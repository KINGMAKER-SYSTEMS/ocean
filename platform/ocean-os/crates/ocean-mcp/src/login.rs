//! The logins of tool servers: where they are kept and how they are renewed.
//! [`sign_in`] is how one is made.
//!
//! `<config_dir>/mcp-logins.json` holds one login for each server address, with
//! the sign-in server that gave it out. A login is found by the whole address, so
//! an entry of `ocean.toml` that changes to another server never gets the login of
//! the old one. The access token goes to that address alone, in a header and
//! without following redirects, and the refresh token to the token endpoint that
//! its own sign-in server named.
//!
//! Every request reads the file, so all connections, turns and Ocean processes
//! use the login there is now. Nothing here implements `Debug` for a token, and
//! no error quotes what the file or a sign-in server holds.

use std::fs::File;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{ensure, Context, Result};
use reqwest::header::{HeaderValue, ACCEPT, AUTHORIZATION};
use reqwest::{RequestBuilder, StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tokio::time::Instant;
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::transport::read_http_body;

mod sign_in;
pub(crate) use sign_in::SignIn;

const FILE_NAME: &str = "mcp-logins.json";

/// How long one request to a sign-in server may take.
const REQUEST_LIMIT: Duration = Duration::from_secs(30);

/// How long a call waits while another one renews the login.
const RENEWAL_WAIT: Duration = Duration::from_secs(60);

/// A login counts as expired this long before it does, for the way to the server.
const EXPIRY_MARGIN_MS: i64 = 30_000;

/// The renewals under way.
static RENEWALS: LazyLock<TaskTracker> = LazyLock::new(TaskTracker::new);

/// At shutdown, let the renewals under way save their logins, for at most `wait`.
pub async fn finish_login_renewals(wait: Duration) {
    RENEWALS.close();
    if tokio::time::timeout(wait, RENEWALS.wait()).await.is_err() {
        tracing::warn!("exiting while the login of a tool server is still renewed");
    }
}

/// All logins of tool servers.
#[derive(Clone)]
pub struct Logins {
    file: PathBuf,
}

impl Logins {
    pub fn in_dir(config_dir: &Path) -> Self {
        Self {
            file: config_dir.join(FILE_NAME),
        }
    }

    /// Whether two spellings of an address share one login.
    pub fn are_one(&self, address: &str, other: &str) -> bool {
        let place = |address: &str| Some(self.place(&address.trim().parse().ok()?).address);
        place(address).is_some_and(|address| Some(address) == place(other))
    }

    /// The login for the server at `address`, if there is one now.
    pub(crate) fn find(&self, address: &str) -> Result<Option<Login>> {
        let Ok(address) = address.trim().parse() else {
            return Ok(None);
        };
        let login = self.place(&address);
        Ok(login.grant()?.map(|_| login))
    }

    /// Forget the login for the server at `address`. Whether there was one. The
    /// sign-in server is not told.
    pub async fn remove(&self, address: &str) -> Result<bool> {
        let Ok(address) = address.trim().parse() else {
            return Ok(false);
        };
        let Login { file, address } = self.place(&address);
        edit(&file, move |all| Ok(all.remove(&address).is_some())).await
    }

    /// Whether a login could be added to the file.
    fn check(&self) -> Result<()> {
        parse(std::fs::read(&self.file)).map(drop)
    }

    fn place(&self, address: &Url) -> Login {
        let mut address = address.clone();
        address.set_fragment(None);
        Login {
            file: self.file.clone(),
            address: address.into(),
        }
    }
}

/// The login of one server, as the file has it at any moment.
#[derive(Clone)]
pub(crate) struct Login {
    file: PathBuf,
    address: String,
}

/// What a sign-in leaves behind.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Grant {
    issuer: String,
    token_endpoint: String,
    /// What the sign-in server calls the tool server (RFC 8707).
    resource: String,
    client: Client,
    access: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    refresh: Option<String>,
    /// In milliseconds since 1970. Without it the login holds until the server
    /// refuses it.
    #[serde(skip_serializing_if = "Option::is_none")]
    expires: Option<i64>,
}

/// How a sign-in server knows Ocean.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Client {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    secret: Option<String>,
}

impl Grant {
    fn is_fresh(&self) -> bool {
        self.expires
            .is_none_or(|expires| expires > now_ms() + EXPIRY_MARGIN_MS)
    }

    /// Add this login to a request for its server.
    pub(crate) fn sign(&self, request: RequestBuilder) -> Result<RequestBuilder> {
        Ok(request.header(AUTHORIZATION, bearer(&self.access)?))
    }

    /// Take the login out of what a server wrote.
    pub(crate) fn hide_in(&self, text: String) -> String {
        text.replace(&self.access, "***")
    }
}

