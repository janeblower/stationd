//! Requests with a secret, sent only to the hosts they were meant for.

use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use reqwest::{Client, Method, Response, StatusCode, Url, header};
use serde_json::Value;

use crate::http::{USER_AGENT, head};

const MAX_REDIRECTS: usize = 5;
/// Shown in place of a secret.
pub const HIDDEN: &str = "•••";
const METHODS: [&str; 6] = ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"];

/// The header that carries a secret.
#[derive(Clone, PartialEq, Eq)]
pub struct Auth {
    /// `Authorization` most of the time.
    pub header: String,
    /// Put before the secret, as in `Bearer <secret>`.
    pub scheme: Option<String>,
    pub secret: String,
}

impl fmt::Debug for Auth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Auth({}: <redacted>)", self.header)
    }
}

/// A web API with its secret, reached only on the hosts allowed for it.
#[derive(Debug, Clone)]
pub struct Guarded {
    base: Url,
    hosts: Vec<String>,
    auth: Option<Auth>,
    allow_private: bool,
    timeout: Duration,
}

impl Guarded {
    /// Without `hosts` only the host of `base` is allowed. `allow_private`
    /// lets requests reach loopback, private and link-local addresses, such as
    /// a home server; off, a public API cannot be pointed at the home network.
    pub fn new(
        base: &str,
        hosts: &[String],
        auth: Option<Auth>,
        allow_private: bool,
        timeout: Duration,
    ) -> Result<Self> {
        let base = Url::parse(base).with_context(|| format!("{base:?} is not a URL"))?;
        let own = base.host_str().context("the URL has no host")?;
        let hosts = match hosts {
            [] => vec![own.to_owned()],
            hosts => hosts.to_vec(),
        };
        Ok(Self {
            base,
            hosts,
            auth,
            allow_private,
            timeout,
        })
    }

    /// Asks and reads at most `max` bytes of the answer: its status, and JSON
    /// when it parses, else a string. The secret is hidden in it, as a server
    /// may echo the request.
    pub async fn call(
        &self,
        method: &str,
        path: &str,
        query: &[(String, String)],
        headers: &[(String, String)],
        body: Option<Value>,
        max: usize,
    ) -> Result<(u16, Value)> {
        let response = self.open(method, path, query, headers, body).await?;
        let status = response.status().as_u16();
        let (bytes, cut) = head(response, max)
            .await
            .map_err(reqwest::Error::without_url)?;
        let text = self.hide(&String::from_utf8_lossy(&bytes));
        let value = match serde_json::from_str(&text) {
            Ok(value) if !cut => value,
            _ => Value::String(text),
        };
        Ok((status, value))
    }

    /// Asks, following redirects only within the allowed hosts, and returns
    /// the answer unread, whatever its status. `path` is under the base URL,
    /// or a whole URL of an allowed host.
    pub async fn open(
        &self,
        method: &str,
        path: &str,
        query: &[(String, String)],
        headers: &[(String, String)],
        mut body: Option<Value>,
    ) -> Result<Response> {
        let mut method = method.to_ascii_uppercase();
        if !METHODS.contains(&method.as_str()) {
            bail!("method must be one of {}", METHODS.join(", "));
        }
        if body.is_some() && method == "GET" {
            bail!("a GET request has no body");
        }
        let mut url = self.url(path)?;
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        self.check(&url)?;
        for _ in 0..=MAX_REDIRECTS {
            let response = self.send(&method, &url, headers, body.as_ref()).await?;
            let status = response.status();
            let next = response
                .headers()
                .get(header::LOCATION)
                .filter(|_| status.is_redirection());
            let Some(next) = next else {
                return Ok(response);
            };
            let next = url.join(next.to_str()?)?;
            self.check(&next).context("redirect refused")?;
            url = next;
            let to_get = status == StatusCode::SEE_OTHER
                || (method == "POST"
                    && matches!(status, StatusCode::MOVED_PERMANENTLY | StatusCode::FOUND));
            if to_get {
                method = "GET".into();
                body = None;
            }
        }
        bail!("more than {MAX_REDIRECTS} redirects")
    }

    /// `text` with every copy of the secret hidden: for what is read from an
    /// answer of [`Guarded::open`].
    pub fn hide(&self, text: &str) -> String {
        match &self.auth {
            Some(auth) if !auth.secret.is_empty() => text.replace(&auth.secret, HIDDEN),
            _ => text.to_owned(),
        }
    }

    fn url(&self, path: &str) -> Result<Url> {
        if path.starts_with("https://") || path.starts_with("http://") {
            return Ok(Url::parse(path)?);
        }
        if !path.is_empty() && !path.starts_with('/') {
            bail!("path must start with / or be a full URL on an allowed host");
        }
        let base = self.base.as_str();
        Ok(Url::parse(&match path {
            "" => base.to_owned(),
            path => format!("{}{path}", base.trim_end_matches('/')),
        })?)
    }

    /// Refuses `url` unless it is http(s) on an allowed host and, for an
    /// address literal, outside private networks when those are not allowed.
    /// Named hosts are checked again when they are resolved.
    fn check(&self, url: &Url) -> Result<()> {
        if !matches!(url.scheme(), "http" | "https") {
            bail!("{} is not http(s)", url.scheme());
        }
        let host = url.host_str().context("the URL has no host")?;
        if !self.hosts.iter().any(|h| h == host) {
            bail!("host {host} is not allowed for this connection");
        }
        let literal = host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<IpAddr>()
            .ok();
        if !self.allow_private && literal.is_some_and(private) {
            bail!("{host} is in a private network; the connection does not allow that");
        }
        Ok(())
    }

