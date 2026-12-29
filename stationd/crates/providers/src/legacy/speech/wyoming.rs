//! The Wyoming protocol of Home Assistant and Rhasspy: JSON-line event
//! headers over TCP, each optionally followed by JSON data and a payload.

use serde_json::{Map, Value, json};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::net::TcpStream;
use tokio::time::Instant;

use super::{MAX_AUDIO_BYTES, MAX_TEXT_BYTES};
use crate::legacy::config::{SttRoute, TtsRoute};
use stationd_core::legacy::ProviderError;
use stationd_helpers::legacy::convert::{STT_RATE, Sample, pcm_bytes, to_mono};
use stationd_helpers::legacy::http::{Deadlines, timeout_at};

const MAX_HEADER_BYTES: u64 = 64 << 10;
/// 100 ms of 16 kHz audio per chunk, as Wyoming clients send it.
const CHUNK_SAMPLES: usize = 1_600;

#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub kind: String,
    pub data: Map<String, Value>,
    pub payload: Vec<u8>,
}

fn transport(err: std::io::Error) -> ProviderError {
    ProviderError::Transport(err.to_string())
}

/// Writes one event with its data inline in the header, which every
/// version of the protocol reads.
pub async fn write_event(
    w: &mut (impl AsyncWrite + Unpin),
    kind: &str,
    data: Value,
    payload: &[u8],
) -> Result<(), ProviderError> {
    let mut header = json!({"type": kind, "data": data});
    if !payload.is_empty() {
        header["payload_length"] = json!(payload.len());
    }
    let mut line = header.to_string().into_bytes();
    line.push(b'\n');
    line.extend_from_slice(payload);
    w.write_all(&line).await.map_err(transport)
}

/// Reads one event; data sent after the header is merged over inline data.
pub async fn read_event(r: &mut (impl AsyncBufRead + Unpin)) -> Result<Event, ProviderError> {
    let mut line = Vec::new();
    let n = r
        .take(MAX_HEADER_BYTES)
        .read_until(b'\n', &mut line)
        .await
        .map_err(transport)?;
    if n == 0 {
        return Err(ProviderError::Transport(
            "the server closed the connection".into(),
        ));
    }
    if line.last() != Some(&b'\n') {
        return Err(ProviderError::BadResponse("event header too long".into()));
    }
    let header: Value = serde_json::from_slice(&line)
        .map_err(|e| ProviderError::BadResponse(format!("event header: {e}")))?;
    let kind = header["type"].as_str().unwrap_or_default().to_owned();
    let mut data = header["data"].as_object().cloned().unwrap_or_default();
    let length = |key: &str, max: u64| -> Result<usize, ProviderError> {
        let n = header[key].as_u64().unwrap_or(0);
        if n > max {
            return Err(ProviderError::BadResponse(format!(
                "{key} {n} is too large"
            )));
        }
        Ok(usize::try_from(n).unwrap_or(0))
    };
    let data_len = length("data_length", MAX_HEADER_BYTES)?;
    let payload_len = length("payload_length", MAX_AUDIO_BYTES as u64)?;
    if data_len > 0 {
        let mut buf = vec![0; data_len];
        r.read_exact(&mut buf).await.map_err(transport)?;
        let more: Map<String, Value> = serde_json::from_slice(&buf)
            .map_err(|e| ProviderError::BadResponse(format!("event data: {e}")))?;
        data.extend(more);
    }
    let mut payload = vec![0; payload_len];
    r.read_exact(&mut payload).await.map_err(transport)?;
    Ok(Event {
        kind,
        data,
        payload,
    })
}

async fn connect(address: &str, by: Instant) -> Result<BufReader<TcpStream>, ProviderError> {
    let stream = timeout_at(by, TcpStream::connect(address))
        .await?
        .map_err(transport)?;
    let _ = stream.set_nodelay(true);
    Ok(BufReader::new(stream))
}

fn refused(event: &Event) -> ProviderError {
    let text = event
        .data
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("error");
    ProviderError::BadResponse(text.chars().take(MAX_TEXT_BYTES).collect())
}

/// Recognizes 16 kHz `pcm`; `route.model` picks the model when set.
pub async fn transcribe(
    address: &str,
    route: &SttRoute,
    pcm: &[i16],
    by: Instant,
) -> Result<String, ProviderError> {
    let mut conn = connect(address, by).await?;
    let mut ask = Map::new();
    if let Some(lang) = &route.language {
        ask.insert("language".into(), json!(lang));
    }
    if !route.model.is_empty() {
        ask.insert("name".into(), json!(route.model));
    }
    let format = json!({"rate": STT_RATE, "width": 2, "channels": 1});
    let send = async {
        write_event(&mut conn, "transcribe", Value::Object(ask), &[]).await?;
        write_event(&mut conn, "audio-start", format.clone(), &[]).await?;
        for chunk in pcm.chunks(CHUNK_SAMPLES) {
            let bytes: Vec<u8> = pcm_bytes(chunk).collect();
            write_event(&mut conn, "audio-chunk", format.clone(), &bytes).await?;
        }
        write_event(&mut conn, "audio-stop", json!({}), &[]).await?;
        conn.flush().await.map_err(transport)
    };
    timeout_at(by, send).await??;
    loop {
        let event = timeout_at(by, read_event(&mut conn)).await??;
        match event.kind.as_str() {
            "transcript" => {
                let text = event
                    .data
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                return Ok(text.trim().to_owned());
            }
            "error" => return Err(refused(&event)),
            _ => {}
        }
    }
}

