//! The password of the panel and stateless session tokens.
//!
//! A token is `EXPIRY.MAC`, the MAC keyed by the password, so sessions survive
//! a restart and end when the password changes.

use std::io::ErrorKind;
use std::path::Path;

use anyhow::{Context, anyhow};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use stationd_helpers::fs::write_atomic;

pub const SESSION_TTL_S: u64 = 30 * 24 * 3600;
const LOGIN: &[u8] = b"stationd login";
const PASSWORD_FILE: &str = "keys/ui-password";
const PASSWORD_CHARS: usize = 12;
/// 32 of them, none easy to take for another.
const ALPHABET: &[u8; 32] = b"abcdefghijkmnpqrstuvwxyz23456789";

pub struct Auth {
    key: hmac::Key,
}

impl Auth {
    /// With the password kept in `dir`, made at the first start.
    pub fn load(dir: &Path) -> anyhow::Result<Self> {
        let path = dir.join(PASSWORD_FILE);
        let kept = match std::fs::read_to_string(&path) {
            Err(err) if err.kind() == ErrorKind::NotFound => String::new(),
            read => read.with_context(|| format!("read {}", path.display()))?,
        };
        if !kept.trim().is_empty() {
            return Ok(Self::new(kept.trim()));
        }
        let made = new_password()?;
        write_atomic(&path, format!("{made}\n").as_bytes(), true)
            .with_context(|| format!("write {}", path.display()))?;
        Ok(Self::new(&made))
    }

    fn new(password: &str) -> Self {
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

fn new_password() -> anyhow::Result<String> {
    let mut bytes = [0; PASSWORD_CHARS];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow!("no randomness for the password"))?;
    Ok(bytes
        .iter()
        .map(|b| char::from(ALPHABET[usize::from(*b) % ALPHABET.len()]))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use stationd_helpers::testing::temp_dir;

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

    #[test]
    fn a_password_is_made_once_and_never_an_empty_one() {
        let dir = temp_dir("panel-password");
        let path = dir.join(PASSWORD_FILE);
        Auth::load(&dir).unwrap();
        let made = std::fs::read_to_string(&path).unwrap();
        assert_eq!(made.trim().len(), PASSWORD_CHARS);
        assert!(Auth::load(&dir).unwrap().password_matches(made.trim()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        std::fs::write(&path, "\n").unwrap();
        assert!(!Auth::load(&dir).unwrap().password_matches(""));
        assert_ne!(std::fs::read_to_string(&path).unwrap(), "\n");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
