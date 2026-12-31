//! What is sent to Uniproxy.

use jiff::Timestamp;

use crate::actions::Callback;
use crate::auth::Credentials;
use crate::identity::{FEATURES, Identity};
use crate::proto::client::{
    AliceRequest, Application, AsrOptions, AsrRecognize, DeviceState, Event, Experiment,
    Experiments, Input, RequestBody, RequestHeader, RequestOptions, SERVER_ACTION,
    SynchronizeState, TEXT_INPUT, TtsGenerate, User, VOICE_INPUT, event_frame,
};
use crate::proto::{EventHeader, json_struct, new_id};

const LANG: &str = "ru-RU";
const TOPIC: &str = "quasar-general";
const OPUS: &str = "audio/opus";
/// Without them the cloud answers in JSON only. As the stock client sends
/// them.
const EVENTS: [u32; 23] = [
    3, 5, 6, 7, 9, 13, 15, 17, 18, 20, 21, 23, 25, 27, 28, 30, 37, 38, 41, 49, 60, 62, 67,
];

/// What Alice is asked.
pub enum Query<'a> {
    Voice { spotter: Option<&'a str> },
    Text(&'a str),
    Action(&'a Callback),
}

/// The headers of the WebSocket's handshake.
pub fn handshake(id: &Identity, credentials: &Credentials) -> [(&'static str, String); 19] {
    let stock = &id.stock;
    [
        ("user-agent", "WebSocket++/0.8.2".into()),
        ("accept", "application/protobuf".into()),
        ("x-uprx-app-id", stock.app_id.clone()),
        ("x-uprx-app-type", String::new()),
        ("x-uprx-app-version", stock.app_version.clone()),
        ("x-uprx-auth-token", stock.api_key.clone()),
        ("x-uprx-oauth-token", credentials.token.clone()),
        ("x-uprx-device-id", id.device_id.clone()),
        ("x-uprx-device-manufacturer", stock.manufacturer.clone()),
        ("x-uprx-device-model", id.model.clone()),
        ("x-uprx-firmware", id.firmware.clone()),
        ("x-uprx-os-version", stock.os_version.clone()),
        ("x-uprx-platform", stock.os.clone()),
        ("x-uprx-retry-count", "0".into()),
        ("x-uprx-speechkit-version", "4.16.1".into()),
        ("x-uprx-connection-priority", "UserAction".into()),
        ("x-uprx-ssid", new_id()),
        ("x-uprx-uuid", id.uuid.clone()),
        ("x-uprx-uid", credentials.uid.to_string()),
    ]
}

/// The first message of a session.
pub fn hello(id: &Identity, credentials: &Credentials, tz: &str) -> Vec<u8> {
    let message_id = new_id();
    let hello = SynchronizeState {
        oauth_token: credentials.token.clone(),
        api_key: id.stock.api_key.clone(),
        application: Some(Application {
            // Empty here in the stock client's hello too.
            lang: String::new(),
            ..application(id, tz)
        }),
        supported_features: features(),
        experiments: Some(experiments(id)),
        supported_events: EVENTS.into(),
        users: vec![User {
            oauth_token: credentials.token.clone(),
            uid: credentials.uid.to_string(),
        }],
    };
    let header = EventHeader {
        rt_log_id: Some(message_id.clone()),
        message_id,
        ..EventHeader::default()
    };
    event_frame(header, Event::SynchronizeState(Box::new(hello)))
}

/// Alice's own request, with the speaker as it is now.
pub fn alice(
    id: &Identity,
    token: String,
    tz: &str,
    device: DeviceState,
    query: &Query<'_>,
    request_id: &str,
) -> Event {
    let voice_session = !matches!(query, Query::Action(_));
    let (enable_spotter_validation, spotter_phrase) = match query {
        Query::Voice {
            spotter: Some(phrase),
        } if !phrase.is_empty() => (true, (*phrase).to_owned()),
        _ => (false, String::new()),
    };
    let request = AliceRequest {
        header: Some(RequestHeader {
            request_id: request_id.to_owned(),
            sequence_number: 1,
        }),
        application: Some(application(id, tz)),
        request: Some(RequestBody {
            event: Some(input(query)),
            experiments: Some(experiments(id)),
            device_state: Some(device),
            options: Some(RequestOptions {
                oauth_token: token,
                supported_features: features(),
            }),
            voice_session,
        }),
        enable_spotter_validation,
        spotter_phrase,
        lang: LANG.into(),
        topic: TOPIC.into(),
        format: if voice_session {
            OPUS.into()
        } else {
            String::new()
        },
    };
    match query {
        Query::Voice { .. } => Event::VoiceInput(Box::new(request)),
        Query::Text(_) | Query::Action(_) => Event::TextInput(Box::new(request)),
    }
}

fn input(query: &Query<'_>) -> Input {
    match query {
        Query::Voice { .. } => Input {
            kind: VOICE_INPUT,
            ..Input::default()
        },
        Query::Text(text) => Input {
            kind: TEXT_INPUT,
            text: (*text).to_owned(),
            ..Input::default()
        },
        Query::Action(action) => Input {
            kind: SERVER_ACTION,
            name: action.name.clone(),
            payload: json_struct(action.payload.clone()),
            ..Input::default()
        },
    }
}

pub fn recognize() -> Event {
    Event::AsrRecognize(Box::new(AsrRecognize {
        lang: LANG.into(),
        topic: TOPIC.into(),
        format: OPUS.into(),
        options: Some(AsrOptions {
            partial_results: true,
        }),
    }))
}

pub fn synthesize(text: &str, voice: &str, speed: f64) -> Event {
    Event::TtsGenerate(Box::new(TtsGenerate {
        lang: LANG.into(),
        emotion: "neutral".into(),
        format: OPUS.into(),
        quality: "UltraHigh".into(),
        speed,
        text: text.to_owned(),
        voice: voice.to_owned(),
        volume: 1.0,
    }))
}

fn application(id: &Identity, tz: &str) -> Application {
    let now = Timestamp::now();
    Application {
        app_id: id.stock.app_id.clone(),
        app_version: id.stock.app_version.clone(),
        os_version: id.stock.os_version.clone(),
        platform: id.stock.os.clone(),
        uuid: id.uuid.clone(),
        device_id: id.device_id.clone(),
        lang: LANG.into(),
        // UTC, with the zone beside it: so the cloud takes it.
        client_time: now.strftime("%Y%m%dT%H%M%S").to_string(),
        timezone: tz.to_owned(),
        epoch: now.as_second().to_string(),
        device_model: id.model.clone(),
        device_manufacturer: id.stock.manufacturer.clone(),
        quasmodrom_group: "production".into(),
        quasmodrom_subgroup: "production".into(),
        firmware: id.firmware.clone(),
        wifi_model: "Amlogic".into(),
        client_type: 1,
    }
}

fn features() -> Vec<String> {
    FEATURES.map(str::to_owned).into()
}

fn experiments(id: &Identity) -> Experiments {
    let on = Experiment { value: "1".into() };
    Experiments {
        flags: id
            .stock
            .experiments
            .iter()
            .map(|name| (name.clone(), on.clone()))
            .collect(),
    }
}
