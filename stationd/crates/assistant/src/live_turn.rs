//! Full-duplex real-time voice conversation over Gemini Live WebSocket API.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use stationd_core::{Block, Blocks, MIC_RATE, Mic, PcmTx, Phase};
use stationd_helpers::journal::log;
use stationd_helpers::lock;
use stationd_hw::{Flash, Hold, Show};
use stationd_player::{Cue, Playing};
use stationd_providers::gemini_live::{
    self, LiveEvent, LiveFunctionCall, LiveSetup, LiveToolResult,
};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{broadcast, mpsc};
use tokio::time::{Instant, sleep_until, timeout};

use crate::brain::{Brain, Live};
use crate::dialog::system_prompt;
use crate::station::Station;
use crate::trace::Trace;
use crate::turns::{Answerer, Outcome, StepStage};

/// 100 ms chunks of 16 kHz mono PCM sent over WebSocket (~10 frames/sec).
const CHUNK_SAMPLES: usize = (MIC_RATE as usize) / 10;
/// Trim the first 80 ms of spotter pre-roll overlap so Gemini does not hear the
/// trailing syllable of the wake word.
const TRIM_WAKE_SAMPLES: usize = (MIC_RATE as usize) * 80 / 1000;
/// Maximum audio buffered while the WebSocket handshake + setup runs (4 s).
const MAX_PRE_CONNECT_SAMPLES: usize = (MIC_RATE as usize) * 4;
const CUE_MAX: Duration = Duration::from_secs(2);
/// Safety timeout after `end_conversation` so a quiet farewell never hangs.
const END_GRACE: Duration = Duration::from_secs(6);
/// Hold mic-to-Gemini muted for this long after playback finishes (when
/// `barge_in` is off) so ALSA hardware buffer and room reverb die out.
const ECHO_TAIL: Duration = Duration::from_millis(400);
const END_TOOL: &str = "end_conversation";

const LIVE_HINT: &str = "Это голосовой разговор в реальном времени через умную колонку. \
                         Отвечай естественно, живо и кратко, как в разговоре по телефону, \
                         без списков и разметки. Если пользователь прощается или просит \
                         закончить разговор («пока», «спасибо, хватит», «до свидания»), \
                         вызови инструмент end_conversation.";

struct Playback {
    tx: Option<PcmTx>,
    playing: Playing,
}

