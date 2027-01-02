//! One connection to Uniproxy. An actor owns the socket and hands what comes
//! to the request it answers.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use futures_util::{SinkExt, StreamExt};
use stationd_core::ProviderError;
use stationd_helpers::journal::log;
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue};
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::auth::{Credentials, Refused};
use crate::identity::{Identity, Net};
use crate::proto::client::{self, Ack, RequestRef};
use crate::proto::directive::Directive;
use crate::proto::server::{Event, ServerEvent, ServerMessage, server_message};
use crate::proto::{EventHeader, Frame, audio, decode, new_id};
use crate::request;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
/// A link that brings nothing, not even the pong, between two pings is dead.
const PING_EVERY: Duration = Duration::from_secs(30);

/// What comes for one request.
#[derive(Debug)]
pub enum Msg {
    Event(Event),
    Audio(Vec<u8>),
    /// The speech is over.
    Closed,
}

enum Out {
    Frame(Vec<u8>),
    /// From here on, answers to these ids go to this channel.
    Expect([String; 2], mpsc::UnboundedSender<Msg>),
}

#[derive(Clone)]
pub struct Session {
    out: mpsc::UnboundedSender<Out>,
    streams: Arc<AtomicU32>,
}

impl Session {
    /// The receiver gets the directives the cloud sends on its own, and ends
    /// with the link.
    pub async fn connect(
        net: &Net,
        identity: &Identity,
        credentials: &Credentials,
        tz: &str,
    ) -> Result<(Self, mpsc::UnboundedReceiver<Vec<Directive>>)> {
        let mut socket = tokio::time::timeout(CONNECT_TIMEOUT, open(net, identity, credentials))
            .await
            .context("connect: timeout")??;
        let hello = request::hello(identity, credentials, tz);
        tokio::time::timeout(HELLO_TIMEOUT, greet(&mut socket, hello))
            .await
            .context("hello: timeout")??;
        let (out, sent) = mpsc::unbounded_channel();
        let (push, pushes) = mpsc::unbounded_channel();
        let link = Link {
            socket,
            sent,
            push,
            requests: HashMap::new(),
            speech: HashMap::new(),
        };
        tokio::spawn(link.run());
        let session = Self {
            out,
            // Streams of the client have odd numbers.
            streams: Arc::new(AtomicU32::new(1)),
        };
        Ok((session, pushes))
    }

    /// Opens a request, with a stream of its own if sound goes up in it.
    pub fn request(&self, sounds: bool, event: impl FnOnce(&str) -> client::Event) -> Request {
        let stream = sounds.then(|| self.streams.fetch_add(2, Ordering::Relaxed));
        let (id, request_id) = (new_id(), new_id());
        let (tx, answers) = mpsc::unbounded_channel();
        let ids = [id.clone(), request_id.clone()];
        let _ = self.out.send(Out::Expect(ids, tx));
        let header = EventHeader {
            message_id: id.clone(),
            stream_id: stream.map(Into::into),
            rt_log_id: Some(request_id.clone()),
            ..EventHeader::default()
        };
        let request = Request {
            id,
            stream,
            answers,
            out: self.out.clone(),
            answered: false,
        };
        request.send(client::event_frame(header, event(&request_id)));
        request
    }
}

/// A question under way. Dropped before its answer, it is taken back.
pub struct Request {
    pub id: String,
    stream: Option<u32>,
    answers: mpsc::UnboundedReceiver<Msg>,
    out: mpsc::UnboundedSender<Out>,
    answered: bool,
}

impl Request {
    /// The next message, if it comes in time. An answer or the end of a
    /// speech settles the request.
    pub async fn next(&mut self, by: Instant) -> Result<Msg, ProviderError> {
        let msg = tokio::time::timeout_at(by, self.answers.recv())
            .await
            .map_err(|_| ProviderError::Timeout)?
            .ok_or_else(|| ProviderError::Transport("alice: the link was lost".into()))?;
        match &msg {
            Msg::Event(Event::Exception(exception)) => {
                self.answered = true;
                let why = exception.error.clone().unwrap_or_default().message;
                return Err(ProviderError::BadResponse(format!("alice: {why}")));
            }
            Msg::Event(Event::AliceResponse(_)) | Msg::Closed => self.answered = true,
            _ => {}
        }
        Ok(msg)
    }

    /// Lets the request be, answered or not.
    pub fn settle(&mut self) {
        self.answered = true;
    }

    /// Sends a piece of the phrase.
    pub fn sound(&self, ogg: &[u8]) {
        if let Some(stream) = self.stream.filter(|_| !ogg.is_empty()) {
            self.send(audio(stream, ogg));
        }
    }

    pub fn spotter_end(&self) {
        if let Some(stream) = self.stream {
            self.send(client::spotter_end(stream));
        }
    }

    pub fn end_sound(&self) {
        if let Some(stream) = self.stream {
            self.send(client::close(stream));
        }
    }

    /// Uniproxy starts on a typed question only after this.
    pub fn go_on(&self) {
        self.send(client::event(client::Event::Continue(self.reference())));
    }

    fn reference(&self) -> RequestRef {
        RequestRef {
            request_message_id: self.id.clone(),
        }
    }

    /// The link is lost if nobody takes it, and [`Self::next`] tells so.
    pub fn send(&self, frame: Vec<u8>) {
        let _ = self.out.send(Out::Frame(frame));
    }

    pub fn stream(&self) -> u32 {
        self.stream.unwrap_or_default()
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        if !self.answered {
            self.send(client::event(client::Event::Cancel(self.reference())));
        }
    }
}

