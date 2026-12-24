//! Yandex OAuth2 client (`authd` equivalent) and `/data/quasar/account_storage.dat`
//! protobuf storage.
//!
//! Protobuf layout of `quasar.proto.AccountStorage` / `AccountInfo` (verified
//! against `maind` `0x9bc41a` and live `account_storage.dat`):
//!   - `AccountStorage { repeated AccountInfo accounts = 1; uint64 active_uid = 2; }`
//!   - `AccountInfo { uint64 id = 1; string auth_token = 2; string x_token = 3;
//!                    string refresh_token = 4; uint64 x_token_expires_at = 5;
//!                    int32 account_type = 6; }`

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use prost::Message;
use serde::Deserialize;

/// OAuth client credentials from Station Lite `quasar.cfg` (`authd` section).
#[derive(Clone)]
pub struct AuthEndpoints {
    pub passport_url: String,
    pub code_url: String,
    pub login_url: String,
    pub x_token_client_id: String,
    pub x_token_client_secret: String,
    pub auth_token_client_id: String,
    pub auth_token_client_secret: String,
    pub device_name: String,
}

impl Default for AuthEndpoints {
    fn default() -> Self {
        Self {
            passport_url: "https://oauth.yandex.ru".into(),
            code_url: "https://mobileproxy.passport.yandex.net".into(),
            login_url: "https://login.yandex.ru".into(),
            x_token_client_id: "ee06d0aa5b0b4fbe8ae476bb33d13721".into(),
            x_token_client_secret: "8308d2ea7299475a84be851fe32a57d3".into(),
            auth_token_client_id: "0f7488e7bfdf49be85c64158f2b67c6c".into(),
            auth_token_client_secret: "8e9800ee9c9f4a5db6933b8fb88fef6a".into(),
            device_name: "Яндекс.Станция Лайт".into(),
        }
    }
}

impl fmt::Debug for AuthEndpoints {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthEndpoints")
            .field("passport_url", &self.passport_url)
            .field("code_url", &self.code_url)
            .field("login_url", &self.login_url)
            .field("device_name", &self.device_name)
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, prost::Enumeration)]
#[repr(i32)]
pub enum AccountType {
    Undefined = 0,
    Owner = 1,
    Guest = 2,
}

/// `quasar.proto.AccountStorage` stored in `/data/quasar/account_storage.dat`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct AccountStorage {
    #[prost(message, repeated, tag = "1")]
    pub accounts: Vec<AccountInfo>,
    #[prost(uint64, tag = "2")]
    pub active_uid: u64,
}

/// `quasar.proto.AccountInfo` — tokens are NEVER printed in `Debug`.
/// Verified against live `/data/quasar/account_storage.dat` and `quasar.yandex.net`:
/// tag 2 is `x_token` (Passport client), tag 3 is `auth_token` (Quasar/Alice client).
#[derive(Clone, PartialEq, prost::Message)]
pub struct AccountInfo {
    #[prost(uint64, tag = "1")]
    pub id: u64,
    #[prost(string, tag = "2")]
    pub x_token: String,
    #[prost(string, tag = "3")]
    pub auth_token: String,
    #[prost(string, tag = "4")]
    pub refresh_token: String,
    #[prost(uint64, tag = "5")]
    pub x_token_expires_at: u64,
    #[prost(enumeration = "AccountType", tag = "6")]
    pub account_type: i32,
}

impl AccountStorage {
    pub fn load(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
        Self::decode(bytes.as_slice()).with_context(|| format!("decode {}", path.display()))
    }

    pub fn save_atomic(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("dat.tmp");
        std::fs::write(&tmp, self.encode_to_vec())
            .with_context(|| format!("write {}", tmp.display()))?;
        std::fs::rename(&tmp, path)
            .with_context(|| format!("rename {} -> {}", tmp.display(), path.display()))?;
        Ok(())
    }

    pub fn active(&self) -> Option<&AccountInfo> {
        self.accounts
            .iter()
            .find(|a| a.id == self.active_uid)
            .or_else(|| self.accounts.first())
    }

