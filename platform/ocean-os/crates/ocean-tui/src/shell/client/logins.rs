//! The logins of providers that the daemon has saved.

use std::time::Duration;

use ocean_oauth::RemoteRevocation;
use reqwest::Method;
use serde::Deserialize;

use super::{
    owner::{OwnerError, LIMIT},
    DaemonClient,
};

/// The daemon asks a provider several times to end a login.
const SIGN_OUT_LIMIT: Duration = Duration::from_secs(60);

/// One provider that Ocean can sign in to.
#[derive(Debug, Clone, Deserialize)]
pub struct ProviderLogins {
    pub provider: String,
    pub label: String,
    /// Where the login in use comes from. None: there is none.
    pub source: Option<String>,
    /// The main login in Ocean's file.
    pub stored: StoredLogin,
    #[serde(default)]
    pub accounts: Vec<LoginAccount>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StoredLogin {
    #[serde(default)]
    pub present: bool,
    /// Ocean cannot read its file.
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LoginAccount {
    pub account: String,
}

#[derive(Debug, Clone, Copy, Deserialize)]
pub struct SignedOut {
    /// Whether there was a login.
    pub removed: bool,
    pub remote_revocation: RemoteRevocation,
}

impl DaemonClient {
    pub async fn provider_logins(&self) -> Result<Vec<ProviderLogins>, OwnerError> {
        #[derive(Deserialize)]
        struct Answer {
            providers: Vec<ProviderLogins>,
        }
        let answer = self.ask_owner(Method::GET, "/v1/auth/providers", None, LIMIT);
        answer.await.map(|answer: Answer| answer.providers)
    }

    /// Sign out the main login of `provider`, or the backup with the label `account`.
    pub async fn sign_out(
        &self,
        provider: &str,
        account: Option<&str>,
    ) -> Result<SignedOut, OwnerError> {
        let account = account.map(|label| format!("?account={label}"));
        let account = account.unwrap_or_default();
        let path = format!("/v1/auth/providers/{provider}/logout{account}");
        self.ask_owner(Method::POST, &path, None, SIGN_OUT_LIMIT)
            .await
    }
}
