//! What the Wi-Fi task reaches the speaker through: the control socket of
//! wpa_supplicant (no `wpa_cli`, so no password among a process's
//! arguments), the firmware's programs and files.

use std::future::Future;
use std::net::SocketAddr;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tokio::net::TcpStream;

use stationd_helpers::child;
use stationd_helpers::fs::write_atomic;
use stationd_helpers::journal::log;

pub const IFACE: &str = "wlan0";
/// The longest a scan may take: a passive one over every 5 GHz channel.
const SCAN_WAIT: Duration = Duration::from_secs(10);
/// A script that never ends must not leave wlan0 without its task.
const RUN_WAIT: Duration = Duration::from_secs(60);
const ANSWER_WAIT: Duration = Duration::from_secs(5);
const SECRET_FIELDS: [&str; 4] = ["psk", "sae_password", "password", "wep_key0"];

/// How a program ended and what it printed, errors included.
#[derive(Debug, Default)]
pub struct Said {
    pub ok: bool,
    pub text: String,
}

pub trait System: Send + Sync + 'static {
    /// One control socket request and its reply.
    fn request(&self, cmd: &str) -> impl Future<Output = Result<String>> + Send;
    /// Asks for a scan and waits until it ends, at most [`SCAN_WAIT`].
    fn scan(&self) -> impl Future<Output = Result<()>> + Send;
    fn run(&self, argv: &[&str]) -> impl Future<Output = Said> + Send;
    /// Whether somebody is at `to`: a refused connection is an answer too.
    fn answers(&self, to: SocketAddr) -> impl Future<Output = bool> + Send;
    fn read(&self, path: &str) -> Option<Vec<u8>>;
    /// Replaces a file only root may read.
    fn write(&self, path: &str, data: &[u8]) -> impl Future<Output = Result<()>> + Send;
    fn remove(&self, path: &str);

    fn text(&self, path: &str) -> Option<String> {
        self.read(path)
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
    }

    /// Runs a program that changes something, and logs it.
    fn act(&self, argv: &[&str]) -> impl Future<Output = bool> + Send {
        async move {
            let said = self.run(argv).await;
            let line = argv.join(" ");
            if said.ok {
                log(format_args!("wifi: {line}"));
            } else {
                let last = said.text.lines().last().unwrap_or_default();
                log(format_args!("wifi: {line}: failed: {last}"));
            }
            said.ok
        }
    }
}

pub struct Speaker;

impl System for Speaker {
    async fn request(&self, cmd: &str) -> Result<String> {
        socket::request(cmd)
            .await
            .with_context(|| format!("wpa_supplicant {}", redact(cmd)))
    }

    async fn scan(&self) -> Result<()> {
        socket::scan(SCAN_WAIT).await.context("wpa_supplicant SCAN")
    }

    async fn run(&self, argv: &[&str]) -> Said {
        let mut command = tokio::process::Command::from(child::command(argv[0]));
        command.args(&argv[1..]).stdin(Stdio::null());
        match tokio::time::timeout(RUN_WAIT, command.output()).await {
            Ok(Ok(out)) => Said {
                ok: out.status.success(),
                text: String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned(),
            },
            Ok(Err(err)) => Said {
                ok: false,
                text: err.to_string(),
            },
            Err(_) => Said {
                ok: false,
                text: format!("still runs after {} s", RUN_WAIT.as_secs()),
            },
        }
    }

    async fn answers(&self, to: SocketAddr) -> bool {
        match tokio::time::timeout(ANSWER_WAIT, TcpStream::connect(to)).await {
            Ok(Ok(_)) => true,
            Ok(Err(err)) => err.kind() == std::io::ErrorKind::ConnectionRefused,
            Err(_) => false,
        }
    }

    fn read(&self, path: &str) -> Option<Vec<u8>> {
        std::fs::read(path).ok()
    }

    async fn write(&self, path: &str, data: &[u8]) -> Result<()> {
        let (to, data) = (std::path::PathBuf::from(path), data.to_vec());
        tokio::task::spawn_blocking(move || write_atomic(&to, &data, true))
            .await?
            .with_context(|| path.to_owned())
    }

    fn remove(&self, path: &str) {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(unix)]
mod socket {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    use anyhow::{Context, Result};
    use tokio::net::UnixDatagram;