    pub fn active_mut(&mut self) -> Option<&mut AccountInfo> {
        let uid = self.active_uid;
        if let Some(pos) = self.accounts.iter().position(|a| a.id == uid) {
            return self.accounts.get_mut(pos);
        }
        self.accounts.first_mut()
    }

    pub fn upsert(&mut self, info: AccountInfo, make_active: bool) {
        let uid = info.id;
        if let Some(existing) = self.accounts.iter_mut().find(|a| a.id == uid) {
            *existing = info;
        } else {
            self.accounts.push(info);
        }
        if make_active || self.active_uid == 0 {
            self.active_uid = uid;
        }
    }
}

/// Redacted view of active credentials.
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    pub uid: u64,
    pub auth_token: String,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("uid", &self.uid)
            .field("auth_token", &"<redacted>")
            .finish()
    }
}

#[derive(Debug, Deserialize)]
pub struct TokenResponse {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub expires_in: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct LoginInfo {
    id: String,
}

/// Manages OAuth2 exchanges, token refreshes, and `account_storage.dat`.
pub struct AuthManager {
    http: reqwest::Client,
    endpoints: AuthEndpoints,
    device_id: String,
    storage_path: PathBuf,
    state: RwLock<AccountStorage>,
}

impl AuthManager {
    pub fn new(
        http: reqwest::Client,
        endpoints: AuthEndpoints,
        device_id: impl Into<String>,
        storage_path: impl Into<PathBuf>,
    ) -> Self {
        let storage_path = storage_path.into();
        let state = AccountStorage::load(&storage_path).unwrap_or_default();
        Self {
            http,
            endpoints,
            device_id: device_id.into(),
            storage_path,
            state: RwLock::new(state),
        }
    }

    /// Returns currently stored active credentials (without network I/O).
    pub fn credentials(&self) -> Option<Credentials> {
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        let acc = guard.active()?;
        let token = if !acc.auth_token.is_empty() {
            acc.auth_token.clone()
        } else if !acc.x_token.is_empty() {
            acc.x_token.clone()
        } else {
            return None;
        };
        Some(Credentials {
            uid: acc.id,
            auth_token: token,
        })
    }

    /// Exchanges an authorization code (from BLE setup / app pairing) for `x_token`
    /// + `refresh_token`, derives `auth_token`, fetches UID, and persists account.
    pub async fn link_with_code(&self, code: &str, is_owner: bool) -> Result<Credentials> {
        let x_resp = self.exchange_code_for_x_token(code).await?;
        let auth_resp = self
            .exchange_x_token_for_auth_token(&x_resp.access_token)
            .await?;
        let uid = self.fetch_uid(&auth_resp.access_token).await?;
        let expires_at = unix_now().saturating_add(x_resp.expires_in.unwrap_or(86_400 * 30));
        let info = AccountInfo {
            id: uid,
            auth_token: auth_resp.access_token.clone(),
            x_token: x_resp.access_token,
            refresh_token: x_resp.refresh_token.unwrap_or_default(),
            x_token_expires_at: expires_at,
            account_type: if is_owner {
                AccountType::Owner as i32
            } else {
                AccountType::Guest as i32
            },
        };
        {
            let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
            guard.upsert(info, true);
            guard.save_atomic(&self.storage_path)?;
        }
        Ok(Credentials {
            uid,
            auth_token: auth_resp.access_token,
        })
    }

