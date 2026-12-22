//! Dedicated-identity SSH transport for daemon-owned device actions.
//!
//! This module intentionally has no route, tool, or public crate surface. Room
//! integration may call it only after registry and grant validation.

use std::{path::Path, process::Stdio, time::Duration};

use serde_json::Value;
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::{Child, Command},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_STREAM_BYTES: usize = 64 * 1024;
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SshOutput {
    pub(super) stdout: Vec<u8>,
    pub(super) stderr: String,
    pub(super) json: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SshError {
    InvalidInput,
    Spawn,
    Timeout,
    Cancelled,
    OutputLimit,
    Failed {
        status: Option<i32>,
        diagnostic: String,
    },
}

/// Run a validated fixed argv through OpenSSH using only the device identity.
/// `ssh_program` is crate-private test injection; production always uses `ssh`.
pub(super) async fn run(
    alias: &str,
    identity: &Path,
    argv: &[String],
    cancellation: &CancellationToken,
) -> Result<SshOutput, SshError> {
    run_with_program("ssh", alias, identity, argv, cancellation).await
}

async fn run_with_program(
    ssh_program: &str,
    alias: &str,
    identity: &Path,
    argv: &[String],
    cancellation: &CancellationToken,
) -> Result<SshOutput, SshError> {
    if ssh_program == "ssh" && !valid_alias(alias)
        || !identity.is_absolute()
        || argv.is_empty()
        || argv.iter().any(|word| word.contains('\0'))
    {
        return Err(SshError::InvalidInput);
    }

    if cancellation.is_cancelled() {
        return Err(SshError::Cancelled);
    }

    let remote = argv
        .iter()
        .map(|word| quote_remote_word(word))
        .collect::<Vec<_>>()
        .join(" ");
    let mut command = Command::new(ssh_program);
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .arg("-F")
        .arg("none")
        .arg("-o")
        .arg("BatchMode=yes")
        .arg("-o")
        .arg("PubkeyAuthentication=yes")
        .arg("-o")
        .arg("PasswordAuthentication=no")
        .arg("-o")
        .arg("KbdInteractiveAuthentication=no")
        .arg("-o")
        .arg("GSSAPIAuthentication=no")
        .arg("-o")
        .arg("HostbasedAuthentication=no")
        .arg("-o")
        .arg("IdentitiesOnly=yes")
        .arg("-o")
        .arg("IdentityAgent=none")
        .arg("-o")
        .arg("ControlMaster=no")
        .arg("-o")
        .arg("ControlPath=none")
        .arg("-o")
        .arg("ControlPersist=no")
        .arg("-o")
        .arg("ForwardAgent=no")
        .arg("-i")
        .arg(identity)
        .arg("--")
        .arg(alias)
        .arg(remote)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command.spawn().map_err(|_| SshError::Spawn)?;
    let stdout = child.stdout.take().ok_or(SshError::Spawn)?;
    let stderr = child.stderr.take().ok_or(SshError::Spawn)?;

    let result = tokio::select! {
        _ = cancellation.cancelled() => Err(SshError::Cancelled),
        result = timeout(COMMAND_TIMEOUT, async {
            let stdout_task = tokio::spawn(read_capped(stdout));
            let stderr_task = tokio::spawn(read_capped(stderr));
            let status = child.wait().await.map_err(|_| SshError::Spawn)?;
            let (stdout, stderr) = tokio::join!(stdout_task, stderr_task);
            let stdout = stdout.map_err(|_| SshError::Spawn)??;
            let stderr = stderr.map_err(|_| SshError::Spawn)??;
            Ok::<_, SshError>((status, stdout, stderr))
        }) => match result {
            Ok(result) => result,
            Err(_) => Err(SshError::Timeout),
        }
    };

    match result {
        Ok((status, stdout, stderr)) if status.success() => {
            let json = serde_json::from_slice(&stdout).ok();
            Ok(SshOutput {
                stdout,
                stderr: String::from_utf8_lossy(&stderr).into_owned(),
                json,
            })
        }
        Ok((status, _, stderr)) => Err(SshError::Failed {
            status: status.code(),
            diagnostic: diagnostic(&stderr),
        }),
        Err(error) => {
            cleanup(&mut child).await;
            Err(error)
        }
    }
}

async fn cleanup(child: &mut Child) {
    let _ = child.start_kill();
    let _ = timeout(CLEANUP_TIMEOUT, child.wait()).await;
}

async fn read_capped<R: AsyncRead + Unpin>(mut stream: R) -> Result<Vec<u8>, SshError> {
    let mut kept = Vec::new();
    let mut buffer = [0u8; 8192];
    let mut overflow = false;
    loop {
        let count = stream
            .read(&mut buffer)
            .await
            .map_err(|_| SshError::Spawn)?;
        if count == 0 {
            break;
        }
        let remaining = MAX_STREAM_BYTES.saturating_sub(kept.len());
        let copy = count.min(remaining);
        kept.extend_from_slice(&buffer[..copy]);
        overflow |= copy != count;
    }
    // Keep draining after the cap so the child cannot block on a full pipe;
    // the caller will kill it as soon as this reader reports overflow.
    if overflow {
        Err(SshError::OutputLimit)
    } else {
        Ok(kept)
    }
}

fn diagnostic(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return "remote command failed".to_owned();
    }
    trimmed.chars().take(2048).collect()
}

