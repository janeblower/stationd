//! Tells the LAN of Glagol by mDNS (RFC 6762, RFC 6763), as the stock
//! firmware does: `YandexIOReceiver-<device id>._yandexio._tcp.local`.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::Duration;

use anyhow::{Context, Result};
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;

use stationd_helpers::journal::log;

const MDNS_ADDR: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
const MDNS_PORT: u16 = 5353;
const SERVICE_TYPE: &str = "_yandexio._tcp.local";
const ANNOUNCE_EVERY: Duration = Duration::from_secs(60);
const TTL_SECS: u32 = 120;

const TYPE_A: u16 = 1;
const TYPE_PTR: u16 = 12;
const TYPE_TXT: u16 = 16;
const TYPE_SRV: u16 = 33;
const CLASS_IN: u16 = 1;
const CLASS_IN_FLUSH: u16 = 0x8001;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceAnnouncement {
    pub device_id: String,
    pub platform: String,
    pub port: u16,
    pub ipv4: Ipv4Addr,
}

/// Asks which services there are.
const SERVICES: &str = "_services._dns-sd._udp.local";

/// What of ours a packet asks for.
#[derive(Debug, Default, PartialEq)]
struct Wanted {
    /// The service, its instance or the host.
    service: bool,
    services: bool,
    /// The answer is for the asker alone.
    unicast: bool,
}

impl ServiceAnnouncement {
    fn instance_name(&self) -> String {
        format!("YandexIOReceiver-{}.{SERVICE_TYPE}", self.device_id)
    }

    fn host_name(&self) -> String {
        format!("{}-{}.local", self.platform, self.device_id)
    }

    /// The PTR, SRV, TXT and A records of the service in one answer.
    fn build_response(&self, ttl: u32) -> Vec<u8> {
        let (instance, host) = (self.instance_name(), self.host_name());
        let mut service = Vec::new();
        encode_name(&mut service, &instance);
        // Priority and weight are 0.
        let mut target = vec![0; 4];
        target.extend_from_slice(&self.port.to_be_bytes());
        encode_name(&mut target, &host);
        let mut facts = Vec::new();
        for fact in [
            format!("deviceId={}", self.device_id),
            format!("platform={}", self.platform),
        ] {
            if let Ok(len) = u8::try_from(fact.len()) {
                facts.push(len);
                facts.extend_from_slice(fact.as_bytes());
            }
        }
        let address = self.ipv4.octets();
        let mut pkt = Vec::with_capacity(256);
        // An authoritative answer with four records.
        for word in [0, 0x8400u16, 0, 4, 0, 0] {
            pkt.extend_from_slice(&word.to_be_bytes());
        }
        write_rr(&mut pkt, SERVICE_TYPE, TYPE_PTR, CLASS_IN, ttl, &service);
        write_rr(&mut pkt, &instance, TYPE_SRV, CLASS_IN_FLUSH, ttl, &target);
        write_rr(&mut pkt, &instance, TYPE_TXT, CLASS_IN_FLUSH, ttl, &facts);
        write_rr(&mut pkt, &host, TYPE_A, CLASS_IN_FLUSH, ttl, &address);
        pkt
    }

    /// The answer to [`SERVICES`].
    fn build_services_response(&self, ttl: u32) -> Vec<u8> {
        let mut rdata = Vec::new();
        encode_name(&mut rdata, SERVICE_TYPE);
        let mut pkt = Vec::with_capacity(96);
        for word in [0, 0x8400u16, 0, 1, 0, 0] {
            pkt.extend_from_slice(&word.to_be_bytes());
        }
        write_rr(&mut pkt, SERVICES, TYPE_PTR, CLASS_IN, ttl, &rdata);
        pkt
    }

