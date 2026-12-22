//! Stdio transport for plugins, mirroring `ocean-mcp`'s `StdioTransport`.
//!
//! The contract is line-oriented JSON: `send` writes exactly one JSON value as a
//! single newline-terminated line; `recv` returns the next complete line. This
//! is the same framing MCP uses over stdio, reused here so a plugin subprocess is
//! driven identically to an MCP server child — without taking a dependency on
//! `ocean-mcp`.

use anyhow::{bail, Context, Result};
use async_trait::async_trait;
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};

use crate::LaunchOptions;

/// Hard ceiling on a single plugin message (one JSON line). Plugins are
/// third-party executables; without this bound a buggy or hostile plugin could
/// emit one newline-less multi-gigabyte line and exhaust memory. A message past
/// this cap fails the read and tears the connection down. Matches the 16 MiB cap
/// `ocean-mcp` uses for the same reason.
const MAX_MESSAGE_BYTES: u64 = 16 * 1024 * 1024;

/// A bidirectional line-delimited JSON channel to a plugin process.
#[async_trait]
pub trait Transport: Send + Sync {
    /// Write one JSON line (the impl appends the newline).
    async fn send(&mut self, json_line: &str) -> Result<()>;
    /// Read the next JSON line. `Ok(None)` means the peer closed the stream
    /// (EOF).
    async fn recv(&mut self) -> Result<Option<String>>;
    /// Best-effort shutdown: close stdin, then terminate the child.
    async fn close(&mut self) -> Result<()>;
}

/// stdio transport: spawns the plugin as a child process and speaks
/// newline-delimited JSON over its stdin/stdout. The child's stderr is inherited
/// so its logs surface in the host's terminal (stderr is reserved for plugin
/// logging, never for protocol messages).
pub struct StdioTransport {
    child: Option<Child>,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    /// Bytes consumed from stdout that don't yet form a complete line. Persisted
    /// across `recv` calls: `read_until` is NOT cancellation-safe, and the plugin
    /// io-loop drives `recv` inside a `select!` that drops the read future
    /// whenever an outbound send wins. With a local buffer those already-consumed
    /// partial bytes would be lost, tearing the next JSON frame and hanging the
    /// request that owned the response. (Same fix as ocean-mcp #240.)
    pending: Vec<u8>,
}

/// Pop the first complete line (up to and including the next `\n`) out of
/// `pending`, trimming the trailing `\r?\n`. `None` when no newline is buffered
/// yet. Pure over the buffer so the resume-after-cancellation behavior is
/// unit-testable without spawning a process.
fn try_take_line(pending: &mut Vec<u8>) -> Option<Result<String>> {
    let pos = pending.iter().position(|&b| b == b'\n')?;
    let mut line: Vec<u8> = pending.drain(..=pos).collect();
    while line.last() == Some(&b'\n') || line.last() == Some(&b'\r') {
        line.pop();
    }
    Some(String::from_utf8(line).context("plugin sent invalid UTF-8"))
}

/// Reject an oversized frame before `try_take_line` drains it. A newline at
/// index `MAX_MESSAGE_BYTES` is valid because the index counts only payload
/// bytes; a newline after that is an oversized message even though it is
/// already complete.
fn check_pending_size(pending: &[u8]) -> Result<()> {
    let payload_len = pending
        .iter()
        .position(|&byte| byte == b'\n')
        .unwrap_or(pending.len());
    if payload_len as u64 > MAX_MESSAGE_BYTES {
        bail!("plugin message exceeded {MAX_MESSAGE_BYTES} bytes; dropping connection");
    }
    Ok(())
}

/// Spawn the child, retrying a small bounded number of times on `ETXTBSY`
/// (os error 26 — "text file busy"). Under parallel `cargo test`, a sibling
/// process can briefly inherit the write fd of a just-written plugin script, so
/// `exec` races and fails with `ETXTBSY`. The fd is closed promptly, so a short
/// backoff clears it. Any other spawn error (or exhausting retries) is returned
/// as-is, so a genuinely broken plugin still fails fast and gets skipped.
fn inject_platform_baseline(cmd: &mut tokio::process::Command) {
    #[cfg(unix)]
    if let Some(path) = std::env::var_os("PATH") {
        cmd.env("PATH", path);
    }

    #[cfg(windows)]
    for name in ["PATH", "SystemRoot", "WINDIR", "COMSPEC", "PATHEXT"] {
        if let Some(value) = std::env::var_os(name) {
            cmd.env(name, value);
        }
    }
}

