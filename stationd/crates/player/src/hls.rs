//! HLS for the player: the AAC variant of a station, its new segments as
//! the playlist moves on, and their audio out of MPEG-TS. Fragmented MP4
//! goes to the decoder as it is, each init section before the first
//! segment that needs it. AES-128 segments are decrypted with their key.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use aes::cipher::{BlockModeDecrypt, KeyIvInit, block_padding::Pkcs7};
use anyhow::{Context, Result, bail};
use mpeg2ts::pes::{PesPacketReader, ReadPesPacket};
use mpeg2ts::ts::TsPacketReader;
use quick_m3u8::config::ParsingOptionsBuilder;
use quick_m3u8::tag::KnownTag;
use quick_m3u8::tag::hls::{EnumeratedString, Key as KeyTag, Method, Tag};
use quick_m3u8::{HlsLine, Reader};
use reqwest::{Client, Url, header};
use stationd_helpers::http;
use stationd_helpers::journal::log;
use tokio::sync::mpsc;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Segments from a live playlist's end to start at, as the HLS spec asks.
const LIVE_EDGE: usize = 3;
/// Playlist or segment failures in a row that end a station.
const FAILURES: u32 = 5;
const SEEN: usize = 64;
/// Of a playlist or a segment, which holds some seconds of sound.
const MAX_BYTES: usize = 32 << 20;

/// The audio of the HLS stream at `url`, segment by segment, until the
/// playlist ends; `live` is set if it has no end yet.
pub async fn audio(
    client: Client,
    url: Url,
    tx: mpsc::Sender<Vec<u8>>,
    live: &AtomicBool,
) -> Result<()> {
    let (mut url, mut playlist) = fetch_playlist(&client, url).await?;
    if !playlist.variants.is_empty() {
        let variant = pick_variant(&playlist.variants).context("no audio variant")?;
        url = url.join(&variant.uri)?;
        (url, playlist) = fetch_playlist(&client, url).await?;
    }
    live.store(!playlist.end, Ordering::Relaxed);
    let mut reader = SegmentReader::new(client.clone());
    let mut patience = Patience::default();
    let mut seen = VecDeque::new();
    let mut first = true;
    loop {
        if let Some(why) = playlist.unsupported {
            bail!(why);
        }
        for segment in new_segments(&playlist, &mut seen, first) {
            let Some(audio) = patience.try_on(reader.read(&url, segment).await)? else {
                continue;
            };
            if tx.send(audio).await.is_err() {
                return Ok(());
            }
        }
        first = false;
        if playlist.end {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_secs(playlist.target.max(1)) / 2).await;
        if let Some((_, next)) = patience.try_on(fetch_playlist(&client, url.clone()).await)? {
            playlist = next;
        }
    }
}

/// Lets a few failures in a row pass.
#[derive(Default)]
struct Patience(u32);

impl Patience {
    fn try_on<T>(&mut self, result: Result<T>) -> Result<Option<T>> {
        match result {
            Ok(value) => {
                self.0 = 0;
                Ok(Some(value))
            }
            Err(err) if self.0 < FAILURES => {
                self.0 += 1;
                log(format_args!("player: {err:#}"));
                Ok(None)
            }
            Err(err) => Err(err),
        }
    }
}

/// Fetches segments and keeps what the next ones share.
struct SegmentReader {
    client: Client,
    key: Option<(Url, [u8; 16])>,
    /// The init section the decoder has.
    init: Option<Part>,
}

impl SegmentReader {
    fn new(client: Client) -> Self {
        Self {
            client,
            key: None,
            init: None,
        }
    }

    /// The segment's audio, its init section first if the decoder lacks it.
    async fn read(&mut self, base: &Url, segment: Segment) -> Result<Vec<u8>> {
        let mut audio = Vec::new();
        let new_init = segment.init.filter(|init| self.init.as_ref() != Some(init));
        if let Some(init) = &new_init {
            audio = self.part(base, init).await?;
        }
        let mut media = self.part(base, &segment.part).await?;
        if let Some(key) = &segment.key {
            let iv = key.iv.unwrap_or(u128::from(segment.sequence).to_be_bytes());
            media = decrypt(&self.key(base.join(&key.uri)?).await?, &iv, &media)?;
        }
        audio.extend(audio_of(media)?);
        if new_init.is_some() {
            self.init = new_init;
        }
        Ok(audio)
    }