    fn wanted(&self, pkt: &[u8]) -> Wanted {
        let mut wanted = Wanted::default();
        if pkt.len() < 12 {
            return wanted;
        }
        let flags = u16::from_be_bytes([pkt[2], pkt[3]]);
        if flags & 0x8000 != 0 {
            return wanted;
        }
        let qdcount = u16::from_be_bytes([pkt[4], pkt[5]]);
        let mut pos = 12;
        let targets = [
            SERVICE_TYPE.to_ascii_lowercase(),
            self.instance_name().to_ascii_lowercase(),
            self.host_name().to_ascii_lowercase(),
        ];
        for _ in 0..qdcount {
            let Some(name) = decode_name(pkt, &mut pos) else {
                return wanted;
            };
            if pos + 4 > pkt.len() {
                return wanted;
            }
            let qclass = u16::from_be_bytes([pkt[pos + 2], pkt[pos + 3]]);
            pos += 4;
            let lower = name.to_ascii_lowercase();
            let service = targets.contains(&lower);
            let services = lower == SERVICES;
            wanted.service |= service;
            wanted.services |= services;
            wanted.unicast |= (service || services) && qclass & 0x8000 != 0;
        }
        wanted
    }
}

/// Announces the service and answers queries for it until `local_ip` gives
/// another address: the socket joined the group on the old one.
pub async fn serve(
    announcement: ServiceAnnouncement,
    local_ip: impl Fn() -> Option<Ipv4Addr>,
) -> Result<()> {
    let socket = bind_mdns_socket()?;
    let dest = SocketAddr::V4(SocketAddrV4::new(MDNS_ADDR, MDNS_PORT));
    let response = announcement.build_response(TTL_SECS);
    let services = announcement.build_services_response(TTL_SECS);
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
                let (n, peer) = res.context("receive")?;
                let wanted = announcement.wanted(&buf[..n]);
                // A plain resolver asks from another port and hears no group.
                let alone = wanted.unicast || peer.port() != MDNS_PORT;
                let to = if alone { peer } else { dest };
                if wanted.service {
                    let _ = socket.send_to(&response, to).await;
                }
                if wanted.services {
                    let _ = socket.send_to(&services, to).await;
                }
            }
            _ = announce.tick() => {
                if local_ip().is_some_and(|ip| ip != announcement.ipv4) {
                    // Without it the old address is kept for the whole TTL.
                    let goodbye = announcement.build_response(0);
                    let _ = socket.send_to(&goodbye, dest).await;
                    return Ok(());
                }
                let _ = socket.send_to(&response, dest).await;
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
        q[5] = 1;
        encode_name(&mut q, name);
        q.extend_from_slice(&TYPE_PTR.to_be_bytes());
        q.extend_from_slice(&CLASS_IN.to_be_bytes());
        q
    }

    #[test]
    fn builds_valid_mdns_response_and_matches_yandexio_queries() {
        let ann = ServiceAnnouncement {
            device_id: "L00TEST0000001".into(),
            platform: "yandexmicro".into(),
            port: 1961,
            ipv4: Ipv4Addr::new(192, 168, 10, 8),
        };
        let resp = ann.build_response(120);
        assert_eq!(u16::from_be_bytes([resp[2], resp[3]]), 0x8400);
        assert_eq!(u16::from_be_bytes([resp[6], resp[7]]), 4);
        assert!(resp.windows(14).any(|w| w == b"L00TEST0000001"));
        assert!(resp.windows(20).any(|w| w == b"platform=yandexmicro"));
        assert!(resp.windows(4).any(|w| w == [192, 168, 10, 8]));

        let service = Wanted {
            service: true,
            ..Wanted::default()
        };
        assert_eq!(ann.wanted(&query_for("_yandexio._tcp.local")), service);
        let instance = "YandexIOReceiver-L00TEST0000001._yandexio._tcp.local";
        assert_eq!(ann.wanted(&query_for(instance)), service);
        let other = query_for("_http._tcp.local");
        assert_eq!(ann.wanted(&other), Wanted::default());
        assert_eq!(ann.wanted(&resp), Wanted::default(), "an answer");

        let mut query = query_for(SERVICES);
        let class = query.len() - 2;
        query[class] |= 0x80;
        let services = Wanted {
            services: true,
            unicast: true,
            ..Wanted::default()
        };
        assert_eq!(ann.wanted(&query), services);
        for cut in 0..query.len() {
            assert_eq!(ann.wanted(&query[..cut]), Wanted::default(), "{cut}");
        }
        let resp = ann.build_services_response(120);
        assert_eq!(u16::from_be_bytes([resp[6], resp[7]]), 1);
        assert!(resp.windows(9).any(|w| w == b"_yandexio"));
    }
}