fn spawn_with_etxtbsy_retry(cmd: &mut tokio::process::Command) -> std::io::Result<Child> {
    const MAX_ATTEMPTS: u32 = 3;
    const BACKOFF: std::time::Duration = std::time::Duration::from_millis(50);
    let mut attempt = 1;
    loop {
        match cmd.spawn() {
            Ok(child) => return Ok(child),
            Err(e) if e.raw_os_error() == Some(26) && attempt < MAX_ATTEMPTS => {
                attempt += 1;
                std::thread::sleep(BACKOFF);
            }
            Err(e) => return Err(e),
        }
    }
}

impl StdioTransport {
    /// Spawn with an explicit real cwd and a minimal environment. The only
    /// inherited values are the documented platform process-resolution baseline:
    /// `PATH` on Unix; `PATH`, `SystemRoot`, `WINDIR`, `COMSPEC`, and `PATHEXT` on
    /// Windows when present. Caller entries are then injected explicitly.
    pub fn spawn(command: &str, args: &[String], options: &LaunchOptions) -> Result<Self> {
        let cwd = std::fs::canonicalize(options.current_dir()).with_context(|| {
            format!(
                "canonicalize plugin current directory `{}`",
                options.current_dir().display()
            )
        })?;
        if !cwd.is_dir() {
            bail!(
                "plugin current directory `{}` is not a directory",
                cwd.display()
            );
        }

        let mut cmd = tokio::process::Command::new(command);
        cmd.args(args).env_clear();
        inject_platform_baseline(&mut cmd);
        cmd.envs(options.env().iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .current_dir(&cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);

        #[cfg(unix)]
        cmd.env("PWD", &cwd);

        let mut child = spawn_with_etxtbsy_retry(&mut cmd)
            .with_context(|| format!("spawn plugin `{command}`"))?;

        let stdin = child
            .stdin
            .take()
            .context("plugin child stdin not captured")?;
        let stdout = child
            .stdout
            .take()
            .context("plugin child stdout not captured")?;

        Ok(Self {
            child: Some(child),
            stdin,
            stdout: BufReader::new(stdout),
            pending: Vec::new(),
        })
    }

    pub(crate) fn take_child(&mut self) -> Child {
        self.child
            .take()
            .expect("newly spawned transport owns child")
    }
}

#[async_trait]
impl Transport for StdioTransport {
    async fn send(&mut self, json_line: &str) -> Result<()> {
        self.stdin.write_all(json_line.as_bytes()).await?;
        self.stdin.write_all(b"\n").await?;
        self.stdin.flush().await?;
        Ok(())
    }

    async fn recv(&mut self) -> Result<Option<String>> {
        loop {
            // Defend the extraction boundary even if a future reader supplies a
            // larger buffer; the bounded read below already caps normal input.
            check_pending_size(&self.pending)?;
            if let Some(line) = try_take_line(&mut self.pending) {
                return Ok(Some(line?));
            }
            // Bound total buffered bytes BEFORE reading more, so a plugin that
            // never sends a newline can't make us allocate without limit. Checked
            // on `pending` so the cap holds across the partial reads a cancelled
            // recv may have accumulated.
            if self.pending.len() as u64 > MAX_MESSAGE_BYTES {
                bail!("plugin message exceeded {MAX_MESSAGE_BYTES} bytes; dropping connection");
            }
            // Append onto the PERSISTENT buffer. `read_until` is not
            // cancellation-safe, but because it appends into `self.pending`, a
            // drop of this future (the io-loop select! choosing an outbound send)
            // leaves the consumed bytes in place for the next `recv` to resume.
            let cap = (MAX_MESSAGE_BYTES + 1).saturating_sub(self.pending.len() as u64);
            let n = (&mut self.stdout)
                .take(cap)
                .read_until(b'\n', &mut self.pending)
                .await?;
            if n == 0 {
                // EOF. Surface a trailing newline-less line once, then None.
                check_pending_size(&self.pending)?;
                if self.pending.is_empty() {
                    return Ok(None);
                }
                let mut line = std::mem::take(&mut self.pending);
                while line.last() == Some(&b'\r') {
                    line.pop();
                }
                return Ok(Some(
                    String::from_utf8(line).context("plugin sent invalid UTF-8")?,
                ));
            }
        }
    }