/// Runs a full-duplex Gemini Live conversation until the user stops it,
/// `end_conversation` is called, the server closes, or idle timeout expires.
pub(crate) async fn run(
    b: Arc<Brain>,
    st: Arc<Station>,
    mic: Mic,
    mut initial_audio: Blocks,
) -> bool {
    let live = b.live();
    let trace = Trace::new(Some(&b.turns), Answerer::Model);
    b.manner.begin();

    // Subscribe to the live mic stream BEFORE dropping `initial_audio` so we
    // lose no frames while letting `stationd_wake`'s `utterance` task exit
    // (which re-enables command words like «стоп»/«хватит» during speech).
    let mut mic_rx = mic.live();
    let mut pre_connect = drain_initial(&mut initial_audio);
    drop(initial_audio);

    let _duck = st.volume.duck();
    let light: Mutex<Option<Hold>> = Mutex::default();
    let enter = |phase: Phase| {
        st.phase(phase);
        let show = match phase {
            Phase::Listening => Show::Listening,
            Phase::Thinking => Show::Thinking,
            _ => Show::Speaking,
        };
        *lock(&light) = Some(st.leds.show(show));
    };
    enter(Phase::Listening);

    let cfg = &live.config.live;
    let endpoint = match live
        .engines
        .live_endpoint(&cfg.provider, cfg.url.as_deref())
    {
        Ok(ep) => ep,
        Err(err) => {
            log(format_args!("gemini live: {err}"));
            trace.over(Outcome::Failed, &err.to_string());
            fail(&b, &st).await;
            return false;
        }
    };

    let setup = build_setup(&b, &live);
    let cue_level = b.manner.level(false);
    let cue = st.output.cue(Cue::Listening, cue_level);
    let connect_started = Instant::now();

    // Connect WebSocket + wait for setupComplete while buffering mic audio and
    // playing the listening chime in parallel.
    let (connected, ()) = tokio::join!(
        connect_while_buffering(&endpoint, &setup, &mut mic_rx, &mut pre_connect),
        async {
            let _ = timeout(CUE_MAX, cue.wait()).await;
        }
    );

    let (mut sink, mut stream) = match connected {
        Ok(pair) => {
            trace.step(
                StepStage::Model,
                &format!("live:{}/{}", cfg.provider, cfg.model),
                connect_started,
                "connected",
            );
            pair
        }
        Err(err) => {
            log(format_args!("gemini live: connect failed: {err}"));
            trace.over(Outcome::Failed, &err.to_string());
            fail(&b, &st).await;
            return false;
        }
    };

    // Flush speech captured during handshake + setup.
    for chunk in pre_connect.chunks(CHUNK_SAMPLES) {
        if let Err(err) = sink.send_audio(chunk).await {
            log(format_args!("gemini live: send pre-roll failed: {err}"));
            trace.over(Outcome::Failed, &err.to_string());
            fail(&b, &st).await;
            return false;
        }
    }

    let idle_timeout = Duration::from_secs(cfg.idle_timeout_s.max(5));
    let allow_barge_in = cfg.barge_in;
    let mut idle_deadline: Option<Instant> = Some(Instant::now() + idle_timeout);
    let mut end_deadline: Option<Instant> = None;
    let mut mic_resume_at: Option<Instant> = None;
    let mut ending_after_turn = false;
    let mut mic_buf: Vec<i16> = Vec::with_capacity(CHUNK_SAMPLES * 2);
    let mut playback: Option<Playback> = None;
    let mut user_transcript = String::new();
    let mut model_transcript = String::new();
    let mut had_exchange = false;
    let mut mic_off = st.mics();
    let mut outcome: Result<(), String> = Ok(());

    loop {
        let mut playback_done = false;
        let idle_sleep = async {
            match idle_deadline {
                Some(at) => sleep_until(at).await,
                None => std::future::pending().await,
            }
        };
        let end_sleep = async {
            match end_deadline {
                Some(at) => sleep_until(at).await,
                None => std::future::pending().await,
            }
        };
        let drain_playback = async {
            if let Some(pb) = &mut playback
                && pb.tx.is_none()
            {
                pb.playing.finished().await;
            } else {
                std::future::pending::<()>().await;
            }
        };

        tokio::select! {
            biased;

            changed = mic_off.changed() => {
                if changed.is_err() || *mic_off.borrow() {
                    log(format_args!("gemini live: microphones muted, ending session"));
                    break;
                }
            }

            () = end_sleep => {
                log(format_args!("gemini live: farewell grace elapsed, ending session"));
                break;
            }

            () = drain_playback => {
                playback_done = true;
            }

            event = stream.next() => {
                match event {
                    Some(Ok(LiveEvent::Audio(pcm))) => {
                        had_exchange = true;
                        idle_deadline = None;
                        if !allow_barge_in {
                            mic_buf.clear();
                            mic_resume_at = None;
                        }
                        let need_new = playback.as_ref().is_none_or(|pb| pb.tx.is_none());
                        if need_new {
                            drop(playback.take());
                            enter(Phase::Speaking);
                            let (tx, rx) = mpsc::unbounded_channel();
                            let level = b.manner.level(false);
                            let playing = st.output.play(rx, level);
                            playback = Some(Playback { tx: Some(tx), playing });
                        }
                        if let Some(tx) = playback.as_ref().and_then(|pb| pb.tx.as_ref()) {
                            let _ = tx.send(pcm);
                        }
                    }
                    Some(Ok(LiveEvent::Interrupted)) => {
                        log(format_args!("gemini live: interrupted (barge-in)"));
                        playback = None;
                        enter(Phase::Listening);
                        idle_deadline = Some(Instant::now() + idle_timeout);
                    }
                    Some(Ok(LiveEvent::TurnComplete)) => {
                        if let Some(pb) = &mut playback {
                            pb.tx = None;
                        } else if ending_after_turn {
                            break;
                        } else {
                            enter(Phase::Listening);
                            idle_deadline = Some(Instant::now() + idle_timeout);
                        }
                    }
                    Some(Ok(LiveEvent::InputTranscript(piece))) => {
                        had_exchange = true;
                        append_text(&mut user_transcript, &piece);
                        trace.heard(&user_transcript);
                        if playback.is_none() {
                            idle_deadline = Some(Instant::now() + idle_timeout);
                        }
                    }
                    Some(Ok(LiveEvent::OutputTranscript(piece))) => {
                        had_exchange = true;
                        append_text(&mut model_transcript, &piece);
                        trace.answered(Answerer::Model, &model_transcript);
                    }
                    Some(Ok(LiveEvent::ToolCall(calls))) => {
                        had_exchange = true;
                        idle_deadline = None;
                        enter(Phase::Thinking);
                        let (responses, should_end) =
                            run_tools(&b, &live, &trace, &calls).await;
                        if should_end {
                            ending_after_turn = true;
                            end_deadline = Some(Instant::now() + END_GRACE);
                        }
                        if let Err(err) = sink.send_tool_responses(&responses).await {
                            log(format_args!("gemini live: toolResponse failed: {err}"));
                            outcome = Err(err.to_string());
                            break;
                        }
                    }
                    Some(Ok(LiveEvent::GoAway(left))) => {
                        log(format_args!("gemini live: server goAway ({left:?})"));
                        ending_after_turn = true;
                        if playback.is_none() {
                            break;
                        }
                        end_deadline = Some(Instant::now() + END_GRACE);
                    }
                    Some(Err(err)) => {
                        log(format_args!("gemini live: stream error: {err}"));
                        outcome = Err(err.to_string());
                        break;
                    }
                    None => {
                        log(format_args!("gemini live: server closed stream"));
                        if let Some(pb) = &mut playback {
                            pb.tx = None;
                            let _ = timeout(END_GRACE, pb.playing.finished()).await;
                        }
                        break;
                    }
                }
            }

            block = mic_rx.recv() => {
                match block {
                    Ok(block) => {
                        let echo_muted = !allow_barge_in
                            && (playback.is_some()
                                || mic_resume_at.is_some_and(|at| Instant::now() < at));
                        if echo_muted {
                            mic_buf.clear();
                            continue;
                        }
                        mic_resume_at = None;
                        mic_buf.extend_from_slice(&block);
                        while mic_buf.len() >= CHUNK_SAMPLES {
                            let chunk: Vec<i16> = mic_buf.drain(..CHUNK_SAMPLES).collect();
                            if let Err(err) = sink.send_audio(&chunk).await {
                                log(format_args!("gemini live: send audio failed: {err}"));
                                outcome = Err(err.to_string());
                                break;
                            }
                        }
                        if outcome.is_err() {
                            break;
                        }
                    }
                    Err(RecvError::Lagged(n)) => {
                        log(format_args!("gemini live: mic lagged {n} blocks"));
                    }
                    Err(RecvError::Closed) => {
                        log(format_args!("gemini live: mic closed"));
                        break;
                    }
                }
            }

            () = idle_sleep => {
                log(format_args!("gemini live: idle timeout ({} s)", idle_timeout.as_secs()));
                let level = b.manner.level(false);
                let _ = timeout(CUE_MAX, st.output.cue(Cue::Cancel, level).wait()).await;
                break;
            }
        }

        if playback_done {
            playback = None;
            if ending_after_turn {
                break;
            }
            if !allow_barge_in {
                mic_buf.clear();
                mic_resume_at = Some(Instant::now() + ECHO_TAIL);
            }
            enter(Phase::Listening);
            idle_deadline = Some(Instant::now() + idle_timeout);
        }
    }

    drop(playback);
    sink.close().await;

    match outcome {
        Ok(()) if had_exchange => trace.over(Outcome::Ok, ""),
        Ok(()) => trace.over(Outcome::Dropped, "silence"),
        Err(why) => {
            trace.over(Outcome::Failed, &why);
            if !had_exchange {
                fail(&b, &st).await;
            }
        }
    }
    false
}

