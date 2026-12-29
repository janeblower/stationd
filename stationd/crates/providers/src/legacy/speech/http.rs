//! Any HTTP speech API, described by request templates and reached through
//! an `http` connection: its secret, allowed hosts and private-network rule.

use std::net::SocketAddr;

use base64::Engine;
use reqwest::header::CONTENT_TYPE;
use reqwest::multipart::{Form, Part};
use reqwest::{Client, Method, RequestBuilder, StatusCode, Url};
use serde_json::Value;

use super::{Ctx, MAX_AUDIO_BYTES, MAX_TEXT_BYTES};
use crate::legacy::config::{
    HttpSpeech, HttpStt, HttpTts, SttAudio, SttRoute, TtsResponse, TtsRoute, Upload,
};
use stationd_core::legacy::ProviderError;
use stationd_helpers::http::USER_AGENT;
use stationd_helpers::legacy::convert::Speech;
use stationd_helpers::legacy::convert::{STT_RATE, decode, ogg_to_pcm, wav};
use stationd_helpers::legacy::web;
use stationd_helpers::legacy::web::{Api, HttpConnection, fill, private};

const ERROR_BODY_CHARS: usize = 300;

fn refused(why: impl std::fmt::Display) -> ProviderError {
    ProviderError::Transport(why.to_string())
}

struct Target<'a> {
    conn: &'a HttpConnection,
    api: Api,
}

impl<'a> Target<'a> {
    fn new(ctx: Ctx<'a>, speech: &HttpSpeech) -> Result<Self, ProviderError> {
        let Some(conn) = ctx.connections.http(&speech.connection) else {
            return Err(refused(format!("no http connection {}", speech.connection)));
        };
        let api = Api::new(conn.clone(), ctx.connections.key_file(&speech.connection));
        Ok(Self { conn, api })
    }

    /// `template` with placeholders URL-encoded, under `base_url` unless it
    /// is a full URL, and only on an allowed host.
    fn url(&self, template: &str, params: &Params) -> Result<Url, ProviderError> {
        let filled = params.fill(template, url_encode)?;
        let full = if filled.starts_with("http://") || filled.starts_with("https://") {
            filled
        } else {
            format!(
                "{}/{}",
                self.conn.base_url.trim_end_matches('/'),
                filled.trim_start_matches('/')
            )
        };
        let url = Url::parse(&full).map_err(|e| refused(format!("bad URL {full}: {e}")))?;
        let host = url
            .host_str()
            .ok_or_else(|| refused("the URL has no host"))?;
        let base = Url::parse(&self.conn.base_url).map_err(refused)?;
        let allowed = match self.conn.allowed_hosts.as_slice() {
            [] => base.host_str() == Some(host),
            hosts => hosts.iter().any(|h| h == host),
        };
        if !allowed {
            return Err(refused(format!(
                "host {host} is not allowed for this connection"
            )));
        }
        Ok(url)
    }

    /// A client that reaches `url` only at addresses checked against the
    /// private-network rule, so DNS cannot point it elsewhere afterwards.
    async fn client(&self, url: &Url) -> Result<Client, ProviderError> {
        let host = url
            .host_str()
            .ok_or_else(|| refused("the URL has no host"))?;
        let port = url.port_or_known_default().unwrap_or(80);
        let bare = host.trim_start_matches('[').trim_end_matches(']');
        let addrs: Vec<SocketAddr> = tokio::net::lookup_host((bare, port))
            .await
            .map_err(|e| refused(format!("resolve {host}: {e}")))?
            .collect();
        if addrs.is_empty() {
            return Err(refused(format!("{host} has no address")));
        }
        if !self.conn.allow_private && addrs.iter().any(|a| private(a.ip())) {
            return Err(refused(format!(
                "{host} is in a private network; the connection does not allow that"
            )));
        }
        Client::builder()
            .user_agent(USER_AGENT)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .resolve_to_addrs(bare, &addrs)
            .build()
            .map_err(refused)
    }

    /// `req` with the connection's secret in its auth header.
    fn authorize(&self, mut req: RequestBuilder) -> Result<RequestBuilder, ProviderError> {
        let Some(auth) = &self.conn.auth else {
            return Ok(req);
        };
        let secret = std::fs::read_to_string(&self.api.key_file).unwrap_or_default();
        let secret = secret.trim();
        if secret.is_empty() {
            return Err(refused("the connection's secret is not set"));
        }
        let value = match &auth.scheme {
            Some(scheme) => format!("{scheme} {secret}"),
            None => secret.to_owned(),
        };
        let mut value = reqwest::header::HeaderValue::from_str(&value)
            .map_err(|_| refused("the secret is not a valid header value"))?;
        value.set_sensitive(true);
        req = req.header(&auth.header, value);
        Ok(req)
    }

