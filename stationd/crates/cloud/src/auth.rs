//! The account the stock firmware linked, and its tokens.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use prost::Message;
use serde::Deserialize;
use stationd_helpers::fs::write_atomic;
use stationd_helpers::journal::log;
use stationd_helpers::{http, lock};

use crate::Status;
use crate::identity::{Identity, Net};
use crate::keymaster::encode_pairs;

pub const STORAGE: &str = "/data/quasar/account_storage.dat";
pub const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_ANSWER: usize = 64 * 1024;
/// The shortest time between two refreshes that worked: the cloud may go on
/// refusing the fresh token too.
const REFRESH_EVERY: Duration = Duration::from_secs(5 * 60);
const RETRY: Duration = Duration::from_secs(30);
const RETRY_MAX: Duration = Duration::from_secs(60 * 60);

/// The cloud refused the token itself, so a new one may help.
#[derive(Debug, thiserror::Error)]
#[error("the token was refused: {0}")]
pub struct Refused(pub String);

/// `quasar.proto.AccountStorage`. All its fields are here: after a rollback
/// the stock firmware reads what was written back.
#[derive(Clone, PartialEq, prost::Message)]
pub struct Storage {
    #[prost(message, repeated, tag = "1")]
    pub accounts: Vec<Account>,
    #[prost(uint64, tag = "2")]
    pub current: u64,
    #[prost(uint64, optional, tag = "3")]
    pub active: Option<u64>,
}

#[derive(Clone, PartialEq, prost::Message)]
#[prost(skip_debug)]
pub struct Account {
    #[prost(uint64, tag = "1")]
    pub id: u64,
    #[prost(string, tag = "2")]
    pub x_token: String,
    #[prost(string, tag = "3")]
    pub auth_token: String,
    #[prost(string, tag = "4")]
    pub refresh_token: String,
    #[prost(int64, optional, tag = "5")]
    pub refreshed_at: Option<i64>,
    #[prost(int32, optional, tag = "6")]
    pub kind: Option<i32>,
    #[prost(message, optional, tag = "7")]
    pub x: Option<Token>,
    #[prost(message, optional, tag = "8")]
    pub auth: Option<Token>,
}

/// The same token again, as newer firmware keeps it.
#[derive(Clone, PartialEq, prost::Message)]
#[prost(skip_debug)]
pub struct Token {
    #[prost(string, optional, tag = "1")]
    pub token: Option<String>,
    #[prost(string, optional, tag = "2")]
    pub refresh_token: Option<String>,
    #[prost(int64, optional, tag = "3")]
    pub expires_at: Option<i64>,
}

impl fmt::Debug for Account {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Account(<redacted>)")
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(<redacted>)")
    }
}

impl Storage {
    pub fn load(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
        Self::decode(bytes.as_slice()).with_context(|| format!("decode {}", path.display()))
    }

    /// The account the speaker is linked to.
    pub fn owner(&self) -> Option<&Account> {
        self.accounts
            .iter()
            .find(|a| a.id == self.current)
            .or_else(|| self.accounts.first())
    }

    pub fn credentials(&self) -> Option<Credentials> {
        let account = self.owner().filter(|a| !a.auth_token.is_empty())?;
        Some(Credentials {
            uid: account.id,
            token: account.auth_token.clone(),
        })
    }
}

impl Account {
    fn set_x_token(&mut self, new: &Issued) {
        self.x_token.clone_from(&new.access_token);
        self.refreshed_at = Some(stamp(self.refreshed_at, 0));
        let rotated = new.refresh_token.as_ref().filter(|t| !t.is_empty());
        if let Some(rotated) = rotated {
            self.refresh_token.clone_from(rotated);
        }
        if let Some(x) = &mut self.x {
            x.set(new);
        }
    }

    fn set_auth_token(&mut self, new: &Issued) {
        self.auth_token.clone_from(&new.access_token);
        if let Some(auth) = &mut self.auth {
            auth.set(new);
        }
    }
}

impl Token {
    fn set(&mut self, new: &Issued) {
        self.token = Some(new.access_token.clone());
        if self.refresh_token.is_some() && new.refresh_token.is_some() {
            self.refresh_token.clone_from(&new.refresh_token);
        }
        if let Some(lives) = new.expires_in {
            self.expires_at = Some(stamp(self.expires_at, lives));
        }
    }
}

