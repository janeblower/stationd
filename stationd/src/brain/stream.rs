//! Speaking an answer sentence by sentence, so playback starts before the
//! whole answer is synthesized.

use std::time::Duration;

use futures_util::{Stream, StreamExt};
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::{Brain, rand_serial};
use crate::audio::{AudioError, OggOpusStream};
use crate::config::TtsRoute;
use crate::fallback::{self, Attempt, ChainError, Success};
use crate::providers::{self, ProviderError, Speech};
use crate::voices;

/// Synthesis requests in flight at once; free models are rate-limited.
const LOOKAHEAD: usize = 2;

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
    /// stream, handing each piece to `emit` as soon as it is ready. If the
    /// first sentence fails nothing is emitted; a later failure still ends
    /// the stream.
    pub async fn voice_stream(
        &self,
        mut sentences: impl Stream<Item = String> + Unpin,
        mut emit: impl FnMut(Piece),
    ) -> Result<(), ChainError> {
        let Some(first) = sentences.next().await else {
            return Err(ChainError(Vec::new()));
        };
        let policy = self.config.voice_policy.as_ref();
        let preferred = voices::ordered(&self.config.tts, policy, self.moment());
        let ogg = OggOpusStream::new(rand_serial()).map_err(encode_failed)?;
        let (mut ogg, chosen) = self.speak_live(&preferred, &first, ogg, &mut emit).await?;

        let same_voice_first: Vec<&TtsRoute> = std::iter::once(chosen)
            .chain(preferred.into_iter().filter(|r| !std::ptr::eq(*r, chosen)))
            .collect();
        let order = same_voice_first.as_slice();
        // Futures are lazy: `buffered` starts each one only when a slot frees up.
        let mut next = sentences
            .map(|text| async move { self.speak_sentence(order, &text).await })
            .buffered(LOOKAHEAD);
        let mut failure = None;
        while let Some(result) = next.next().await {
            match result {
                Ok((speech, _, voiced)) => {
                    let (more, audio) = encode(ogg, speech, self.tts_gain()).await?;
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
    /// audio went out is not replaced: what was said stays said.
    async fn speak_live<'a>(
        &self,
        routes: &[&'a TtsRoute],
        text: &str,
        ogg: OggOpusStream,
        emit: &mut impl FnMut(Piece),
    ) -> Result<(OggOpusStream, &'a TtsRoute), ChainError> {
        let started = Instant::now();
        let (pcm_tx, mut pcm_rx) = mpsc::unbounded_channel::<Speech>();
        let synthesis = async move {
            let label = |r: &&TtsRoute| format!("tts {}", r.name);
            let result = fallback::run(routes, label, &self.cooldowns, |route| {
                let pcm_tx = pcm_tx.clone();
                async move {
                    let ep = self.paid_endpoint(&route.provider, &route.model)?;
                    let mut sent = false;
                    let streamed =
                        providers::speak_stream(&self.http, ep, route, text, |pcm, rate| {
                            sent = true;
                            let speech = Speech {
                                pcm: pcm.to_vec(),
                                rate,
                            };
                            let _ = pcm_tx.send(speech);
                        })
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
            while let Some(mut speech) = pcm_rx.recv().await {
                // One response has one rate, and only one response is sent.
                while let Ok(more) = pcm_rx.try_recv() {
                    speech.pcm.extend(more.pcm);
                }
                let (more, audio) = encode(ogg, speech, self.tts_gain()).await?;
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
        let ok = synthesized?;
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
        Ok((ogg, route))
    }

    async fn speak_sentence<'a>(
        &self,
        routes: &[&'a TtsRoute],
        text: &str,
    ) -> Result<Spoken<'a>, ChainError> {
        let started = Instant::now();
        let label = |r: &&TtsRoute| format!("tts {}", r.name);
        let ok = fallback::run(routes, label, &self.cooldowns, |route| async move {
            let ep = self.paid_endpoint(&route.provider, &route.model)?;
            let speech = providers::speak(&self.http, ep, route, text).await?;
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
        let result = b.voice_stream(sentences, |p| pieces.push(p)).await;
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
