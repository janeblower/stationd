//! Yandex OAuth2 client (`authd` equivalent) and `/data/quasar/account_storage.dat`
//! protobuf storage.
//!
//! Protobuf layout of `quasar.proto.AccountStorage` / `AccountInfo` (verified
//! against `maind` `0x9bc41a` and live `account_storage.dat`):
//!   - `AccountStorage { repeated AccountInfo accounts = 1; uint64 active_uid = 2; }`
//!   - `AccountInfo { uint64 id = 1; string x_token = 2; string auth_token = 3;
//!                    string refresh_token = 4; uint64 x_token_expires_at = 5;
//!                    int32 account_type = 6; }`

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use prost::Message;
use serde::Deserialize;

use crate::legacy::HTTP_TIMEOUT;
use stationd_helpers::fs::write_atomic;
use stationd_helpers::journal::log;

/// An `x_token` with less than this left is refreshed ahead of time.
const REFRESH_AHEAD_S: u64 = 3_600;
const X_TOKEN_TTL_S: u64 = 30 * 86_400;
/// The shortest time between two refreshes that worked: the cloud may go on
/// refusing the fresh token too.
const REFRESH_EVERY: Duration = Duration::from_secs(5 * 60);
const REFRESH_RETRY: Duration = Duration::from_secs(30);
const REFRESH_RETRY_MAX: Duration = Duration::from_secs(60 * 60);

/// The cloud refused the token itself, so a new one may help.
#[derive(Debug, thiserror::Error)]
#[error("token refused: {0}")]
pub struct TokenRefused(pub String);

/// OAuth client credentials from Station Lite `quasar.cfg` (`authd` section).
#[derive(Clone)]
pub struct AuthEndpoints {
    pub passport_url: String,
    pub x_token_client_id: String,
    pub x_token_client_secret: String,
    pub auth_token_client_id: String,
    pub auth_token_client_secret: String,
    pub device_name: String,
}

impl AuthEndpoints {
    pub fn new(device_name: impl Into<String>) -> Self {
        Self {
            passport_url: "https://oauth.yandex.ru".into(),
            x_token_client_id: "ee06d0aa5b0b4fbe8ae476bb33d13721".into(),
            x_token_client_secret: "8308d2ea7299475a84be851fe32a57d3".into(),
            auth_token_client_id: "0f7488e7bfdf49be85c64158f2b67c6c".into(),
            auth_token_client_secret: "8e9800ee9c9f4a5db6933b8fb88fef6a".into(),
            device_name: device_name.into(),
        }
    }
}

