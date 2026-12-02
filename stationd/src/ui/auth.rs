//! Password login and stateless session tokens.
//!
//! A token is `EXPIRY.MAC`, the MAC keyed by the password, so sessions survive
//! the restart that applies a saved config and end when the password changes.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::hmac;

pub const SESSION_TTL_S: u64 = 30 * 24 * 3600;
const LOGIN: &[u8] = b"stationd login";

pub struct Auth {
    key: hmac::Key,
}

impl Auth {
    pub fn new(password: &str) -> Self {
        Self {
            key: hmac::Key::new(hmac::HMAC_SHA256, password.as_bytes()),
        }
    }

    /// Compares in constant time: both sides are reduced to a MAC first.
    pub fn password_matches(&self, given: &str) -> bool {
        let given = hmac::Key::new(hmac::HMAC_SHA256, given.as_bytes());
        hmac::verify(&self.key, LOGIN, hmac::sign(&given, LOGIN).as_ref()).is_ok()
    }

    pub fn issue(&self, now_s: u64) -> String {
        let expiry = now_s + SESSION_TTL_S;
        let mac = hmac::sign(&self.key, &session_message(expiry));
        format!("{expiry}.{}", URL_SAFE_NO_PAD.encode(mac.as_ref()))
    }

    pub fn session_valid(&self, token: &str, now_s: u64) -> bool {
        let Some((expiry, mac)) = token.split_once('.') else {
            return false;
        };
        let (Ok(expiry), Ok(mac)) = (expiry.parse::<u64>(), URL_SAFE_NO_PAD.decode(mac)) else {
            return false;
        };
        expiry > now_s && hmac::verify(&self.key, &session_message(expiry), &mac).is_ok()
    }
}

fn session_message(expiry: u64) -> Vec<u8> {
    format!("stationd session {expiry}").into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_the_password() {
        let auth = Auth::new("hunter2");
        assert!(auth.password_matches("hunter2"));
        assert!(!auth.password_matches("hunter3"));
        assert!(!auth.password_matches(""));
    }

    #[test]
    fn sessions_expire_and_cannot_be_forged() {
        let auth = Auth::new("hunter2");
        let token = auth.issue(1_000);
        assert!(auth.session_valid(&token, 1_001));
        assert!(!auth.session_valid(&token, 1_000 + SESSION_TTL_S));
        assert!(!Auth::new("other").session_valid(&token, 1_001));
        let (_, mac) = token.split_once('.').unwrap();
        let extended = format!("{}.{mac}", 1_000 + 2 * SESSION_TTL_S);
        assert!(!auth.session_valid(&extended, 1_001));
        assert!(!auth.session_valid("garbage", 1_001));
    }
}