fn valid_alias(alias: &str) -> bool {
    !alias.is_empty()
        && alias.len() <= 255
        && alias
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

/// OpenSSH joins remote command arguments with spaces before sending them.
/// Single-quoting each word makes the remote shell parse the original argv.
fn quote_remote_word(word: &str) -> String {
    let mut quoted = String::with_capacity(word.len() + 2);
    quoted.push('\'');
    for ch in word.chars() {
        if ch == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(ch);
        }
    }
    quoted.push('\'');
    quoted
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::path::PathBuf;

    #[test]
    fn valid_alias_checks_length_and_ascii_characters() {
        // Leading dashes with only allowed characters are accepted by `valid_alias`
        // (option injection is blocked by `--` before the alias in `ssh` argv);
        // option forms carrying `=` or whitespace are rejected.
        for alias in [
            "a",
            "mesh-studio",
            "host.local",
            "a_b",
            "-host",
            "--",
            "Node42",
        ] {
            assert!(valid_alias(alias), "{alias:?}");
        }
        assert!(valid_alias(&"a".repeat(255)));
        assert!(!valid_alias(&"a".repeat(256)));

        for alias in [
            "",
            " ",
            " host",
            "host ",
            "-oProxyCommand=x",
            "-p 22",
            "a b",
            "a\tb",
            "a\nb",
            "a\rb",
            "a@b",
            "a/b",
            "a:b",
            "a;b",
            "a|b",
            "a&b",
            "a$b",
            "a`b",
            "a(b)",
            "a'b",
            "a\"b",
            "a\\b",
            "a*b",
            "a?b",
            "a<b",
            "a>b",
            "café",
        ] {
            assert!(!valid_alias(alias), "{alias:?}");
        }
    }

    #[test]
    fn diagnostic_trims_stderr_and_replaces_invalid_utf8() {
        assert_eq!(diagnostic(b""), "remote command failed");
        assert_eq!(diagnostic(b" \t\r\n"), "remote command failed");
        assert_eq!(diagnostic(b"  access denied\n"), "access denied");
        assert_eq!(diagnostic(b"a\xffb"), "a\u{fffd}b");
    }

    #[test]
    fn diagnostic_keeps_first_2048_characters() {
        let prefix = "é".repeat(2048);
        assert_eq!(diagnostic(format!("{prefix}尾").as_bytes()), prefix);
    }

    #[test]
    fn quote_remote_word_preserves_empty_words_quotes_and_spaces() {
        assert_eq!(quote_remote_word(""), "''");
        assert_eq!(quote_remote_word("plain"), "'plain'");
        assert_eq!(quote_remote_word("foo-bar_1.2"), "'foo-bar_1.2'");
        assert_eq!(quote_remote_word("hello world"), "'hello world'");
        assert_eq!(quote_remote_word(" a  b "), "' a  b '");
        assert_eq!(quote_remote_word("'"), r"''\'''");
        assert_eq!(quote_remote_word("it's"), r"'it'\''s'");
        assert_eq!(quote_remote_word("a'b'c'd"), r"'a'\''b'\''c'\''d'");
        assert_eq!(
            quote_remote_word("$HOME; echo $(id)"),
            "'$HOME; echo $(id)'"
        );
    }

    #[cfg(unix)]
    #[test]
    fn remote_argv_round_trips_shell_words() {
        let words = ["", "space here", "'quote'", "$HOME; *", "line\nbreak", "é"];
        let script = format!(
            "set -- {}; printf '%s\\0' \"$@\"",
            words
                .iter()
                .map(|w| quote_remote_word(w))
                .collect::<Vec<_>>()
                .join(" ")
        );
        let output = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(script)
            .output()
            .unwrap();
        assert!(output.status.success());
        let actual = output
            .stdout
            .strip_suffix(b"\0")
            .expect("NUL-terminated words")
            .split(|b| *b == 0)
            .map(|v| String::from_utf8_lossy(v).into_owned())
            .collect::<Vec<_>>();
        assert_eq!(actual, words);
    }

    /// A child process writes the stub. If this process did, a test forking at
    /// that moment could hold it open and make its exec fail with ETXTBSY.
    #[cfg(unix)]
    fn stub(contents: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ssh-stub");
        let written = std::process::Command::new("/bin/sh")
            .args(["-c", r#"printf '%s' "$1" > "$0" && chmod 700 "$0""#])
            .arg(&path)
            .arg(contents)
            .status()
            .unwrap();
        assert!(written.success());
        (dir, path)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn exact_arguments_exclusive_identity_and_json_output() {
        // Command's cleared environment is intentional; the stub writes beside
        // its own executable.
        let (dir, program) = stub(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"${0%/*}/args\"\nprintf '%s\\n' '{\"ok\":true}'",
        );
        let capture = dir.path().join("args");
        let identity = dir.path().join("key");
        let result = run_with_program(
            program.to_str().unwrap(),
            "device-1",
            &identity,
            &["echo".into(), "a b".into()],
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(result.json, Some(serde_json::json!({"ok": true})));
        assert!(result.stderr.is_empty());
        let args = std::fs::read_to_string(capture).unwrap();
        // Pin the entire argv, including the absence of StrictHostKeyChecking
        // or known-hosts overrides: normal OpenSSH host verification must apply.
        assert_eq!(
            args.lines().collect::<Vec<_>>(),
            vec![
                "-F",
                "none",
                "-o",
                "BatchMode=yes",
                "-o",
                "PubkeyAuthentication=yes",
                "-o",
                "PasswordAuthentication=no",
                "-o",
                "KbdInteractiveAuthentication=no",
                "-o",
                "GSSAPIAuthentication=no",
                "-o",
                "HostbasedAuthentication=no",
                "-o",
                "IdentitiesOnly=yes",
                "-o",
                "IdentityAgent=none",
                "-o",
                "ControlMaster=no",
                "-o",
                "ControlPath=none",
                "-o",
                "ControlPersist=no",
                "-o",
                "ForwardAgent=no",
                "-i",
                identity.to_str().unwrap(),
                "--",
                "device-1",
                "'echo' 'a b'",
            ]
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn timeout_cancellation_and_single_failure() {
        let (_dir, program) = stub("#!/bin/sh\nsleep 10\n");
        let cancellation = CancellationToken::new();
        let task = tokio::spawn({
            let program = program.clone();
            let cancellation = cancellation.clone();
            async move {
                run_with_program(
                    program.to_str().unwrap(),
                    "device",
                    Path::new("/key"),
                    &["true".into()],
                    &cancellation,
                )
                .await
            }
        });
        cancellation.cancel();
        assert_eq!(task.await.unwrap(), Err(SshError::Cancelled));

        let (_dir, program) = stub("#!/bin/sh\nprintf '  denied\\n' >&2\nexit 7\n");
        assert_eq!(
            run_with_program(
                program.to_str().unwrap(),
                "device",
                Path::new("/key"),
                &["false".into()],
                &CancellationToken::new()
            )
            .await,
            Err(SshError::Failed {
                status: Some(7),
                diagnostic: "denied".into()
            })
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn output_overflow_is_drained_and_rejected() {
        let (_dir, program) = stub("#!/bin/sh\nhead -c 70000 /dev/zero\n");
        let result = run_with_program(
            program.to_str().unwrap(),
            "device",
            Path::new("/key"),
            &["true".into()],
            &CancellationToken::new(),
        )
        .await;
        assert_eq!(result, Err(SshError::OutputLimit));
    }
}
