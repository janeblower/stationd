//! HLS for the player: the AAC variant of a station, its new segments as
//! the playlist moves on, and their audio out of MPEG-TS.

use std::collections::VecDeque;
use std::time::Duration;

use anyhow::{Context, bail};
use mpeg2ts::pes::{PesPacketReader, ReadPesPacket};
use mpeg2ts::ts::TsPacketReader;
use reqwest::Url;
use tokio::sync::mpsc;

use crate::journal::log;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Segments from a live playlist's end to start at, as the HLS spec asks.
const LIVE_EDGE: usize = 3;
/// Playlist or segment failures in a row that end a station.
const FAILURES: u32 = 5;
const SEEN: usize = 64;

/// The audio of the HLS stream at `url`, segment by segment, until the
/// playlist ends.
pub async fn audio(
    client: reqwest::Client,
    url: Url,
    tx: mpsc::Sender<Vec<u8>>,
) -> anyhow::Result<()> {
    let (mut url, mut playlist) = fetch_playlist(&client, url).await?;
    if !playlist.variants.is_empty() {
        let variant = pick_variant(&playlist.variants).context("no audio variant")?;
        url = url.join(&variant.uri)?;
        (url, playlist) = fetch_playlist(&client, url).await?;
    }
    let mut seen = VecDeque::new();
    let mut first = true;
    let mut failures = 0;
    loop {
        if let Some(why) = playlist.unsupported {
            bail!("{url}: {why}");
        }
        for uri in new_segments(&playlist, &mut seen, first) {
            let segment = match fetch(&client, url.join(&uri)?).await {
                Ok(segment) => segment,
                Err(err) if failures < FAILURES => {
                    failures += 1;
                    log(format_args!("player: {err:#}"));
                    continue;
                }
                Err(err) => return Err(err),
            };
            failures = 0;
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

async fn fetch(client: &reqwest::Client, url: Url) -> anyhow::Result<Vec<u8>> {
    let answer = client
        .get(url.clone())
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await?
        .error_for_status()?;
    Ok(answer
        .bytes()
        .await
        .with_context(|| url.to_string())?
        .into())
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
    segments: Vec<String>,
    /// `EXT-X-TARGETDURATION`, seconds.
    target: u64,
    end: bool,
    unsupported: Option<&'static str>,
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
        let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
        if lines.next()?.trim_start_matches('\u{feff}') != "#EXTM3U" {
            return None;
        }
        let mut p = Self::default();
        let mut variant = None;
        for line in lines {
            if let Some(attrs) = line.strip_prefix("#EXT-X-STREAM-INF:") {
                variant = Some(Variant {
                    uri: String::new(),
                    bandwidth: attr(attrs, "BANDWIDTH")
                        .and_then(|b| b.parse().ok())
                        .unwrap_or(0),
                    lc: attr(attrs, "CODECS").is_some_and(|c| c.contains("mp4a.40.2")),
                });
            } else if let Some(target) = line.strip_prefix("#EXT-X-TARGETDURATION:") {
                p.target = target.parse().unwrap_or(0);
            } else if line == "#EXT-X-ENDLIST" {
                p.end = true;
            } else if let Some(attrs) = line.strip_prefix("#EXT-X-KEY:") {
                if attr(attrs, "METHOD") != Some("NONE") {
                    p.unsupported = Some("encrypted HLS");
                }
            } else if line.starts_with("#EXT-X-MAP:") {
                p.unsupported = Some("fragmented MP4 HLS");
            } else if line.starts_with('#') {
                continue;
            } else if let Some(mut v) = variant.take() {
                v.uri = line.into();
                p.variants.push(v);
            } else {
                p.segments.push(line.into());
            }
        }
        Some(p)
    }
}

/// The value of `key` in an attribute list such as
/// `BANDWIDTH=100400,CODECS="mp4a.40.2,avc1.4d401f"`.
fn attr<'a>(mut list: &'a str, key: &str) -> Option<&'a str> {
    while !list.is_empty() {
        let (name, rest) = list.split_once('=')?;
        let (value, next) = match rest.strip_prefix('"') {
            Some(quoted) => {
                let (value, next) = quoted.split_once('"')?;
                (value, next.strip_prefix(',').unwrap_or(next))
            }
            None => rest.split_once(',').unwrap_or((rest, "")),
        };
        if name.trim() == key {
            return Some(value);
        }
        list = next;
    }
    None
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
fn new_segments(playlist: &Playlist, seen: &mut VecDeque<String>, first: bool) -> Vec<String> {
    let skip = if first && !playlist.end {
        playlist.segments.len().saturating_sub(LIVE_EDGE)
    } else {
        0
    };
    let mut new = Vec::new();
    for uri in &playlist.segments[skip..] {
        if seen.contains(uri) {
            continue;
        }
        seen.push_back(uri.clone());
        if seen.len() > SEEN {
            seen.pop_front();
        }
        new.push(uri.clone());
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
    fn reads_attribute_lists_with_quoted_commas() {
        let list = "BANDWIDTH=1,CODECS=\"mp4a.40.2,avc1\",AUDIO=\"a\"";
        assert_eq!(attr(list, "CODECS"), Some("mp4a.40.2,avc1"));
        assert_eq!(attr(list, "AUDIO"), Some("a"));
        assert_eq!(attr(list, "BANDWIDTH"), Some("1"));
        assert_eq!(attr(list, "NONE"), None);
    }

    #[test]
    fn refuses_what_it_cannot_play() {
        assert!(Playlist::parse("<html>").is_none());
        let key = parse("#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"k\"\na.ts\n");
        assert_eq!(key.unsupported, Some("encrypted HLS"));
        let map = parse("#EXTM3U\n#EXT-X-MAP:URI=\"init.mp4\"\na.m4s\n");
        assert_eq!(map.unsupported, Some("fragmented MP4 HLS"));
        assert_eq!(
            parse("#EXTM3U\n#EXT-X-KEY:METHOD=NONE\na.ts\n").unsupported,
            None
        );
    }

    #[test]
    fn a_live_stream_starts_near_its_end_and_plays_each_segment_once() {
        let mut seen = VecDeque::new();
        let first = parse(&media(&["a", "b", "c", "d", "e"], false));
        assert_eq!(first.target, 6);
        assert_eq!(new_segments(&first, &mut seen, true), ["c", "d", "e"]);
        let next = parse(&media(&["d", "e", "f"], false));
        assert_eq!(new_segments(&next, &mut seen, false), ["f"]);
        let whole = parse(&media(&["a", "b"], true));
        assert_eq!(new_segments(&whole, &mut VecDeque::new(), true), ["a", "b"]);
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
        let fetching = audio(reqwest::Client::new(), url, tx);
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