impl Login {
    /// The login to use for a request now, renewed if it has expired. None if
    /// the owner has to sign in again; the request then goes without one, and the
    /// server says what it makes of that.
    pub(crate) async fn current(&self) -> Result<Option<Grant>> {
        match self.grant()? {
            Some(grant) if !grant.is_fresh() => self.renew(grant).await,
            grant => Ok(grant),
        }
    }

    /// A newer login than `used`, which has expired or was refused.
    pub(crate) async fn renew(&self, used: Grant) -> Result<Option<Grant>> {
        let login = self.clone();
        // On a task of its own, since most sign-in servers take a refresh token
        // only once: a caller that goes away must not lose the new one, nor must
        // the end of the daemon.
        RENEWALS
            .spawn(async move { login.renew_now(used).await })
            .await?
            .context(
                "the login of this tool server could not be renewed (sign in again if that goes on)",
            )
    }

    async fn renew_now(&self, used: Grant) -> Result<Option<Grant>> {
        let _turn = self.turn().await?;
        let stored = self.grant()?;
        if stored.as_ref() != Some(&used) {
            // Renewed, or signed in anew, while this one waited.
            return Ok(stored);
        }
        let Some(refresh) = &used.refresh else {
            return Ok(None);
        };
        self.check_writable().await?;
        let form = [
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh),
            ("resource", &used.resource),
        ];
        let renewed = match request_tokens(&used.token_endpoint, &used.client, &form).await? {
            Answer::Granted(tokens) => Some(Grant {
                access: tokens.access,
                refresh: tokens.refresh.or_else(|| used.refresh.clone()),
                expires: tokens.expires,
                ..used.clone()
            }),
            Answer::Refused(error) => {
                tracing::warn!(%error, "a sign-in server ended the login of a tool server");
                None
            }
        };
        let address = self.address.clone();
        edit(&self.file, move |all| {
            let stored = grant_in(all, &address)?;
            if stored.as_ref() != Some(&used) {
                // Signed out, or signed in anew, meanwhile.
                return Ok(stored);
            }
            match &renewed {
                Some(renewed) => all.insert(address, serde_json::to_value(renewed)?),
                None => all.remove(&address),
            };
            Ok(renewed)
        })
        .await
    }

    /// Held during a renewal. Some sign-in servers end a login whose refresh
    /// token comes twice, so no other call and no other Ocean process may renew
    /// it at the same time.
    async fn turn(&self) -> Result<File> {
        let digest = Sha256::digest(self.address.as_bytes());
        let id = u64::from_be_bytes(digest[..8].try_into()?);
        let path = self.file.with_file_name(format!(".mcp-login-{id:x}.lock"));
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)?;
        let deadline = Instant::now() + RENEWAL_WAIT;
        let contended = fs2::lock_contended_error().raw_os_error();
        loop {
            match fs2::FileExt::try_lock_exclusive(&file) {
                Ok(()) => return Ok(file),
                Err(error) if error.raw_os_error() != contended => return Err(error.into()),
                Err(_) => ensure!(Instant::now() < deadline, "another call still renews it"),
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn grant(&self) -> Result<Option<Grant>> {
        grant_in(&parse(std::fs::read(&self.file))?, &self.address)
    }

    /// Fail before a refresh token is spent if the new one could not be saved.
    async fn check_writable(&self) -> Result<()> {
        let file = self.file.clone();
        let check = move || ocean_providers::lock_auth_file(&file)?.check_publishable();
        tokio::task::spawn_blocking(check)
            .await?
            .with_context(|| format!("{FILE_NAME} cannot be written"))
    }

    /// Save the login of a sign-in, unless that was `given_up` before.
    async fn save(&self, grant: Grant, given_up: CancellationToken) -> Result<()> {
        let address = self.address.clone();
        edit(&self.file, move |all| {
            ensure!(!given_up.is_cancelled(), "this sign-in was given up");
            all.insert(address, serde_json::to_value(grant)?);
            Ok(())
        })
        .await
    }
}

/// Look at the logins and change them while nobody else can. This runs to its end
/// even if the caller goes away.
async fn edit<T: Send + 'static>(
    file: &Path,
    change: impl FnOnce(&mut Map<String, Value>) -> Result<T> + Send + 'static,
) -> Result<T> {
    let file = file.to_owned();
    let edit = move || -> Result<T> {
        let guard = ocean_providers::lock_auth_file(&file)?;
        let before = parse(guard.read())?;
        let mut all = before.clone();
        let result = change(&mut all)?;
        if all != before {
            match guard.publish(&serde_json::to_vec_pretty(&all)?) {
                Err(error) if !error.published() => return Err(error.into()),
                _ => {}
            }
        }
        Ok(result)
    };
    tokio::task::spawn_blocking(edit)
        .await?
        .with_context(|| format!("{FILE_NAME} could not be changed"))
}