fn drain_initial(audio: &mut Blocks) -> Vec<i16> {
    let mut pcm = Vec::new();
    while let Ok(block) = audio.try_recv() {
        pcm.extend_from_slice(&block);
    }
    if pcm.len() > TRIM_WAKE_SAMPLES {
        pcm.drain(..TRIM_WAKE_SAMPLES);
    } else {
        pcm.clear();
    }
    if pcm.len() > MAX_PRE_CONNECT_SAMPLES {
        pcm.drain(..pcm.len() - MAX_PRE_CONNECT_SAMPLES);
    }
    pcm
}

async fn connect_while_buffering(
    endpoint: &gemini_live::LiveEndpoint,
    setup: &LiveSetup,
    mic_rx: &mut broadcast::Receiver<Block>,
    buf: &mut Vec<i16>,
) -> Result<(gemini_live::LiveSink, gemini_live::LiveStream), stationd_core::ProviderError> {
    let conn = gemini_live::connect(endpoint, setup);
    tokio::pin!(conn);
    loop {
        tokio::select! {
            res = &mut conn => return res,
            block = mic_rx.recv() => {
                if let Ok(block) = block {
                    buf.extend_from_slice(&block);
                    if buf.len() > MAX_PRE_CONNECT_SAMPLES {
                        let drop_n = buf.len() - MAX_PRE_CONNECT_SAMPLES;
                        buf.drain(..drop_n);
                    }
                }
            }
        }
    }
}

