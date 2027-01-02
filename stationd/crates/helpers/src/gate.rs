//! The only way to Yandex: its networks are closed to everything else, and an
//! address is opened just before the first connection to it.

use std::collections::HashSet;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::process::Stdio;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::{Client, ClientBuilder};
use tokio::net::TcpStream;

use crate::journal::log;
use crate::{child, http, lock};

/// The group the firewall lets out to opened addresses.
pub const GID: u32 = 6001;
/// Where Alice lives, all on port 443.
pub const HOSTS: [&str; 3] = [
    "oauth.yandex.ru",
    "quasar.yandex.net",
    "uniproxy.alice.yandex.net",
];

const CHAIN: &str = "stationd_alice";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// The panel asks for [`Gate::on`] all the time.
const ON_KEPT: Duration = Duration::from_secs(60);

/// The rules `service` loads at boot.
const RULES: &str = include_str!("../../../deploy/block.v4");

/// Whether the firewall keeps `ip` from everything but the gate.
pub fn closed(ip: IpAddr) -> bool {
    static NETS: LazyLock<Vec<(u32, u32)>> = LazyLock::new(|| {
        let nets = RULES.lines().filter_map(|rule| {
            let net = rule.strip_prefix("-A netblock -d ")?;
            let (base, bits) = net.split_once(' ')?.0.split_once('/')?;
            let base: Ipv4Addr = base.parse().ok()?;
            let host_bits = 32 - bits.parse::<u32>().ok()?;
            Some((u32::from(base) >> host_bits, host_bits))
        });
        nets.collect()
    });
    match ip {
        IpAddr::V4(ip) => NETS.iter().any(|(net, bits)| u32::from(ip) >> bits == *net),
        // 2a02:6b8::/29, which `service` closes.
        IpAddr::V6(ip) => ip.segments()[0] == 0x2a02 && ip.segments()[1] & 0xfff8 == 0x06b8,
    }
}

/// Runs `iptables` with these arguments; whether it succeeded.
type Iptables = Arc<dyn Fn(&[&str]) -> bool + Send + Sync>;

#[derive(Clone)]
pub struct Gate {
    http: Client,
    media: Client,
    names: Names,
    seen_on: Arc<Mutex<Option<(Instant, bool)>>>,
}

impl Default for Gate {
    fn default() -> Self {
        Self::new()
    }
}

impl Gate {
    /// Touches nothing: `--probe` runs beside a live stationd.
    ///
    /// # Panics
    /// If TLS cannot be set up, which no speaker can cause.
    pub fn new() -> Self {
        Self::with(Arc::new(iptables))
    }

    fn with(iptables: Iptables) -> Self {
        let media = Names {
            only: None,
            opened: Arc::default(),
            iptables,
        };
        let names = Names {
            only: Some(&HOSTS),
            ..media.clone()
        };
        // Installs the TLS provider for both.
        let media = http::streaming().dns_resolver(media);
        let http = Client::builder()
            .user_agent(http::USER_AGENT)
            .dns_resolver(names.clone());
        // A default client in place of a failed one would reach any host.
        let build = |client: ClientBuilder| client.build().expect("the built-in TLS settings");
        Self {
            http: build(http),
            media: build(media),
            names,
            seen_on: Arc::default(),
        }
    }

    /// Reaches only [`HOSTS`].
    pub fn http(&self) -> &Client {
        &self.http
    }

    /// A connection to one of [`HOSTS`], for the WebSocket.
    pub async fn dial(&self, host: &str) -> io::Result<TcpStream> {
        let addrs: Vec<SocketAddr> = self
            .names
            .open(host)
            .await?
            .into_iter()
            .map(|ip| (ip, 443).into())
            .collect();
        tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(&addrs[..]))
            .await
            .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))?
    }

    /// Only for streams the cloud ordered.
    pub fn media(&self) -> &Client {
        &self.media
    }

    /// Whether the firewall is loaded. Runs a program: not for a thread of the
    /// runtime.
    pub fn on(&self) -> bool {
        let mut seen = lock(&self.seen_on);
        match *seen {
            Some((at, on)) if at.elapsed() < ON_KEPT => on,
            _ => {
                let on = (self.names.iptables)(&["-C", "OUTPUT", "-j", "netblock"]);
                if !on && !matches!(*seen, Some((_, false))) {
                    log(format_args!(
                        "gate: the firewall is off, Yandex is open to all"
                    ));
                }
                *seen = Some((Instant::now(), on));
                on
            }
        }
    }
}

