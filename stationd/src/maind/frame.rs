//! Frames of maind's local IPC: `u32 LE` length, then a `QuasarMessage` in
//! its envelope form, the submessage serialized in `payload` and its number
//! in `type`.

use std::fmt;

use prost::Message;
use tokio::io::{AsyncRead, AsyncReadExt};

/// The largest frame accepted; the biggest one expected, VQE_INFO, is ~12 KB.
pub const MAX_LEN: u32 = 64 * 1024;

/// Payloads on :9875 may carry the user's OAuth token, so `Debug` shows
/// only the type and the length.
#[derive(Clone, PartialEq, Message)]
#[prost(skip_debug)]
pub struct Envelope {
    #[prost(bytes = "vec", tag = "252")]
    pub payload: Vec<u8>,
    #[prost(int32, tag = "253")]
    pub kind: i32,
}

impl fmt::Debug for Envelope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "type {} ({} B)", self.kind, self.payload.len())
    }
}

pub fn encode(kind: i32, payload: &[u8]) -> Vec<u8> {
    let body = Envelope {
        payload: payload.to_vec(),
        kind,
    }
    .encode_to_vec();
    let mut frame = (body.len() as u32).to_le_bytes().to_vec();
    frame.extend(body);
    frame
}

/// Reads one frame; `None` when the peer closed between frames.
pub async fn read(stream: &mut (impl AsyncRead + Unpin)) -> std::io::Result<Option<Envelope>> {
    let len = match stream.read_u32_le().await {
        Ok(len) => len,
        Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => return Err(err),
    };
    if len > MAX_LEN {
        return Err(std::io::Error::other(format!("frame of {len} B")));
    }
    let mut body = vec![0; len as usize];
    stream.read_exact(&mut body).await?;
    // prost's errors name fields, never their contents.
    Envelope::decode(body.as_slice())
        .map(Some)
        .map_err(std::io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    #[tokio::test]
    async fn reassembles_a_frame_cut_into_pieces() {
        let frame = encode(158, &[7; 3000]);
        // A tiny pipe makes every read return a few bytes only.
        let (mut tx, mut rx) = tokio::io::duplex(7);
        let writer = tokio::spawn(async move {
            for piece in frame.chunks(5) {
                tx.write_all(piece).await.unwrap();
            }
        });
        let got = read(&mut rx).await.unwrap().unwrap();
        writer.await.unwrap();
        assert_eq!((got.kind, got.payload), (158, vec![7; 3000]));
        assert!(read(&mut rx).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn refuses_an_oversized_frame() {
        let mut data: &[u8] = &(MAX_LEN + 1).to_le_bytes();
        assert!(read(&mut data).await.is_err());
    }

    #[test]
    fn debug_hides_the_payload() {
        let env = Envelope {
            payload: b"fake-oauth-token".to_vec(),
            kind: 210,
        };
        assert_eq!(format!("{env:?}"), "type 210 (16 B)");
    }
}
