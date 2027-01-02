//! Connections of the folders: where they lead, and whether they work.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::Url;
use serde_json::{Map, Value, json};
use stationd_helpers::journal::log;
use stationd_helpers::lock;
use stationd_helpers::web::{Auth, Guarded};

use crate::home::Home;
use crate::manifest::{ConnectionKind, ConnectionSpec, HealthSpec};
use crate::mcp;
use crate::values::fill;

/// A dead host must not hold the other checks up for long.
const CHECK_TIMEOUT: Duration = Duration::from_secs(10);
/// A single failure is often a DNS hiccup.
const CHECK_AGAIN: Duration = Duration::from_secs(2);

/// Where a connection leads: a saved secret is only for this.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    kind: ConnectionKind,
    base: String,
    hosts: Vec<String>,
    /// The header that carries the secret.
    header: Option<String>,
}

impl Address {
    pub fn new(spec: &ConnectionSpec, settings: &Map<String, Value>) -> Result<Self, String> {
        let filled = fill(&spec.base_url, settings);
        let base = filled.into_iter().next().ok_or("не указан адрес")?;
        let own = Url::parse(&base).ok();
        let own = own.as_ref().and_then(Url::host_str);
        let own = own.ok_or_else(|| format!("{base:?} — не адрес"))?;
        let mut hosts = vec![own.to_owned()];
        for host in spec.hosts.iter().flat_map(|h| fill(h, settings)) {
            hosts.extend(hosts_of(&host));
        }
        hosts.sort();
        hosts.dedup();
        Ok(Self {
            kind: spec.kind,
            hosts,
            base,
            header: spec.auth.as_ref().map(|a| a.header.clone()),
        })
    }

    /// All that tells it from another one.
    pub fn parts(self) -> Vec<String> {
        let base = self.base.trim_end_matches('/').to_owned();
        [vec![base], self.hosts, self.header.into_iter().collect()].concat()
    }
}

/// A host as it is; of a URL its host with and without `www.`, as feeds like
/// to redirect between the two.
fn hosts_of(host: &str) -> Vec<String> {
    if !host.contains("://") {
        return vec![host.to_owned()];
    }
    let Some(host) = Url::parse(host)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
    else {
        return Vec::new();
    };
    let other = match host.strip_prefix("www.") {
        Some(bare) => bare.to_owned(),
        None => format!("www.{host}"),
    };
    vec![host, other]
}

/// All that makes a connection: with nothing of it changed, a reload keeps the
/// connection with its session and its health.
#[derive(PartialEq)]
struct Setup {
    address: Address,
    auth: Option<Auth>,
    headers: Vec<(String, String)>,
    allow_private: bool,
    timeout: Duration,
    health: Option<HealthSpec>,
    /// Domains voice may control, for Home Assistant.
    domains: Vec<String>,
}

impl Setup {
    fn new(
        address: Address,
        spec: &ConnectionSpec,
        settings: &Map<String, Value>,
        secret: Option<Result<String, String>>,
        domains: &[String],
    ) -> Result<Self, String> {
        let auth = match (&spec.auth, secret) {
            (Some(auth), Some(secret)) => Some(Auth {
                header: auth.header.clone(),
                scheme: auth.scheme.clone(),
                secret: secret?,
            }),
            _ => None,
        };
        let header = |(name, value): (&String, &String)| {
            Some((name.clone(), fill(value, settings).into_iter().next()?))
        };
        let is_home = spec.kind == ConnectionKind::HomeAssistant;
        Ok(Self {
            address,
            auth,
            headers: spec.headers.iter().filter_map(header).collect(),
            allow_private: spec.allow_private,
            timeout: Duration::from_secs(spec.timeout_s),
            health: spec.health.clone(),
            domains: if is_home {
                domains.to_vec()
            } else {
                Vec::new()
            },
        })
    }
}

pub enum Link {
    Http(Guarded),
    Home(Home),
    Mcp(mcp::Client),
}

/// Consecutive background check failures before an already-working connection
/// is marked down.
const MISSES_TO_DOWN: u8 = 2;

