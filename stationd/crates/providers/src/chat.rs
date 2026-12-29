//! A conversation with a model over any of the three APIs.

use std::collections::HashMap;
use std::time::Duration;

use reqwest::{Method, RequestBuilder, Response};
use serde_json::{Map, Value, json};
use stationd_core::ProviderError;
use stationd_helpers::fs::revision;
use stationd_helpers::http::Deadlines;

use crate::api::{ANSWER_LIMIT, Api, MAX_JSON, bad, content_type, read_json, reported_error, send};
use crate::{
    Account, ChatMessage, Completion, FunctionCall, ModelRoute, Proto, Role, ToolCall, Usage, Wire,
};

mod completions;
mod messages;
mod responses;

/// CommandCode refuses a chat without it: one value for a conversation.
const SESSION_HEADER: &str = "CommandCode-Session-Id";
/// Bounds a runaway answer, and leaves room for thinking that cannot be
/// turned off. `extra` of a route may change it.
const MAX_TOKENS: u32 = 4_096;
/// What `extra` of a route may not change.
const OURS: [&str; 4] = ["model", "stream", "messages", "input"];
/// The most calls an answer may ask for, so that a broken index makes no huge
/// list.
const MAX_TOOL_CALLS: usize = 16;

/// What a line of a stream says.
#[derive(Debug, PartialEq)]
enum Event {
    Text(String),
    /// A piece of a call: the first brings its id and name, the later ones more
    /// of its arguments.
    Call {
        index: Option<u64>,
        id: String,
        name: String,
        arguments: String,
    },
    Usage(Usage),
    /// The limit of tokens stopped the model.
    Cut,
    Done,
}

/// Asks for the next turn after `messages`. `patience` bounds the wait for the
/// first text and every pause after it.
pub(crate) async fn ask(
    api: &Api,
    route: &ModelRoute,
    messages: &[ChatMessage],
    tools: &[Value],
    patience: Duration,
    on_text: &mut (dyn FnMut(&str) + Send),
) -> Result<Completion, ProviderError> {
    let wire = match (route.wire, api.preset.proto) {
        (Some(wire), _) | (None, Proto::Http(wire)) => wire,
        _ => Wire::Chat,
    };
    let path = match wire {
        Wire::Chat => "chat/completions",
        Wire::Responses => "responses",
        Wire::Messages => "messages",
    };
    let mut request = api
        .request(Method::POST, path)
        .json(&body(api, wire, route, messages, tools));
    if api.preset.account == Some(Account::CommandCode) {
        request = request.header(SESSION_HEADER, session(messages));
    }
    let limits = Deadlines::new(patience, ANSWER_LIMIT);
    let first = async {
        let mut stream = Stream::open(request, wire).await?;
        let events = stream.next().await?;
        Ok::<_, ProviderError>((stream, events))
    };
    let (mut stream, mut events) = limits.wait(first).await??;
    let mut turn = Completion::default();
    while !events.is_empty() {
        for event in events {
            if event == Event::Done {
                return finished(turn);
            }
            take(&mut turn, event, on_text);
        }
        events = limits.wait(stream.next()).await??;
    }
    finished(turn)
}

fn body(
    api: &Api,
    wire: Wire,
    route: &ModelRoute,
    messages: &[ChatMessage],
    tools: &[Value],
) -> Value {
    let messages = renumbered(messages);
    let mut body = match wire {
        Wire::Chat => completions::body(api.preset, &messages, tools),
        Wire::Responses => responses::body(&messages, tools),
        Wire::Messages => messages::body(&messages, tools),
    };
    let extra = route.extra.iter();
    let extra = extra.filter(|(name, _)| !OURS.contains(&name.as_str()));
    body.extend(extra.map(|(name, value)| (name.clone(), value.clone())));
    body.insert("model".into(), json!(route.model));
    body.insert("stream".into(), json!(true));
    Value::Object(body)
}

/// Adds the tools, if there are any, in the shape an API wants.
fn with_tools(body: Value, tools: &[Value], shape: impl Fn(&Value) -> Value) -> Map<String, Value> {
    let Value::Object(mut body) = body else {
        unreachable!("a request is an object");
    };
    if !tools.is_empty() {
        body.insert("tools".into(), tools.iter().map(shape).collect());
    }
    body
}

/// The same for every turn of a conversation: made of its first phrase.
fn session(messages: &[ChatMessage]) -> String {
    let first = messages.iter().find(|m| m.role == Role::User);
    revision(first.map_or("", |m| &m.content).as_bytes())
}

/// The calls under ids of ours. The models of one conversation repeat each
/// other's, which Anthropic refuses; Mistral takes only nine letters and
/// digits.
fn renumbered(messages: &[ChatMessage]) -> Vec<ChatMessage> {
    let mut ids: HashMap<&str, String> = HashMap::new();
    let mut calls = 0;
    let mut out = messages.to_vec();
    for (from, to) in messages.iter().zip(&mut out) {
        if let Some(id) = &from.tool_call_id
            && let Some(new) = ids.get(id.as_str())
        {
            to.tool_call_id = Some(new.clone());
        }
        for (from, to) in from.tool_calls.iter().zip(&mut to.tool_calls) {
            to.id = format!("call{calls:05}");
            calls += 1;
            ids.insert(&from.id, to.id.clone());
        }
    }
    out
}

