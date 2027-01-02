//! The panel's self-signed certificate, made on first start and kept next to
//! the config.

use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::path::Path;
use std::sync::Arc;

use anyhow::Context;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use stationd_helpers::fs::write_atomic;
use stationd_helpers::http::tls_provider;
use stationd_helpers::journal::log;
use tokio_rustls::TlsAcceptor;

const CERT: &str = "ui-tls.crt";
const KEY: &str = "ui-tls.key";
const CERT_YEARS: i32 = 10;

pub struct Tls {
    pub acceptor: TlsAcceptor,
    /// SHA-256 of the certificate, as browsers show it.
    pub fingerprint: String,
}

/// `listen` adds its address to a new certificate. A pair that does not load is
/// replaced: without the panel only SSH could mend it.
pub fn load(dir: &Path, listen: &str) -> anyhow::Result<Tls> {
    if dir.join(CERT).exists() {
        match read(dir) {
            Ok(tls) => return Ok(tls),
            Err(err) => log(format_args!("panel: a new certificate: {err:#}")),
        }
    }
    generate(dir, &names(listen))?;
    read(dir)
}

fn read(dir: &Path) -> anyhow::Result<Tls> {
    let cert = CertificateDer::from_pem_file(dir.join(CERT)).with_context(|| CERT)?;
    let key = PrivateKeyDer::from_pem_file(dir.join(KEY)).with_context(|| KEY)?;
    let fingerprint = fingerprint(&cert);
    let ring = Arc::new(tls_provider());
    let mut config = rustls::ServerConfig::builder_with_provider(ring)
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .context("certificate and key do not fit")?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Tls {
        acceptor: TlsAcceptor::from(Arc::new(config)),
        fingerprint,
    })
}

fn generate(dir: &Path, names: &[String]) -> anyhow::Result<()> {
    let pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)?;
    let mut params = rcgen::CertificateParams::new(names)?;
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "stationd");
    // rcgen's default runs to the year 4096, which some clients refuse to parse.
    let now = jiff::Timestamp::now().to_zoned_datetime(jiff::tz::TimeZone::UTC);
    let year = i32::from(now.year());
    params.not_before = rcgen::date_time_ymd(year - 1, 1, 1);
    params.not_after = rcgen::date_time_ymd(year + CERT_YEARS, 1, 1);
    let made = params.self_signed(&pair)?;
    write_atomic(&dir.join(KEY), pair.serialize_pem().as_bytes(), true).with_context(|| KEY)?;
    write_atomic(&dir.join(CERT), made.pem().as_bytes(), true).with_context(|| CERT)
}

/// Names the speaker is reached by: its hostname, its LAN address, the
/// address the panel listens on, and loopback for `ssh -L`.
fn names(listen: &str) -> Vec<String> {
    let hostname = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|h| h.trim().to_ascii_lowercase())
        .ok()
        .filter(|h| {
            !h.is_empty()
                && h.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
        });
    let listening = listen.parse().map(|a: SocketAddr| a.ip());
    let addresses = listening.into_iter().chain(lan_address());
    let mut names = vec!["localhost".to_owned(), "127.0.0.1".to_owned()];
    names.extend(hostname);
    names.extend(
        addresses
            .filter(|ip| !ip.is_unspecified())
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
    Some(socket.local_addr().ok()?.ip())
}

fn fingerprint(cert: &CertificateDer<'_>) -> String {
    ring::digest::digest(&ring::digest::SHA256, cert.as_ref())
        .as_ref()
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

#[cfg(test)]
mod tests {
    use super::*;
    use stationd_helpers::testing::temp_dir;

    #[test]
    fn a_certificate_is_kept_until_it_is_broken() {
        let dir = temp_dir("panel-tls");
        let made = load(&dir, "127.0.0.1:0").unwrap().fingerprint;
        assert_eq!(made.len(), 32 * 3 - 1);
        assert_eq!(load(&dir, "127.0.0.1:0").unwrap().fingerprint, made);
        #[cfg(unix)]
        for file in [CERT, KEY] {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join(file)).unwrap().permissions();
            assert_eq!(mode.mode() & 0o777, 0o600);
        }

        std::fs::write(dir.join(KEY), "").unwrap();
        assert_ne!(load(&dir, "127.0.0.1:0").unwrap().fingerprint, made);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