    async fn send(
        &self,
        method: &str,
        url: &Url,
        headers: &[(String, String)],
        body: Option<&Value>,
    ) -> Result<Response> {
        let method = Method::from_bytes(method.as_bytes())?;
        let mut request = client(self.allow_private)?
            .request(method, url.clone())
            .timeout(self.timeout);
        for (name, value) in headers {
            request = request.header(name, value);
        }
        if let Some(auth) = &self.auth {
            let value = match &auth.scheme {
                Some(scheme) => format!("{scheme} {}", auth.secret),
                None => auth.secret.clone(),
            };
            let mut value = header::HeaderValue::from_str(&value)
                .map_err(|_| anyhow!("the secret is not a valid header value"))?;
            value.set_sensitive(true);
            request = request.header(&auth.header, value);
        }
        if let Some(body) = body {
            request = request.json(body);
        }
        Ok(request.send().await.map_err(reqwest::Error::without_url)?)
    }
}

/// Loopback, private, link-local, carrier-grade NAT, multicast and
/// unspecified addresses: none of them belongs to a public API.
pub fn private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || a == 0
                || (a == 100 && (b & 0xc0) == 64)
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            // IPv4-compatible and NAT64 addresses reach the IPv4 address inside.
            let nat64 = (s[..6] == [0x64, 0xff9b, 0, 0, 0, 0])
                .then(|| std::net::Ipv4Addr::from(u32::from(s[6]) << 16 | u32::from(s[7])));
            v6.to_ipv4()
                .or(nat64)
                .is_some_and(|v4| private(IpAddr::V4(v4)))
                || v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (s[0] & 0xfe00) == 0xfc00
                || (s[0] & 0xffc0) == 0xfe80
        }
    }
}

/// Resolves names and, unless private networks are allowed, refuses any
/// that point into one; checking here, not before the request, leaves no
/// window for the name to change its address.
struct Resolver {
    allow_private: bool,
}

impl reqwest::dns::Resolve for Resolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let allow_private = self.allow_private;
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addrs: Vec<SocketAddr> =
                tokio::net::lookup_host((host.as_str(), 0)).await?.collect();
            if !allow_private && let Some(a) = addrs.iter().find(|a| private(a.ip())) {
                return Err(format!("{host} is in a private network ({})", a.ip()).into());
            }
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// One client per private-network setting. Redirects are followed by hand
/// and a proxy from the environment would hide the real address, so both
/// are off; pooled connections are not kept, as tool calls are rare.
fn client(allow_private: bool) -> anyhow::Result<&'static Client> {
    static CLIENTS: [OnceLock<Result<Client, String>>; 2] = [OnceLock::new(), OnceLock::new()];
    CLIENTS[usize::from(allow_private)]
        .get_or_init(|| {
            Client::builder()
                .user_agent(USER_AGENT)
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .pool_max_idle_per_host(0)
                .dns_resolver(Arc::new(Resolver { allow_private }))
                .build()
                .map_err(|e| e.to_string())
        })
        .as_ref()
        .map_err(|e| anyhow!("http client: {e}"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    fn guarded(server: &MockServer, allow_private: bool) -> Guarded {
        let auth = Auth {
            header: "Authorization".into(),
            scheme: Some("Bearer".into()),
            secret: "s3cret".into(),
        };
        let limit = Duration::from_secs(5);
        Guarded::new(&server.uri(), &[], Some(auth), allow_private, limit).unwrap()
    }

    #[tokio::test]
    async fn the_secret_goes_out_and_never_comes_back() {
        let server = MockServer::start().await;
        Mock::given(path("/echo"))
            .and(header("authorization", "Bearer s3cret"))
            .and(query_param("q", "чай"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"you": "Bearer s3cret"})))
            .mount(&server)
            .await;
        let api = guarded(&server, true);
        assert!(!format!("{api:?}").contains("s3cret"));
        let query = [("q".to_owned(), "чай".to_owned())];
        let (status, body) = api
            .call("get", "/echo", &query, &[], None, 1_000)
            .await
            .unwrap();
        assert_eq!((status, body), (200, json!({"you": "Bearer •••"})));
        let (_, cut) = api
            .call("GET", "/echo", &query, &[], None, 5)
            .await
            .unwrap();
        assert_eq!(cut, json!("{\"you"));
    }

    #[tokio::test]
    async fn redirects_and_private_addresses_are_checked() {
        let server = MockServer::start().await;
        let to = |at: &str| ResponseTemplate::new(302).insert_header("location", at);
        for (at, answer) in [
            ("/away", to("http://example.com/")),
            ("/here", to("/there")),
            ("/there", ResponseTemplate::new(200).set_body_string("ok")),
        ] {
            Mock::given(path(at))
                .respond_with(answer)
                .mount(&server)
                .await;
        }
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        let api = guarded(&server, true);
        let get = |at| api.call("GET", at, &[], &[], None, 100);
        assert_eq!(get("/here").await.unwrap(), (200, json!("ok")));
        assert!(get("/away").await.is_err());
        assert!(get("http://example.com/").await.is_err());
        assert!(get("there").await.is_err());
        let closed = guarded(&server, false);
        assert!(
            closed
                .call("GET", "/there", &[], &[], None, 100)
                .await
                .is_err()
        );
    }
}
