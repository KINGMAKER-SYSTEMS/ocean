//! Requests that only the owner of a daemon may send.

use std::{net::IpAddr, path::Path, time::Duration};

use anyhow::{bail, ensure, Context};
use ocean_providers::{read_operator_key, OPERATOR_KEY_FILE};
use reqwest::{redirect::Policy, Method, RequestBuilder, StatusCode, Url};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::Daemon;

/// The daemon of this machine, and the key that makes its owner. The key goes to
/// this machine only: through no proxy and along no redirect.
pub(crate) struct Owner {
    client: reqwest::Client,
    base: String,
    key: String,
}

impl Owner {
    pub(crate) fn of(daemon: &Daemon<'_>, config_dir: &Path) -> anyhow::Result<Self> {
        ensure!(
            is_here(daemon.base),
            "only the owner of a daemon on this machine can ask for that"
        );
        let file = config_dir.join(OPERATOR_KEY_FILE);
        let key = read_operator_key(&file)
            .with_context(|| format!("the owner's key cannot be read from {}", file.display()))?;
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .timeout(Duration::from_secs(180))
            .build()?;
        Ok(Self {
            client,
            base: daemon.base.to_owned(),
            key,
        })
    }

    pub(crate) fn request(&self, method: Method, path: &str) -> RequestBuilder {
        let request = self.client.request(method, format!("{}{path}", self.base));
        request.header("x-ocean-operator", &self.key)
    }
}

/// Whether the address of a daemon is on this machine.
pub(crate) fn is_here(base: &str) -> bool {
    let Ok(url) = Url::parse(base) else {
        return false;
    };
    let host = url.host_str().unwrap_or_default();
    let ip = host.trim_matches(['[', ']']).parse::<IpAddr>();
    host == "localhost" || ip.is_ok_and(|ip| ip.is_loopback())
}

/// Send a request and read the answer, or say why the daemon refused.
pub(crate) async fn ask<T: DeserializeOwned>(request: RequestBuilder) -> anyhow::Result<T> {
    let response = request.send().await;
    let response = response.map_err(|error| match error.is_timeout() {
        true => anyhow::anyhow!("the Ocean daemon took too long to answer"),
        false => anyhow::anyhow!("the Ocean daemon does not answer; does it run?"),
    })?;
    let status = response.status();
    let body: Value = response.json().await.unwrap_or_default();
    if status.is_success() {
        return serde_json::from_value(body).context("the daemon's answer cannot be read");
    }
    match (body["message"].as_str(), body["error"].as_str()) {
        (Some(message), _) => bail!("{message}"),
        (None, Some("operator_credential_invalid")) => {
            bail!("the daemon has another owner's key; it uses another config folder")
        }
        (None, Some(code)) => bail!("the daemon refused: {code}"),
        (None, None) if status == StatusCode::NOT_FOUND => {
            bail!("this daemon is too old for that; update and restart it")
        }
        (None, None) => bail!("the daemon answered {status}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_stays_on_this_machine() {
        for (url, expected) in [
            ("http://127.0.0.1:4780", true),
            ("http://localhost:4780", true),
            ("http://[::1]:4780", true),
            ("http://192.0.2.7:4780", false),
            ("http://localhost.example.com", false),
            ("http://localhost@example.com", false),
        ] {
            assert_eq!(is_here(url), expected, "{url}");
        }
    }
}
