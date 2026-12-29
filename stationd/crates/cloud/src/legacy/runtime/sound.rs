//! Plays Alice's speech and the stock cues.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;

use crate::proto::TtsSpeak;
use stationd_helpers::journal::log;
use stationd_player::legacy::duck::{self, Ducker};
use stationd_player::legacy::playback;

pub(super) async fn play_stock_cue(ducker: &Arc<Ducker>, path: &str) {
    if let Some(sound) = playback::stock_sound(path) {
        let _ = tokio::time::timeout(Duration::from_secs(5), play_pcm(ducker, sound)).await;
    }
}

pub(super) fn tts_level_override(speak: &TtsSpeak, whisper_mode: bool) -> Option<u8> {
    if let Some(lvl) = speak.sound_level
        && (1..=10).contains(&lvl)
    {
        return Some(lvl as u8);
    }
    if speak.is_whisper || whisper_mode {
        return Some(1);
    }
    None
}

fn spawn_tts_player(ducker: &Arc<Ducker>, level_override: Option<u8>) -> Option<playback::Player> {
    let gain = if let Some(lvl) = level_override {
        let fixed = duck::gain(lvl);
        Some(Box::new(move || fixed) as playback::Gain)
    } else {
        ducker.level().map(|level| {
            let (ducker, mut last) = (ducker.clone(), duck::gain(level));
            Box::new(move || {
                last = ducker.level().map_or(last, duck::gain);
                last
            }) as playback::Gain
        })
    };
    playback::Player::spawn(gain)
        .map_err(|err| log(format_args!("yandex tts player: {err}")))
        .ok()
}

pub(super) async fn play_stream(
    ducker: Arc<Ducker>,
    mut audio: mpsc::UnboundedReceiver<Vec<u8>>,
    level_override: Option<u8>,
) {
    let Some(first) = audio.recv().await else {
        return;
    };
    let Some(mut player) = spawn_tts_player(&ducker, level_override) else {
        return;
    };
    let mut next = Some(first);
    while let Some(chunk) = next {
        if let Err(err) = player.push(&chunk).await {
            log(format_args!("yandex tts push: {err}"));
            return;
        }
        next = audio.recv().await;
    }
    if let Err(err) = player.finish().await {
        log(format_args!("yandex tts finish: {err}"));
    }
}

pub(super) async fn play_pcm(ducker: &Arc<Ducker>, sound: Vec<i16>) {
    let Some(mut player) = spawn_tts_player(ducker, None) else {
        return;
    };
    if player.pcm(&playback::lead_in(&sound)).await.is_ok() {
        let _ = player.finish().await;
    }
}
