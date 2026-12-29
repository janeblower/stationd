//! The Wyoming protocol of Home Assistant and Rhasspy: events as lines of JSON
//! over TCP, each with more JSON and a payload after it if it says so.

use serde_json::{Map, Value, json};
use stationd_core::{MIC_RATE, Pcm, PcmTx, ProviderError, Transcript};
use stationd_helpers::audio::{Sample, pcm_bytes, to_mono};
use stationd_helpers::http::Deadlines;
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::net::TcpStream;

use crate::api::{MAX_AUDIO, bad, transport};
use crate::{HearingRoute, Model, Stage, VoiceRoute};

const MAX_HEADER: usize = 64 << 10;
/// 100 ms, as Wyoming clients send it.
const CHUNK_SAMPLES: usize = 1_600;

type Conn = BufReader<TcpStream>;

#[derive(Debug, Clone, PartialEq)]
struct Event {
    kind: String,
    data: Map<String, Value>,
    payload: Vec<u8>,
}

impl Event {
    fn text(&self) -> &str {
        let text = self.data.get("text").and_then(Value::as_str);
        text.unwrap_or_default()
    }

    fn number(&self, name: &str) -> Option<u64> {
        self.data.get(name).and_then(Value::as_u64)
    }
}

/// Writes the data in the header, which every version of the protocol reads.
async fn write(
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

async fn read(r: &mut (impl AsyncBufRead + Unpin)) -> Result<Event, ProviderError> {
    let mut line = Vec::new();
    let mut head = (&mut *r).take(MAX_HEADER as u64);
    head.read_until(b'\n', &mut line).await.map_err(transport)?;
    if line.is_empty() {
        return Err(transport("the server closed the connection"));
    }
    if line.last() != Some(&b'\n') {
        return Err(bad("the header of an event is too long"));
    }
    let header: Value = serde_json::from_slice(&line).map_err(bad)?;
    let length = |name: &str, max: usize| {
        let n = header[name].as_u64().unwrap_or(0);
        let fits = usize::try_from(n).ok().filter(|n| *n <= max);
        fits.ok_or_else(|| bad(format!("{name} {n} is too large")))
    };
    let mut more = vec![0; length("data_length", MAX_HEADER)?];
    let mut payload = vec![0; length("payload_length", MAX_AUDIO)?];
    r.read_exact(&mut more).await.map_err(transport)?;
    r.read_exact(&mut payload).await.map_err(transport)?;
    let mut data = header["data"].as_object().cloned().unwrap_or_default();
    if !more.is_empty() {
        data.extend(serde_json::from_slice::<Map<String, Value>>(&more).map_err(bad)?);
    }
    Ok(Event {
        kind: header["type"].as_str().unwrap_or_default().to_owned(),
        data,
        payload,
    })
}

/// The next event of one of the `kinds`; an `error` of the server is an error.
async fn wait_for(conn: &mut Conn, kinds: &[&str]) -> Result<Event, ProviderError> {
    loop {
        let event = read(conn).await?;
        if event.kind == "error" {
            return Err(bad(event.text()));
        }
        if kinds.contains(&event.kind.as_str()) {
            return Ok(event);
        }
    }
}

async fn connect(address: &str) -> Result<Conn, ProviderError> {
    let stream = TcpStream::connect(address).await.map_err(transport)?;
    let _ = stream.set_nodelay(true);
    Ok(BufReader::new(stream))
}

/// Recognizes 16 kHz `pcm`; the caller bounds the time.
pub(crate) async fn transcribe(
    address: &str,
    route: &HearingRoute,
    pcm: &[i16],
) -> Result<Transcript, ProviderError> {
    let mut conn = connect(address).await?;
    let mut ask = json!({"language": route.language});
    if let Some(model) = &route.model {
        ask["name"] = json!(model);
    }
    let format = json!({"rate": MIC_RATE, "width": 2, "channels": 1});
    write(&mut conn, "transcribe", ask, &[]).await?;
    write(&mut conn, "audio-start", format.clone(), &[]).await?;
    for chunk in pcm.chunks(CHUNK_SAMPLES) {
        let bytes: Vec<u8> = pcm_bytes(chunk).collect();
        write(&mut conn, "audio-chunk", format.clone(), &bytes).await?;
    }
    write(&mut conn, "audio-stop", json!({}), &[]).await?;
    let heard = wait_for(&mut conn, &["transcript"]).await?;
    Ok(Transcript {
        text: heard.text().to_owned(),
        score: None,
    })
}

async fn describe(conn: &mut Conn) -> Result<Map<String, Value>, ProviderError> {
    write(conn, "describe", json!({}), &[]).await?;
    Ok(wait_for(conn, &["info"]).await?.data)
}

fn list_of(from: Option<&Value>) -> impl Iterator<Item = &Value> {
    from.and_then(Value::as_array).into_iter().flatten()
}

fn speaks(voice: &Value, language: &str) -> bool {
    let language = language.to_ascii_lowercase().replace('-', "_");
    list_of(voice.get("languages"))
        .filter_map(Value::as_str)
        .any(|l| {
            l.to_ascii_lowercase()
                .replace('-', "_")
                .starts_with(&language)
        })
}

/// Its installed voices.
fn voices(program: &Value) -> impl Iterator<Item = &Value> {
    list_of(program.get("voices")).filter(|v| v["installed"] != false)
}

/// What the server offers for `stage`; the Russian voices come first.
pub(crate) async fn list(address: &str, stage: Stage) -> Result<Vec<Model>, ProviderError> {
    let info = describe(&mut connect(address).await?).await?;
    let name = |v: &Value| v["name"].as_str().unwrap_or_default().to_owned();
    if stage == Stage::Voices {
        let programs = list_of(info.get("tts"));
        let models = programs.map(|program| {
            let mut found: Vec<&Value> = voices(program).collect();
            found.sort_by_key(|v| !speaks(v, "ru"));
            Model {
                id: name(program),
                name: name(program),
                voices: found.into_iter().map(name).collect(),
                ..Model::default()
            }
        });
        return Ok(models.collect());
    }
    let models = list_of(info.get("asr")).flat_map(|p| list_of(p.get("models")));
    let models = models.map(|m| Model {
        id: name(m),
        name: m["description"]
            .as_str()
            .map_or_else(|| name(m), str::to_owned),
        ..Model::default()
    });
    Ok(models.collect())
}

/// Speaks `text`. A voice `name#speaker` picks a speaker; with a language and
/// no voice it is the first that speaks it.
pub(crate) async fn speak(
    address: &str,
    route: &VoiceRoute,
    text: &str,
    limits: Deadlines,
    out: &PcmTx,
) -> Result<(), ProviderError> {
    let (mut conn, mut pcm) = limits
        .wait(async {
            let mut conn = connect(address).await?;
            let voice = voice(&mut conn, route).await?;
            let ask = json!({"text": text, "voice": voice});
            write(&mut conn, "synthesize", ask, &[]).await?;
            let pcm = next_sound(&mut conn).await?;
            Ok::<_, ProviderError>((conn, pcm))
        })
        .await??;
    if pcm.is_none() {
        return Err(bad("empty audio"));
    }
    let mut total = 0;
    while let Some(piece) = pcm {
        total += piece.samples.len() * 2;
        if total > MAX_AUDIO {
            return Err(bad("too much audio"));
        }
        if out.send(piece).is_err() {
            return Ok(());
        }
        pcm = limits.wait(next_sound(&mut conn)).await??;
    }
    Ok(())
}

async fn voice(conn: &mut Conn, route: &VoiceRoute) -> Result<Value, ProviderError> {
    let mut voice = json!({});
    if let Some(language) = &route.language {
        voice["language"] = json!(language);
    }
    match (route.voice.as_deref(), &route.language) {
        (Some(chosen), _) => {
            let (name, speaker) = chosen.split_once('#').unzip();
            voice["name"] = json!(name.unwrap_or(chosen));
            if let Some(speaker) = speaker {
                voice["speaker"] = json!(speaker);
            }
        }
        (None, Some(language)) => {
            let info = describe(conn).await?;
            let mut all = list_of(info.get("tts")).flat_map(voices);
            let found = all.find(|v| speaks(v, language));
            let found = found.ok_or_else(|| bad(format!("no voice speaks {language}")))?;
            voice["name"] = found["name"].clone();
        }
        (None, None) => {}
    }
    Ok(voice)
}

/// The next piece of sound as 16-bit mono; `None` after the last one.
async fn next_sound(conn: &mut Conn) -> Result<Option<Pcm>, ProviderError> {
    loop {
        let event = wait_for(conn, &["audio-chunk", "audio-stop"]).await?;
        if event.kind == "audio-stop" {
            return Ok(None);
        }
        let rate = event.number("rate").and_then(|r| u32::try_from(r).ok());
        let rate = rate.filter(|r| *r > 0);
        let rate = rate.ok_or_else(|| bad("audio without a rate"))?;
        let sample = Sample::from_width(event.number("width").unwrap_or(2))?;
        let channels = event.number("channels").unwrap_or(1);
        let channels = usize::try_from(channels).unwrap_or(1);
        let samples = to_mono(&event.payload, sample, channels);
        if !samples.is_empty() {
            return Ok(Some(Pcm { rate, samples }));
        }
    }
}

#[cfg(test)]
mod tests;
