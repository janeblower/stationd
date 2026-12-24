//! Pure-Rust mDNS responder (RFC 6762 / RFC 6763) announcing Yandex Glagol:
//!   - Service: `_yandexio._tcp.local.`
//!   - Instance: `YandexIOReceiver-<device_id>._yandexio._tcp.local.`
//!   - Host: `yandexmicro-<device_id>.local.`
//!   - Port: `1961`
//!   - TXT: `deviceId=<device_id>`, `platform=<device_type>`

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::Duration;

use anyhow::{Context, Result};
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;

use crate::journal::log;

pub const MDNS_ADDR: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
pub const MDNS_PORT: u16 = 5353;
pub const SERVICE_TYPE: &str = "_yandexio._tcp.local";
const ANNOUNCE_EVERY: Duration = Duration::from_secs(60);
const TTL_SECS: u32 = 120;

const TYPE_A: u16 = 1;
const TYPE_PTR: u16 = 12;
const TYPE_TXT: u16 = 16;
const TYPE_SRV: u16 = 33;
const CLASS_IN: u16 = 1;
const CLASS_IN_FLUSH: u16 = 0x8001;

/// Service parameters published on the LAN.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceAnnouncement {
    pub device_id: String,
    pub platform: String,
    pub port: u16,
    pub ipv4: Ipv4Addr,
}

impl ServiceAnnouncement {
    pub fn instance_name(&self) -> String {
        format!("YandexIOReceiver-{}.{SERVICE_TYPE}", self.device_id)
    }

    pub fn host_name(&self) -> String {
        format!("{}-{}.local", self.platform, self.device_id)
    }

    /// Builds an unsolicited mDNS response packet containing PTR, SRV, TXT, and A records.
    pub fn build_response(&self, ttl: u32) -> Vec<u8> {
        let mut pkt = Vec::with_capacity(256);
        // Header: ID=0, Flags=0x8400 (QR=1, AA=1), QD=0, AN=4, NS=0, AR=0
        pkt.extend_from_slice(&0u16.to_be_bytes());
        pkt.extend_from_slice(&0x8400u16.to_be_bytes());
        pkt.extend_from_slice(&0u16.to_be_bytes());
        pkt.extend_from_slice(&4u16.to_be_bytes());
        pkt.extend_from_slice(&0u16.to_be_bytes());
        pkt.extend_from_slice(&0u16.to_be_bytes());

        let instance = self.instance_name();
        let host = self.host_name();

        // 1. PTR: _yandexio._tcp.local -> YandexIOReceiver-<id>._yandexio._tcp.local
        let mut ptr_rdata = Vec::new();
        encode_name(&mut ptr_rdata, &instance);
        write_rr(&mut pkt, SERVICE_TYPE, TYPE_PTR, CLASS_IN, ttl, &ptr_rdata);

        // 2. SRV: instance -> priority=0, weight=0, port, host
        let mut srv_rdata = Vec::new();
        srv_rdata.extend_from_slice(&0u16.to_be_bytes());
        srv_rdata.extend_from_slice(&0u16.to_be_bytes());
        srv_rdata.extend_from_slice(&self.port.to_be_bytes());
        encode_name(&mut srv_rdata, &host);
        write_rr(
            &mut pkt,
            &instance,
            TYPE_SRV,
            CLASS_IN_FLUSH,
            ttl,
            &srv_rdata,
        );

        // 3. TXT: deviceId=<id>, platform=<platform>
        let mut txt_rdata = Vec::new();
        for kv in [
            format!("deviceId={}", self.device_id),
            format!("platform={}", self.platform),
        ] {
            let b = kv.as_bytes();
            if b.len() <= 255 {
                txt_rdata.push(b.len() as u8);
                txt_rdata.extend_from_slice(b);
            }
        }
        write_rr(
            &mut pkt,
            &instance,
            TYPE_TXT,
            CLASS_IN_FLUSH,
            ttl,
            &txt_rdata,
        );

        // 4. A: host -> ipv4
        write_rr(
            &mut pkt,
            &host,
            TYPE_A,
            CLASS_IN_FLUSH,
            ttl,
            &self.ipv4.octets(),
        );

        pkt
    }

    /// Returns `true` if `query_packet` is a DNS query asking for `_yandexio._tcp.local`,
    /// our instance name, or our host name.
    pub fn matches_query(&self, pkt: &[u8]) -> bool {
        if pkt.len() < 12 {
            return false;
        }
        let flags = u16::from_be_bytes([pkt[2], pkt[3]]);
        if flags & 0x8000 != 0 {
            // Response packet, ignore.
            return false;
        }
        let qdcount = u16::from_be_bytes([pkt[4], pkt[5]]);
        let mut pos = 12;
        let targets = [
            SERVICE_TYPE.to_ascii_lowercase(),
            self.instance_name().to_ascii_lowercase(),
            self.host_name().to_ascii_lowercase(),
            "_services._dns-sd._udp.local".to_owned(),
        ];
        for _ in 0..qdcount {
            let Some(name) = decode_name(pkt, &mut pos) else {
                return false;
            };
            if pos + 4 > pkt.len() {
                return false;
            }
            pos += 4;
            let lower = name.to_ascii_lowercase();
            if targets.contains(&lower) {
                return true;
            }
        }
        false
    }
}