/// `after` seconds from now, in the unit of the `old` time.
fn stamp(old: Option<i64>, after: i64) -> i64 {
    const SURELY_MS: i64 = 100_000_000_000;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let at = now.saturating_add(after);
    if old.is_some_and(|old| old > SURELY_MS) {
        at.saturating_mul(1000)
    } else {
        at
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    pub uid: u64,
    pub token: String,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Credentials(<redacted>)")
    }
}

/// The answer of `oauth.yandex.ru/token`.
#[derive(Deserialize)]
struct Issued {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: Option<i64>,
}

/// When the tokens may be refreshed next, and which one the cloud refused.
#[derive(Default)]
struct Refresh {
    not_before: Option<Instant>,
    failures: u32,
    refused: Option<String>,
}

pub struct Auth {
    net: Net,
    identity: Arc<Identity>,
    path: PathBuf,
    /// `None` until an account is found.
    storage: Mutex<Option<Storage>>,
    /// The file is older than `storage`.
    unsaved: AtomicBool,
    refresh: tokio::sync::Mutex<Refresh>,
}

impl Auth {
    pub fn new(net: Net, identity: Arc<Identity>, path: PathBuf) -> Self {
        Self {
            net,
            identity,
            path,
            storage: Mutex::default(),
            unsaved: AtomicBool::new(false),
            refresh: tokio::sync::Mutex::default(),
        }
    }

    /// The stored credentials.
    pub fn credentials(&self) -> Option<Credentials> {
        lock(&self.storage).as_ref()?.credentials()
    }

    /// The credentials for a new connection, refreshed first when they are
    /// missing or were refused. While the refresh fails, the stored ones are
    /// given. The error is what to show.
    pub async fn fresh(self: &Arc<Self>) -> Result<Credentials, Status> {
        // Switching Alice off aborts who asks. A new refresh token on its way
        // would be lost then, and the old one is dead already.
        let auth = self.clone();
        let refreshed = tokio::spawn(async move { auth.refreshed().await }).await;
        refreshed.unwrap_or_else(|err| Err(Status::Offline(err.to_string())))
    }

    async fn refreshed(&self) -> Result<Credentials, Status> {
        let mut refresh = self.refresh.lock().await;
        if self.unsaved.load(Ordering::Relaxed)
            && let Err(err) = self.save()
        {
            log(format_args!("alice: {err:#}"));
        }
        let account = self.account().ok_or(Status::NoAccount)?;
        let stale =
            account.auth_token.is_empty() || refresh.refused.as_ref() == Some(&account.auth_token);
        let waits = refresh.not_before.is_some_and(|at| Instant::now() < at);
        if stale && !waits {
            let pause = match self.renew(&account).await {
                Ok(()) => {
                    *refresh = Refresh::default();
                    REFRESH_EVERY
                }
                Err(err) => {
                    log(format_args!("alice: no new token: {err:#}"));
                    let pause = RETRY.saturating_mul(1 << refresh.failures.min(16));
                    refresh.failures += 1;
                    pause.min(RETRY_MAX)
                }
            };
            refresh.not_before = Some(Instant::now() + pause);
        }
        self.credentials().ok_or(Status::Refused)
    }

    /// Notes that the cloud refused `token`, for the next [`Self::fresh`].
    pub async fn refused(&self, token: String) {
        self.refresh.lock().await.refused = Some(token);
    }

    fn account(&self) -> Option<Account> {
        let mut storage = lock(&self.storage);
        if storage.is_none() {
            *storage = Storage::load(&self.path)
                .ok()
                .filter(|s| s.owner().is_some());
        }
        storage.as_ref()?.owner().cloned()
    }

    /// Trades the x-token for a new auth token, and gets a new x-token first
    /// if the old one is refused too.
    async fn renew(&self, account: &Account) -> Result<()> {
        let renewable = !account.refresh_token.is_empty();
        let issued = match self.auth_token(&account.x_token).await {
            Err(err) if renewable && err.is::<Refused>() => {
                let x = self.x_token(&account.refresh_token).await?;
                // At once, both together: the old refresh token is dead.
                self.update(account.id, |a| a.set_x_token(&x))?;
                self.auth_token(&x.access_token).await?
            }
            issued => issued?,
        };
        self.update(account.id, |a| a.set_auth_token(&issued))
    }