impl fmt::Debug for AuthEndpoints {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthEndpoints")
            .field("passport_url", &self.passport_url)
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
        write_atomic(path, &self.encode_to_vec(), true)
            .with_context(|| format!("write {}", path.display()))
    }

    pub fn active(&self) -> Option<&AccountInfo> {
        self.accounts
            .iter()
            .find(|a| a.id == self.active_uid)
            .or_else(|| self.accounts.first())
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

/// When the tokens may be refreshed next, and which one the cloud refused.
#[derive(Default)]
struct Refresh {
    not_before: Option<Instant>,
    failures: u32,
    refused: Option<String>,
}

/// Manages OAuth2 exchanges, token refreshes, and `account_storage.dat`.
pub struct AuthManager {
    http: reqwest::Client,
    endpoints: AuthEndpoints,
    device_id: String,
    storage_path: PathBuf,
    state: RwLock<AccountStorage>,
    refresh: tokio::sync::Mutex<Refresh>,
}

impl AuthManager {
    pub fn new(
        http: reqwest::Client,
        endpoints: AuthEndpoints,
        device_id: impl Into<String>,
        storage_path: impl Into<PathBuf>,
    ) -> Result<Self> {
        let storage_path = storage_path.into();
        let state = AccountStorage::load(&storage_path)?;
        if state.active().is_none() {
            bail!("no Yandex account in {}", storage_path.display());
        }
        Ok(Self {
            http,
            endpoints,
            device_id: device_id.into(),
            storage_path,
            state: RwLock::new(state),
            refresh: tokio::sync::Mutex::default(),
        })
    }

    /// Returns currently stored active credentials (without network I/O).
    pub fn credentials(&self) -> Option<Credentials> {
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        let acc = guard.active()?;
        (!acc.auth_token.is_empty()).then(|| Credentials {
            uid: acc.id,
            auth_token: acc.auth_token.clone(),
        })
    }

    /// The credentials for a new request, refreshed first when they are
    /// missing, about to expire or refused by the cloud. While the refresh
    /// fails, the stored ones are given.
    pub async fn fresh_credentials(&self) -> Option<Credentials> {
        let mut refresh = self.refresh.lock().await;
        let waits = refresh.not_before.is_some_and(|at| Instant::now() < at);
        if !waits && self.stale(refresh.refused.as_deref()) {
            let pause = match self.refresh_active().await {
                Ok(_) => {
                    *refresh = Refresh::default();
                    REFRESH_EVERY
                }
                Err(err) => {
                    log(format_args!("yandex auth: refresh failed: {err:#}"));
                    let pause = REFRESH_RETRY.saturating_mul(1 << refresh.failures.min(16));
                    refresh.failures += 1;
                    pause.min(REFRESH_RETRY_MAX)
                }
            };
            refresh.not_before = Some(Instant::now() + pause);
        }
        drop(refresh);
        self.credentials()
    }

    /// Notes that the cloud refused `auth_token`, for the next
    /// [`Self::fresh_credentials`].
    pub async fn refused(&self, auth_token: &str) {
        self.refresh.lock().await.refused = Some(auth_token.to_owned());
    }

    fn stale(&self, refused: Option<&str>) -> bool {
        let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
        guard.active().is_some_and(|acc| {
            acc.auth_token.is_empty()
                || refused == Some(acc.auth_token.as_str())
                || (acc.x_token_expires_at > 0 && expires_soon(acc.x_token_expires_at))
        })
    }

    /// Refreshes the active account's `x_token` when it is about to expire or
    /// refused, and obtains a fresh `auth_token`.
    pub async fn refresh_active(&self) -> Result<Credentials> {
        let current = {
            let guard = self.state.read().unwrap_or_else(|e| e.into_inner());
            guard
                .active()
                .cloned()
                .context("no active Yandex account")?
        };
        let renewable = !current.refresh_token.is_empty();
        let mut renewed = false;
        let mut x_token = current.x_token.clone();
        if renewable && (x_token.is_empty() || expires_soon(current.x_token_expires_at)) {
            x_token = self.renew_x_token(&current).await?;
            renewed = true;
        }
        if x_token.is_empty() {
            bail!("cannot refresh auth_token: missing x_token");
        }
        let auth_token = match self.exchange_x_token_for_auth_token(&x_token).await {
            Err(err) if renewable && !renewed && err.is::<TokenRefused>() => {
                x_token = self.renew_x_token(&current).await?;
                self.exchange_x_token_for_auth_token(&x_token).await?
            }
            exchanged => exchanged?,
        }
        .access_token;
        self.update(current.id, |acc| acc.auth_token.clone_from(&auth_token))?;
        Ok(Credentials {
            uid: current.id,
            auth_token,
        })
    }

    /// Trades the refresh token for a new `x_token`. Both are saved at once:
    /// the old refresh token no longer works.
    async fn renew_x_token(&self, account: &AccountInfo) -> Result<String> {
        let new = self.refresh_x_token(&account.refresh_token).await?;
        let expires_at = unix_now().saturating_add(new.expires_in.unwrap_or(X_TOKEN_TTL_S));
        self.update(account.id, |acc| {
            acc.x_token.clone_from(&new.access_token);
            acc.x_token_expires_at = expires_at;
            if let Some(rotated) = new.refresh_token.filter(|t| !t.is_empty()) {
                acc.refresh_token = rotated;
            }
        })?;
        Ok(new.access_token)
    }

    fn update(&self, id: u64, change: impl FnOnce(&mut AccountInfo)) -> Result<()> {
        let mut guard = self.state.write().unwrap_or_else(|e| e.into_inner());
        if let Some(acc) = guard.accounts.iter_mut().find(|a| a.id == id) {
            change(acc);
        }
        guard.save_atomic(&self.storage_path)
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

    async fn post_token(&self, url: &str, form: &[(&str, &str)]) -> Result<TokenResponse> {
        let resp = self
            .http
            .post(url)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(encode_form(form))
            .timeout(HTTP_TIMEOUT)
            .send()
            .await
            .with_context(|| format!("POST {url}"))?;
        let status = resp.status();
        if matches!(status.as_u16(), 400 | 401 | 403) {
            return Err(TokenRefused(format!("OAuth HTTP {status}")).into());
        }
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
                crate::keymaster::percent_encode_rfc3986(k),
                crate::keymaster::percent_encode_rfc3986(v)
            )
        })
        .collect::<Vec<_>>()
        .join("&")
}