    async fn close(&mut self) -> Result<()> {
        if let Some(child) = &mut self.child {
            let _ = self.stdin.shutdown().await;
            child.kill().await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn try_take_line_extracts_and_keeps_remainder() {
        let mut buf = b"line1\nline2\n".to_vec();
        assert_eq!(try_take_line(&mut buf).unwrap().unwrap(), "line1");
        assert_eq!(buf, b"line2\n", "remainder kept for the next line");
        assert_eq!(try_take_line(&mut buf).unwrap().unwrap(), "line2");
        assert!(buf.is_empty());
        let mut partial = b"half".to_vec();
        assert!(try_take_line(&mut partial).is_none());
        assert_eq!(partial, b"half", "no newline -> buffer untouched");
        let mut crlf = b"x\r\n".to_vec();
        assert_eq!(try_take_line(&mut crlf).unwrap().unwrap(), "x");
    }

    #[test]
    fn message_size_check_rejects_complete_and_partial_oversize_frames() {
        let mut complete = vec![b'x'; MAX_MESSAGE_BYTES as usize + 1];
        complete.push(b'\n');
        assert!(check_pending_size(&complete).is_err());

        let partial = vec![b'x'; MAX_MESSAGE_BYTES as usize + 1];
        assert!(check_pending_size(&partial).is_err());

        let mut exact = vec![b'x'; MAX_MESSAGE_BYTES as usize];
        exact.push(b'\n');
        assert!(check_pending_size(&exact).is_ok());
    }

    #[test]
    fn message_size_check_bounds_each_frame_not_the_whole_buffer() {
        let mut pending = b"first\n".to_vec();
        pending.resize(pending.len() + MAX_MESSAGE_BYTES as usize + 1, b'x');
        pending.push(b'\n');
        assert!(check_pending_size(&pending).is_ok());
        assert_eq!(try_take_line(&mut pending).unwrap().unwrap(), "first");
        assert!(check_pending_size(&pending).is_err());
    }

    /// Exercise the real bounded reader with a disposable, finite byte producer.
    /// These cases pin the existing read cap; they do not reproduce a bypass on
    /// main. No JSON parsing occurs at this transport layer.
    #[cfg(unix)]
    async fn receive_fixture(payload_len: u64, newline: bool) -> Result<Vec<String>> {
        let suffix = if newline { "printf '\\nnext\\n'" } else { ":" };
        let script = format!("/bin/dd if=/dev/zero bs={payload_len} count=1 2>/dev/null; {suffix}");
        let options = LaunchOptions::new(std::env::temp_dir());
        let mut transport =
            StdioTransport::spawn("/bin/sh", &["-c".into(), script], &options).unwrap();
        let result = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            let mut frames = Vec::new();
            while let Some(frame) = transport.recv().await? {
                frames.push(frame);
                if frames.len() > 2 {
                    bail!("fixture emitted an unexpected extra frame");
                }
            }
            Ok::<_, anyhow::Error>(frames)
        })
        .await;
        transport.close().await.unwrap();
        result.expect("bounded fixture receive must finish")
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn recv_accepts_exact_limit_newline_frame_and_next_frame() {
        let frames = receive_fixture(MAX_MESSAGE_BYTES, true).await.unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].len(), MAX_MESSAGE_BYTES as usize);
        assert!(frames[0].bytes().all(|byte| byte == 0));
        assert_eq!(frames[1], "next");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn recv_accepts_exact_limit_eof_frame_once() {
        let frames = receive_fixture(MAX_MESSAGE_BYTES, false).await.unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].len(), MAX_MESSAGE_BYTES as usize);
        assert!(frames[0].bytes().all(|byte| byte == 0));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn recv_rejects_oversized_newline_frame() {
        let err = receive_fixture(MAX_MESSAGE_BYTES + 1, true)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("plugin message exceeded"),
            "{err:#}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn recv_rejects_oversized_eof_frame() {
        let err = receive_fixture(MAX_MESSAGE_BYTES + 1, false)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("plugin message exceeded"),
            "{err:#}"
        );
    }

    #[test]
    fn try_take_line_resumes_after_a_partial_read() {
        // The cancellation-recovery contract: a recv() dropped mid-line leaves
        // its consumed bytes in `pending`; the next read appends the rest and the
        // full frame comes back intact (not torn). Same guarantee as ocean-mcp #240.
        let mut pending = Vec::new();
        pending.extend_from_slice(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"resu");
        assert!(try_take_line(&mut pending).is_none(), "no newline yet");
        pending.extend_from_slice(b"lt\":{}}\n");
        assert_eq!(
            try_take_line(&mut pending).unwrap().unwrap(),
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}",
            "frame reassembled intact across the split"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn take_child_returns_the_live_spawned_child() {
        let options = LaunchOptions::new(std::env::temp_dir());
        let mut transport = StdioTransport::spawn("cat", &[], &options).unwrap();
        let mut child = transport.take_child();
        assert!(child.id().is_some(), "spawned child has a pid");
        child.kill().await.unwrap();
        child.wait().await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    #[should_panic(expected = "newly spawned transport owns child")]
    async fn take_child_panics_when_taken_twice() {
        let options = LaunchOptions::new(std::env::temp_dir());
        let mut transport = StdioTransport::spawn("cat", &[], &options).unwrap();
        // kill_on_drop (if set) reaps the first child when it drops during unwind.
        let mut first = transport.take_child();
        let _ = first.start_kill();
        let _second = transport.take_child();
    }
}
