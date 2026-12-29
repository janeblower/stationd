//! Just enough DHCP (RFC 2131) for a phone on the setup network: an
//! address from a small pool, the speaker as router and DNS, and the setup
//! page as the captive portal (RFC 8910). Leases live as long as the
//! setup network.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;

use super::Activity;
use stationd_helpers::journal::log;

const SERVER_PORT: u16 = 67;
const CLIENT_PORT: u16 = 68;
const BOOTREQUEST: u8 = 1;
const BOOTREPLY: u8 = 2;
const ETHERNET: u8 = 1;
const MAC_LEN: u8 = 6;
const COOKIE: [u8; 4] = [99, 130, 83, 99];
/// Fixed header up to the cookie.
const HEADER: usize = 236;
const MIN_REPLY: usize = 300;
const LEASE_S: u32 = 600;
const POOL: std::ops::RangeInclusive<u8> = 10..=250;

const OPT_PAD: u8 = 0;
const OPT_MASK: u8 = 1;
const OPT_ROUTER: u8 = 3;
const OPT_DNS: u8 = 6;
const OPT_REQUESTED: u8 = 50;
const OPT_LEASE: u8 = 51;
const OPT_TYPE: u8 = 53;
const OPT_SERVER: u8 = 54;
const OPT_CAPTIVE: u8 = 114;
const OPT_END: u8 = 255;

const DISCOVER: u8 = 1;
const OFFER: u8 = 2;
const REQUEST: u8 = 3;
const ACK: u8 = 5;
const NAK: u8 = 6;

type Mac = [u8; 6];

/// Addresses given out, by hardware address.
#[derive(Default)]
pub struct Leases(HashMap<Mac, Ipv4Addr>);

impl Leases {
    fn lease(&mut self, mac: Mac, server: Ipv4Addr) -> Option<Ipv4Addr> {
        if let Some(ip) = self.0.get(&mac) {
            return Some(*ip);
        }
        let [a, b, c, _] = server.octets();
        let ip = POOL
            .map(|d| Ipv4Addr::new(a, b, c, d))
            .find(|ip| !self.0.values().any(|v| v == ip))?;
        self.0.insert(mac, ip);
        Some(ip)
    }
}

struct Message<'a> {
    xid: &'a [u8],
    flags: &'a [u8],
    ciaddr: Ipv4Addr,
    giaddr: &'a [u8],
    chaddr: &'a [u8],
    mac: Mac,
    kind: u8,
    requested: Option<Ipv4Addr>,
    server: Option<Ipv4Addr>,
}

fn ip(bytes: &[u8]) -> Option<Ipv4Addr> {
    <[u8; 4]>::try_from(bytes).ok().map(Ipv4Addr::from)
}

fn parse(packet: &[u8]) -> Option<Message<'_>> {
    if packet.len() < HEADER + COOKIE.len()
        || packet[0] != BOOTREQUEST
        || packet[1] != ETHERNET
        || packet[2] != MAC_LEN
        || packet[HEADER..HEADER + 4] != COOKIE
    {
        return None;
    }
    let mut msg = Message {
        xid: &packet[4..8],
        flags: &packet[10..12],
        ciaddr: ip(&packet[12..16])?,
        giaddr: &packet[24..28],
        chaddr: &packet[28..44],
        mac: packet[28..34].try_into().ok()?,
        kind: 0,
        requested: None,
        server: None,
    };
    let mut options = &packet[HEADER + 4..];
    while let Some((&code, rest)) = options.split_first() {
        match code {
            OPT_PAD => {
                options = rest;
                continue;
            }
            OPT_END => break,
            _ => {}
        }
        let (&len, rest) = rest.split_first()?;
        let value = rest.get(..usize::from(len))?;
        options = &rest[usize::from(len)..];
        match code {
            OPT_TYPE => msg.kind = *value.first()?,
            OPT_REQUESTED => msg.requested = ip(value),
            OPT_SERVER => msg.server = ip(value),
            _ => {}
        }
    }
    (msg.kind != 0).then_some(msg)
}