fn take(turn: &mut Completion, event: Event, on_text: &mut (dyn FnMut(&str) + Send)) {
    match event {
        Event::Text(piece) => {
            turn.text.push_str(&piece);
            on_text(&piece);
        }
        Event::Call {
            index,
            id,
            name,
            arguments,
        } => merge_call(&mut turn.tool_calls, index, id, &name, &arguments),
        Event::Usage(u) => {
            let before = turn.usage.unwrap_or_default();
            // Anthropic may tell the prompt at the start and the rest at the end.
            turn.usage = Some(Usage {
                prompt: u.prompt.max(before.prompt),
                completion: u.completion,
                cached: u.cached.or(before.cached),
            });
        }
        Event::Cut => turn.cut = true,
        Event::Done => {}
    }
}

fn merge_call(
    calls: &mut Vec<ToolCall>,
    index: Option<u64>,
    id: String,
    name: &str,
    arguments: &str,
) {
    let index = match index {
        // Gemini has sent parallel calls whole, all of them under index 0.
        Some(i) if starts_another(calls, i, &id, name) => calls.len(),
        Some(i) => usize::try_from(i).unwrap_or(usize::MAX),
        // Some providers leave the index out: a new id then starts a new call.
        None => calls
            .iter()
            .position(|c| c.id == id)
            .or_else(|| (id.is_empty() && !calls.is_empty()).then(|| calls.len() - 1))
            .unwrap_or(calls.len()),
    };
    if index >= MAX_TOOL_CALLS {
        return;
    }
    if index >= calls.len() {
        calls.resize_with(index + 1, || ToolCall {
            kind: "function".into(),
            ..ToolCall::default()
        });
    }
    let call = &mut calls[index];
    if !id.is_empty() {
        call.id = id;
    }
    // Some providers repeat the whole name in every piece.
    if call.function.name != name {
        call.function.name.push_str(name);
    }
    call.function.arguments.push_str(arguments);
}

/// Whether a call at `index` is there and whole already, and this is not it.
fn starts_another(calls: &[ToolCall], index: u64, id: &str, name: &str) -> bool {
    let there = usize::try_from(index).ok().and_then(|i| calls.get(i));
    there.is_some_and(|call| {
        let other = !id.is_empty() && !name.is_empty() && !call.id.is_empty() && call.id != id;
        other && serde_json::from_str::<Value>(&call.function.arguments).is_ok()
    })
}

fn finished(mut turn: Completion) -> Result<Completion, ProviderError> {
    // Half-written arguments come from the limit of tokens, and some providers
    // leave an unfinished call behind before they repeat it whole.
    turn.tool_calls.retain(|c| {
        let FunctionCall { name, arguments } = &c.function;
        let arguments = arguments.trim();
        let whole = arguments.is_empty() || serde_json::from_str::<Value>(arguments).is_ok();
        !name.is_empty() && whole
    });
    turn.text = turn.text.trim().to_owned();
    if turn.text.is_empty() && turn.tool_calls.is_empty() {
        return Err(bad(match turn.cut {
            true => "cut off by the limit of tokens",
            false => "empty completion",
        }));
    }
    Ok(turn)
}

struct Stream {
    response: Response,
    wire: Wire,
    unread: Vec<u8>,
    ended: bool,
}

impl Stream {
    async fn open(request: RequestBuilder, wire: Wire) -> Result<Self, ProviderError> {
        let response = send(request).await?;
        if !content_type(&response).starts_with("text/event-stream") {
            // As a rule an error with the code 200.
            read_json(response).await?;
            return Err(bad("the answer is not a stream"));
        }
        Ok(Self {
            response,
            wire,
            unread: Vec::new(),
            ended: false,
        })
    }

    /// The events of the next line that says something; none, the end.
    async fn next(&mut self) -> Result<Vec<Event>, ProviderError> {
        loop {
            while let Some(end) = self.unread.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.unread.drain(..=end).collect();
                let events = events(self.wire, &line)?;
                if !events.is_empty() {
                    return Ok(events);
                }
            }
            if self.ended {
                return Ok(Vec::new());
            }
            if self.unread.len() > MAX_JSON {
                return Err(bad("a line of the stream is too long"));
            }
            match self.response.chunk().await? {
                Some(chunk) => self.unread.extend_from_slice(&chunk),
                None => {
                    self.ended = true;
                    self.unread.push(b'\n');
                }
            }
        }
    }
}

/// Reads one line of a stream of server-sent events.
fn events(wire: Wire, line: &[u8]) -> Result<Vec<Event>, ProviderError> {
    let Some(data) = line.trim_ascii().strip_prefix(b"data:") else {
        return Ok(Vec::new());
    };
    match data.trim_ascii() {
        b"" => return Ok(Vec::new()),
        b"[DONE]" => return Ok(vec![Event::Done]),
        _ => {}
    }
    let event: Value = serde_json::from_slice(data).map_err(|e| bad(format!("stream: {e}")))?;
    if let Some(err) = reported_error(&event) {
        return Err(err);
    }
    match wire {
        Wire::Chat => Ok(completions::events(&event)),
        Wire::Responses => responses::events(&event),
        Wire::Messages => Ok(messages::events(&event)),
    }
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

#[cfg(test)]
mod tests;