    async fn x_token(&self, refresh_token: &str) -> Result<Issued> {
        let (id, secret) = &self.identity.stock.x_client;
        self.token(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", id),
            ("client_secret", secret),
        ])
        .await
    }

    async fn auth_token(&self, x_token: &str) -> Result<Issued> {
        if x_token.is_empty() {
            return Err(Refused("no x-token".into()).into());
        }
        let (id, secret) = &self.identity.stock.auth_client;
        self.token(&[
            ("grant_type", "x-token"),
            ("access_token", x_token),
            ("client_id", id),
            ("client_secret", secret),
            ("device_id", &self.identity.device_id),
            ("device_name", &self.identity.name),
        ])
        .await
    }

    async fn token(&self, form: &[(&str, &str)]) -> Result<Issued> {
        let request = self
            .net
            .http()
            .post(format!("{}/token", self.net.oauth))
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(encode_pairs(form))
            .timeout(HTTP_TIMEOUT);
        let answer = match http::send(request).await {
            Ok(answer) => answer,
            Err(http::Error::Status {
                code: code @ (400 | 401 | 403),
                ..
            }) => return Err(Refused(format!("OAuth HTTP {code}")).into()),
            // The body may hold what was sent.
            Err(http::Error::Status { code, .. }) => bail!("OAuth HTTP {code}"),
            Err(err) => return Err(err).context("OAuth"),
        };
        serde_json::from_slice(&http::body(answer, MAX_ANSWER).await?)
            .map_err(|_| anyhow::anyhow!("OAuth: not a token in the answer"))
    }

    fn update(&self, id: u64, change: impl FnOnce(&mut Account)) -> Result<()> {
        if let Some(storage) = lock(&self.storage).as_mut()
            && let Some(account) = storage.accounts.iter_mut().find(|a| a.id == id)
        {
            change(account);
        }
        self.save()
    }

    fn save(&self) -> Result<()> {
        let bytes = lock(&self.storage).as_ref().map(Message::encode_to_vec);
        let saved = write_atomic(&self.path, &bytes.context("no account")?, true);
        self.unsaved.store(saved.is_err(), Ordering::Relaxed);
        saved.with_context(|| format!("write {}", self.path.display()))
    }
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use stationd_core::testing::profile;
    use stationd_helpers::gate::Gate;
    use stationd_helpers::testing::temp_dir;

    struct Cloud {
        server: MockServer,
        dir: PathBuf,
    }

    impl Cloud {
        async fn new() -> Self {
            Self {
                server: MockServer::start().await,
                dir: temp_dir("auth"),
            }
        }

        fn file(&self) -> PathBuf {
            self.dir.join("account_storage.dat")
        }

        fn auth(&self) -> Arc<Auth> {
            let account = Account {
                id: 42,
                auth_token: "auth-1".into(),
                x_token: "x-1".into(),
                refresh_token: "refresh-1".into(),
                // As the firmware writes it: when, not until when.
                refreshed_at: Some(1_700_000_000_000),
                kind: Some(1),
                x: Some(Token {
                    token: Some("x-1".into()),
                    refresh_token: Some("refresh-1".into()),
                    expires_at: Some(1_700_000_000),
                }),
                auth: None,
            };
            let storage = Storage {
                accounts: vec![account],
                current: 42,
                active: Some(42),
            };
            std::fs::write(self.file(), storage.encode_to_vec()).unwrap();
            let net = Net {
                oauth: self.server.uri().into(),
                ..Net::new(Gate::new())
            };
            let identity = Identity::new(profile("yandexmicro"), "L00TEST0000001".into());
            Arc::new(Auth::new(net, Arc::new(identity), self.file()))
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

        fn stored(&self) -> Account {
            Storage::load(&self.file())
                .unwrap()
                .owner()
                .unwrap()
                .clone()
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
            "refresh_token": "refresh-2",
            "expires_in": 86400
        }))
    }

    #[tokio::test]
    async fn a_token_nobody_refused_is_not_renewed() {
        let cloud = Cloud::new().await;
        let auth = cloud.auth();
        assert_eq!(auth.fresh().await.unwrap().token, "auth-1");
        assert!(cloud.server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_refused_token_is_replaced_but_not_over_and_over() {
        let cloud = Cloud::new().await;
        cloud.answer("x-token", "x-1", tokens("auth-2"), 1).await;
        let auth = cloud.auth();
        auth.fresh().await.unwrap();
        for refused in ["auth-1", "auth-2"] {
            auth.refused(refused.into()).await;
            assert_eq!(auth.fresh().await.unwrap().token, "auth-2");
        }
        assert_eq!(cloud.stored().auth_token, "auth-2");
        assert_eq!(cloud.stored().refresh_token, "refresh-1");
    }

    #[tokio::test]
    async fn a_rotated_refresh_token_is_kept_even_if_the_exchange_fails() {
        let cloud = Cloud::new().await;
        cloud
            .answer("x-token", "x-1", ResponseTemplate::new(400), 1)
            .await;
        cloud
            .answer("refresh_token", "refresh-1", tokens("x-2"), 1)
            .await;
        cloud
            .answer("x-token", "x-2", ResponseTemplate::new(500), 1)
            .await;
        let auth = cloud.auth();
        auth.fresh().await.unwrap();
        auth.refused("auth-1".into()).await;
        for _ in 0..2 {
            assert_eq!(auth.fresh().await.unwrap().token, "auth-1");
        }
        let stored = cloud.stored();
        assert_eq!((stored.x_token.as_str(), stored.kind), ("x-2", Some(1)));
        assert_eq!(stored.refresh_token, "refresh-2");
        // In the units they had.
        assert!(stored.refreshed_at.unwrap() > 1_700_000_000_000);
        let x = stored.x.unwrap();
        assert_eq!(x.token.as_deref(), Some("x-2"));
        assert_eq!(x.refresh_token.as_deref(), Some("refresh-2"));
        assert!((1_700_000_000..100_000_000_000).contains(&x.expires_at.unwrap()));
        assert_eq!(Storage::load(&cloud.file()).unwrap().active, Some(42));
    }

    #[tokio::test]
    async fn a_new_refresh_token_is_kept_whoever_asked_for_it_is_gone() {
        let cloud = Cloud::new().await;
        let slow = tokens("x-2").set_delay(Duration::from_millis(200));
        cloud
            .answer("x-token", "x-1", ResponseTemplate::new(400), 1)
            .await;
        cloud.answer("refresh_token", "refresh-1", slow, 1).await;
        cloud.answer("x-token", "x-2", tokens("auth-2"), 1).await;
        let auth = cloud.auth();
        auth.fresh().await.unwrap();
        auth.refused("auth-1".into()).await;
        let switched_off = Duration::from_millis(100);
        assert!(
            tokio::time::timeout(switched_off, auth.fresh())
                .await
                .is_err()
        );
        assert_eq!(auth.fresh().await.unwrap().token, "auth-2");
        assert_eq!(cloud.stored().refresh_token, "refresh-2");
    }

    #[tokio::test]
    async fn tokens_that_could_not_be_written_are_written_later() {
        let cloud = Cloud::new().await;
        cloud
            .answer("x-token", "x-1", ResponseTemplate::new(400), 1)
            .await;
        cloud
            .answer("refresh_token", "refresh-1", tokens("x-2"), 1)
            .await;
        let auth = cloud.auth();
        auth.fresh().await.unwrap();
        auth.refused("auth-1".into()).await;
        // A file cannot take the place of a folder.
        std::fs::remove_file(cloud.file()).unwrap();
        std::fs::create_dir(cloud.file()).unwrap();
        assert_eq!(auth.fresh().await.unwrap().token, "auth-1");
        std::fs::remove_dir(cloud.file()).unwrap();
        auth.fresh().await.unwrap();
        assert_eq!(cloud.stored().refresh_token, "refresh-2");
    }

    #[tokio::test]
    async fn a_speaker_linked_to_nobody_says_so() {
        let cloud = Cloud::new().await;
        let auth = cloud.auth();
        std::fs::remove_file(cloud.file()).unwrap();
        assert_eq!(auth.fresh().await, Err(Status::NoAccount));
    }

    #[test]
    fn tokens_do_not_show_in_debug_output() {
        let account = Account {
            x_token: "s3cret".into(),
            ..Account::default()
        };
        let storage = Storage {
            accounts: vec![account],
            ..Storage::default()
        };
        assert!(!format!("{storage:?}").contains("s3cret"));
    }
}
