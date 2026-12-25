//! One server for one turn: a stdio server that a project brings along and the
//! operator approved.

use std::future::Future;
use std::sync::Arc;

use futures_util::FutureExt;
use ocean_runtime::capability::SharedTool;
use tokio::sync::watch;
use tokio::time::Duration;

use crate::client::McpClient;
use crate::servers::{State, Status};
use crate::tool;
use crate::transport::StdioTransport;

/// A turn owns this lease independently of any outstanding tool references.
pub struct ProjectConnection {
    stop: tokio::sync::oneshot::Sender<()>,
    io: tokio::task::JoinHandle<anyhow::Result<()>>,
}

impl ProjectConnection {
    pub async fn close(self) -> anyhow::Result<()> {
        drop(self.stop);
        self.io.await?
    }
}

/// Connect a prevalidated project launch. Discovery is a fixed turn-local
/// snapshot, and the lease shuts down I/O even if tools retain the client.
pub async fn connect_project(
    name: &str,
    command: &str,
    args: &[String],
    env: &[(String, String)],
    root: &std::path::Path,
    timeout: Duration,
    cancelled: impl Future<Output = ()> + Send + 'static,
) -> anyhow::Result<(Vec<SharedTool>, ProjectConnection)> {
    let mut cancelled = Box::pin(cancelled);
    anyhow::ensure!(
        cancelled.as_mut().now_or_never().is_none(),
        "project MCP cancelled"
    );
    anyhow::ensure!(
        std::path::Path::new(command).is_absolute(),
        "project MCP requires an absolute command"
    );
    let transport = StdioTransport::spawn_with_scope(command, args, env, Some(root))?;
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let (client, io) = McpClient::start(Box::new(transport), async move {
        tokio::select! {
            _ = stopped => {}
            _ = cancelled => {}
        }
    });
    let lease = ProjectConnection { stop, io };
    let client = Arc::new(client);
    match tokio::time::timeout(timeout, client.discover()).await {
        Ok(Ok(defs)) => {
            // Never reconnected: the lease is all there is.
            let (_, server) = watch::channel(State {
                status: Status::Ready(client),
                tools: Some(tool::specs(name, defs, None)),
                attempt: 0,
            });
            Ok((tool::tools(&server), lease))
        }
        _ => {
            lease.close().await?;
            anyhow::bail!("project MCP discovery failed or timed out");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_test_path(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "ocean-mcp-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock should follow the Unix epoch")
                .as_nanos()
        ))
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn connect_project_fails_before_spawning_when_cancelled() {
        let marker = unique_test_path("cancelled-marker");
        let args = vec!["-c".to_string(), format!("touch '{}'", marker.display())];

        let result = connect_project(
            "cancelled",
            "/bin/sh",
            &args,
            &[],
            &std::env::temp_dir(),
            Duration::from_secs(2),
            std::future::ready(()),
        )
        .await;

        assert!(result.is_err(), "pre-cancelled connection should fail");
        assert!(!marker.exists(), "server command must not be spawned");
    }

    #[tokio::test]
    async fn connect_project_returns_error_for_missing_command() {
        let command = unique_test_path("missing-command");

        let result = tokio::time::timeout(
            Duration::from_secs(2),
            connect_project(
                "missing",
                command.to_str().expect("temporary path should be UTF-8"),
                &[],
                &[],
                &std::env::temp_dir(),
                Duration::from_secs(2),
                std::future::pending(),
            ),
        )
        .await
        .expect("missing command should fail within two seconds");

        assert!(result.is_err(), "missing command should return an error");
    }
}