#[derive(Default)]
struct Health {
    checked: bool,
    misses: u8,
    down: Option<String>,
}

pub struct Connection {
    id: String,
    pub address: Option<Address>,
    setup: Option<Setup>,
    link: Result<Link, String>,
    /// Why it does not work, as last checked; unchecked counts as working.
    health: Mutex<Health>,
}

impl Connection {
    /// `secret` is the one the manifest asks for, or why there is none. `old` is
    /// this connection before the reload.
    pub fn open(
        id: &str,
        spec: &ConnectionSpec,
        settings: &Map<String, Value>,
        secret: Option<Result<String, String>>,
        domains: &[String],
        old: Option<&Arc<Self>>,
    ) -> Arc<Self> {
        let address = Address::new(spec, settings);
        let setup = address
            .clone()
            .and_then(|address| Setup::new(address, spec, settings, secret, domains));
        if let (Ok(setup), Some(old)) = (&setup, old)
            && old.setup.as_ref() == Some(setup)
        {
            return old.clone();
        }
        let link = setup
            .as_ref()
            .map_err(String::clone)
            .and_then(|s| link(id, s));
        Arc::new(Self {
            id: id.to_owned(),
            address: address.ok(),
            link,
            setup: setup.ok(),
            health: Mutex::default(),
        })
    }

    /// The way to it, or why it is not set up.
    pub fn link(&self) -> Result<&Link, String> {
        self.link.as_ref().map_err(String::clone)
    }

    /// Why it did not work when last checked.
    pub fn down(&self) -> Option<String> {
        lock(&self.health).down.clone()
    }

    /// Asks whether it works, once more after a failure. When `immediate` is
    /// false and the connection was already known to be up, a single failed
    /// round is tolerated before marking it down.
    pub async fn check(&self, immediate: bool) {
        let Ok(link) = &self.link else { return };
        let mut done = self.try_check(link).await;
        if done.is_err() {
            tokio::time::sleep(CHECK_AGAIN).await;
            done = self.try_check(link).await;
        }
        let mut health = lock(&self.health);
        match done {
            Ok(()) => {
                let was_down = health.down.take().is_some();
                health.checked = true;
                health.misses = 0;
                if was_down {
                    log(format_args!("connection {}: up", self.id));
                }
            }
            Err(why) => {
                health.misses = health.misses.saturating_add(1);
                let hold = !immediate
                    && health.checked
                    && health.down.is_none()
                    && health.misses < MISSES_TO_DOWN;
                health.checked = true;
                if hold {
                    return;
                }
                let before = health.down.replace(why.clone());
                if before.as_ref() != Some(&why) {
                    log(format_args!("connection {}: down: {why}", self.id));
                }
            }
        }
    }

    async fn try_check(&self, link: &Link) -> Result<(), String> {
        let checked = async {
            match link {
                Link::Http(api) => self.check_http(api).await,
                Link::Home(home) => home.check().await,
                Link::Mcp(client) => client.refresh().await,
            }
        };
        match tokio::time::timeout(CHECK_TIMEOUT, checked).await {
            Ok(done) => done.map_err(|e| format!("{e:#}")),
            Err(_) => Err("не отвечает".into()),
        }
    }

    async fn check_http(&self, api: &Guarded) -> anyhow::Result<()> {
        let Some(setup) = &self.setup else {
            return Ok(());
        };
        let (response, wanted) = match &setup.health {
            Some(health) => {
                let answer = api.open("GET", &health.path, &[], &setup.headers, None);
                (answer.await?, health.status)
            }
            // A request with a key every minute gets keys like Tavily's blocked.
            None => {
                let anonymous = guarded(setup, None).map_err(anyhow::Error::msg)?;
                (anonymous.open("HEAD", "", &[], &[], None).await?, None)
            }
        };
        let status = response.status();
        let fine = match (wanted, &setup.health) {
            // A limit on the check says nothing about the real requests.
            _ if status == 429 => true,
            (Some(wanted), _) => status == wanted,
            (None, Some(_)) => status.is_success(),
            (None, None) => !status.is_server_error(),
        };
        match status.as_u16() {
            _ if fine => Ok(()),
            401 | 403 => anyhow::bail!("ключ не подошёл (HTTP {})", status.as_u16()),
            status => anyhow::bail!("HTTP {status}"),
        }
    }

