use ocean_core::HealthResponse;

use crate::Daemon;

pub(crate) async fn run(daemon: &Daemon<'_>) -> anyhow::Result<()> {
    let res: HealthResponse = daemon
        .client
        .get(format!("{}/health", daemon.base))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    println!(
        "{} {} backend={}",
        if res.ok { "ok" } else { "error" },
        res.service,
        res.backend
    );
    Ok(())
}
