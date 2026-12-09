//! Speaking an answer sentence by sentence, so playback starts before the
//! whole answer is synthesized.

use std::borrow::Cow;
use std::sync::OnceLock;
use std::time::Duration;

use futures_util::{Stream, StreamExt};
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::{Brain, rand_serial};
use crate::audio::{AudioError, OggOpusStream};
use crate::config::{TtsRoute, VoiceMode};
use crate::fallback::{self, Attempt, ChainError, Success};
use crate::providers::{ProviderError, Speech};
use crate::voice_features::Style;
use crate::voices;

/// Synthesis requests in flight at once; free models are rate-limited.
const LOOKAHEAD: usize = 2;
/// aliced plays a reply by the wall clock from its first audio and skips
/// what arrives late, so the stream is kept this far ahead with silence.
const LOW_WATER: Duration = Duration::from_millis(300);
const PAD: Duration = Duration::from_millis(200);

/// How a reply sounds, and when its first audio went out.
#[derive(Clone, Copy)]
struct Voicing<'c> {
    gain: f32,
    speed: Option<f32>,
    first_audio: &'c OnceLock<Instant>,
}

/// A piece of a streamed reply's Ogg/Opus stream.
#[derive(Debug)]
pub struct Piece {
    pub audio: Vec<u8>,
    /// How the sentence this piece ends was synthesized and how long it
    /// took; `None` for pieces in the middle of a sentence and for the piece
    /// that ends the stream.
    pub voiced: Option<Success<Duration>>,
}

type Spoken<'a> = (Speech, &'a TtsRoute, Success<Duration>);

