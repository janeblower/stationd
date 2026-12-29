//! TLS for the panel: the person's own certificate, or a self-signed one
//! made on first start and kept next to the config.

use std::net::{IpAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::TlsAcceptor;

use stationd_assistant::legacy::config::{TlsMode, UiTls};
use stationd_helpers::fs::write_atomic;

pub const AUTO_CERT: &str = "ui-tls.crt";
pub const AUTO_KEY: &str = "ui-tls.key";
const CERT_YEARS: i32 = 10;

pub struct Tls {
    pub acceptor: TlsAcceptor,
    /// SHA-256 of the certificate, as browsers show it.
    pub fingerprint: String,
}

/// `None` when TLS is off. `listen` adds its address to a new certificate.
pub fn load(tls: &UiTls, config_dir: &Path, listen: &str) -> anyhow::Result<Option<Tls>> {
    let (cert, key) = match tls {
        UiTls::Mode(TlsMode::Off) => return Ok(None),
        UiTls::Mode(TlsMode::Auto) => {
            let (cert, key) = (config_dir.join(AUTO_CERT), config_dir.join(AUTO_KEY));
            if !(cert.exists() && key.exists()) {
                generate(&cert, &key, &names(listen))?;
            }
            (cert, key)
        }
        UiTls::Files(f) => (PathBuf::from(&f.cert_file), PathBuf::from(&f.key_file)),
    };
    let chain: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(&cert)
        .and_then(Iterator::collect)
        .with_context(|| format!("read {}", cert.display()))?;
    let first = chain
        .first()
        .with_context(|| format!("{} holds no certificate", cert.display()))?;
    let fingerprint = fingerprint(first);
    let private =
        PrivateKeyDer::from_pem_file(&key).with_context(|| format!("read {}", key.display()))?;
    let mut config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(chain, private)
        .context("certificate and key do not fit")?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Some(Tls {
        acceptor: TlsAcceptor::from(Arc::new(config)),
        fingerprint,
    }))
}

fn generate(cert: &Path, key: &Path, names: &[String]) -> anyhow::Result<()> {
    let pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)?;
    let mut params = rcgen::CertificateParams::new(names.to_vec())?;
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "stationd");
    // rcgen's default runs to the year 4096, which some clients refuse to parse.
    let year = jiff::Timestamp::now()
        .to_zoned_datetime(jiff::tz::TimeZone::UTC)
        .year();
    let year = i32::from(year);
    params.not_before = rcgen::date_time_ymd(year - 1, 1, 1);
    params.not_after = rcgen::date_time_ymd(year + CERT_YEARS, 1, 1);
    let made = params.self_signed(&pair)?;
    write_atomic(key, pair.serialize_pem().as_bytes(), true)
        .with_context(|| format!("write {}", key.display()))?;
    write_atomic(cert, made.pem().as_bytes(), true)
        .with_context(|| format!("write {}", cert.display()))
}

/// Names the speaker is reached by: its hostname, its LAN address, the
/// address the panel listens on, and loopback for `ssh -L`.
fn names(listen: &str) -> Vec<String> {
    let mut names = vec!["localhost".to_owned(), "127.0.0.1".to_owned()];
    let hostname = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .map(|h| h.trim().to_ascii_lowercase())
        .filter(|h| {
            !h.is_empty()
                && h.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
        });
    names.extend(hostname);
    let listening = listen
        .parse::<std::net::SocketAddr>()
        .ok()
        .map(|a| a.ip())
        .filter(|ip| !ip.is_unspecified());
    names.extend(
        listening
            .into_iter()
            .chain(lan_address())
            .map(|ip| ip.to_string()),
    );
    names.sort();
    names.dedup();
    names
}

/// The address of the interface the default route leaves by; connecting a
/// UDP socket sends nothing.
fn lan_address() -> Option<IpAddr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    Some(socket.local_addr().ok()?.ip()).filter(|ip| !ip.is_unspecified())
}

pub fn fingerprint(cert: &CertificateDer<'_>) -> String {
    ring::digest::digest(&ring::digest::SHA256, cert.as_ref())
        .as_ref()
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}
