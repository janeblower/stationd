//! Trying speech providers from the panel: a recognition of the built-in
//! clip, a synthesis of a short phrase, health probes and Home Assistant's
//! speech entities.

use futures_util::future::join_all;
use serde::Deserialize;
use serde_json::json;
use tokio::time::Instant;

use super::{Request, Response, Server};
use crate::config::{Config, HA, HaSpeech, SttRoute, TtsRoute};
use crate::speech::{self, home_assistant};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Check {
    /// The config being edited, saved or not.
    config: Config,
    provider: String,
    stage: CheckStage,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum CheckStage {
    Stt,
    Tts,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edited {
    config: Config,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HaList {
    config: Config,
    #[serde(default)]
    connection: Option<String>,
}

fn parse<T: for<'de> Deserialize<'de>>(
    server: &Server,
    req: &Request,
) -> Result<(T, std::path::PathBuf), Response> {
    serde_json::from_slice(&req.body)
        .map(|v| (v, server.config_dir()))
        .map_err(|err| Response::error(400, &err.to_string()))
}

/// The provider's first route in the chain, or a plain one in Russian.
fn stt_route(config: &Config, provider: &str) -> SttRoute {
    config
        .stt
        .iter()
        .find(|r| r.provider == provider)
        .cloned()
        .unwrap_or_else(|| SttRoute {
            provider: provider.to_owned(),
            model: String::new(),
            language: Some("ru".into()),
            timeout_ms: 10_000,
        })
}

fn tts_route(config: &Config, provider: &str) -> TtsRoute {
    config
        .tts
        .iter()
        .find(|r| r.provider == provider)
        .cloned()
        .unwrap_or_else(|| TtsRoute {
            name: "check".into(),
            provider: provider.to_owned(),
            model: String::new(),
            voice: String::new(),
            language: Some("ru".into()),
            pcm_rate: 22_050,
            timeout_ms: 10_000,
            speed: None,
            instructions: None,
            prefix: None,
        })
}

impl Server {
    pub(super) async fn check_speech(&self, req: &Request) -> Response {
        let (
            Check {
                mut config,
                provider,
                stage,
            },
            dir,
        ) = match parse(self, req) {
            Ok(check) => check,
            Err(resp) => return resp,
        };
        config.dir = dir;
        config.use_native(self.brain.native());
        if !config.providers.contains_key(&provider) {
            return Response::error(400, &format!("unknown provider {provider}"));
        }
        let started = Instant::now();
        match stage {
            CheckStage::Stt => {
                let route = stt_route(&config, &provider);
                match self
                    .brain
                    .hear(&config, &route, speech::TEST_CLIP, None)
                    .await
                {
                    Ok(heard) => Response::json(
                        200,
                        &json!({
                            "text": heard.text,
                            "expected": speech::TEST_CLIP_TEXT,
                            "ms": started.elapsed().as_millis(),
                        }),
                    ),
                    Err(err) => Response::error(502, &err.to_string()),
                }
            }
            CheckStage::Tts => {
                let route = tts_route(&config, &provider);
                match self
                    .brain
                    .speak(&config, &route, speech::TEST_PHRASE, false)
                    .await
                {
                    Ok(said) => Response::json(
                        200,
                        &json!({
                            "phrase": speech::TEST_PHRASE,
                            "duration_ms": said.pcm.len() as u64 * 1000 / u64::from(said.rate.max(1)),
                            "format": format!("PCM 16 бит, моно, {} Гц", said.rate),
                            "ms": started.elapsed().as_millis(),
                        }),
                    ),
                    Err(err) => Response::error(502, &err.to_string()),
                }
            }
        }
    }

    /// Probes every provider that is not OpenAI-compatible.
    pub(super) async fn speech_health(&self, req: &Request) -> Response {
        let (Edited { mut config }, dir) = match parse(self, req) {
            Ok(edited) => edited,
            Err(resp) => return resp,
        };
        config.dir = dir;
        config.use_native(self.brain.native());
        let engines = self.brain.engines(&config);
        let probes = config
            .providers
            .iter()
            .filter(|(_, p)| p.openai().is_none())
            .map(|(name, p)| async move {
                let state = match speech::probe(engines, p).await {
                    Ok(detail) => json!({ "ok": true, "detail": detail }),
                    Err(err) => json!({ "ok": false, "error": err.to_string() }),
                };
                (name.clone(), state)
            });
        let health: serde_json::Map<_, _> = join_all(probes).await.into_iter().collect();
        Response::json(200, &json!({ "providers": health }))
    }

    pub(super) async fn ha_speech_entities(&self, req: &Request) -> Response {
        let (
            HaList {
                mut config,
                connection,
            },
            dir,
        ) = match parse(self, req) {
            Ok(list) => list,
            Err(resp) => return resp,
        };
        config.dir = dir;
        let ha = HaSpeech {
            connection: connection.unwrap_or_else(|| HA.into()),
        };
        let engines = self.brain.engines(&config);
        let found = tokio::time::timeout(
            speech::PROBE_TIMEOUT,
            home_assistant::entities(engines, &ha),
        )
        .await;
        match found {
            Ok(Ok((stt, tts))) => Response::json(200, &json!({ "stt": stt, "tts": tts })),
            Ok(Err(err)) => Response::error(502, &err.to_string()),
            Err(_) => Response::error(502, "timed out"),
        }
    }
}