    async fn request(
        &self,
        method: &str,
        url: Url,
        headers: Vec<(String, String)>,
        body: impl FnOnce(RequestBuilder) -> RequestBuilder,
        max: usize,
    ) -> Result<(Vec<u8>, Url), ProviderError> {
        let method = Method::from_bytes(method.as_bytes()).map_err(refused)?;
        let client = self.client(&url).await?;
        let mut req = client.request(method, url.clone());
        for (k, v) in headers {
            req = req.header(k, v);
        }
        let resp = self.authorize(body(req))?.send().await?;
        let status = resp.status();
        let (bytes, cut) = web::read_limited(resp, max as u64)
            .await
            .map_err(|e| refused(format!("{e:#}")))?;
        if !status.is_success() {
            return Err(self.failed(status, bytes));
        }
        if cut {
            return Err(ProviderError::BadResponse(format!(
                "the answer is larger than {max} bytes"
            )));
        }
        Ok((bytes, url))
    }

    fn failed(&self, status: StatusCode, body: Vec<u8>) -> ProviderError {
        match status {
            StatusCode::TOO_MANY_REQUESTS => ProviderError::RateLimited { retry_after: None },
            StatusCode::PAYMENT_REQUIRED => ProviderError::NoCredits,
            _ => {
                let text = String::from_utf8_lossy(&body).into_owned();
                let text = web::hide_text(&self.api, text).unwrap_or_default();
                ProviderError::Status {
                    status: status.as_u16(),
                    body: text.chars().take(ERROR_BODY_CHARS).collect(),
                }
            }
        }
    }
}

fn url_encode(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(b).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// `{text}`, `{voice}`, `{lang}` and `{model}` for templates.
struct Params<'a> {
    text: &'a str,
    voice: &'a str,
    lang: &'a str,
    model: &'a str,
}

impl Params<'_> {
    fn fill(
        &self,
        template: &str,
        encode: impl Fn(&str) -> String,
    ) -> Result<String, ProviderError> {
        fill(template, |name| {
            let value = match name {
                "text" => self.text,
                "voice" => self.voice,
                "lang" => self.lang,
                "model" => self.model,
                _ => return Err(refused(format!("unknown placeholder {{{name}}}"))),
            };
            Ok(encode(value))
        })
    }

    fn headers(
        &self,
        templates: &std::collections::BTreeMap<String, String>,
    ) -> Result<Vec<(String, String)>, ProviderError> {
        templates
            .iter()
            .map(|(k, v)| Ok((k.clone(), self.fill(v, str::to_owned)?)))
            .collect()
    }

    /// Every string in `template` filled in.
    fn body(&self, template: &Value) -> Result<Value, ProviderError> {
        Ok(match template {
            Value::String(s) => Value::String(self.fill(s, str::to_owned)?),
            Value::Array(items) => Value::Array(
                items
                    .iter()
                    .map(|v| self.body(v))
                    .collect::<Result<_, _>>()?,
            ),
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(k, v)| Ok((k.clone(), self.body(v)?)))
                    .collect::<Result<_, ProviderError>>()?,
            ),
            other => other.clone(),
        })
    }
}

fn pointed<'v>(value: &'v Value, pointer: &str) -> Result<&'v str, ProviderError> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .ok_or_else(|| ProviderError::BadResponse(format!("no text at {pointer} in the answer")))
}

fn stt_spec(speech: &HttpSpeech) -> Result<&HttpStt, ProviderError> {
    speech
        .stt
        .as_ref()
        .ok_or_else(|| refused("the provider has no stt template"))
}

fn tts_spec(speech: &HttpSpeech) -> Result<&HttpTts, ProviderError> {
    speech
        .tts
        .as_ref()
        .ok_or_else(|| refused("the provider has no tts template"))
}

