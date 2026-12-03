//! Music from the user's yt-resolver: a query becomes a direct m4a link that
//! the speaker's own player streams. The scripts in `builtin/music` play it;
//! here are the tool definitions and the resolver's health check.

use anyhow::bail;
use serde_json::{Value, json};

use super::web;

pub const CONNECTION: &str = "yt_resolver";
pub const UNAVAILABLE: &str = "Сервис музыки недоступен";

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
        bare(
            "resume_music",
            "Resume the music, also after the speaker's own pause or stop.",
        ),
        bare("stop_music", "Stop the music."),
        bare(
            "now_playing",
            "The music started last: title, artist, and its state on the speaker:              playing, paused, stopped or unknown.",
        ),
    ]
}

pub fn is_tool(name: &str) -> bool {
    matches!(
        name,
        "play_music" | "pause_music" | "resume_music" | "stop_music" | "now_playing"
    )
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
