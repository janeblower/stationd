//! Voice turns, and what the rest of stationd pushes to the runtime.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinHandle;

use super::execute::{execute_directives, fire_callback};
use super::ringing::{remind, start_ring};
use super::sound::{play_pcm, play_stream, tts_level_override};
use super::state::SharedState;
use super::turn::{TURN_TIMEOUT, run_server_action};
use super::{AbortOnDrop, AnsweringGuard};
use crate::audio::OggOpusStream;
use crate::device::{QUASAR_DATA, played_id, rings_alarm, said_text, volume_now};
use crate::journal::log;
use crate::maind::{Spot, mic};
use crate::platform::player::RewindMode;
use crate::playback;
use crate::proto::{CloseReason, Directive, SpotterResult};
use crate::ring::{Flash, Show};
use crate::yandex::uniproxy::UniProxyEvent;

const EARCON_MAX: Duration = Duration::from_secs(2);

pub(super) async fn voice_loop(
    shared: Arc<SharedState>,
    mut spots: mpsc::UnboundedReceiver<Spot>,
    mut pushes: broadcast::Receiver<Vec<Directive>>,
) {
    let mut active: Option<JoinHandle<()>> = None;
    loop {
        tokio::select! {
            spot = spots.recv() => {
                let Some(spot) = spot else { break };
                let is_follow_up = shared.follow_up_pending.swap(false, Ordering::SeqCst);
                let was_busy = active.as_ref().is_some_and(|j| !j.is_finished());
                let was_ringing = shared.stop_ring().await;
                if let Some(prev) = active.take() {
                    prev.abort();
                }
                if spot.button && !is_follow_up && (was_busy || was_ringing) {
                    log(format_args!("yandex voice: stopped by button"));
                    shared.set_alice_state("IDLE");
                    continue;
                }
                let shared = shared.clone();
                active = Some(tokio::spawn(async move {
                    handle_voice_turn(shared, spot).await;
                }));
            }
            pushed = pushes.recv() => {
                let Ok(directives) = pushed else { continue };
                if directives.iter().any(|d| d.name == crate::device::STOP_ACTION) {
                    shared.follow_up_pending.store(false, Ordering::SeqCst);
                    let stopped_ring = shared.stop_ring().await;
                    if let Some(prev) = active.take() {
                        log(format_args!("yandex voice: cancelled"));
                        prev.abort();
                    }
                    if stopped_ring {
                        log(format_args!("yandex ring: stopped"));
                    }
                    shared.set_alice_state("IDLE");
                }
                for is_alarm in directives.iter().filter_map(rings_alarm) {
                    shared.forget_gone_schedule_ids();
                    start_ring(&shared, is_alarm).await;
                }
                if directives
                    .iter()
                    .any(|d| matches!(d.name.as_str(), "audio_stop" | "player_pause"))
                {
                    let is_stop = directives.iter().any(|d| d.name == "audio_stop");
                    let stop_cb = if is_stop {
                        let _ = shared
                            .deps
                            .player
                            .carry_out(&crate::device::audio_stop_directive());
                        let prev = shared.current_player.lock().ok().and_then(|mut g| g.take());
                        shared.set_pending_next(None);
                        prev.and_then(|p| p.on_stopped)
                    } else {
                        let pause_dir = crate::device::player_pause_directives()
                            .into_iter()
                            .next()
                            .unwrap_or_else(crate::device::audio_stop_directive);
                        let _ = shared.deps.player.carry_out(&pause_dir);
                        let mut cb = None;
                        if let Ok(mut g) = shared.current_player.lock()
                            && let Some(p) = g.as_mut()
                        {
                            p.offset_ms = p.position_ms();
                            p.started = None;
                            cb = p.on_stopped.clone();
                        }
                        cb
                    };
                    shared.deps.sounding.playing.store(false, Ordering::Relaxed);
                    shared.deps.ring.flash(Flash::PlayerPause);
                    shared.set_alice_state("IDLE");
                    if let Some(cb) = stop_cb {
                        fire_callback(&shared, &cb).await;
                    }
                    log(format_args!("yandex player: stopped"));
                }
                for text in directives.iter().filter_map(|d| said_text(d.payload.as_ref())) {
                    tokio::spawn(remind(shared.clone(), text.to_owned()));
                }
                for ended_id in directives.iter().filter_map(played_id) {
                    let repeat_one = shared
                        .repeat_mode
                        .lock()
                        .ok()
                        .is_some_and(|m| m.as_str() == "one");
                    if repeat_one
                        && matches!(shared.deps.player.rewind(RewindMode::Absolute, 0), Ok(true))
                    {
                        if let Ok(mut g) = shared.current_player.lock()
                            && let Some(p) = g.as_mut()
                        {
                            p.offset_ms = 0;
                            p.started = Some(Instant::now());
                        }
                        log(format_args!("yandex player: repeating track {ended_id}"));
                        continue;
                    }
                    if shared.clear_player_if_matches(Some(ended_id)) {
                        shared.deps.sounding.playing.store(false, Ordering::Relaxed);
                        shared.set_alice_state("IDLE");
                        if let Some(cb) = shared.take_pending_next() {
                            log(format_args!(
                                "yandex stack: track {ended_id} finished, requesting {}",
                                cb.name
                            ));
                            let s = shared.clone();
                            tokio::spawn(run_server_action(s, cb.name, cb.payload));
                        }
                    }
                }
            }
        }
    }
    let _ = shared.stop_ring().await;
    if let Some(prev) = active {
        prev.abort();
    }
}