    /// `ctrl_interface` of the speaker's wpa_supplicant.conf.
    const CTRL: &str = "/var/run/wpa_supplicant/wlan0";
    const TIMEOUT: Duration = Duration::from_secs(10);
    /// SCAN_RESULTS of a crowded block of flats.
    const REPLY_MAX: usize = 64 * 1024;

    struct Bound(std::path::PathBuf);

    impl Drop for Bound {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    /// A socket of its own: wpa_supplicant answers to the address the
    /// request came from.
    fn open() -> Result<(UnixDatagram, Bound)> {
        static N: AtomicU64 = AtomicU64::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("stationd-wpa-{}-{n}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let sock = UnixDatagram::bind(&path)?;
        let bound = Bound(path);
        sock.connect(CTRL)?;
        Ok((sock, bound))
    }

    async fn recv(sock: &UnixDatagram, wait: Duration) -> Result<String> {
        let mut reply = vec![0; REPLY_MAX];
        let n = tokio::time::timeout(wait, sock.recv(&mut reply))
            .await
            .context("no reply")??;
        reply.truncate(n);
        Ok(String::from_utf8_lossy(&reply).into_owned())
    }

    pub async fn request(cmd: &str) -> Result<String> {
        let (sock, _bound) = open()?;
        sock.send(cmd.as_bytes()).await?;
        recv(&sock, TIMEOUT).await
    }

    /// SCAN on an attached socket, then its events until the results are
    /// in or `wait` is up; FAIL-BUSY is a scan already under way, as good.
    pub async fn scan(wait: Duration) -> Result<()> {
        let (sock, _bound) = open()?;
        sock.send(b"ATTACH").await?;
        let reply = recv(&sock, TIMEOUT).await?;
        anyhow::ensure!(reply.trim() == "OK", "ATTACH: {}", reply.trim());
        sock.send(b"SCAN").await?;
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            let Ok(said) = recv(&sock, left).await else {
                break;
            };
            if super::scan_ended(&said)? {
                break;
            }
        }
        let _ = sock.send(b"DETACH").await;
        Ok(())
    }
}

#[cfg(not(unix))]
mod socket {
    use anyhow::{Result, bail};

    pub async fn request(_: &str) -> Result<String> {
        bail!("no wpa_supplicant here")
    }

    pub async fn scan(_: std::time::Duration) -> Result<()> {
        bail!("no wpa_supplicant here")
    }
}

/// Whether a message on an attached socket ends the scan asked for; a
/// refused SCAN is an error.
#[cfg_attr(not(unix), allow(dead_code))]
fn scan_ended(said: &str) -> Result<bool> {
    let said = said.trim();
    if said.starts_with("FAIL") && said != "FAIL-BUSY" {
        bail!("SCAN: {said}");
    }
    Ok(said.contains("CTRL-EVENT-SCAN-RESULTS") || said.contains("CTRL-EVENT-SCAN-FAILED"))
}

/// `cmd` fit for the log: a password set is shown as `***`.
pub fn redact(cmd: &str) -> String {
    let words: Vec<&str> = cmd.splitn(4, ' ').collect();
    match words.as_slice() {
        ["SET_NETWORK", id, field, _] if SECRET_FIELDS.contains(field) => {
            format!("SET_NETWORK {id} {field} ***")
        }
        _ => cmd.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords_never_reach_the_log() {
        assert_eq!(
            redact("SET_NETWORK 3 psk \"secret one\""),
            "SET_NETWORK 3 psk ***"
        );
        assert_eq!(
            redact("SET_NETWORK 3 sae_password x"),
            "SET_NETWORK 3 sae_password ***"
        );
        assert_eq!(redact("SET_NETWORK 3 ssid 6162"), "SET_NETWORK 3 ssid 6162");
        assert_eq!(redact("STATUS"), "STATUS");
    }

    #[test]
    fn a_scan_ends_with_its_results_and_fails_when_refused() {
        assert!(!scan_ended("OK\n").unwrap());
        assert!(!scan_ended("FAIL-BUSY\n").unwrap());
        assert!(!scan_ended("<3>CTRL-EVENT-SCAN-STARTED ").unwrap());
        assert!(scan_ended("<2>CTRL-EVENT-SCAN-RESULTS ").unwrap());
        assert!(scan_ended("<3>CTRL-EVENT-SCAN-FAILED ret=-16").unwrap());
        assert!(scan_ended("FAIL\n").is_err());
    }
}