/// Resolves names and opens the way to what they resolve to.
#[derive(Clone)]
struct Names {
    /// The names it knows; `None` is any.
    only: Option<&'static [&'static str]>,
    opened: Arc<Mutex<HashSet<Ipv4Addr>>>,
    iptables: Iptables,
}

impl Names {
    /// The addresses of `host`, each let through the firewall already: the
    /// rule must be there before the first packet.
    async fn open(&self, host: &str) -> io::Result<Vec<Ipv4Addr>> {
        if self.only.is_some_and(|only| !only.contains(&host)) {
            let why = format!("{host} is not a host of Alice");
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, why));
        }
        let ips = lookup_ipv4(host).await.map_err(|err| {
            io::Error::new(err.kind(), format!("адрес {host} не находится: {err}"))
        })?;
        if ips.is_empty() {
            let why = format!("у {host} нет адреса IPv4");
            return Err(io::Error::new(io::ErrorKind::NotFound, why));
        }
        let (names, opening) = (self.clone(), ips.clone());
        tokio::task::spawn_blocking(move || names.let_out(&opening))
            .await
            .map_err(io::Error::other)?;
        Ok(ips)
    }

    /// Without the chain there is no block either, so a failure is no error.
    fn let_out(&self, ips: &[Ipv4Addr]) {
        let mut opened = lock(&self.opened);
        for ip in ips {
            if opened.contains(ip) {
                continue;
            }
            let to = ip.to_string();
            let rule = |act| (self.iptables)(&[act, CHAIN, "-d", &to, "-p", "tcp", "-j", "ACCEPT"]);
            if rule("-C") || rule("-A") {
                opened.insert(*ip);
            }
        }
    }
}

impl Resolve for Names {
    fn resolve(&self, name: Name) -> Resolving {
        let names = self.clone();
        Box::pin(async move {
            let ips = names.open(name.as_str()).await.inspect_err(|err| {
                log(format_args!("gate: {err}"));
            })?;
            let addrs: Addrs = Box::new(ips.into_iter().map(|ip| (ip, 0).into()));
            Ok(addrs)
        })
    }
}

/// Resolves IPv4 addresses only (`AF_INET`).
///
/// Yandex over IPv6 stays closed, and on musl `getaddrinfo(AF_UNSPEC)` fails
/// the entire lookup with `EAI_AGAIN` whenever the `AAAA` query times out even
/// if `A` succeeded.
#[cfg(target_os = "linux")]
pub(crate) async fn lookup_ipv4(host: &str) -> io::Result<Vec<Ipv4Addr>> {
    let host = std::ffi::CString::new(host)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "host contains NUL"))?;
    tokio::task::spawn_blocking(move || lookup_ipv4_sync(&host))
        .await
        .map_err(io::Error::other)?
}