    async fn part(&self, base: &Url, part: &Part) -> Result<Vec<u8>> {
        Ok(fetch(&self.client, base.join(&part.uri)?, part.range)
            .await?
            .1)
    }

    async fn key(&mut self, url: Url) -> Result<[u8; 16]> {
        if let Some((_, key)) = self.key.as_ref().filter(|(at, _)| *at == url) {
            return Ok(*key);
        }
        let (_, bytes) = fetch(&self.client, url.clone(), None).await?;
        let Ok(key) = <[u8; 16]>::try_from(bytes) else {
            bail!("not an AES-128 key");
        };
        self.key = Some((url, key));
        Ok(key)
    }
}

/// `url` or the `(offset, length)` of it, and where it was found, past
/// redirects.
async fn fetch(client: &Client, url: Url, range: Option<(u64, u64)>) -> Result<(Url, Vec<u8>)> {
    let mut request = client.get(url).timeout(REQUEST_TIMEOUT);
    if let Some((offset, length)) = range {
        let last = offset + length.max(1) - 1;
        request = request.header(header::RANGE, format!("bytes={offset}-{last}"));
    }
    let answer = http::send(request).await?;
    let url = answer.url().clone();
    Ok((url, http::body(answer, MAX_BYTES).await?))
}

/// An AES-128-CBC segment, PKCS#7-padded.
fn decrypt(key: &[u8; 16], iv: &[u8; 16], data: &[u8]) -> Result<Vec<u8>> {
    cbc::Decryptor::<aes::Aes128>::new(key.into(), iv.into())
        .decrypt_padded_vec::<Pkcs7>(data)
        .map_err(|_| anyhow::anyhow!("AES-128: bad padding, a wrong key?"))
}

/// The playlist and the address its links are relative to.
async fn fetch_playlist(client: &Client, url: Url) -> Result<(Url, Playlist)> {
    let (url, bytes) = fetch(client, url, None).await?;
    let playlist = Playlist::parse(&String::from_utf8_lossy(&bytes)).context("not a playlist")?;
    Ok((url, playlist))
}

/// What the player needs of a playlist: the variants of a master playlist
/// or the segments of a media one.
#[derive(Debug, Default)]
struct Playlist {
    variants: Vec<Variant>,
    segments: Vec<Segment>,
    /// `EXT-X-TARGETDURATION`, seconds.
    target: u64,
    end: bool,
    unsupported: Option<&'static str>,
}

/// A resource, or the `(offset, length)` of it.
#[derive(Debug, Clone, PartialEq)]
struct Part {
    uri: String,
    range: Option<(u64, u64)>,
}

#[derive(Debug, Clone, PartialEq)]
struct Segment {
    part: Part,
    /// `EXT-X-MAP`: what the decoder needs first.
    init: Option<Part>,
    key: Option<Key>,
    /// Its media sequence number: the IV when the key names none.
    sequence: u64,
}

/// `EXT-X-KEY` with `METHOD=AES-128`.
#[derive(Debug, Clone, PartialEq)]
struct Key {
    uri: String,
    iv: Option<[u8; 16]>,
}

#[derive(Debug, Default)]
struct Variant {
    uri: String,
    bandwidth: u64,
    /// AAC-LC by its `CODECS`.
    lc: bool,
}

impl Playlist {
    fn parse(text: &str) -> Option<Self> {
        let options = ParsingOptionsBuilder::new()
            .with_parsing_for_m3u()
            .with_parsing_for_stream_inf()
            .with_parsing_for_targetduration()
            .with_parsing_for_endlist()
            .with_parsing_for_key()
            .with_parsing_for_map()
            .with_parsing_for_byterange()
            .with_parsing_for_media_sequence()
            .build();
        let mut lines = Reader::from_str(text.trim_start_matches('\u{feff}'), options);
        let Ok(Some(HlsLine::KnownTag(KnownTag::Hls(Tag::M3u(_))))) = lines.read_line() else {
            return None;
        };
        let mut parser = Parser::default();
        while let Some(line) = lines.read_line().transpose() {
            match line {
                Ok(HlsLine::KnownTag(KnownTag::Hls(tag))) => parser.tag(&tag),
                Ok(HlsLine::Uri(uri)) => parser.uri(uri.trim()),
                // A malformed line is skipped, as unknown tags are.
                _ => {}
            }
        }
        Some(parser.playlist)
    }
}