    /// Refreshes the active account's `x_token` (if `refresh_token` is present)
    /// and obtains a fresh `auth_token`, persisting updates to `account_storage.dat`.
    pub async fn refresh_active(&self) -> Result<Credentials> {
        let current = {
            let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
            guard
                .active()
                .cloned()
                .context("no active Yandex account")?
        };
        let mut x_token = current.x_token.clone();
        let mut refresh_token = current.refresh_token.clone();
        let mut expires_at = current.x_token_expires_at;

        if !refresh_token.is_empty() && unix_now().saturating_add(3600) >= expires_at {
            let refreshed = self.refresh_x_token(&refresh_token).await?;
            x_token = refreshed.access_token;
            if let Some(rt) = refreshed.refresh_token.filter(|s| !s.is_empty()) {
                refresh_token = rt;
            }
            expires_at = unix_now().saturating_add(refreshed.expires_in.unwrap_or(86_400 * 30));
        }

        if x_token.is_empty() {
            bail!("cannot refresh auth_token: missing x_token");
        }
        let auth_resp = self.exchange_x_token_for_auth_token(&x_token).await?;
        let new_auth = auth_resp.access_token;
        {
            let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
            if let Some(acc) = guard.active_mut() {
                acc.x_token = x_token;
                acc.refresh_token = refresh_token;
                acc.x_token_expires_at = expires_at;
                acc.auth_token = new_auth.clone();
            }
            guard.save_atomic(&self.storage_path)?;
        }
        Ok(Credentials {
            uid: current.id,
            auth_token: new_auth,
        })
    }

    pub async fn exchange_code_for_x_token(&self, code: &str) -> Result<TokenResponse> {
        let url = format!(
            "{}/token",
            self.endpoints.passport_url.trim_end_matches('/')
        );
        let form = [
            ("grant_type", "authorization_code"),
            ("code", code),
            ("client_id", &self.endpoints.x_token_client_id),
            ("client_secret", &self.endpoints.x_token_client_secret),
            ("device_id", &self.device_id),
            ("device_name", &self.endpoints.device_name),
        ];
        self.post_token(&url, &form).await
    }

    pub async fn refresh_x_token(&self, refresh_token: &str) -> Result<TokenResponse> {
        let url = format!(
            "{}/token",
            self.endpoints.passport_url.trim_end_matches('/')
        );
        let form = [
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", &self.endpoints.x_token_client_id),
            ("client_secret", &self.endpoints.x_token_client_secret),
        ];
        self.post_token(&url, &form).await
    }

    pub async fn exchange_x_token_for_auth_token(&self, x_token: &str) -> Result<TokenResponse> {
        let url = format!(
            "{}/token",
            self.endpoints.passport_url.trim_end_matches('/')
        );
        let form = [
            ("grant_type", "x-token"),
            ("access_token", x_token),
            ("client_id", &self.endpoints.auth_token_client_id),
            ("client_secret", &self.endpoints.auth_token_client_secret),
            ("device_id", &self.device_id),
            ("device_name", &self.endpoints.device_name),
        ];
        self.post_token(&url, &form).await
    }

    pub async fn revoke_token(&self, access_token: &str) -> Result<()> {
        let url = format!(
            "{}/revoke_token",
            self.endpoints.passport_url.trim_end_matches('/')
        );
        let body = encode_form(&[
            ("access_token", access_token),
            ("client_id", &self.endpoints.auth_token_client_id),
            ("client_secret", &self.endpoints.auth_token_client_secret),
        ]);
        let resp = self
            .http
            .post(&url)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await
            .context("revoke_token request")?;
        if !resp.status().is_success() {
            bail!("revoke_token HTTP {}", resp.status());
        }
        Ok(())
    }

    pub async fn fetch_uid(&self, auth_token: &str) -> Result<u64> {
        let url = format!(
            "{}/info?format=json",
            self.endpoints.login_url.trim_end_matches('/')
        );
        let info: LoginInfo = self
            .http
            .get(&url)
            .header("Authorization", format!("OAuth {auth_token}"))
            .send()
            .await
            .context("login info request")?
            .error_for_status()
            .context("login info status")?
            .json()
            .await
            .context("parse login info")?;
        info.id.parse::<u64>().context("parse Yandex uid")
    }

