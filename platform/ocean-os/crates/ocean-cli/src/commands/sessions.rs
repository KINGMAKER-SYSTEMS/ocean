//! `ocean sessions` and `ocean session`.

use anyhow::Context;
use ocean_core::{SessionId, SessionResponse};

use crate::{resolve_cwd, urlencoding, Daemon};

pub(crate) async fn list(daemon: &Daemon<'_>) -> anyhow::Result<()> {
    let Daemon { client, base, .. } = daemon;
    let cwd = resolve_cwd(daemon.project);
    let url = format!("{}/v1/sessions?cwd={}", base, urlencoding(&cwd));
    let text = client
        .get(url)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await
        .context("read sessions response")?;
    println!("{text}");
    Ok(())
}

pub(crate) async fn show(daemon: &Daemon<'_>, id: SessionId) -> anyhow::Result<()> {
    let Daemon { client, base, .. } = daemon;
    let response = client
        .get(format!("{base}/v1/sessions/{id}"))
        .send()
        .await?;
    let status = response.status();
    let body: SessionResponse = response.json().await.context("read session response")?;
    anyhow::ensure!(
        status.is_success() && body.ok,
        "{}",
        body.error
            .unwrap_or_else(|| format!("session request failed: {status}"))
    );
    println!("{}", serde_json::to_string_pretty(&body)?);
    Ok(())
}