/// The server's `info`: its models, voices and languages.
pub async fn describe(address: &str, by: Instant) -> Result<Map<String, Value>, ProviderError> {
    let mut conn = connect(address, by).await?;
    describe_on(&mut conn, by).await
}

async fn describe_on(
    conn: &mut BufReader<TcpStream>,
    by: Instant,
) -> Result<Map<String, Value>, ProviderError> {
    timeout_at(by, write_event(conn, "describe", json!({}), &[])).await??;
    loop {
        let event = timeout_at(by, read_event(conn)).await??;
        if event.kind == "info" {
            return Ok(event.data);
        }
    }
}

/// The first installed voice that speaks `lang`.
fn voice_for(info: &Map<String, Value>, lang: &str) -> Option<String> {
    let lang = lang.to_ascii_lowercase();
    let speaks = |v: &&Value| {
        v["languages"].as_array().is_some_and(|ls| {
            ls.iter()
                .filter_map(Value::as_str)
                .any(|l| l.to_ascii_lowercase().replace('-', "_").starts_with(&lang))
        })
    };
    info.get("tts")?
        .as_array()?
        .iter()
        .flat_map(|t| t["voices"].as_array().into_iter().flatten())
        .filter(|v| v["installed"].as_bool() != Some(false))
        .find(speaks)
        .and_then(|v| v["name"].as_str().map(str::to_owned))
}

/// Synthesizes `text`, handing each chunk to `on_pcm` as 16-bit mono with
/// its rate. A voice of the form `name#speaker` picks a speaker.
pub async fn speak(
    address: &str,
    route: &TtsRoute,
    text: &str,
    deadlines: &mut Deadlines,
    mut on_pcm: impl FnMut(&[i16], u32),
) -> Result<u32, ProviderError> {
    let mut conn = connect(address, deadlines.next()).await?;
    let (name, speaker) = match route.voice.split_once('#') {
        Some((n, s)) => (n.to_owned(), Some(s)),
        None => (route.voice.clone(), None),
    };
    let name = match (&route.language, name.is_empty()) {
        (Some(lang), true) => voice_for(&describe_on(&mut conn, deadlines.next()).await?, lang)
            .ok_or_else(|| ProviderError::BadResponse(format!("no voice speaks {lang}")))?,
        _ => name,
    };
    let mut voice = Map::new();
    if !name.is_empty() {
        voice.insert("name".into(), json!(name));
    }
    if let Some(lang) = &route.language {
        voice.insert("language".into(), json!(lang));
    }
    if let Some(s) = speaker {
        voice.insert("speaker".into(), json!(s));
    }
    let ask = json!({"text": text, "voice": voice});
    timeout_at(
        deadlines.next(),
        write_event(&mut conn, "synthesize", ask, &[]),
    )
    .await??;
    let mut rate = 0;
    let mut total = 0usize;
    loop {
        let event = timeout_at(deadlines.next(), read_event(&mut conn)).await??;
        match event.kind.as_str() {
            "audio-chunk" => {
                let field = |k: &str| event.data.get(k).and_then(Value::as_u64);
                rate = field("rate")
                    .and_then(|r| u32::try_from(r).ok())
                    .unwrap_or(rate);
                let sample = Sample::from_width(field("width").unwrap_or(2))?;
                let channels = usize::try_from(field("channels").unwrap_or(1)).unwrap_or(1);
                total += event.payload.len();
                if total > MAX_AUDIO_BYTES {
                    return Err(ProviderError::BadResponse("too much audio".into()));
                }
                let pcm = to_mono(&event.payload, sample, channels);
                if rate == 0 {
                    return Err(ProviderError::BadResponse("audio without a rate".into()));
                }
                if !pcm.is_empty() {
                    deadlines.heard();
                    on_pcm(&pcm, rate);
                }
            }
            "audio-stop" => break,
            "error" => return Err(refused(&event)),
            _ => {}
        }
    }
    if !deadlines.has_heard() {
        return Err(ProviderError::BadResponse("empty audio".into()));
    }
    Ok(rate)
}

#[cfg(any(test, feature = "testing"))]
pub mod fake;

#[cfg(test)]
mod tests;