fn option(out: &mut Vec<u8>, code: u8, value: &[u8]) {
    out.push(code);
    out.push(value.len() as u8);
    out.extend_from_slice(value);
}

fn reply(msg: &Message, kind: u8, yiaddr: Ipv4Addr, server: Ipv4Addr) -> Vec<u8> {
    let mut out = vec![0u8; HEADER];
    out[0] = BOOTREPLY;
    out[1] = ETHERNET;
    out[2] = MAC_LEN;
    out[4..8].copy_from_slice(msg.xid);
    out[10..12].copy_from_slice(msg.flags);
    out[16..20].copy_from_slice(&yiaddr.octets());
    out[20..24].copy_from_slice(&server.octets());
    out[24..28].copy_from_slice(msg.giaddr);
    out[28..44].copy_from_slice(msg.chaddr);
    out.extend_from_slice(&COOKIE);
    option(&mut out, OPT_TYPE, &[kind]);
    option(&mut out, OPT_SERVER, &server.octets());
    if kind != NAK {
        option(&mut out, OPT_LEASE, &LEASE_S.to_be_bytes());
        option(&mut out, OPT_MASK, &[255, 255, 255, 0]);
        // Without a router a phone calls the network broken, not captive.
        option(&mut out, OPT_ROUTER, &server.octets());
        option(&mut out, OPT_DNS, &server.octets());
        option(
            &mut out,
            OPT_CAPTIVE,
            format!("http://{server}/").as_bytes(),
        );
    }
    out.push(OPT_END);
    out.resize(out.len().max(MIN_REPLY), 0);
    out
}

/// The reply to `packet`, if it wants one from `server`.
pub fn answer(packet: &[u8], server: Ipv4Addr, leases: &mut Leases) -> Option<Vec<u8>> {
    let msg = parse(packet)?;
    match msg.kind {
        DISCOVER => {
            let ip = leases.lease(msg.mac, server)?;
            Some(reply(&msg, OFFER, ip, server))
        }
        // Another server's offer was taken.
        REQUEST if msg.server.is_some_and(|s| s != server) => None,
        REQUEST => {
            let ip = leases.lease(msg.mac, server)?;
            let asked = msg.requested.unwrap_or(msg.ciaddr);
            Some(if asked == ip {
                reply(&msg, ACK, ip, server)
            } else {
                reply(&msg, NAK, Ipv4Addr::UNSPECIFIED, server)
            })
        }
        _ => None,
    }
}

/// Answers on wlan0 until aborted.
pub async fn serve(server: Ipv4Addr, activity: Arc<Activity>) {
    let socket = match bind() {
        Ok(socket) => socket,
        Err(err) => return log(format_args!("wifi: dhcp: {err}")),
    };
    let mut leases = Leases::default();
    let mut buf = [0u8; 1500];
    let to = SocketAddr::from((Ipv4Addr::BROADCAST, CLIENT_PORT));
    loop {
        let n = match socket.recv(&mut buf).await {
            Ok(n) => n,
            Err(err) => return log(format_args!("wifi: dhcp: {err}")),
        };
        let Some(out) = answer(&buf[..n], server, &mut leases) else {
            continue;
        };
        activity.touch();
        // A client without an address hears only broadcasts.
        if let Err(err) = socket.send_to(&out, to).await {
            log(format_args!("wifi: dhcp: {err}"));
        }
    }
}