/// What the tags so far say of the next URIs.
#[derive(Default)]
struct Parser {
    playlist: Playlist,
    variant: Option<Variant>,
    init: Option<Part>,
    key: Option<Key>,
    sequence: u64,
    /// The offset, if told, and the length of the next part.
    range: Option<(Option<u64>, u64)>,
    /// Where the last part of a URI ended.
    end: Option<(String, u64)>,
}

impl Parser {
    fn tag(&mut self, tag: &Tag) {
        match tag {
            Tag::StreamInf(inf) => {
                self.variant = Some(Variant {
                    uri: String::new(),
                    bandwidth: inf.bandwidth(),
                    lc: inf.codecs().is_some_and(|c| c.contains("mp4a.40.2")),
                });
            }
            Tag::Targetduration(t) => self.playlist.target = t.target_duration(),
            Tag::Endlist(_) => self.playlist.end = true,
            Tag::Key(tag) => match key(tag) {
                Ok(key) => self.key = key,
                Err(why) => self.playlist.unsupported = Some(why),
            },
            Tag::MediaSequence(m) => self.sequence = m.media_sequence(),
            Tag::Map(map) => {
                self.init = Some(Part {
                    uri: map.uri().to_owned(),
                    range: map.byterange().map(|r| (r.offset, r.length)),
                });
            }
            Tag::Byterange(r) => self.range = Some((r.offset(), r.length())),
            _ => {}
        }
    }

    fn uri(&mut self, uri: &str) {
        let uri = uri.to_owned();
        if let Some(variant) = self.variant.take() {
            self.playlist.variants.push(Variant { uri, ..variant });
            return;
        }
        let range = self.range.take().map(|(offset, length)| {
            let follows = self.end.as_ref().filter(|(last, _)| *last == uri);
            let offset = offset.or(follows.map(|(_, end)| *end)).unwrap_or(0);
            self.end = Some((uri.clone(), offset + length));
            (offset, length)
        });
        // shortcut: an init section under a key is not decrypted; rare.
        self.playlist.segments.push(Segment {
            part: Part { uri, range },
            init: self.init.clone(),
            key: self.key.clone(),
            sequence: self.sequence,
        });
        self.sequence += 1;
    }
}

fn key(tag: &KeyTag) -> Result<Option<Key>, &'static str> {
    match tag.method() {
        EnumeratedString::Known(Method::None) => return Ok(None),
        EnumeratedString::Known(Method::Aes128) => {}
        _ => return Err("SAMPLE-AES encrypted HLS"),
    }
    let iv = tag.iv().map(|iv| {
        let hex = iv.trim_start_matches("0x").trim_start_matches("0X");
        u128::from_str_radix(hex, 16).map(u128::to_be_bytes)
    });
    match (tag.uri(), iv.transpose()) {
        (Some(uri), Ok(iv)) => Ok(Some(Key {
            uri: uri.to_owned(),
            iv,
        })),
        _ => Err("a malformed AES-128 key"),
    }
}

/// The best AAC-LC variant: symphonia decodes no HE-AAC. Without codecs
/// named, the best one at all.
fn pick_variant(variants: &[Variant]) -> Option<&Variant> {
    let best = |lc_only: bool| {
        variants
            .iter()
            .filter(move |v| v.lc || !lc_only)
            .max_by_key(|v| v.bandwidth)
    };
    best(true).or_else(|| best(false))
}

/// The segments not played yet; a live stream starts [`LIVE_EDGE`]
/// segments from its end.
fn new_segments(playlist: &Playlist, seen: &mut VecDeque<Part>, first: bool) -> Vec<Segment> {
    let skip = if first && !playlist.end {
        playlist.segments.len().saturating_sub(LIVE_EDGE)
    } else {
        0
    };
    let mut new = Vec::new();
    for segment in &playlist.segments[skip..] {
        if seen.contains(&segment.part) {
            continue;
        }
        seen.push_back(segment.part.clone());
        if seen.len() > SEEN {
            seen.pop_front();
        }
        new.push(segment.clone());
    }
    new
}

