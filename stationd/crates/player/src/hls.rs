//! HLS for the player: the AAC variant of a station, its new segments as
//! the playlist moves on, and their audio out of MPEG-TS. Fragmented MP4
//! goes to the decoder as it is, each init section before the first
//! segment that needs it. AES-128 segments are decrypted with their key.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use aes::cipher::{BlockModeDecrypt, KeyIvInit, block_padding::Pkcs7};
use anyhow::{Context, bail};
use mpeg2ts::pes::{PesPacketReader, ReadPesPacket};
use mpeg2ts::ts::TsPacketReader;
use quick_m3u8::config::ParsingOptionsBuilder;
use quick_m3u8::tag::KnownTag;
use quick_m3u8::tag::hls::{EnumeratedString, Method, Tag};
use quick_m3u8::{HlsLine, Reader};
use reqwest::{Url, header};
use tokio::sync::mpsc;

use stationd_helpers::journal::log;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Segments from a live playlist's end to start at, as the HLS spec asks.
const LIVE_EDGE: usize = 3;
/// Playlist or segment failures in a row that end a station.
const FAILURES: u32 = 5;
const SEEN: usize = 64;

/// The audio of the HLS stream at `url`, segment by segment, until the
/// playlist ends; `live` is set if it has no end yet.
pub async fn audio(
    client: reqwest::Client,
    url: Url,
    tx: mpsc::Sender<Vec<u8>>,
    live: &AtomicBool,
) -> anyhow::Result<()> {
    let (mut url, mut playlist) = fetch_playlist(&client, url).await?;
    if !playlist.variants.is_empty() {
        let variant = pick_variant(&playlist.variants).context("no audio variant")?;
        url = url.join(&variant.uri)?;
        (url, playlist) = fetch_playlist(&client, url).await?;
    }
    live.store(!playlist.end, Ordering::Relaxed);
    let mut seen = VecDeque::new();
    let mut first = true;
    let mut failures = 0;
    let mut init_sent = None;
    let mut last_key: Option<(Url, [u8; 16])> = None;
    loop {
        if let Some(why) = playlist.unsupported {
            bail!("{url}: {why}");
        }
        for segment in new_segments(&playlist, &mut seen, first) {
            let init = segment.init.filter(|init| init_sent.as_ref() != Some(init));
            let fetched = async {
                let mut audio = match &init {
                    Some(init) => fetch(&client, url.join(&init.uri)?, init.range).await?,
                    None => Vec::new(),
                };
                let part = &segment.part;
                let mut media = fetch(&client, url.join(&part.uri)?, part.range).await?;
                if let Some(key) = &segment.key {
                    let at = url.join(&key.uri)?;
                    let bytes = match &last_key {
                        Some((cached, bytes)) if *cached == at => *bytes,
                        _ => {
                            let raw = fetch(&client, at.clone(), None).await?;
                            let bytes: [u8; 16] = raw
                                .try_into()
                                .map_err(|_| anyhow::anyhow!("{at}: not an AES-128 key"))?;
                            last_key = Some((at, bytes));
                            bytes
                        }
                    };
                    let iv = key.iv.unwrap_or(u128::from(segment.sequence).to_be_bytes());
                    media = decrypt(&bytes, &iv, &media)?;
                }
                audio.extend(media);
                anyhow::Ok(audio)
            };
            let segment = match fetched.await {
                Ok(segment) => segment,
                Err(err) if failures < FAILURES => {
                    failures += 1;
                    log(format_args!("player: {err:#}"));
                    continue;
                }
                Err(err) => return Err(err),
            };
            failures = 0;
            if init.is_some() {
                init_sent = init;
            }
            if tx.send(audio_of(segment)?).await.is_err() {
                return Ok(());
            }
        }
        first = false;
        if playlist.end {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_secs(playlist.target.max(1)) / 2).await;
        match fetch_playlist(&client, url.clone()).await {
            Ok((_, next)) => {
                failures = 0;
                playlist = next;
            }
            Err(err) if failures < FAILURES => {
                failures += 1;
                log(format_args!("player: {err:#}"));
            }
            Err(err) => return Err(err),
        }
    }
}

/// `url`, or the `(offset, length)` of it.
async fn fetch(
    client: &reqwest::Client,
    url: Url,
    range: Option<(u64, u64)>,
) -> anyhow::Result<Vec<u8>> {
    let mut request = client.get(url.clone()).timeout(REQUEST_TIMEOUT);
    if let Some((offset, length)) = range {
        let last = offset + length.max(1) - 1;
        request = request.header(header::RANGE, format!("bytes={offset}-{last}"));
    }
    let answer = request.send().await?.error_for_status()?;
    Ok(answer
        .bytes()
        .await
        .with_context(|| url.to_string())?
        .into())
}

/// An AES-128-CBC segment, PKCS#7-padded.
fn decrypt(key: &[u8; 16], iv: &[u8; 16], data: &[u8]) -> anyhow::Result<Vec<u8>> {
    cbc::Decryptor::<aes::Aes128>::new(key.into(), iv.into())
        .decrypt_padded_vec::<Pkcs7>(data)
        .map_err(|_| anyhow::anyhow!("AES-128: bad padding, a wrong key?"))
}