fn bind() -> std::io::Result<tokio::net::UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    socket.set_broadcast(true)?;
    // Broadcasts out of the setup network, whatever the routes say.
    #[cfg(target_os = "linux")]
    socket.bind_device(Some(b"wlan0"))?;
    socket.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, SERVER_PORT)).into())?;
    socket.set_nonblocking(true)?;
    tokio::net::UdpSocket::from_std(socket.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERVER: Ipv4Addr = Ipv4Addr::new(10, 42, 0, 1);

    fn request(kind: u8, mac: u8, extra: &[(u8, &[u8])]) -> Vec<u8> {
        let mut p = vec![0u8; HEADER];
        p[0] = BOOTREQUEST;
        p[1] = ETHERNET;
        p[2] = MAC_LEN;
        p[4..8].copy_from_slice(&[1, 2, 3, 4]);
        p[10] = 0x80;
        p[28..34].copy_from_slice(&[2, 0, 0, 0, 0, mac]);
        p.extend_from_slice(&COOKIE);
        option(&mut p, OPT_TYPE, &[kind]);
        p.push(OPT_PAD);
        for (code, value) in extra {
            option(&mut p, *code, value);
        }
        p.push(OPT_END);
        p
    }

    fn options(reply: &[u8]) -> HashMap<u8, Vec<u8>> {
        let mut found = HashMap::new();
        let mut rest = &reply[HEADER + 4..];
        while let [code, len, tail @ ..] = rest {
            if *code == OPT_END {
                break;
            }
            found.insert(*code, tail[..usize::from(*len)].to_vec());
            rest = &tail[usize::from(*len)..];
        }
        found
    }

    #[test]
    fn offers_then_acks_an_address_with_the_speaker_as_everything() {
        let mut leases = Leases::default();
        let offer = answer(&request(DISCOVER, 1, &[]), SERVER, &mut leases).unwrap();
        assert_eq!(offer[0], BOOTREPLY);
        assert_eq!(&offer[4..8], &[1, 2, 3, 4]);
        assert_eq!(offer[10], 0x80, "broadcast flag kept");
        assert_eq!(&offer[16..20], &[10, 42, 0, 10]);
        assert!(offer.len() >= MIN_REPLY);
        let opts = options(&offer);
        assert_eq!(opts[&OPT_TYPE], [OFFER]);
        assert_eq!(opts[&OPT_ROUTER], [10, 42, 0, 1]);
        assert_eq!(opts[&OPT_DNS], [10, 42, 0, 1]);
        assert_eq!(opts[&OPT_CAPTIVE], b"http://10.42.0.1/");

        let ours: &[u8] = &[10, 42, 0, 1];
        let ack = answer(
            &request(
                REQUEST,
                1,
                &[(OPT_REQUESTED, &[10, 42, 0, 10]), (OPT_SERVER, ours)],
            ),
            SERVER,
            &mut leases,
        )
        .unwrap();
        assert_eq!(options(&ack)[&OPT_TYPE], [ACK]);
        assert_eq!(&ack[16..20], &[10, 42, 0, 10]);

        let other = answer(&request(DISCOVER, 2, &[]), SERVER, &mut leases).unwrap();
        assert_eq!(&other[16..20], &[10, 42, 0, 11]);
    }

    #[test]
    fn naks_a_stale_address_and_ignores_other_servers() {
        let mut leases = Leases::default();
        let nak = answer(
            &request(REQUEST, 1, &[(OPT_REQUESTED, &[192, 168, 1, 7])]),
            SERVER,
            &mut leases,
        )
        .unwrap();
        assert_eq!(options(&nak)[&OPT_TYPE], [NAK]);
        let theirs: &[u8] = &[192, 168, 1, 1];
        assert!(
            answer(
                &request(REQUEST, 1, &[(OPT_SERVER, theirs)]),
                SERVER,
                &mut leases
            )
            .is_none()
        );
        assert!(answer(&[0u8; 100], SERVER, &mut leases).is_none());
        let mut truncated = request(DISCOVER, 1, &[]);
        truncated.truncate(HEADER + 7);
        truncated.push(OPT_REQUESTED);
        truncated.push(40);
        assert!(answer(&truncated, SERVER, &mut leases).is_none());
    }
}