/// Runs the mDNS announcer/responder loop until `shutdown` closes.
pub async fn serve(
    announcement: ServiceAnnouncement,
    mut shutdown: tokio::sync::watch::Receiver<bool>,
) -> Result<()> {
    let socket = bind_mdns_socket()?;
    let dest = SocketAddr::V4(SocketAddrV4::new(MDNS_ADDR, MDNS_PORT));
    let response = announcement.build_response(TTL_SECS);
    let _ = socket.send_to(&response, dest).await;
    log(format_args!(
        "mdns: advertising {} on port {} ({})",
        announcement.instance_name(),
        announcement.port,
        announcement.ipv4
    ));

    let mut announce = tokio::time::interval(ANNOUNCE_EVERY);
    announce.tick().await;
    let mut buf = [0u8; 1500];
    loop {
        tokio::select! {
            res = socket.recv_from(&mut buf) => {
                if let Ok((n, _peer)) = res && announcement.matches_query(&buf[..n]) {
                    let _ = socket.send_to(&response, dest).await;
                }
            }
            _ = announce.tick() => {
                let _ = socket.send_to(&response, dest).await;
            }
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    // Send goodbye packet (TTL=0)
                    let goodbye = announcement.build_response(0);
                    let _ = socket.send_to(&goodbye, dest).await;
                    return Ok(());
                }
            }
        }
    }
}

fn bind_mdns_socket() -> Result<UdpSocket> {
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))
        .context("create mDNS UDP socket")?;
    sock.set_reuse_address(true)?;
    #[cfg(unix)]
    let _ = sock.set_reuse_port(true);
    sock.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, MDNS_PORT).into())
        .context("bind mDNS 5353")?;
    sock.join_multicast_v4(&MDNS_ADDR, &Ipv4Addr::UNSPECIFIED)
        .context("join 224.0.0.251")?;
    sock.set_multicast_ttl_v4(255)?;
    sock.set_nonblocking(true)?;
    UdpSocket::from_std(sock.into()).context("tokio mDNS UdpSocket")
}

fn write_rr(out: &mut Vec<u8>, name: &str, rr_type: u16, class: u16, ttl: u32, rdata: &[u8]) {
    encode_name(out, name);
    out.extend_from_slice(&rr_type.to_be_bytes());
    out.extend_from_slice(&class.to_be_bytes());
    out.extend_from_slice(&ttl.to_be_bytes());
    out.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
    out.extend_from_slice(rdata);
}

fn encode_name(out: &mut Vec<u8>, name: &str) {
    for label in name.trim_end_matches('.').split('.') {
        if label.is_empty() {
            continue;
        }
        let bytes = label.as_bytes();
        out.push(bytes.len() as u8);
        out.extend_from_slice(bytes);
    }
    out.push(0);
}

fn decode_name(pkt: &[u8], pos: &mut usize) -> Option<String> {
    let mut labels = Vec::new();
    let mut cur = *pos;
    let mut jumped = false;
    let mut steps = 0;
    loop {
        steps += 1;
        if steps > 64 || cur >= pkt.len() {
            return None;
        }
        let len = pkt[cur];
        if len == 0 {
            if !jumped {
                *pos = cur + 1;
            }
            break;
        }
        if len & 0xC0 == 0xC0 {
            if cur + 1 >= pkt.len() {
                return None;
            }
            let ptr = ((usize::from(len & 0x3F)) << 8) | usize::from(pkt[cur + 1]);
            if !jumped {
                *pos = cur + 2;
                jumped = true;
            }
            cur = ptr;
            continue;
        }
        cur += 1;
        let end = cur + usize::from(len);
        let label = std::str::from_utf8(pkt.get(cur..end)?).ok()?;
        labels.push(label.to_owned());
        cur = end;
    }
    Some(labels.join("."))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn query_for(name: &str) -> Vec<u8> {
        let mut q = vec![0u8; 12];
        q[5] = 1; // QDCOUNT = 1
        encode_name(&mut q, name);
        q.extend_from_slice(&TYPE_PTR.to_be_bytes());
        q.extend_from_slice(&CLASS_IN.to_be_bytes());
        q
    }

    #[test]
    fn builds_valid_mdns_response_and_matches_yandexio_queries() {
        let ann = ServiceAnnouncement {
            device_id: "L00TDT400B0VCB".into(),
            platform: "yandexmicro".into(),
            port: 1961,
            ipv4: Ipv4Addr::new(192, 168, 10, 8),
        };
        let resp = ann.build_response(120);
        // Header: QR=1 AA=1, ANCOUNT=4
        assert_eq!(u16::from_be_bytes([resp[2], resp[3]]), 0x8400);
        assert_eq!(u16::from_be_bytes([resp[6], resp[7]]), 4);
        assert!(resp.windows(14).any(|w| w == b"L00TDT400B0VCB"));
        assert!(resp.windows(20).any(|w| w == b"platform=yandexmicro"));
        assert!(resp.windows(4).any(|w| w == [192, 168, 10, 8]));

        assert!(ann.matches_query(&query_for("_yandexio._tcp.local")));
        assert!(ann.matches_query(&query_for(
            "YandexIOReceiver-L00TDT400B0VCB._yandexio._tcp.local"
        )));
        assert!(!ann.matches_query(&query_for("_http._tcp.local")));
        assert!(!ann.matches_query(&resp), "ignores response packets");
    }
}