fn parse(file: std::io::Result<Vec<u8>>) -> Result<Map<String, Value>> {
    let bytes = match file {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Map::new()),
        file => file.with_context(|| format!("{FILE_NAME} cannot be read"))?,
    };
    // The parser's own error could quote a token.
    let all = serde_json::from_slice(&bytes).ok();
    all.with_context(|| format!("{FILE_NAME} is not a JSON object"))
}

fn grant_in(all: &Map<String, Value>, address: &str) -> Result<Option<Grant>> {
    let Some(entry) = all.get(address) else {
        return Ok(None);
    };
    let grant = Grant::deserialize(entry).ok();
    Ok(Some(grant.with_context(|| {
        format!("the login of this server in {FILE_NAME} cannot be read; sign in again")
    })?))
}

struct Tokens {
    access: String,
    refresh: Option<String>,
    expires: Option<i64>,
}

/// The errors which say that what we asked with, or Ocean itself, does not count
/// any more: those of RFC 6749, 5.2, and what some servers say instead. Any other
/// may pass, as servers also report a failure of their own like this.
const FINAL: [&str; 8] = [
    "invalid_grant",
    "invalid_client",
    "unauthorized_client",
    "invalid_refresh_token",
    "bad_refresh_token",
    "token_revoked",
    "invalid_client_id",
    "bad_client_secret",
];

enum Answer {
    Granted(Tokens),
    /// One of the [`FINAL`] errors.
    Refused(String),
}

/// Ask a token endpoint for a token (RFC 6749, 4.1.3 and 6).
async fn request_tokens(endpoint: &str, client: &Client, form: &[(&str, &str)]) -> Result<Answer> {
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct Reply {
        access_token: Option<String>,
        token_type: Option<String>,
        expires_in: Value,
        refresh_token: Option<String>,
        error: Option<String>,
    }
    let secret = client.secret.as_deref();
    let known = [("client_id", client.id.as_str())].into_iter();
    let known = known.chain(secret.map(|secret| ("client_secret", secret)));
    let form: Vec<_> = form.iter().copied().chain(known).collect();
    let request = http_client()?.post(endpoint).form(&form);
    let (status, body) = answer_to(request).await?;
    let reply: Reply = serde_json::from_str(&body).unwrap_or_default();
    if let Some(error) = reply.error {
        ensure!(
            FINAL.contains(&error.as_str()),
            "the sign-in server gave no token: {}",
            error_code(&error)
        );
        return Ok(Answer::Refused(error));
    }
    let access = reply.access_token.filter(|access| !access.is_empty());
    let access = access
        .filter(|_| status.is_success())
        .with_context(|| format!("the sign-in server gave no token, with status {status}"))?;
    ensure!(
        reply
            .token_type
            .is_none_or(|kind| kind.eq_ignore_ascii_case("bearer")),
        "the sign-in server gave a token of a kind that Ocean does not know"
    );
    bearer(&access)?;
    let expires_in = &reply.expires_in;
    let seconds = expires_in
        .as_f64()
        .or_else(|| expires_in.as_str()?.parse().ok());
    Ok(Answer::Granted(Tokens {
        access,
        refresh: reply.refresh_token.filter(|refresh| !refresh.is_empty()),
        expires: seconds.map(|seconds| now_ms().saturating_add((seconds * 1000.0) as i64)),
    }))
}

/// The error a sign-in server gave, if it looks like one of the standard's. It
/// may be anything, also a token that came with the request.
fn error_code(error: &str) -> &str {
    let plain = |c: u8| c.is_ascii_lowercase() || c == b'_';
    if (1..=40).contains(&error.len()) && error.bytes().all(plain) {
        error
    } else {
        "an error of its own"
    }
}

fn bearer(access: &str) -> Result<HeaderValue> {
    let mut value = HeaderValue::from_str(&format!("Bearer {access}"))
        .ok()
        .context("the sign-in server gave a token that does not fit into a header")?;
    value.set_sensitive(true);
    Ok(value)
}

/// For requests to sign-in servers. A redirect would carry a login elsewhere.
fn http_client() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(REQUEST_LIMIT)
        .build()?)
}

async fn answer_to(request: RequestBuilder) -> Result<(StatusCode, String)> {
    let reply = request
        .header(ACCEPT, "application/json")
        .send()
        .await
        .map_err(reqwest::Error::without_url)
        .context("the sign-in server could not be reached")?;
    Ok((reply.status(), read_http_body(reply).await?))
}

fn now_ms() -> i64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |now| now.as_millis() as i64)
}

#[cfg(test)]
mod tests {
    use super::error_code;

    #[test]
    fn an_error_that_could_be_a_token_is_not_repeated() {
        assert_eq!(error_code("invalid_grant"), "invalid_grant");
        for other in ["", "xoxe-1-abcd", "refresh token", &"a".repeat(41)] {
            assert_eq!(error_code(other), "an error of its own");
        }
    }
}