/// The audio elementary stream of an MPEG-TS segment; any other segment
/// as it is (ADTS or MP3).
fn audio_of(segment: Vec<u8>) -> Result<Vec<u8>> {
    const TS_SYNC: u8 = 0x47;
    if segment.first() != Some(&TS_SYNC) {
        return Ok(segment);
    }
    let mut pes = PesPacketReader::new(TsPacketReader::new(segment.as_slice()));
    let mut audio = Vec::new();
    while let Some(packet) = pes.read_pes_packet().context("MPEG-TS")? {
        if packet.header.stream_id.is_audio() {
            audio.extend(packet.data);
        }
    }
    Ok(audio)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const MASTER: &str = "#EXTM3U
#EXT-X-INDEPENDENT-SEGMENTS
#EXT-X-STREAM-INF:BANDWIDTH=100400,CODECS=\"mp4a.40.2\"
96/playlist.m3u8?hlssid=1
#EXT-X-STREAM-INF:BANDWIDTH=168400,CODECS=\"mp4a.40.5,avc1.4d401f\"
64/playlist.m3u8?hlssid=1
";

    fn media(segments: &[&str], end: bool) -> String {
        let mut text = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXT-X-DISCONTINUITY\n".to_owned();
        for s in segments {
            text += &format!("#EXTINF:6.0,\n{s}\n");
        }
        if end {
            text += "#EXT-X-ENDLIST\n";
        }
        text
    }

    fn parse(text: &str) -> Playlist {
        Playlist::parse(text).unwrap()
    }

    /// All the audio of a stream that ends.
    async fn all(url: Url) -> Vec<u8> {
        let (tx, mut rx) = mpsc::channel(4);
        let live = AtomicBool::new(false);
        let draining = async {
            let mut all = Vec::new();
            while let Some(piece) = rx.recv().await {
                all.extend(piece);
            }
            all
        };
        let (fetched, got) = tokio::join!(audio(http::client(), url, tx, &live), draining);
        fetched.unwrap();
        got
    }

    #[test]
    fn picks_the_aac_lc_variant() {
        let master = parse(MASTER);
        assert_eq!(master.variants.len(), 2);
        assert!(master.segments.is_empty());
        let picked = pick_variant(&master.variants).unwrap();
        assert_eq!(picked.uri, "96/playlist.m3u8?hlssid=1");
        let unnamed =
            parse("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\na\n#EXT-X-STREAM-INF:BANDWIDTH=2\nb\n");
        assert_eq!(pick_variant(&unnamed.variants).unwrap().uri, "b");
    }

    #[test]
    fn refuses_what_it_cannot_play() {
        assert!(Playlist::parse("<html>").is_none());
        let key = parse("#EXTM3U\n#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"k\"\na.ts\n");
        assert_eq!(key.unsupported, Some("SAMPLE-AES encrypted HLS"));
        assert_eq!(
            parse("#EXTM3U\n#EXT-X-KEY:METHOD=NONE\na.ts\n").unsupported,
            None
        );
    }

    fn uris(segments: Vec<Segment>) -> Vec<String> {
        segments.into_iter().map(|s| s.part.uri).collect()
    }

    #[test]
    fn a_live_stream_starts_near_its_end_and_plays_each_segment_once() {
        let mut seen = VecDeque::new();
        let first = parse(&media(&["a", "b", "c", "d", "e"], false));
        assert_eq!(first.target, 6);
        assert_eq!(uris(new_segments(&first, &mut seen, true)), ["c", "d", "e"]);
        let next = parse(&media(&["d", "e", "f"], false));
        assert_eq!(uris(new_segments(&next, &mut seen, false)), ["f"]);
        let whole = parse(&media(&["a", "b"], true));
        assert_eq!(
            uris(new_segments(&whole, &mut VecDeque::new(), true)),
            ["a", "b"]
        );
    }

    #[tokio::test]
    async fn aes_128_segments_are_decrypted() {
        use aes::cipher::BlockModeEncrypt;
        let key = [7u8; 16];
        let encrypt = |iv: [u8; 16], plain: &[u8]| {
            cbc::Encryptor::<aes::Aes128>::new(&key.into(), &iv.into())
                .encrypt_padded_vec::<Pkcs7>(plain)
        };
        // The first by the media sequence number, the second by its IV.
        let s5 = encrypt(u128::to_be_bytes(5), b"first segment");
        let s6 = encrypt(u128::to_be_bytes(0xab), b"second");
        let playlist = "#EXTM3U
#EXT-X-TARGETDURATION:6
#EXT-X-MEDIA-SEQUENCE:5
#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"
#EXTINF:6.0,
s5.aac
#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\",IV=0x000000000000000000000000000000AB
#EXTINF:6.0,
s6.aac
#EXT-X-ENDLIST
";
        let server = MockServer::start().await;
        let ok = |body: Vec<u8>| ResponseTemplate::new(200).set_body_bytes(body);
        for (at, body) in [
            ("a.m3u8", playlist.as_bytes().to_vec()),
            ("key.bin", key.to_vec()),
            ("s5.aac", s5),
            ("s6.aac", s6),
        ] {
            Mock::given(path(format!("/enc/{at}")))
                .respond_with(ok(body))
                .mount(&server)
                .await;
        }
        let url = format!("{}/enc/a.m3u8", server.uri()).parse().unwrap();
        let got = all(url).await;
        assert_eq!(got, b"first segmentsecond");
    }

    /// Apple's fMP4 example: a file served in ranges, its init section first.
    const FMP4: &str = "#EXTM3U
#EXT-X-TARGETDURATION:6
#EXT-X-MAP:URI=\"main.mp4\",BYTERANGE=\"4@0\"
#EXTINF:6.0,
#EXT-X-BYTERANGE:2@4
main.mp4
#EXTINF:6.0,
#EXT-X-BYTERANGE:3
main.mp4
#EXT-X-ENDLIST
";

    #[test]
    fn byte_ranges_follow_each_other() {
        let p = parse(FMP4);
        let init = Some(Part {
            uri: "main.mp4".into(),
            range: Some((0, 4)),
        });
        let ranges: Vec<_> = p.segments.iter().map(|s| s.part.range).collect();
        assert_eq!(ranges, [Some((4, 2)), Some((6, 3))]);
        assert!(p.segments.iter().all(|s| s.init == init));
    }

    #[tokio::test]
    async fn fragmented_mp4_gets_its_init_section_once() {
        use wiremock::Request;
        let server = MockServer::start().await;
        Mock::given(path("/fmp4/a.m3u8"))
            .respond_with(ResponseTemplate::new(200).set_body_string(FMP4))
            .mount(&server)
            .await;
        Mock::given(path("/fmp4/main.mp4"))
            .respond_with(|req: &Request| {
                let file = b"INITs1s22";
                let range = req.headers.get("range").unwrap().to_str().unwrap();
                let (from, to) = range["bytes=".len()..].split_once('-').unwrap();
                let (from, to): (usize, usize) = (from.parse().unwrap(), to.parse().unwrap());
                ResponseTemplate::new(206).set_body_bytes(file[from..=to].to_vec())
            })
            .mount(&server)
            .await;
        let url = format!("{}/fmp4/a.m3u8", server.uri()).parse().unwrap();
        let got = all(url).await;
        assert_eq!(got, b"INITs1s22");
    }

    #[tokio::test]
    async fn follows_the_master_playlist_to_its_segments() {
        let server = MockServer::start().await;
        let ok = |body: String| ResponseTemplate::new(200).set_body_string(body);
        Mock::given(path("/live/playlist.m3u8"))
            .respond_with(ok(MASTER.into()))
            .mount(&server)
            .await;
        Mock::given(path("/live/96/playlist.m3u8"))
            .respond_with(ok(media(&["s1.aac", "s2.aac"], true)))
            .mount(&server)
            .await;
        for s in ["s1", "s2"] {
            Mock::given(path(format!("/live/96/{s}.aac")))
                .respond_with(ok(s.into()))
                .mount(&server)
                .await;
        }
        let url = format!("{}/live/playlist.m3u8", server.uri())
            .parse()
            .unwrap();
        let got = all(url).await;
        assert_eq!(got, b"s1s2");
    }
}