async fn open(net: &Net, identity: &Identity, credentials: &Credentials) -> Result<Socket> {
    let mut request = net.uniproxy.as_ref().into_client_request()?;
    for (name, value) in request::handshake(identity, credentials) {
        // A header of a wrong value is as good as none.
        if let Ok(value) = HeaderValue::from_str(&value) {
            request
                .headers_mut()
                .insert(HeaderName::from_static(name), value);
        }
    }
    let tcp = net.dial().await?;
    let (socket, _) = tokio_tungstenite::client_async_tls(request, tcp)
        .await
        .map_err(|err| match err {
            WsError::Http(r) if matches!(r.status().as_u16(), 401 | 403) => {
                Refused(format!("Uniproxy HTTP {}", r.status())).into()
            }
            err => anyhow::Error::from(err),
        })?;
    Ok(socket)
}

/// Uniproxy answers a bad token with a text or by closing.
async fn greet(socket: &mut Socket, hello: Vec<u8>) -> Result<()> {
    socket.send(Message::binary(hello)).await?;
    while let Some(message) = socket.next().await {
        let event = match message? {
            Message::Binary(frame) => event_of(&frame),
            Message::Text(text) => return Err(Refused(format!("hello: {text}")).into()),
            Message::Close(why) => return Err(Refused(format!("hello: closed, {why:?}")).into()),
            _ => None,
        };
        match event {
            Some((_, Event::SynchronizeStateResponse(_))) => return Ok(()),
            Some((_, Event::InvalidAuth(_))) => return Err(Refused("hello".into()).into()),
            Some((_, Event::Exception(e))) => {
                bail!("hello: {}", e.error.unwrap_or_default().message)
            }
            _ => {}
        }
    }
    bail!("hello: the link was lost")
}

fn event_of(frame: &[u8]) -> Option<(EventHeader, Event)> {
    match decode::<ServerMessage>(frame)? {
        Frame::Message(ServerMessage {
            message: Some(server_message::Message::Event(event)),
        }) => unpack(event),
        _ => None,
    }
}

fn unpack(event: ServerEvent) -> Option<(EventHeader, Event)> {
    Some((event.header.unwrap_or_default(), event.event?))
}

struct Link {
    socket: Socket,
    sent: mpsc::UnboundedReceiver<Out>,
    push: mpsc::UnboundedSender<Vec<Directive>>,
    /// By message id and by request id.
    requests: HashMap<String, mpsc::UnboundedSender<Msg>>,
    speech: HashMap<i64, mpsc::UnboundedSender<Msg>>,
}

impl Link {
    async fn run(mut self) {
        let Err(why) = self.serve().await else {
            let _ = self.socket.close(None).await;
            return;
        };
        log(format_args!("alice: disconnected: {why:#}"));
    }

    /// Ends well when nobody needs the session.
    async fn serve(&mut self) -> Result<()> {
        let mut ping = tokio::time::interval(PING_EVERY);
        ping.tick().await;
        let mut heard = true;
        loop {
            tokio::select! {
                out = self.sent.recv() => match out {
                    None => return Ok(()),
                    Some(Out::Frame(frame)) => self.send(Message::binary(frame)).await?,
                    Some(Out::Expect(ids, tx)) => {
                        self.requests.extend(ids.map(|id| (id, tx.clone())));
                    }
                },
                message = self.socket.next() => {
                    heard = true;
                    match message.context("eof")?? {
                        Message::Binary(frame) => self.route(&frame).await?,
                        Message::Ping(payload) => self.send(Message::Pong(payload)).await?,
                        Message::Close(why) => bail!("closed by the server: {why:?}"),
                        _ => {}
                    }
                }
                _ = ping.tick() => {
                    if !std::mem::take(&mut heard) {
                        bail!("no pong");
                    }
                    self.requests.retain(|_, tx| !tx.is_closed());
                    self.speech.retain(|_, tx| !tx.is_closed());
                    self.send(Message::Ping(Vec::new().into())).await?;
                }
            }
        }
    }

    async fn route(&mut self, frame: &[u8]) -> Result<()> {
        match decode::<ServerMessage>(frame) {
            Some(Frame::Audio(stream, ogg)) => {
                if let Some(tx) = self.speech.get(&stream) {
                    let _ = tx.send(Msg::Audio(ogg));
                }
            }
            Some(Frame::Message(ServerMessage {
                message: Some(message),
            })) => match message {
                server_message::Message::StreamControl(end) => {
                    if let Some(tx) = self.speech.remove(&end.stream_id) {
                        let _ = tx.send(Msg::Closed);
                    }
                }
                server_message::Message::Event(event) => {
                    if let Some((header, event)) = unpack(event) {
                        self.hand_out(header, event).await?;
                    }
                }
            },
            _ => {}
        }
        Ok(())
    }

    async fn hand_out(&mut self, header: EventHeader, event: Event) -> Result<()> {
        let to = match &event {
            Event::Push(push) => {
                let _ = self.push.send(push.directives.clone());
                let ack = Ack {
                    received: Some(EventHeader {
                        message_id: header.message_id,
                        ..EventHeader::default()
                    }),
                };
                let ack = client::event(client::Event::Ack(ack));
                return self.send(Message::binary(ack)).await;
            }
            // It comes later than the answer, by the request's own id.
            Event::Deferred(deferred) => &deferred.request_id,
            _ => &header.ref_message_id,
        };
        let Some(tx) = self.requests.get(to) else {
            return Ok(());
        };
        if let (Event::TtsSpeak(_), Some(stream)) = (&event, header.stream_id) {
            self.speech.insert(stream, tx.clone());
        }
        let _ = tx.send(Msg::Event(event));
        Ok(())
    }

    async fn send(&mut self, message: Message) -> Result<()> {
        tokio::time::timeout(SEND_TIMEOUT, self.socket.send(message))
            .await
            .context("send: timeout")??;
        Ok(())
    }
}
