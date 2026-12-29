//! Every name is the speaker on the setup network: a phone's connectivity
//! check lands on the setup page, which it then offers to open.

use std::net::{Ipv4Addr, SocketAddr};

use stationd_helpers::journal::log;

const PORT: u16 = 53;
const HEADER: usize = 12;
const TYPE_A: u16 = 1;
const TYPE_ANY: u16 = 255;
const CLASS_IN: u16 = 1;
const TTL_S: u32 = 10;
const QR: u8 = 0x80;
const OPCODE: u8 = 0x78;
const AA: u8 = 0x04;
const RD: u8 = 0x01;
const NAME_AT_QUESTION: [u8; 2] = [0xc0, HEADER as u8];

/// The answer to `query`: `ip` for an A question, no records for any other.
pub fn answer(query: &[u8], ip: Ipv4Addr) -> Option<Vec<u8>> {
    if query.len() < HEADER || query[2] & (QR | OPCODE) != 0 || query[4..6] != [0, 1] {
        return None;
    }
    let mut end = HEADER;
    loop {
        let len = usize::from(*query.get(end)?);
        // A question's name is never compressed.
        if len & 0xc0 != 0 {
            return None;
        }
        end += 1 + len;
        if len == 0 {
            break;
        }
    }
    let fixed = query.get(end..end + 4)?;
    let kind = u16::from_be_bytes([fixed[0], fixed[1]]);
    let class = u16::from_be_bytes([fixed[2], fixed[3]]);
    end += 4;
    let a = class == CLASS_IN && matches!(kind, TYPE_A | TYPE_ANY);
    let mut out = Vec::with_capacity(end + 16);
    out.extend_from_slice(&query[..2]);
    out.push(QR | AA | (query[2] & RD));
    out.push(0);
    out.extend_from_slice(&[0, 1, 0, u8::from(a), 0, 0, 0, 0]);
    out.extend_from_slice(&query[HEADER..end]);
    if a {
        out.extend_from_slice(&NAME_AT_QUESTION);
        out.extend_from_slice(&TYPE_A.to_be_bytes());
        out.extend_from_slice(&CLASS_IN.to_be_bytes());
        out.extend_from_slice(&TTL_S.to_be_bytes());
        out.extend_from_slice(&4u16.to_be_bytes());
        out.extend_from_slice(&ip.octets());
    }
    Some(out)
}

/// Answers on `ip` until aborted.
pub async fn serve(ip: Ipv4Addr) {
    let socket = match tokio::net::UdpSocket::bind(SocketAddr::from((ip, PORT))).await {
        Ok(socket) => socket,
        Err(err) => return log(format_args!("wifi: dns: {err}")),
    };
    let mut buf = [0u8; 512];
    loop {
        let (n, from) = match socket.recv_from(&mut buf).await {
            Ok(got) => got,
            Err(err) => return log(format_args!("wifi: dns: {err}")),
        };
        if let Some(out) = answer(&buf[..n], ip)
            && let Err(err) = socket.send_to(&out, from).await
        {
            log(format_args!("wifi: dns: {err}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IP: Ipv4Addr = Ipv4Addr::new(10, 42, 0, 1);

    fn query(name: &str, kind: u16) -> Vec<u8> {
        let mut q = vec![0xab, 0xcd, RD, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        for label in name.split('.') {
            q.push(label.len() as u8);
            q.extend_from_slice(label.as_bytes());
        }
        q.push(0);
        q.extend_from_slice(&kind.to_be_bytes());
        q.extend_from_slice(&CLASS_IN.to_be_bytes());
        q
    }

    #[test]
    fn any_name_is_the_speaker() {
        let q = query("connectivitycheck.gstatic.com", TYPE_A);
        let a = answer(&q, IP).unwrap();
        assert_eq!(&a[..2], &[0xab, 0xcd]);
        assert_eq!(a[2], QR | AA | RD);
        assert_eq!(&a[4..8], &[0, 1, 0, 1]);
        assert_eq!(&a[HEADER..q.len()], &q[HEADER..]);
        assert_eq!(&a[a.len() - 4..], &[10, 42, 0, 1]);
        assert_eq!(a.len(), q.len() + 16);
    }

    #[test]
    fn other_questions_get_no_records_and_junk_no_answer() {
        let a = answer(&query("captive.apple.com", 28), IP).unwrap();
        assert_eq!(&a[6..8], &[0, 0], "no AAAA");
        let mut response = query("x.ru", TYPE_A);
        response[2] |= QR;
        assert!(answer(&response, IP).is_none());
        assert!(answer(&[0u8; 5], IP).is_none());
        let mut cut = query("example.com", TYPE_A);
        cut.truncate(cut.len() - 3);
        assert!(answer(&cut, IP).is_none());
    }
}