impl Brain {
    /// Speaks `sentences`, as they arrive, in one voice as a single Ogg/Opus
    /// stream, handing each piece to `emit` as soon as it is ready. A first
    /// sentence that is a filler plays from its ready audio, and the answer
    /// goes on in the filler's voice. If the first sentence fails nothing is
    /// emitted; a later failure still ends the stream.
    pub async fn voice_stream<'a>(
        &'a self,
        mut sentences: impl Stream<Item = String> + Unpin,
        style: &Style,
        mut to_caller: impl FnMut(Piece),
    ) -> Result<(), ChainError> {
        let Some(first) = sentences.next().await else {
            return Err(ChainError(Vec::new()));
        };
        let first_audio = OnceLock::new();
        // stationd's own player queues what comes late instead of skipping
        // it: silence would only break into speech still queued to play.
        let paced = self.config.voice.mode != VoiceMode::Own;
        let mut emit = |piece: Piece| {
            if paced && !piece.audio.is_empty() {
                let _ = first_audio.set(Instant::now());
            }
            to_caller(piece);
        };
        // Decided after the first sentence, so «говори шёпотом» is answered in a whisper.
        let whisper = self.whispering(style);
        let gain = self.reply_gain(whisper);
        let speed = style.speed;
        let voicing = Voicing {
            gain,
            speed,
            first_audio: &first_audio,
        };
        let policy = self.config.voice_policy.as_ref();
        let preferred = match whisper {
            true => voices::whispered(&self.config.tts, policy, self.moment()),
            false => voices::ordered(&self.config.tts, policy, self.moment()),
        };
        let ogg = OggOpusStream::new(rand_serial()).map_err(encode_failed)?;
        let same_voice_first = |chosen: &'a TtsRoute| -> Vec<&'a TtsRoute> {
            std::iter::once(chosen)
                .chain(
                    preferred
                        .iter()
                        .copied()
                        .filter(|r| !std::ptr::eq(*r, chosen)),
                )
                .collect()
        };
        let filler = self.filler_speech(&first).filter(|_| !whisper);
        let (mut ogg, chosen) = match filler {
            Some((voice, filler)) => {
                let (mut ogg, audio) = encode(ogg, (*filler).clone(), gain).await?;
                emit(Piece {
                    audio,
                    voiced: Some(Success {
                        value: Duration::ZERO,
                        route: format!("filler {} «{first}»", voice.name),
                        failures: Vec::new(),
                    }),
                });
                let waited = padded(sentences.next(), &mut ogg, voicing, &mut emit).await?;
                match waited {
                    None => (ogg, voice),
                    Some(text) => {
                        let order = same_voice_first(voice);
                        let (ogg, spoken) = self
                            .speak_live(&order, &text, ogg, voicing, &mut emit)
                            .await?;
                        match spoken {
                            Ok(chosen) => (ogg, chosen),
                            Err(err) => {
                                emit(Piece {
                                    audio: ogg.finish().map_err(encode_failed)?,
                                    voiced: None,
                                });
                                return Err(err);
                            }
                        }
                    }
                }
            }
            None => {
                let (ogg, spoken) = self
                    .speak_live(&preferred, &first, ogg, voicing, &mut emit)
                    .await?;
                (ogg, spoken?)
            }
        };

        let same_voice_first = same_voice_first(chosen);
        let order = same_voice_first.as_slice();
        // Futures are lazy: `buffered` starts each one only when a slot frees up.
        let mut next = sentences
            .map(|text| async move { self.speak_sentence(order, &text, speed).await })
            .buffered(LOOKAHEAD);
        let mut failure = None;
        while let Some(result) = padded(next.next(), &mut ogg, voicing, &mut emit).await? {
            match result {
                Ok((speech, _, voiced)) => {
                    let (more, audio) = encode(ogg, speech, gain).await?;
                    ogg = more;
                    emit(Piece {
                        audio,
                        voiced: Some(voiced),
                    });
                }
                Err(err) => {
                    failure = Some(err);
                    break;
                }
            }
        }
        emit(Piece {
            audio: ogg.finish().map_err(encode_failed)?,
            voiced: None,
        });
        failure.map_or(Ok(()), Err)
    }

    /// Speaks `text` in the first voice that works, emitting its audio while
    /// it is still being synthesized. A voice that breaks off after some
    /// audio went out is not replaced: what was said stays said. The stream
    /// comes back unless encoding failed, so a failed voice can still end it.
    async fn speak_live<'a>(
        &self,
        routes: &[&'a TtsRoute],
        text: &str,
        ogg: OggOpusStream,
        voicing: Voicing<'_>,
        emit: &mut impl FnMut(Piece),
    ) -> Result<(OggOpusStream, Result<&'a TtsRoute, ChainError>), ChainError> {
        let started = Instant::now();
        let Voicing { gain, speed, .. } = voicing;
        let (pcm_tx, mut pcm_rx) = mpsc::unbounded_channel::<Speech>();
        let synthesis = async move {
            let label = |r: &&TtsRoute| format!("tts {}", r.name);
            let result = fallback::run(routes, label, &self.cooldowns, |route| {
                let pcm_tx = pcm_tx.clone();
                async move {
                    let mut sent = false;
                    let streamed = self
                        .speak_stream(
                            &self.config,
                            &at_speed(route, speed),
                            text,
                            true,
                            |pcm, rate| {
                                sent = true;
                                let speech = Speech {
                                    pcm: pcm.to_vec(),
                                    rate,
                                };
                                let _ = pcm_tx.send(speech);
                            },
                        )
                        .await;
                    match streamed {
                        Ok(_) => Ok((*route, None)),
                        Err(err) if !sent => Err(err),
                        Err(err) => Ok((*route, Some(err))),
                    }
                }
            })
            .await;
            drop(pcm_tx);
            result
        };
        let playback = async move {
            let mut ogg = ogg;
            while let Some(mut speech) = padded(pcm_rx.recv(), &mut ogg, voicing, emit).await? {
                // One response has one rate, and only one response is sent.
                while let Ok(more) = pcm_rx.try_recv() {
                    speech.pcm.extend(more.pcm);
                }
                let (more, audio) = encode(ogg, speech, gain).await?;
                ogg = more;
                if !audio.is_empty() {
                    emit(Piece {
                        audio,
                        voiced: None,
                    });
                }
            }
            Ok::<_, ChainError>((ogg, emit))
        };
        let (synthesized, played) = tokio::join!(synthesis, playback);
        let (ogg, emit) = played?;
        let ok = match synthesized {
            Ok(ok) => ok,
            Err(err) => return Ok((ogg, Err(err))),
        };
        let (route, cut) = ok.value;
        let mut failures = ok.failures;
        failures.extend(cut.map(|error| Attempt {
            route: format!("tts {} broke off", route.name),
            error,
        }));
        emit(Piece {
            audio: Vec::new(),
            voiced: Some(Success {
                value: started.elapsed(),
                route: ok.route,
                failures,
            }),
        });
        Ok((ogg, Ok(route)))
    }

    async fn speak_sentence<'a>(
        &self,
        routes: &[&'a TtsRoute],
        text: &str,
        speed: Option<f32>,
    ) -> Result<Spoken<'a>, ChainError> {
        let started = Instant::now();
        let label = |r: &&TtsRoute| format!("tts {}", r.name);
        let ok = fallback::run(routes, label, &self.cooldowns, |route| async move {
            let route_at_speed = at_speed(route, speed);
            let speech = self
                .speak(&self.config, &route_at_speed, text, true)
                .await?;
            Ok((speech, *route))
        })
        .await?;
        let (speech, route) = ok.value;
        let voiced = Success {
            value: started.elapsed(),
            route: ok.route,
            failures: ok.failures,
        };
        Ok((speech, route, voiced))
    }
}