    /// Those of the manifest, for the requests of scripts.
    pub fn headers(&self) -> &[(String, String)] {
        self.setup.as_ref().map_or(&[], |s| &s.headers)
    }

    pub fn timeout(&self) -> Duration {
        self.setup.as_ref().map_or(CHECK_TIMEOUT, |s| s.timeout)
    }
}

fn guarded(s: &Setup, auth: Option<Auth>) -> Result<Guarded, String> {
    Guarded::new(
        &s.address.base,
        &s.address.hosts,
        auth,
        s.allow_private,
        s.timeout,
    )
    .map_err(|e| format!("{e:#}"))
}

fn link(id: &str, s: &Setup) -> Result<Link, String> {
    let api = guarded(s, s.auth.clone())?;
    Ok(match s.address.kind {
        ConnectionKind::Http => Link::Http(api),
        ConnectionKind::Mcp => Link::Mcp(mcp::Client::new(id, api, s.headers.clone())),
        ConnectionKind::HomeAssistant => {
            let token = s.auth.as_ref().map_or("", |a| &a.secret);
            Link::Home(Home::new(api, &s.address.base, token, s.domains.clone()))
        }
    })
}

/// The tools of an MCP connection, for the panel.
pub fn mcp_tools(link: &Link) -> Option<Vec<Value>> {
    let Link::Mcp(client) = link else { return None };
    let tools = client.tools();
    let tool = |t: &mcp::Tool| json!({"name": t.name, "about": t.description});
    Some(tools.iter().map(tool).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_come_from_the_fields() {
        let spec: ConnectionSpec = serde_json::from_value(json!({
            "base_url": "{feeds}", "hosts": ["{feeds}", "cdn.example"]
        }))
        .unwrap();
        let settings = json!({"feeds": ["https://a.ru/rss", "https://www.b.ru/x"]});
        let address = Address::new(&spec, settings.as_object().unwrap()).unwrap();
        assert_eq!(address.base, "https://a.ru/rss");
        assert_eq!(
            address.hosts,
            ["a.ru", "b.ru", "cdn.example", "www.a.ru", "www.b.ru"]
        );
        for empty in [json!({"feeds": []}), json!({"feeds": ["не адрес"]})] {
            assert!(Address::new(&spec, empty.as_object().unwrap()).is_err());
        }
    }

    #[tokio::test]
    async fn a_single_background_hiccup_does_not_flap_an_up_connection() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use wiremock::matchers::method;
        use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

        struct Sequence(AtomicUsize);
        impl Respond for Sequence {
            fn respond(&self, _: &Request) -> ResponseTemplate {
                // 0: initial check OK; 1-2: first background failure + retry;
                // 3-4: second background failure + retry; 5: recovery.
                match self.0.fetch_add(1, Ordering::Relaxed) {
                    0 | 5 => ResponseTemplate::new(200),
                    _ => ResponseTemplate::new(503),
                }
            }
        }

        let server = MockServer::start().await;
        Mock::given(method("HEAD"))
            .respond_with(Sequence(AtomicUsize::new(0)))
            .mount(&server)
            .await;
        let spec: ConnectionSpec = serde_json::from_value(json!({
            "base_url": server.uri(),
            "allow_private": true
        }))
        .unwrap();
        let conn = Connection::open("open_meteo", &spec, &Map::new(), None, &[], None);
        conn.check(false).await;
        assert_eq!(conn.down(), None);
        conn.check(false).await;
        assert_eq!(conn.down(), None, "one transient failure is tolerated");
        conn.check(false).await;
        assert_eq!(conn.down().as_deref(), Some("HTTP 503"));
        conn.check(false).await;
        assert_eq!(conn.down(), None);
    }
}