fn expires_soon(at: u64) -> bool {
    unix_now().saturating_add(REFRESH_AHEAD_S) >= at
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn account_storage_roundtrips_and_redacts_credentials() {
        let dir = std::env::temp_dir().join(format!("stationd-auth-{}", uuid::Uuid::new_v4()));
        let file = dir.join("account_storage.dat");
        let storage = AccountStorage {
            accounts: vec![AccountInfo {
                id: 123456789,
                auth_token: "secret-auth-tok".into(),
                x_token: "secret-x-tok".into(),
                refresh_token: "secret-ref-tok".into(),
                x_token_expires_at: 1_900_000_000,
                account_type: AccountType::Owner as i32,
            }],
            active_uid: 123456789,
        };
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

    struct Cloud {
        server: MockServer,
        dir: PathBuf,
    }

    impl Cloud {
        async fn new() -> Self {
            let _ = rustls::crypto::ring::default_provider().install_default();
            Self {
                server: MockServer::start().await,
                dir: std::env::temp_dir().join(format!("stationd-auth-{}", uuid::Uuid::new_v4())),
            }
        }

        fn manager(&self, x_token_expires_at: u64) -> AuthManager {
            let file = self.dir.join("account_storage.dat");
            AccountStorage {
                accounts: vec![AccountInfo {
                    id: 424242,
                    auth_token: "auth-tok-1".into(),
                    x_token: "x-tok-1".into(),
                    refresh_token: "ref-tok-1".into(),
                    x_token_expires_at,
                    account_type: AccountType::Owner as i32,
                }],
                active_uid: 424242,
            }
            .save_atomic(&file)
            .unwrap();
            let endpoints = AuthEndpoints {
                passport_url: self.server.uri(),
                ..AuthEndpoints::new("Лайт")
            };
            AuthManager::new(reqwest::Client::new(), endpoints, "L00TEST0000001", file).unwrap()
        }

        async fn answer(&self, grant: &str, token: &str, with: ResponseTemplate, times: u64) {
            Mock::given(method("POST"))
                .and(path("/token"))
                .and(body_string_contains(format!("grant_type={grant}")))
                .and(body_string_contains(format!("={token}")))
                .respond_with(with)
                .expect(times)
                .mount(&self.server)
                .await;
        }

        fn stored(&self) -> AccountInfo {
            let storage = AccountStorage::load(&self.dir.join("account_storage.dat")).unwrap();
            storage.active().unwrap().clone()
        }
    }

    impl Drop for Cloud {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn tokens(access: &str) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "access_token": access,
            "refresh_token": "ref-tok-2",
            "expires_in": 86400
        }))
    }

    #[tokio::test]
    async fn an_expiring_x_token_is_refreshed_once() {
        let cloud = Cloud::new().await;
        cloud
            .answer("refresh_token", "ref-tok-1", tokens("x-tok-2"), 1)
            .await;
        cloud
            .answer("x-token", "x-tok-2", tokens("auth-tok-2"), 1)
            .await;
        let mgr = cloud.manager(unix_now() + 60);
        for _ in 0..2 {
            let creds = mgr.fresh_credentials().await.unwrap();
            assert_eq!(creds.auth_token, "auth-tok-2");
        }
        let stored = cloud.stored();
        assert_eq!(stored.refresh_token, "ref-tok-2");
        assert_eq!(stored.auth_token, "auth-tok-2");
    }

    #[tokio::test]
    async fn a_refused_token_is_replaced_but_not_over_and_over() {
        let cloud = Cloud::new().await;
        cloud
            .answer("x-token", "x-tok-1", tokens("auth-tok-2"), 1)
            .await;
        let mgr = cloud.manager(unix_now() + 86_400);
        assert_eq!(
            mgr.fresh_credentials().await.unwrap().auth_token,
            "auth-tok-1"
        );
        for refused in ["auth-tok-1", "auth-tok-2"] {
            mgr.refused(refused).await;
            let creds = mgr.fresh_credentials().await.unwrap();
            assert_eq!(creds.auth_token, "auth-tok-2");
        }
    }

    #[tokio::test]
    async fn a_refused_x_token_is_renewed() {
        let cloud = Cloud::new().await;
        cloud
            .answer("x-token", "x-tok-1", ResponseTemplate::new(400), 1)
            .await;
        cloud
            .answer("refresh_token", "ref-tok-1", tokens("x-tok-2"), 1)
            .await;
        cloud
            .answer("x-token", "x-tok-2", tokens("auth-tok-2"), 1)
            .await;
        let mgr = cloud.manager(unix_now() + 86_400);
        assert_eq!(mgr.refresh_active().await.unwrap().auth_token, "auth-tok-2");
    }

    #[tokio::test]
    async fn a_rotated_refresh_token_outlives_a_failed_exchange() {
        let cloud = Cloud::new().await;
        cloud
            .answer("refresh_token", "ref-tok-1", tokens("x-tok-2"), 1)
            .await;
        cloud
            .answer("x-token", "x-tok-2", ResponseTemplate::new(500), 1)
            .await;
        let mgr = cloud.manager(unix_now() + 60);
        for _ in 0..2 {
            let creds = mgr.fresh_credentials().await.unwrap();
            assert_eq!(creds.auth_token, "auth-tok-1", "the stored one until then");
        }
        let stored = cloud.stored();
        assert_eq!(stored.refresh_token, "ref-tok-2");
        assert_eq!(stored.x_token, "x-tok-2");
    }
}