fn build_setup(b: &Brain, live: &Live) -> LiveSetup {
    let cfg = &live.config.live;
    let base_prompt = cfg
        .prompt
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .unwrap_or(&live.config.prompt);
    let now = live.now();
    let sys = format!(
        "{}\n\n{LIVE_HINT} Сейчас {}.",
        system_prompt(base_prompt, &now),
        now.strftime("%H:%M")
    );
    let mut tools = vec![json!({
        "type": "function",
        "function": {
            "name": END_TOOL,
            "description": "Завершить голосовой разговор и отключить микрофон, когда пользователь прощается или просит закончить.",
            "parameters": {"type": "object", "properties": {}}
        }
    })];
    if cfg.tools {
        let set = b.skills.set();
        tools.extend(
            set.definitions(None)
                .into_iter()
                .filter(|t| t["function"]["name"].as_str() != Some("ask_alice")),
        );
    }
    LiveSetup {
        model: cfg.model.clone(),
        system_instruction: sys,
        voice: cfg.voice.clone(),
        google_search: cfg.search,
        tools,
    }
}

async fn run_tools(
    b: &Brain,
    live: &Live,
    trace: &Trace<'_>,
    calls: &[LiveFunctionCall],
) -> (Vec<LiveToolResult>, bool) {
    let set = b.skills.set();
    let allow_skills = live.config.live.tools;
    let mut results = Vec::with_capacity(calls.len());
    let mut should_end = false;
    for call in calls {
        let began = Instant::now();
        if call.name == END_TOOL {
            should_end = true;
            trace.step(StepStage::Tool, END_TOOL, began, "ending session");
            results.push(LiveToolResult {
                id: call.id.clone(),
                name: call.name.clone(),
                response: json!({
                    "result": "ok",
                    "message": "Разговор завершается. Коротко попрощайся, если уместно."
                }),
            });
            continue;
        }
        let response = if allow_skills && set.offers(&call.name) {
            match set.run(&call.name, call.args.clone()).await {
                Ok(text) => {
                    trace.step(StepStage::Tool, &call.name, began, &text);
                    json!({"result": text})
                }
                Err(err) => {
                    trace.step(StepStage::Tool, &call.name, began, &err);
                    json!({"error": err})
                }
            }
        } else {
            let err = format!("инструмент {} недоступен", call.name);
            trace.step(StepStage::Tool, &call.name, began, &err);
            json!({"error": err})
        };
        results.push(LiveToolResult {
            id: call.id.clone(),
            name: call.name.clone(),
            response,
        });
    }
    (results, should_end)
}

async fn fail(b: &Brain, st: &Station) {
    st.leds.flash(Flash::Error);
    let cue = match st.output.has(Cue::Unavailable) {
        true => Cue::Unavailable,
        false => Cue::NoInternet,
    };
    let level = b.manner.level(false);
    let _ = timeout(CUE_MAX * 3, st.output.cue(cue, level).wait()).await;
}

