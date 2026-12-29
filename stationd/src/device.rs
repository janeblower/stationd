//! The state of the speaker that others look at.

/// The speaker's audio player at the time of a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Player {
    pub state: &'static str,
    pub stream_id: String,
    pub offset_ms: i64,
}

/// Where maind keeps the volume it last set.
pub const QUASAR_DATA: &str = "/data/quasar/data";

/// The level 0–10 and whether muted, as maind last set them. maind keeps
/// its own scale 0–20, two steps per Yandex level.
pub fn volume_now(data: &std::path::Path) -> anyhow::Result<(u8, bool)> {
    use anyhow::Context;
    let read = |file: &str| {
        let path = data.join(file);
        std::fs::read_to_string(&path)
            .with_context(|| format!("read {}", path.display()))
            .and_then(|s| {
                s.trim()
                    .parse::<u32>()
                    .with_context(|| format!("parse {}", path.display()))
            })
    };
    let platform = read("last_vendor_volume")?;
    let muted = read("is_speaker_muted").unwrap_or(0) != 0;
    Ok((u8::try_from(platform.div_ceil(2)).unwrap_or(u8::MAX), muted))
}