pub(super) async fn handle_voice_turn(shared: Arc<SharedState>, mut spot: Spot) {
    let _answering = AnsweringGuard::new(shared.deps.sounding.clone());
    // `utterance()` feeds PCM into `spot.audio` only while the phrase is polled.
    let phrase_task = AbortOnDrop(tokio::spawn(async move {
        let _ = spot.phrase.await;
    }));
    if let Some(verdict) = spot.verdict
        && !verdict.await
    {
        return log(format_args!(
            "yandex voice: dropped, the wake word was not heard"
        ));
    }
    // 1. Visual + audio feedback + ducking
    let mut ring_hold = Some(shared.deps.ring.show(Show::Listening));
    let _duck = shared.deps.ducker.hold();
    shared.set_alice_state("LISTENING");

    if let Some(sound) = playback::earcon() {
        let ducker = shared.deps.ducker.clone();
        let data = sound.to_vec();
        let _ = tokio::time::timeout(EARCON_MAX, play_pcm(&ducker, data)).await;
    }

    let Some(handle) = shared.session.read().await.clone() else {
        log(format_args!("yandex voice: no active UniProxy session"));
        shared.deps.ring.flash(Flash::Error);
        if let Some(sound) = playback::stock_sound(playback::BACKEND_UNAVAILABLE)
            .or_else(|| playback::stock_sound(playback::NO_INTERNET))
        {
            let _ =
                tokio::time::timeout(Duration::from_secs(6), play_pcm(&shared.deps.ducker, sound))
                    .await;
        }
        drop(ring_hold);
        shared.set_alice_state("IDLE");
        return;
    };
    let Some(creds) = shared.auth.credentials() else {
        log(format_args!("yandex voice: no credentials"));
        drop(ring_hold);
        shared.set_alice_state("IDLE");
        return;
    };

    let mut events = handle.subscribe();
    let voice = match handle.start_voice_input(&creds.auth_token, shared.device_state().await) {
        Ok(v) => v,
        Err(err) => {
            log(format_args!("yandex voice: start_voice_input: {err:#}"));
            drop(ring_hold);
            shared.set_alice_state("IDLE");
            return;
        }
    };
    let voice_msg_id = voice.message_id.clone();
    let voice_req_id = voice.request_id.clone();

    // 2. Stream PCM -> Ogg/Opus frames while watching server SpotterValidation & EOU.
    let mut opus = match OggOpusStream::new(voice.stream_id) {
        Ok(s) => s,
        Err(err) => {
            log(format_args!("yandex voice: opus init: {err}"));
            let _ = voice.cancel();
            drop(ring_hold);
            shared.set_alice_state("IDLE");
            return;
        }
    };

    let mut directives: Vec<Directive> = Vec::new();
    let mut tts_stream_id: Option<u32> = None;
    let mut tts_tx: Option<mpsc::UnboundedSender<Vec<u8>>> = None;
    let mut tts_task: Option<AbortOnDrop> = None;
    let mut got_response = false;
    let mut should_listen = false;
    let mut rejected = false;
    let mut sent_audio_bytes = 0usize;
    let deadline = tokio::time::Instant::now() + TURN_TIMEOUT;

    loop {
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => {
                log(format_args!("yandex voice: turn timeout (sent {sent_audio_bytes}B audio)"));
                let _ = voice.cancel();
                break;
            }
            block = spot.audio.recv() => {
                match block {
                    Some(pcm) => {
                        shared.smart_volume.observe_pcm(&pcm);
                        match opus.push(&pcm, mic::SAMPLE_RATE) {
                            Ok(bytes) if !bytes.is_empty() => {
                                sent_audio_bytes += bytes.len();
                                if voice.send_audio(&bytes).is_err() {
                                    break;
                                }
                            }
                            Ok(_) => {}
                            Err(err) => {
                                log(format_args!("yandex voice: opus push: {err}"));
                                break;
                            }
                        }
                    }
                    None => {
                        if let Ok(tail) = opus.finish()
                            && !tail.is_empty()
                        {
                            sent_audio_bytes += tail.len();
                            let _ = voice.send_audio(&tail);
                        }
                        let _ = voice.close(CloseReason::Ok);
                        log(format_args!("yandex voice: local EOU, sent {sent_audio_bytes}B opus"));
                        ring_hold = Some(shared.deps.ring.show(Show::Thinking));
                        shared.set_alice_state("THINKING");
                        break;
                    }
                }
            }
            ev = events.recv() => {
                match ev {
                    Ok(UniProxyEvent::SpotterValidation { ref_message_id, validation })
                        if ref_message_id == voice_msg_id =>
                    {
                        if validation.result == SpotterResult::SpottingRejected as i32 {
                            log(format_args!("yandex voice: spotter rejected by server"));
                            let _ = voice.cancel();
                            rejected = true;
                            break;
                        }
                    }
                    Ok(UniProxyEvent::AsrResult { ref_message_id, result })
                        if ref_message_id == voice_msg_id =>
                    {
                        if let Some(text) = result.recognition.first().and_then(|r| r.normalized.as_deref()) {
                            log(format_args!("yandex asr (eou={:?}): {text}", result.end_of_utt));
                        }
                        if result.end_of_utt == Some(true) {
                            if let Ok(tail) = opus.finish()
                                && !tail.is_empty()
                            {
                                sent_audio_bytes += tail.len();
                                let _ = voice.send_audio(&tail);
                            }
                            let _ = voice.close(CloseReason::Ok);
                            log(format_args!(
                                "yandex voice: server EOU, sent {sent_audio_bytes}B opus"
                            ));
                            ring_hold = Some(shared.deps.ring.show(Show::Thinking));
                            shared.set_alice_state("THINKING");
                            break;
                        }
                    }
                    Ok(UniProxyEvent::AliceResponse { ref_message_id, response })
                        if ref_message_id == voice_msg_id =>
                    {
                        if let Some(vr) = response.voice_response.as_ref() {
                            should_listen = vr.should_listen;
                        }
                        if let Some(resp) = response.response {
                            directives = resp.directives;
                        }
                        got_response = true;
                        let _ = voice.close(CloseReason::Ok);
                        break;
                    }
                    Ok(UniProxyEvent::Disconnected { .. }) | Err(broadcast::error::RecvError::Closed) => {
                        rejected = true;
                        break;
                    }
                    _ => {}
                }
            }
        }
    }
    drop(phrase_task);

    if rejected {
        shared.deps.ring.flash(Flash::Cancel);
        if let Some(sound) = playback::stock_sound(playback::CANCEL) {
            let _ = tokio::time::timeout(EARCON_MAX, play_pcm(&shared.deps.ducker, sound)).await;
        }
        drop(ring_hold);
        shared.set_alice_state("IDLE");
        return;
    }

    // Apply ambient Smart Volume adaptation before TTS playback (unless manually set recently).
    if let Ok((cur_lvl, false)) = volume_now(Path::new(QUASAR_DATA))
        && let Some(rec) = shared.smart_volume.recommend_level(cur_lvl)
        && rec != cur_lvl
        && shared.deps.volume.set(rec).is_ok()
    {
        log(format_args!("yandex smart_volume: {cur_lvl} -> {rec}"));
    }

    // 3. Receive AliceResponse + streaming TTS audio until StreamClosed.
    while tokio::time::Instant::now() < deadline {
        let ev = match tokio::time::timeout_at(deadline, events.recv()).await {
            Ok(Ok(ev)) => ev,
            _ => break,
        };
        match ev {
            UniProxyEvent::AliceResponse {
                ref_message_id,
                response,
            } if ref_message_id == voice_msg_id => {
                if let Some(vr) = response.voice_response.as_ref() {
                    should_listen = vr.should_listen;
                    if let Some(text) = vr.output_speech.as_ref().and_then(|o| o.text.as_deref()) {
                        log(format_args!("yandex alice: {text}"));
                    }
                }
                let has_voice = response
                    .voice_response
                    .as_ref()
                    .is_some_and(|v| v.has_voice_response);
                if let Some(resp) = response.response {
                    directives = resp.directives;
                }
                got_response = true;
                if !has_voice && tts_stream_id.is_none() {
                    break;
                }
            }
            UniProxyEvent::DeferredResponse { response } if response.request_id == voice_req_id => {
                if let Some(ans) = response.answer {
                    log(format_args!("yandex alice (deferred): {}", ans.text));
                }
            }
            UniProxyEvent::TtsStart {
                ref_message_id,
                stream_id,
                speak,
            } if ref_message_id == voice_msg_id => {
                tts_stream_id = Some(stream_id as u32);
                ring_hold = Some(shared.deps.ring.show(Show::Speaking));
                shared.set_alice_state("SPEAKING");
                let (tx, rx) = mpsc::unbounded_channel();
                tts_tx = Some(tx);
                let ducker = shared.deps.ducker.clone();
                let level_override = tts_level_override(&speak);
                tts_task = Some(AbortOnDrop(tokio::spawn(play_stream(
                    ducker,
                    rx,
                    level_override,
                ))));
            }
            UniProxyEvent::TtsAudio { stream_id, data } if tts_stream_id == Some(stream_id) => {
                if let Some(tx) = tts_tx.as_ref() {
                    let _ = tx.send(data);
                }
            }
            UniProxyEvent::StreamClosed { stream_id }
                if tts_stream_id == Some(stream_id as u32) =>
            {
                drop(tts_tx.take());
                break;
            }
            UniProxyEvent::Disconnected { .. } => break,
            _ => {}
        }
    }
    drop(tts_tx.take());

    let started_audio = directives.iter().any(|d| d.name == "audio_play");
    if got_response || !directives.is_empty() {
        execute_directives(&shared, &directives, tts_task).await;
    } else if let Some(task) = tts_task {
        task.wait().await;
    }
    drop(ring_hold);
    drop(_duck);
    drop(_answering);
    shared.set_alice_state("IDLE");
    if should_listen
        && !started_audio
        && !shared.deps.mute.muted()
        && let Some(ref trigger) = shared.deps.follow_up
    {
        log(format_args!("yandex voice: should_listen follow-up"));
        shared.follow_up_pending.store(true, Ordering::SeqCst);
        let _ = trigger.send(());
    }
}
