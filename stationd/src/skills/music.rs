//! Music from the user's yt-resolver: a query becomes a direct m4a link that
//! the speaker's own player streams. The link is bound to the home's public
//! address and expires, so it is resolved again when it goes stale.

use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{lock, web};
use crate::device::{audio_play_directive, audio_stop_directive, player_pause_directives};
use crate::schedule::Schedule;

pub const CONNECTION: &str = "yt_resolver";
/// The resolver refuses longer queries.
const MAX_QUERY_CHARS: usize = 200;
const MAX_ANSWER_BYTES: u64 = 16 << 10;
/// A link this close to expiry is resolved again before it is played.
const EXPIRY_MARGIN_S: i64 = 120;
pub const UNAVAILABLE: &str = "Сервис музыки недоступен";
const NOT_FOUND: &str = "Не нашла";

/// The resolver itself is at fault; the connection counts as down.
#[derive(Debug, thiserror::Error)]
#[error("{spoken}")]
pub struct Down {
    pub spoken: &'static str,
    pub reason: String,
}

pub fn definitions() -> Vec<Value> {
    let bare = |name: &str, description: &str| {
        json!({"type": "function", "function": {
            "name": name, "description": description,
            "parameters": {"type": "object", "properties": {}, "required": []}}})
    };
    vec![
        json!({"type": "function", "function": {
            "name": "play_music",
            "description": "Find a song, an artist or music for a mood on YouTube Music and play \
                            it on the speaker.",
            "parameters": {"type": "object", "properties": {
                "query": {"type": "string", "description":
                    "Song and artist as the user said them; for a mood, a concrete search such \
                     as «спокойная фортепианная музыка»"}
            }, "required": ["query"]}
        }}),
        bare("pause_music", "Pause the music."),
        bare("resume_music", "Resume the paused music."),
        bare("stop_music", "Stop the music."),
        bare(
            "now_playing",
            "What music is playing now: title, artist, whether paused.",
        ),
    ]
}

pub fn is_tool(name: &str) -> bool {
    matches!(
        name,
        "play_music" | "pause_music" | "resume_music" | "stop_music" | "now_playing"
    )
}