/// Waits for `work`, adding silence to `ogg` whenever less than
/// [`LOW_WATER`] of audio is left to play.
async fn padded<T>(
    work: impl Future<Output = T>,
    ogg: &mut OggOpusStream,
    voicing: Voicing<'_>,
    emit: &mut impl FnMut(Piece),
) -> Result<T, ChainError> {
    tokio::pin!(work);
    loop {
        let Some(first) = voicing.first_audio.get() else {
            return Ok(work.await);
        };
        let due = (*first + ogg.duration())
            .checked_sub(LOW_WATER)
            .unwrap_or(*first);
        tokio::select! {
            out = &mut work => return Ok(out),
            () = tokio::time::sleep_until(due) => {
                let audio = ogg.silence(PAD).map_err(encode_failed)?;
                emit(Piece { audio, voiced: None });
            }
        }
    }
}

/// `route` with its speed scaled by `speed`.
fn at_speed(route: &TtsRoute, speed: Option<f32>) -> Cow<'_, TtsRoute> {
    match speed {
        None => Cow::Borrowed(route),
        Some(factor) => Cow::Owned(TtsRoute {
            speed: Some(route.speed.unwrap_or(1.0) * factor),
            ..route.clone()
        }),
    }
}

async fn encode(
    mut ogg: OggOpusStream,
    mut speech: Speech,
    gain: f32,
) -> Result<(OggOpusStream, Vec<u8>), ChainError> {
    tokio::task::spawn_blocking(move || {
        crate::skills::night::quieter(&mut speech.pcm, gain);
        let audio = ogg.push(&speech.pcm, speech.rate)?;
        Ok::<_, AudioError>((ogg, audio))
    })
    .await
    .map_err(|e| encode_failed(format!("encoder task: {e}")))?
    .map_err(encode_failed)
}