/// The playlist and where it was found, past redirects, which its links
/// are relative to.
async fn fetch_playlist(client: &reqwest::Client, url: Url) -> anyhow::Result<(Url, Playlist)> {
    let answer = client
        .get(url)
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await?
        .error_for_status()?;
    let url = answer.url().clone();
    let text = answer.text().await?;
    let playlist = Playlist::parse(&text).with_context(|| format!("{url}: not a playlist"))?;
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
        let text = text.trim_start_matches('\u{feff}');
        let mut lines = Reader::from_str(
            text,
            ParsingOptionsBuilder::new()
                .with_parsing_for_m3u()
                .with_parsing_for_stream_inf()
                .with_parsing_for_targetduration()
                .with_parsing_for_endlist()
                .with_parsing_for_key()
                .with_parsing_for_map()
                .with_parsing_for_byterange()
                .with_parsing_for_media_sequence()
                .build(),
        );
        let Ok(Some(HlsLine::KnownTag(KnownTag::Hls(Tag::M3u(_))))) = lines.read_line() else {
            return None;
        };
        let mut p = Self::default();
        let mut variant = None;
        let mut init = None;
        let (mut key, mut sequence) = (None, 0);
        // `EXT-X-BYTERANGE` for the next URI, and where the last one ended.
        let mut range: Option<(Option<u64>, u64)> = None;
        let mut end: Option<(String, u64)> = None;
        // A malformed line is skipped, as unknown tags are.
        while let Some(line) = lines.read_line().transpose() {
            match line {
                Ok(HlsLine::KnownTag(KnownTag::Hls(tag))) => match tag {
                    Tag::StreamInf(inf) => {
                        variant = Some(Variant {
                            uri: String::new(),
                            bandwidth: inf.bandwidth(),
                            lc: inf.codecs().is_some_and(|c| c.contains("mp4a.40.2")),
                        });
                    }
                    Tag::Targetduration(t) => p.target = t.target_duration(),
                    Tag::Endlist(_) => p.end = true,
                    Tag::Key(tag) => {
                        key = None;
                        match tag.method() {
                            EnumeratedString::Known(Method::None) => {}
                            EnumeratedString::Known(Method::Aes128) => {
                                let iv = tag.iv().map(|iv| {
                                    let hex = iv.trim_start_matches("0x").trim_start_matches("0X");
                                    u128::from_str_radix(hex, 16).map(u128::to_be_bytes)
                                });
                                match (tag.uri(), iv.transpose()) {
                                    (Some(uri), Ok(iv)) => {
                                        key = Some(Key {
                                            uri: uri.to_owned(),
                                            iv,
                                        });
                                    }
                                    _ => p.unsupported = Some("a malformed AES-128 key"),
                                }
                            }
                            _ => p.unsupported = Some("SAMPLE-AES encrypted HLS"),
                        }
                    }
                    Tag::MediaSequence(m) => sequence = m.media_sequence(),
                    Tag::Map(map) => {
                        init = Some(Part {
                            uri: map.uri().to_owned(),
                            range: map.byterange().map(|r| (r.offset, r.length)),
                        });
                    }
                    Tag::Byterange(r) => range = Some((r.offset(), r.length())),
                    _ => {}
                },
                Ok(HlsLine::Uri(uri)) => {
                    let uri = uri.trim().to_owned();
                    match variant.take() {
                        Some(mut v) => {
                            v.uri = uri;
                            p.variants.push(v);
                        }
                        None => {
                            let range = range.take().map(|(offset, length)| {
                                let follows = end.as_ref().filter(|(u, _)| *u == uri);
                                let offset = offset.or(follows.map(|(_, at)| *at)).unwrap_or(0);
                                end = Some((uri.clone(), offset + length));
                                (offset, length)
                            });
                            // shortcut: an init section under a key is not decrypted; rare.
                            p.segments.push(Segment {
                                part: Part { uri, range },
                                init: init.clone(),
                                key: key.clone(),
                                sequence,
                            });
                            sequence += 1;
                        }
                    }
                }
                _ => {}
            }
        }
        Some(p)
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
pub fn audio_of(segment: Vec<u8>) -> anyhow::Result<Vec<u8>> {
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
        let (tx, mut rx) = mpsc::channel(4);
        let _ = rustls::crypto::ring::default_provider().install_default();
        let live = AtomicBool::new(false);
        let fetching = audio(reqwest::Client::new(), url, tx, &live);
        let draining = async {
            let mut all = Vec::new();
            while let Some(piece) = rx.recv().await {
                all.extend(piece);
            }
            all
        };
        let (fetched, got) = tokio::join!(fetching, draining);
        fetched.unwrap();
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
        let (tx, mut rx) = mpsc::channel(4);
        let _ = rustls::crypto::ring::default_provider().install_default();
        let live = AtomicBool::new(false);
        let fetching = audio(reqwest::Client::new(), url, tx, &live);
        let draining = async {
            let mut all = Vec::new();
            while let Some(piece) = rx.recv().await {
                all.extend(piece);
            }
            all
        };
        let (fetched, got) = tokio::join!(fetching, draining);
        fetched.unwrap();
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
        let (tx, mut rx) = mpsc::channel(4);
        let _ = rustls::crypto::ring::default_provider().install_default();
        let live = AtomicBool::new(false);
        let fetching = audio(reqwest::Client::new(), url, tx, &live);
        let draining = async {
            let mut all = Vec::new();
            while let Some(piece) = rx.recv().await {
                all.extend(piece);
            }
            all
        };
        let (fetched, got) = tokio::join!(fetching, draining);
        fetched.unwrap();
        assert_eq!(got, b"s1s2");
    }
}