/// Said at once when `play_music` is called, so resolving is not silence.
pub fn filler(args: &Value) -> String {
    let query: String = args
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .chars()
        .take(60)
        .collect();
    match query.as_str() {
        "" => "Включаю.".to_owned(),
        q => format!("Включаю {q}."),
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Track {
    /// The player's stream id: played again, the same id resumes.
    id: String,
    url: String,
    title: String,
    artist: Option<String>,
    query: String,
    expires_at: Option<i64>,
    paused: bool,
}

#[derive(Deserialize)]
struct Found {
    url: String,
    title: String,
    artist: Option<String>,
    duration_s: Option<u64>,
    expires_at: Option<i64>,
}

/// The track last started here. The speaker's own «стоп» and the radio do
/// not tell stationd, so it may be stale.
#[derive(Default)]
pub struct Player {
    track: Mutex<Option<Track>>,
}

impl Player {
    /// `now` is unix seconds.
    pub async fn call(
        &self,
        api: &web::Api,
        schedule: &Schedule,
        name: &str,
        args: &Value,
        now: i64,
    ) -> anyhow::Result<Value> {
        let current = lock(&self.track).clone();
        match (name, current) {
            ("play_music", _) => {
                let query = args
                    .get("query")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .trim();
                if query.is_empty() {
                    bail!("say what to play");
                }
                let (track, found) = resolve(api, query).await?;
                self.start(schedule, track)?;
                Ok(json!({"playing": found.title, "artist": found.artist,
                          "duration_s": found.duration_s}))
            }
            ("stop_music", _) => {
                schedule.send(vec![audio_stop_directive()])?;
                *lock(&self.track) = None;
                Ok(json!({"stopped": true}))
            }
            ("now_playing", None) => Ok(json!({"playing": null})),
            ("now_playing", Some(t)) => Ok(json!({
                "title": t.title, "artist": t.artist, "paused": t.paused})),
            (_, None) => bail!("nothing was played"),
            ("pause_music", Some(mut t)) => {
                schedule.send(player_pause_directives())?;
                t.paused = true;
                let title = t.title.clone();
                *lock(&self.track) = Some(t);
                Ok(json!({"paused": title}))
            }
            ("resume_music", Some(t)) => {
                let title = t.title.clone();
                let track = if t.expires_at.is_some_and(|at| at - EXPIRY_MARGIN_S <= now) {
                    resolve(api, &t.query).await?.0
                } else {
                    Track { paused: false, ..t }
                };
                self.start(schedule, track)?;
                Ok(json!({"playing": title}))
            }
            _ => bail!("no such tool: {name}"),
        }
    }

    fn start(&self, schedule: &Schedule, track: Track) -> anyhow::Result<()> {
        schedule.send(vec![audio_play_directive(
            &track.id,
            &track.url,
            &track.title,
        )])?;
        *lock(&self.track) = Some(track);
        Ok(())
    }
}

/// `health_path`, then the token: the resolver checks it before the query,
/// so a request without one answers 400 only to a valid token.
pub async fn probe(api: &web::Api) -> anyhow::Result<()> {
    web::probe(api).await?;
    let (status, _) = web::script_request(api, "GET", "/resolve", &[], None, 1).await?;
    match status {
        401 | 403 => bail!("HTTP {status}: the token was refused"),
        _ => Ok(()),
    }
}

async fn resolve(api: &web::Api, query: &str) -> anyhow::Result<(Track, Found)> {
    let q: String = query.chars().take(MAX_QUERY_CHARS).collect();
    let down = |spoken, reason| Down { spoken, reason };
    let (status, body) = web::script_request(
        api,
        "GET",
        "/resolve",
        &[("q".to_owned(), q.clone())],
        None,
        MAX_ANSWER_BYTES,
    )
    .await
    .map_err(|e| down(UNAVAILABLE, format!("{e:#}")))?;
    let error = body.get("error").and_then(Value::as_str).unwrap_or("");
    match status {
        200 => {}
        404 => bail!(NOT_FOUND),
        401 | 403 => {
            let reason = format!("HTTP {status}: the token was refused");
            return Err(down("Сервис музыки не принял ключ", reason).into());
        }
        503 => return Err(down(UNAVAILABLE, format!("HTTP {status}")).into()),
        _ => bail!("Не получилось включить: HTTP {status} {error}"),
    }
    let found: Found = serde_json::from_value(body).context("the resolver's answer is unclear")?;
    if !(found.url.starts_with("https://") || found.url.starts_with("http://")) {
        bail!("the resolver gave no web link");
    }
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    let track = Track {
        // A fresh stream id: a repeated one makes the player resume, not restart.
        id: format!("stationd-music-{millis}"),
        url: found.url.clone(),
        title: found.title.clone(),
        artist: found.artist.clone(),
        query: q,
        expires_at: found.expires_at,
        paused: false,
    };
    Ok((track, found))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::HttpConnection;
    use wiremock::matchers::{header, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn api(server: &MockServer) -> web::Api {
        let conn: HttpConnection = serde_json::from_value(json!({
            "base_url": server.uri(), "allow_private": true,
            "auth": {"scheme": "Bearer"}, "health_path": "/healthz"}))
        .unwrap();
        let mut api = web::Api::new(conn, "/nonexistent".into());
        api.key = Some("secret-token".into());
        api
    }

    fn schedule() -> Schedule {
        Schedule::load(None, jiff::tz::TimeZone::UTC).unwrap()
    }

    async fn resolver(q: &str, status: u16, body: Value) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(path("/resolve"))
            .and(query_param("q", q))
            .and(header("authorization", "Bearer secret-token"))
            .respond_with(ResponseTemplate::new(status).set_body_json(body))
            .mount(&server)
            .await;
        server
    }

    fn found(url: &str, expires_at: i64) -> Value {
        json!({"url": url, "title": "Yesterday", "artist": "The Beatles",
               "duration_s": 126, "expires_at": expires_at})
    }

    #[tokio::test]
    async fn plays_pauses_resumes_and_stops() {
        let server = resolver("битлз", 200, found("https://g/v?1", 10_000)).await;
        let (api, schedule, player) = (api(&server), schedule(), Player::default());
        let mut rx = schedule.subscribe();
        let play = json!({"query": " битлз "});
        let out = player
            .call(&api, &schedule, "play_music", &play, 0)
            .await
            .unwrap();
        assert_eq!(out["playing"], "Yesterday");
        let started = rx.try_recv().unwrap();
        assert_eq!(started[0].name, "audio_play");
        let none = json!({});
        let now = || player.call(&api, &schedule, "now_playing", &none, 0);
        assert_eq!(now().await.unwrap()["paused"], false);

        player
            .call(&api, &schedule, "pause_music", &json!({}), 0)
            .await
            .unwrap();
        let names: Vec<String> = rx.try_recv().unwrap().into_iter().map(|d| d.name).collect();
        assert_eq!(names, ["player_pause", "clear_queue"]);
        assert_eq!(now().await.unwrap()["paused"], true);

        player
            .call(&api, &schedule, "resume_music", &json!({}), 100)
            .await
            .unwrap();
        assert_eq!(rx.try_recv().unwrap(), started, "same stream id resumes");

        player
            .call(&api, &schedule, "stop_music", &json!({}), 0)
            .await
            .unwrap();
        assert_eq!(rx.try_recv().unwrap()[0].name, "audio_stop");
        assert_eq!(now().await.unwrap()["playing"], Value::Null);
        let err = player.call(&api, &schedule, "resume_music", &none, 0);
        assert!(err.await.is_err());
    }

    #[tokio::test]
    async fn a_stale_link_is_resolved_again_on_resume() {
        let server = resolver("битлз", 200, found("https://g/v?1", 1_000)).await;
        let (api, schedule, player) = (api(&server), schedule(), Player::default());
        let mut rx = schedule.subscribe();
        let play = json!({"query": "битлз"});
        player
            .call(&api, &schedule, "play_music", &play, 0)
            .await
            .unwrap();
        let first = rx.try_recv().unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        player
            .call(&api, &schedule, "resume_music", &json!({}), 950)
            .await
            .unwrap();
        let again = rx.try_recv().unwrap();
        assert_eq!(again[0].name, "audio_play");
        assert_ne!(again, first, "a fresh stream id");
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn failures_say_what_happened() {
        let schedule = schedule();
        let _rx = schedule.subscribe();
        let play = json!({"query": "x"});
        let run = |status: u16| {
            let (schedule, play) = (&schedule, &play);
            async move {
                let server = resolver("x", status, json!({"error": "e"})).await;
                Player::default()
                    .call(&api(&server), schedule, "play_music", play, 0)
                    .await
                    .unwrap_err()
            }
        };
        assert_eq!(run(404).await.to_string(), "Не нашла");
        let refused = run(401).await;
        let down = refused.downcast_ref::<Down>().unwrap();
        assert!(down.reason.contains("401"), "{}", down.reason);
        assert!(run(503).await.downcast_ref::<Down>().is_some());
        assert!(run(502).await.downcast_ref::<Down>().is_none());
        let server = resolver("x", 200, found("file:///etc/passwd", 0)).await;
        let api = api(&server);
        let out = Player::default()
            .call(&api, &schedule, "play_music", &play, 0)
            .await;
        assert!(out.is_err());
        let mut gone = api.clone();
        gone.conn.base_url = "http://127.0.0.1:9".into();
        let gone = Player::default()
            .call(&gone, &schedule, "play_music", &play, 0)
            .await
            .unwrap_err();
        assert!(gone.downcast_ref::<Down>().is_some(), "{gone:#}");
    }

    #[test]
    fn filler_names_the_request() {
        assert_eq!(
            filler(&json!({"query": "что-нибудь спокойное"})),
            "Включаю что-нибудь спокойное."
        );
        assert_eq!(filler(&json!({})), "Включаю.");
    }
}