#[cfg(target_os = "linux")]
fn lookup_ipv4_sync(host: &std::ffi::CStr) -> io::Result<Vec<Ipv4Addr>> {
    use std::ptr;

    // SAFETY: zeroed `addrinfo` is valid C hints; we pass valid C strings/pointers
    // and always release `res` with `freeaddrinfo` on success.
    unsafe {
        let mut hints: libc::addrinfo = std::mem::zeroed();
        hints.ai_family = libc::AF_INET;
        hints.ai_socktype = libc::SOCK_STREAM;
        let mut res: *mut libc::addrinfo = ptr::null_mut();
        let rc = libc::getaddrinfo(host.as_ptr(), ptr::null(), &hints, &mut res);
        if rc != 0 {
            let msg = std::ffi::CStr::from_ptr(libc::gai_strerror(rc))
                .to_string_lossy()
                .into_owned();
            return Err(io::Error::other(format!(
                "failed to lookup address information: {msg}"
            )));
        }
        let mut ips = Vec::new();
        let mut cur = res;
        while !cur.is_null() {
            let ai = &*cur;
            if ai.ai_family == libc::AF_INET && !ai.ai_addr.is_null() {
                let sin = &*(ai.ai_addr.cast::<libc::sockaddr_in>());
                let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                if !ips.contains(&ip) {
                    ips.push(ip);
                }
            }
            cur = ai.ai_next;
        }
        libc::freeaddrinfo(res);
        Ok(ips)
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) async fn lookup_ipv4(host: &str) -> io::Result<Vec<Ipv4Addr>> {
    let found = tokio::net::lookup_host((host, 0)).await?;
    Ok(found
        .filter_map(|addr| match addr.ip() {
            IpAddr::V4(ip) => Some(ip),
            IpAddr::V6(_) => None,
        })
        .collect())
}

fn iptables(args: &[&str]) -> bool {
    // Two at once fail on its lock: an address would stay closed.
    static ONE: Mutex<()> = Mutex::new(());
    let _one = lock(&ONE);
    child::command("iptables")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::any;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    type Ran = Arc<Mutex<Vec<String>>>;

    /// A gate whose `iptables` succeeds for the actions in `allows`.
    fn gate(allows: &'static [&'static str]) -> (Gate, Ran) {
        let ran = Ran::default();
        let told = ran.clone();
        let gate = Gate::with(Arc::new(move |args| {
            lock(&told).push(args.join(" "));
            allows.contains(&args[0])
        }));
        (gate, ran)
    }

    async fn server() -> (MockServer, String) {
        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        let url = format!("http://localhost:{}/", server.address().port());
        (server, url)
    }

    #[tokio::test]
    async fn only_the_hosts_of_alice_are_reached_and_nothing_runs_before_that() {
        let (gate, ran) = gate(&["-A"]);
        let (server, url) = server().await;
        assert!(gate.http().get(&url).send().await.is_err());
        let refused = gate.dial("example.com").await.unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied);
        assert!(server.received_requests().await.unwrap().is_empty());
        assert!(lock(&ran).is_empty());
    }

    #[tokio::test]
    async fn an_address_is_opened_once_and_before_it_is_connected_to() {
        let (gate, ran) = gate(&["-A"]);
        let (server, url) = server().await;
        let names = Names {
            only: None,
            ..gate.names.clone()
        };
        assert_eq!(
            names.open("localhost").await.unwrap(),
            [Ipv4Addr::LOCALHOST]
        );
        let rule = "stationd_alice -d 127.0.0.1 -p tcp -j ACCEPT";
        assert_eq!(*lock(&ran), [format!("-C {rule}"), format!("-A {rule}")]);
        assert!(server.received_requests().await.unwrap().is_empty());

        gate.media().get(&url).send().await.unwrap();
        assert_eq!(lock(&ran).len(), 2);
    }

    #[tokio::test]
    async fn without_a_firewall_the_address_is_still_given() {
        let (gate, ran) = gate(&[]);
        let (_server, url) = server().await;
        for _ in 0..2 {
            gate.media().get(&url).send().await.unwrap();
        }
        assert!(lock(&ran).len() >= 2);
        assert!(!gate.on());
    }

    #[test]
    fn the_networks_of_yandex_are_those_of_the_rules() {
        assert!(RULES.contains("-A netblock -d 77.88.0.0/18 -j REJECT"));
        for ip in [
            "77.88.0.1",
            "77.88.63.255",
            "185.32.187.9",
            "2a02:6b8::feed:ff",
        ] {
            assert!(closed(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["77.88.64.1", "192.168.1.2", "1.1.1.1", "2a02:6c0::1", "::1"] {
            assert!(!closed(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn the_firewall_is_looked_at_once_a_minute() {
        let (gate, ran) = gate(&["-C"]);
        assert!(gate.on() && gate.on());
        assert_eq!(*lock(&ran), ["-C OUTPUT -j netblock"]);
    }

    #[tokio::test]
    async fn lookup_ipv4_resolves_loopback_without_ipv6() {
        assert_eq!(
            lookup_ipv4("127.0.0.1").await.unwrap(),
            [Ipv4Addr::LOCALHOST]
        );
        let localhost = lookup_ipv4("localhost").await.unwrap();
        assert!(localhost.contains(&Ipv4Addr::LOCALHOST), "{localhost:?}");
    }
}