fn encode_failed(err: impl std::fmt::Display) -> ChainError {
    ChainError(vec![Attempt {
        route: "encode".into(),
        error: ProviderError::BadResponse(err.to_string()),
    }])
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::{Arc, Mutex};

    use wiremock::matchers::{body_string_contains, path};
    use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

    use super::*;
    use crate::brain::tests::{brain_with, config, speech};

    const S1: &str = "Первое предложение ответа.";
    const S2: &str = "Второе предложение ответа.";

    fn two_voices(server: &MockServer) -> Brain {
        let mut cfg = config(server);
        let main = cfg.tts[0].clone();
        cfg.tts.push(TtsRoute {
            name: "alt".into(),
            voice: "second".into(),
            ..main
        });
        brain_with(cfg)
    }

    async fn tts(server: &MockServer, voice: &str, text: &str, reply: ResponseTemplate) {
        Mock::given(path("/paid/audio/speech"))
            .and(body_string_contains(format!("\"voice\":\"{voice}")))
            .and(body_string_contains(text))
            .respond_with(reply)
            .mount(server)
            .await;
    }

    async fn speak(b: &Brain, sentences: &[&str]) -> (Vec<Piece>, Result<(), ChainError>) {
        let sentences = futures_util::stream::iter(sentences.iter().map(|s| s.to_string()));
        let mut pieces = Vec::new();
        let result = b
            .voice_stream(sentences, &Style::default(), |p| pieces.push(p))
            .await;
        (pieces, result)
    }

    /// The voice of each spoken sentence, in order.
    fn routes(pieces: &[Piece]) -> Vec<String> {
        let route = |p: &Piece| p.voiced.as_ref().map(|v| v.route.clone());
        pieces.iter().filter_map(route).collect()
    }

    fn voiced(pieces: &[Piece]) -> Vec<&Success<Duration>> {
        pieces.iter().filter_map(|p| p.voiced.as_ref()).collect()
    }

    fn assert_one_ogg_stream(pieces: &[Piece]) {
        let ogg: Vec<u8> = pieces.iter().flat_map(|p| p.audio.clone()).collect();
        let mut reader = ogg::PacketReader::new(Cursor::new(ogg));
        let packets: Vec<_> = std::iter::from_fn(|| reader.read_packet().unwrap()).collect();
        let serial = packets[0].stream_serial();
        assert!(packets.iter().all(|p| p.stream_serial() == serial));
        let ends: Vec<bool> = packets.iter().map(|p| p.last_in_stream()).collect();
        assert_eq!(ends.iter().filter(|e| **e).count(), 1);
        assert!(ends[ends.len() - 1]);
    }

    async fn bodies(server: &MockServer) -> Vec<String> {
        let requests = server.received_requests().await.unwrap();
        requests
            .iter()
            .map(|r| String::from_utf8_lossy(&r.body).into_owned())
            .collect()
    }

    #[tokio::test]
    async fn sentences_are_spoken_in_order_in_the_voice_of_the_first() {
        let server = MockServer::start().await;
        tts(&server, "v\"", S1, ResponseTemplate::new(400)).await;
        tts(&server, "second", "", speech()).await;
        let b = two_voices(&server);

        let (pieces, result) = speak(&b, &[S1, S2]).await;
        result.unwrap();
        assert_eq!(routes(&pieces), ["tts alt", "tts alt"]);
        assert_one_ogg_stream(&pieces);
        let bodies = bodies(&server).await;
        assert_eq!(
            bodies.len(),
            3,
            "main is not retried for the second sentence"
        );
        assert!(bodies[1].contains(S1) && bodies[1].contains("second"));
        assert!(bodies[2].contains(S2) && bodies[2].contains("second"));
    }

    #[tokio::test]
    async fn a_later_sentence_falls_back_when_its_voice_fails() {
        let server = MockServer::start().await;
        tts(&server, "v\"", S2, ResponseTemplate::new(400)).await;
        tts(&server, "", "", speech()).await;
        let b = two_voices(&server);

        let (pieces, result) = speak(&b, &[S1, S2]).await;
        result.unwrap();
        assert_eq!(routes(&pieces), ["tts main", "tts alt"]);
        let failed = &voiced(&pieces)[1].failures;
        assert_eq!(failed[0].route, "tts main");
        assert_one_ogg_stream(&pieces);
    }

    #[tokio::test]
    async fn failure_mid_reply_still_ends_the_stream() {
        let server = MockServer::start().await;
        tts(&server, "", S2, ResponseTemplate::new(400)).await;
        tts(&server, "", S1, speech()).await;
        let b = two_voices(&server);

        let (pieces, result) = speak(&b, &[S1, S2]).await;
        assert_eq!(result.unwrap_err().0.len(), 2);
        assert_eq!(routes(&pieces), ["tts main"]);
        assert_one_ogg_stream(&pieces);
    }

    #[tokio::test]
    async fn failed_first_sentence_emits_nothing() {
        let server = MockServer::start().await;
        tts(&server, "", "", ResponseTemplate::new(400)).await;
        let b = two_voices(&server);
        let (pieces, result) = speak(&b, &[S1, S2]).await;
        assert!(result.is_err());
        assert!(pieces.is_empty());
        assert!(speak(&b, &[]).await.1.is_err());
    }

    #[tokio::test]
    async fn a_filler_plays_from_its_audio_and_the_answer_follows_in_its_voice() {
        let server = MockServer::start().await;
        tts(&server, "", "", speech()).await;
        let b = two_voices(&server);
        let filler = Speech {
            pcm: vec![0; 480],
            rate: 24_000,
        };
        b.fillers.put("main", "Секунду.", filler);

        let (pieces, result) = speak(&b, &["Секунду.", S1, S2]).await;
        result.unwrap();
        assert_eq!(
            routes(&pieces),
            ["filler main «Секунду.»", "tts main", "tts main"]
        );
        assert_one_ogg_stream(&pieces);
        let bodies = bodies(&server).await;
        assert_eq!(bodies.len(), 2, "no synthesis for the filler");
        assert!(!bodies.iter().any(|b| b.contains("Секунду")));
    }

    #[tokio::test]
    async fn an_answer_failing_after_its_filler_still_ends_the_stream() {
        let server = MockServer::start().await;
        tts(&server, "", "", ResponseTemplate::new(400)).await;
        let b = two_voices(&server);
        let filler = Speech {
            pcm: vec![0; 480],
            rate: 24_000,
        };
        b.fillers.put("main", "Секунду.", filler);
        let (pieces, result) = speak(&b, &["Секунду.", S1]).await;
        assert!(result.is_err());
        assert_eq!(routes(&pieces), ["filler main «Секунду.»"]);
        assert_one_ogg_stream(&pieces);
    }

    fn with_whisper(server: &MockServer) -> Brain {
        let mut cfg = config(server);
        let main = cfg.tts[0].clone();
        cfg.tts.push(TtsRoute {
            name: "whisper".into(),
            voice: "hush".into(),
            prefix: Some("[whispers]".into()),
            ..main
        });
        brain_with(cfg)
    }

    async fn speak_as(b: &Brain, style: &Style, sentences: &[&str]) -> Vec<Piece> {
        let sentences = futures_util::stream::iter(sentences.iter().map(|s| s.to_string()));
        let mut pieces = Vec::new();
        b.voice_stream(sentences, style, |p| pieces.push(p))
            .await
            .unwrap();
        pieces
    }

    #[tokio::test]
    async fn a_whispered_reply_uses_the_whisper_voice_and_no_filler() {
        let server = MockServer::start().await;
        tts(&server, "", "", speech()).await;
        let b = with_whisper(&server);
        b.fillers.put(
            "main",
            "Секунду.",
            Speech {
                pcm: vec![0; 480],
                rate: 24_000,
            },
        );
        let whisper = Style {
            whisper: true,
            ..Style::default()
        };

        let pieces = speak_as(&b, &whisper, &["Секунду.", S1]).await;
        assert_eq!(routes(&pieces), ["tts whisper", "tts whisper"]);
        let bodies = bodies(&server).await;
        assert!(
            bodies
                .iter()
                .all(|b| b.contains("[whispers] ") && b.contains("hush"))
        );

        let pieces = speak_as(&b, &Style::default(), &[S1]).await;
        assert_eq!(routes(&pieces), ["tts main"]);
    }

    #[tokio::test]
    async fn voice_mode_whispers_and_the_tempo_sets_the_speed() {
        let server = MockServer::start().await;
        tts(&server, "", "", speech()).await;
        let b = with_whisper(&server);
        b.skills
            .local
            .whisper
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let faster = Style {
            speed: Some(1.1),
            ..Style::default()
        };
        let pieces = speak_as(&b, &faster, &[S1, S2]).await;
        assert_eq!(routes(&pieces), ["tts whisper", "tts whisper"]);
        let bodies = bodies(&server).await;
        assert!(
            bodies.iter().all(|b| b.contains("\"speed\":1.1")),
            "{bodies:?}"
        );
        assert_eq!(b.reply_gain(true), 0.7);
    }

    /// The seconds of audio in the stream for two sentences 1.2 s apart.
    async fn heard_across_a_gap(b: &Brain) -> f64 {
        let gap = Duration::from_millis(1_200);
        let late = async move {
            tokio::time::sleep(gap).await;
            S2.to_string()
        };
        let sentences = futures_util::stream::iter([S1.to_string()])
            .chain(futures_util::stream::once(late))
            .boxed();
        let mut pieces = Vec::new();
        b.voice_stream(sentences, &Style::default(), |p| pieces.push(p))
            .await
            .unwrap();

        assert_one_ogg_stream(&pieces);
        let ogg: Vec<u8> = pieces.iter().flat_map(|p| p.audio.clone()).collect();
        let mut reader = ogg::PacketReader::new(Cursor::new(ogg));
        let granules: Vec<u64> = std::iter::from_fn(|| reader.read_packet().unwrap())
            .map(|p| p.absgp_page())
            .collect();
        assert!(granules.windows(2).all(|w| w[0] <= w[1]), "{granules:?}");
        *granules.last().unwrap() as f64 / 48_000.0
    }

    #[tokio::test]
    async fn a_gap_is_filled_with_silence_and_granules_keep_rising() {
        let server = MockServer::start().await;
        tts(&server, "", "", speech()).await;
        let heard = heard_across_a_gap(&two_voices(&server)).await;
        assert!(heard >= 1.0, "only {heard} s for a 1.2 s gap");
    }

    #[tokio::test]
    async fn own_mode_leaves_a_gap_to_the_player() {
        let server = MockServer::start().await;
        tts(&server, "", "", speech()).await;
        let mut cfg = config(&server);
        cfg.voice.mode = VoiceMode::Own;
        let heard = heard_across_a_gap(&brain_with(cfg)).await;
        assert!(heard < 0.5, "{heard} s of padding");
    }

    const DELAY: Duration = Duration::from_millis(300);

    struct Timed(Arc<Mutex<Vec<std::time::Instant>>>);

    impl Respond for Timed {
        fn respond(&self, _: &Request) -> ResponseTemplate {
            self.0.lock().unwrap().push(std::time::Instant::now());
            speech().set_delay(DELAY)
        }
    }

    #[tokio::test]
    async fn at_most_two_sentences_are_synthesized_at_once() {
        let server = MockServer::start().await;
        let arrivals = Arc::new(Mutex::new(Vec::new()));
        Mock::given(path("/paid/audio/speech"))
            .respond_with(Timed(arrivals.clone()))
            .mount(&server)
            .await;
        let b = two_voices(&server);
        let (pieces, result) = speak(&b, &[S1, S2, S1, S2, S1]).await;
        result.unwrap();
        assert_eq!(voiced(&pieces).len(), 5);

        let arrivals = arrivals.lock().unwrap().clone();
        let busy = DELAY - Duration::from_millis(50);
        let in_flight = |t: std::time::Instant| {
            let started = arrivals.iter().filter(|a| **a <= t && t < **a + busy);
            started.count()
        };
        let peak = arrivals.iter().map(|t| in_flight(*t)).max().unwrap();
        assert_eq!(
            peak, 2,
            "the next sentence is synthesized ahead, but only one"
        );
    }
}