    async fn post_token(&self, url: &str, form: &[(&str, &str)]) -> Result<TokenResponse> {
        let resp = self
            .http
            .post(url)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(encode_form(form))
            .send()
            .await
            .with_context(|| format!("POST {url}"))?;
        let status = resp.status();
        if !status.is_success() {
            bail!("OAuth {url} returned HTTP {status}");
        }
        resp.json::<TokenResponse>()
            .await
            .context("parse OAuth TokenResponse")
    }
}

fn encode_form(fields: &[(&str, &str)]) -> String {
    fields
        .iter()
        .map(|(k, v)| {
            format!(
                "{}={}",
                crate::yandex::keymaster::percent_encode_rfc3986(k),
                crate::yandex::keymaster::percent_encode_rfc3986(v)
            )
        })
        .collect::<Vec<_>>()
        .join("&")
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{body_string_contains, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn account_storage_roundtrips_and_redacts_credentials() {
        let dir = std::env::temp_dir().join(format!("stationd-auth-{}", uuid::Uuid::new_v4()));
        let file = dir.join("account_storage.dat");
        let mut storage = AccountStorage::default();
        storage.upsert(
            AccountInfo {
                id: 123456789,
                auth_token: "secret-auth-tok".into(),
                x_token: "secret-x-tok".into(),
                refresh_token: "secret-ref-tok".into(),
                x_token_expires_at: 1_900_000_000,
                account_type: AccountType::Owner as i32,
            },
            true,
        );
        storage.save_atomic(&file).unwrap();
        let loaded = AccountStorage::load(&file).unwrap();
        assert_eq!(loaded, storage);
        assert_eq!(loaded.active().unwrap().id, 123456789);

        let creds = Credentials {
            uid: 123456789,
            auth_token: "secret-auth-tok".into(),
        };
        let dbg = format!("{creds:?}");
        assert!(!dbg.contains("secret-auth-tok"), "{dbg}");
        assert!(dbg.contains("<redacted>"), "{dbg}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn links_account_and_refreshes_tokens_against_oauth_endpoints() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let server = MockServer::start().await;

        Mock::given(method("POST"))
            .and(path("/token"))
            .and(body_string_contains("grant_type=authorization_code"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "x-tok-1",
                "refresh_token": "ref-tok-1",
                "expires_in": 60
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/token"))
            .and(body_string_contains("grant_type=refresh_token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "x-tok-2",
                "refresh_token": "ref-tok-2",
                "expires_in": 86400
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/token"))
            .and(body_string_contains("grant_type=x-token"))
            .and(body_string_contains("access_token=x-tok-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "auth-tok-1",
                "expires_in": 3600
            })))
            .mount(&server)
            .await;

        Mock::given(method("POST"))
            .and(path("/token"))
            .and(body_string_contains("grant_type=x-token"))
            .and(body_string_contains("access_token=x-tok-2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "auth-tok-2",
                "expires_in": 3600
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/info"))
            .and(header("authorization", "OAuth auth-tok-1"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id": "424242"
            })))
            .mount(&server)
            .await;

        let dir = std::env::temp_dir().join(format!("stationd-auth2-{}", uuid::Uuid::new_v4()));
        let endpoints = AuthEndpoints {
            passport_url: server.uri(),
            code_url: server.uri(),
            login_url: server.uri(),
            ..AuthEndpoints::default()
        };
        let mgr = AuthManager::new(
            reqwest::Client::new(),
            endpoints,
            "L00TDT400B0VCB",
            dir.join("account_storage.dat"),
        );

        let linked = mgr.link_with_code("pair-code-123", true).await.unwrap();
        assert_eq!(linked.uid, 424242);
        assert_eq!(linked.auth_token, "auth-tok-1");

        // expires_in=60 is within the 3600s refresh window, so refresh_active triggers refresh_token + x-token
        let refreshed = mgr.refresh_active().await.unwrap();
        assert_eq!(refreshed.uid, 424242);
        assert_eq!(refreshed.auth_token, "auth-tok-2");

        let persisted = AccountStorage::load(&dir.join("account_storage.dat")).unwrap();
        assert_eq!(persisted.active().unwrap().refresh_token, "ref-tok-2");
        let _ = std::fs::remove_dir_all(dir);
    }
}