/// Sends the utterance as WAV or Ogg/Opus and reads the transcript.
pub async fn transcribe(
    ctx: Ctx<'_>,
    speech: &HttpSpeech,
    route: &SttRoute,
    ogg: &[u8],
) -> Result<String, ProviderError> {
    let spec = stt_spec(speech)?;
    let target = Target::new(ctx, speech)?;
    let params = Params {
        text: "",
        voice: "",
        lang: route.language.as_deref().unwrap_or_default(),
        model: &route.model,
    };
    let (audio, name, mime) = match spec.audio {
        SttAudio::Wav => (
            wav(&ogg_to_pcm(ogg, STT_RATE)?, STT_RATE),
            "audio.wav",
            "audio/wav",
        ),
        SttAudio::OggOpus => (ogg.to_vec(), "audio.ogg", "audio/ogg"),
    };
    let url = target.url(&spec.url, &params)?;
    let headers = params.headers(&spec.headers)?;
    let form = match spec.upload {
        Upload::Raw => None,
        Upload::Multipart => {
            let mut form = Form::new();
            for (k, v) in &spec.fields {
                form = form.text(k.clone(), params.fill(v, str::to_owned)?);
            }
            let part = Part::bytes(audio.clone())
                .file_name(name)
                .mime_str(mime)
                .map_err(refused)?;
            Some(form.part(spec.file_field.clone(), part))
        }
    };
    let typed = headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("content-type"));
    let body = |req: RequestBuilder| match form {
        Some(form) => req.multipart(form),
        None if typed => req.body(audio),
        None => req.header(CONTENT_TYPE, mime).body(audio),
    };
    let (bytes, _) = target
        .request(&spec.method, url, headers, body, MAX_TEXT_BYTES)
        .await?;
    if spec.transcript.is_empty() {
        return Ok(String::from_utf8_lossy(&bytes).trim().to_owned());
    }
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|e| ProviderError::BadResponse(format!("the answer is not JSON: {e}")))?;
    Ok(pointed(&value, &spec.transcript)?.trim().to_owned())
}

/// Renders the request template and gets audio back as the body, base64
/// in JSON, or a URL to fetch.
pub async fn speak(
    ctx: Ctx<'_>,
    speech: &HttpSpeech,
    route: &TtsRoute,
    text: &str,
) -> Result<Speech, ProviderError> {
    let spec = tts_spec(speech)?;
    let target = Target::new(ctx, speech)?;
    let params = Params {
        text,
        voice: &route.voice,
        lang: route.language.as_deref().unwrap_or_default(),
        model: &route.model,
    };
    let url = target.url(&spec.url, &params)?;
    let headers = params.headers(&spec.headers)?;
    let typed = headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("content-type"));
    let body = match &spec.body {
        Some(b) => Some(params.body(b)?),
        None => None,
    };
    let attach = |req: RequestBuilder| match body {
        Some(Value::String(s)) if typed => req.body(s),
        Some(Value::String(s)) => req
            .header(CONTENT_TYPE, "text/plain; charset=utf-8")
            .body(s),
        Some(v) => req.json(&v),
        None => req,
    };
    let max = spec
        .max_bytes
        .and_then(|m| usize::try_from(m).ok())
        .unwrap_or(MAX_AUDIO_BYTES)
        .min(MAX_AUDIO_BYTES);
    let (bytes, from) = target
        .request(&spec.method, url, headers, attach, max)
        .await?;
    let audio = match spec.response {
        TtsResponse::Audio => bytes,
        TtsResponse::Base64 | TtsResponse::Url => {
            let value: Value = serde_json::from_slice(&bytes)
                .map_err(|e| ProviderError::BadResponse(format!("the answer is not JSON: {e}")))?;
            let found = pointed(&value, spec.pointer.as_deref().unwrap_or_default())?;
            if spec.response == TtsResponse::Base64 {
                base64::engine::general_purpose::STANDARD
                    .decode(found.trim())
                    .map_err(|e| ProviderError::BadResponse(format!("base64: {e}")))?
            } else {
                let next = from
                    .join(found)
                    .map_err(|e| ProviderError::BadResponse(format!("audio URL: {e}")))?;
                fetch(&target, next, max).await?
            }
        }
    };
    Ok(decode(&audio, spec.format, route.pcm_rate)?)
}

/// Fetches audio a synthesis answer pointed to, following redirects only
/// within the allowed hosts.
async fn fetch(target: &Target<'_>, url: Url, max: usize) -> Result<Vec<u8>, ProviderError> {
    let resp = web::open(&target.api, Method::GET, url, &[], None)
        .await
        .map_err(|e| refused(format!("{e:#}")))?;
    let status = resp.status();
    let (bytes, cut) = web::read_limited(resp, max as u64)
        .await
        .map_err(|e| refused(format!("{e:#}")))?;
    if !status.is_success() {
        return Err(target.failed(status, bytes));
    }
    if cut {
        return Err(ProviderError::BadResponse("too much audio".into()));
    }
    Ok(bytes)
}

/// The connection's own health check.
pub async fn probe(ctx: Ctx<'_>, speech: &HttpSpeech) -> Result<String, ProviderError> {
    let target = Target::new(ctx, speech)?;
    web::probe(&target.api)
        .await
        .map_err(|e| refused(format!("{e:#}")))?;
    Ok("answers".into())
}

#[cfg(test)]
mod tests;