fn append_text(dst: &mut String, piece: &str) {
    let piece = piece.trim();
    if piece.is_empty() {
        return;
    }
    if !dst.is_empty() && !dst.ends_with(' ') && !piece.starts_with(['.', ',', '!', '?', ':']) {
        dst.push(' ');
    }
    dst.push_str(piece);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{Fakes, phrase, station};
    use crate::turn;
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD as BASE64;
    use futures_util::{SinkExt, StreamExt};
    use serde_json::Value;
    use stationd_core::{End, Spot};
    use stationd_helpers::audio::pcm_bytes;
    use stationd_player::Sound;
    use tokio::net::TcpListener;
    use tokio::sync::oneshot;
    use tokio_tungstenite::accept_async;
    use tokio_tungstenite::tungstenite::Message;

    fn yandex_spot() -> Spot {
        let (tx, phrase_rx) = oneshot::channel();
        tx.send(Ok(phrase(&[], End::Silence))).unwrap();
        let (vtx, verdict_rx) = oneshot::channel();
        vtx.send(true).unwrap();
        let (_atx, audio) = mpsc::unbounded_channel();
        Spot {
            word: Some("яндекс".into()),
            audio,
            phrase: phrase_rx,
            verdict: verdict_rx,
        }
    }

    #[tokio::test]
    async fn yandex_wake_word_runs_gemini_live_with_audio_barge_in_and_end_tool() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(tcp).await.unwrap();
            let _setup = ws.next().await.unwrap().unwrap();
            ws.send(Message::binary(br#"{"setupComplete":{}}"#.to_vec()))
                .await
                .unwrap();

            // Wait for at least one audio chunk from the speaker's mic.
            let msg = ws.next().await.unwrap().unwrap();
            let v: Value = serde_json::from_str(msg.to_text().unwrap()).unwrap();
            assert_eq!(
                v["realtimeInput"]["audio"]["mimeType"],
                "audio/pcm;rate=16000"
            );

            // Send first audio reply, then interrupt it (barge-in).
            let chunk1 = BASE64.encode(pcm_bytes(&[100i16, 200]).collect::<Vec<u8>>());
            ws.send(Message::text(
                json!({
                    "serverContent": {
                        "inputTranscription": {"text": "Привет, Джем"},
                        "modelTurn": {"parts": [{"inlineData": {"mimeType": "audio/pcm;rate=24000", "data": chunk1}}]},
                        "outputTranscription": {"text": "Привет!"}
                    }
                })
                .to_string(),
            ))
            .await
            .unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
            ws.send(Message::text(
                json!({"serverContent": {"interrupted": true}}).to_string(),
            ))
            .await
            .unwrap();

            // Ask to end conversation, then speak farewell and turnComplete.
            ws.send(Message::text(
                json!({
                    "toolCall": {
                        "functionCalls": [{"id": "c1", "name": "end_conversation", "args": {}}]
                    }
                })
                .to_string(),
            ))
            .await
            .unwrap();

            // Read until we get toolResponse (ignoring additional mic frames).
            loop {
                let frame = ws.next().await.unwrap().unwrap();
                let v: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
                if v.get("toolResponse").is_some() {
                    assert_eq!(v["toolResponse"]["functionResponses"][0]["id"], "c1");
                    break;
                }
            }

            let bye = BASE64.encode(pcm_bytes(&[300i16, 400]).collect::<Vec<u8>>());
            ws.send(Message::text(
                json!({
                    "serverContent": {
                        "modelTurn": {"parts": [{"inlineData": {"mimeType": "audio/pcm;rate=24000", "data": bye}}]},
                        "outputTranscription": {"text": "Пока!"},
                        "turnComplete": true
                    }
                })
                .to_string(),
            ))
            .await
            .unwrap();

            // Wait for client to close.
            while let Some(Ok(frame)) = ws.next().await {
                if matches!(frame, Message::Close(_)) {
                    break;
                }
            }
        });

        let mut fakes = Fakes::new(
            "gemini-live-turn",
            json!({
                "providers": {"gemini": {}},
                "live": {
                    "wake": "yandex",
                    "provider": "gemini",
                    "url": format!("ws://{addr}/live"),
                    "model": "test-live",
                    "barge_in": true,
                    "idle_timeout_s": 10
                }
            }),
        );
        std::fs::create_dir_all(fakes.dir.join("keys/providers")).unwrap();
        std::fs::write(fakes.dir.join("keys/providers/gemini"), "k3y").unwrap();
        let brain = fakes.brain().await;
        let (config, _) = crate::Config::load(&fakes.dir);
        brain.set_live(Live::new(config, &fakes.dir, None));
        let (st, played, _orders) = station(&fakes.dir);
        let st = Arc::new(st);
        let mic = Mic::new();

        // Feed mic blocks in the background.
        let mic_feed = mic.clone();
        let feeder = tokio::spawn(async move {
            for _ in 0..40 {
                mic_feed.push(&[42i16; 512]);
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        });

        let again = turn::run(brain.clone(), st, mic, yandex_spot()).await;
        feeder.abort();
        server.await.unwrap();

        assert!(!again);
        let played = lock(&played).clone();
        assert_eq!(played[0].sound, Sound::Cue(Cue::Listening));
        // First speech chunk was cut by barge-in (`whole == false`).
        assert_eq!(played[1].sound, Sound::Pcm(vec![100, 200]));
        assert!(!played[1].whole);
        // Farewell speech played to completion (`whole == true`).
        assert_eq!(played[2].sound, Sound::Pcm(vec![300, 400]));
        assert!(played[2].whole);

        let turn = brain.turns.page(1, None).0.pop().unwrap();
        assert_eq!(turn.outcome, Outcome::Ok);
        assert_eq!(turn.text, "Привет, Джем");
        assert!(turn.answer.contains("Пока!"), "{}", turn.answer);
    }
}
