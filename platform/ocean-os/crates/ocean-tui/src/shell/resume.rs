//! Program Resume Protocol (OSC 7577) reporter.
//!
//! When a supporting terminal (such as Rex) injects `OSC7577_TOKEN` into the
//! PTY environment, Ocean reports its active resume command (`ocean` or
//! `ocean --session <uuid>`, plus `--url <url>` when non-default) and current
//! workspace `cwd` via OSC 7577 so a terminal/server restart brings the pane
//! back inside the exact conversation and directory.
//!
//! Protocol reference (Revision 0.6):
//! <https://www.superlogical.com/rex/docs/build/program-resume>
//!
//! Security and lifecycle invariants:
//! - `OSC7577_TOKEN` is never emitted, logged, or exposed in `Debug` output.
//! - Child processes spawned by the TUI strip `OSC7577_TOKEN` so nested shells
//!   or tools cannot replace Ocean's resume record.
//! - `clear=1` is emitted only on an explicit operator quit (`Ctrl-Q`, `/quit`),
//!   never on SIGHUP, SIGTERM, terminal EOF, or panic.

use std::fmt;
use std::io::{self, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use ocean_agent_sdk::AgentSessionId;
use sha2::{Digest, Sha256};

/// Environment variable set by OSC 7577–capable terminals.
pub const TOKEN_ENV: &str = "OSC7577_TOKEN";

const AGENT_COMMAND: &str = "ocean";
const DEFAULT_DAEMON_URL: &str = "http://127.0.0.1:4780";
/// Minimum sequence length every OSC 7577 terminal is required to accept.
const MAX_SEQUENCE_BYTES: usize = 2048;
/// Minimum `argv` element count every OSC 7577 terminal is required to accept.
const MAX_ARGV_ELEMENTS: usize = 64;

type Sink = Box<dyn FnMut(&str) + Send>;

#[derive(Clone, Debug, PartialEq, Eq)]
struct ReportedState {
    session_id: Option<AgentSessionId>,
    workspace_root: String,
}

/// Emits signed OSC 7577 resume/clear sequences when `OSC7577_TOKEN` is set.
///
/// Even when disabled (outside an OSC 7577 terminal or under `#[cfg(test)]`),
/// `Reporter` tracks the latest `(session_id, workspace_root)` state so unit
/// tests can verify lifecycle transitions without writing to stdout.
pub struct Reporter {
    token: Option<String>,
    pid: u32,
    daemon_url: String,
    last_state: Option<ReportedState>,
    last_time: u64,
    cleared: bool,
    sink: Sink,
}

impl fmt::Debug for Reporter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Reporter")
            // Never expose the secret token in debug/log output.
            .field("token_present", &self.token.is_some())
            .field("pid", &self.pid)
            .field("daemon_url", &self.daemon_url)
            .field("last_state", &self.last_state)
            .field("cleared", &self.cleared)
            .finish()
    }
}

impl Reporter {
    /// Build a reporter from the process environment.
    ///
    /// Disabled automatically under `#[cfg(test)]` so `cargo test` running
    /// inside an operator's Rex pane never overwrites the pane's live resume
    /// record.
    pub fn from_env(daemon_url: &str) -> Self {
        #[cfg(test)]
        let token = None;

        #[cfg(not(test))]
        let token = std::env::var(TOKEN_ENV)
            .ok()
            .filter(|value| is_valid_token(value));

        Self::with_sink(
            token,
            std::process::id(),
            daemon_url,
            Box::new(write_to_stdout),
        )
    }

    fn with_sink(token: Option<String>, pid: u32, daemon_url: &str, sink: Sink) -> Self {
        Self {
            token,
            pid,
            daemon_url: daemon_url.trim_end_matches('/').to_string(),
            last_state: None,
            last_time: 0,
            cleared: false,
            sink,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_token_and_sink(
        token: &str,
        pid: u32,
        daemon_url: &str,
        sink: impl FnMut(&str) + Send + 'static,
    ) -> Self {
        let token = is_valid_token(token).then(|| token.to_string());
        Self::with_sink(token, pid, daemon_url, Box::new(sink))
    }

    /// Report the current session and workspace root whenever either changes.
    ///
    /// If the resulting command cannot be represented within OSC 7577 rules
    /// (for example, a relative `cwd`, control characters, or a sequence over
    /// 2048 bytes), emits `clear=1` instead so an outdated record is not kept.
    pub fn sync(&mut self, session_id: Option<AgentSessionId>, workspace_root: &str) {
        let next = ReportedState {
            session_id,
            workspace_root: workspace_root.to_string(),
        };
        if self.last_state.as_ref() == Some(&next) {
            return;
        }
        self.last_state = Some(next);
        self.cleared = false;

        if self.token.is_none() {
            return;
        }
        let argv = build_argv(session_id, &self.daemon_url);
        let time = self.next_time();
        let token = self.token.as_deref().unwrap();
        let seq = format_report(self.pid, time, &argv, Some(workspace_root), token)
            .or_else(|| format_clear(self.pid, time, token));
        if let Some(seq) = seq {
            (self.sink)(&seq);
        }
    }

    /// Emit `clear=1` on a clean operator quit (`Ctrl-Q` or `/quit`).
    ///
    /// Idempotent across repeated calls within one shutdown sequence. Must NOT
    /// be called on SIGHUP, SIGTERM, terminal EOF, or panic.
    pub fn clear(&mut self) {
        self.last_state = None;
        if self.cleared {
            return;
        }
        self.cleared = true;

        if self.token.is_none() {
            return;
        }
        let time = self.next_time();
        let token = self.token.as_deref().unwrap();
        if let Some(seq) = format_clear(self.pid, time, token) {
            (self.sink)(&seq);
        }
    }

    fn next_time(&mut self) -> u64 {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(1)
            .max(1);
        let next = now.max(self.last_time);
        self.last_time = next;
        next
    }

    #[cfg(test)]
    pub(crate) fn reported_state(&self) -> Option<(Option<AgentSessionId>, &str)> {
        self.last_state
            .as_ref()
            .map(|state| (state.session_id, state.workspace_root.as_str()))
    }

    #[cfg(test)]
    pub(crate) fn is_cleared(&self) -> bool {
        self.cleared
    }
}

fn write_to_stdout(seq: &str) {
    let mut out = io::stdout().lock();
    let _ = out.write_all(seq.as_bytes());
    let _ = out.flush();
}

fn is_valid_token(token: &str) -> bool {
    !token.is_empty() && !contains_control_char(token)
}

fn contains_control_char(value: &str) -> bool {
    value
        .chars()
        .any(|c| matches!(c as u32, 0x00..=0x1F | 0x7F | 0x80..=0x9F))
}

fn is_valid_cwd(cwd: &str) -> bool {
    !cwd.is_empty() && !contains_control_char(cwd) && Path::new(cwd).is_absolute()
}

fn is_valid_command(cmd: &str) -> bool {
    if cmd.is_empty() || contains_control_char(cmd) {
        return false;
    }
    if Path::new(cmd).is_absolute() {
        return true;
    }
    // A bare command name contains no `/`, `\`, or drive separator `:`, and
    // cannot start with `-`.
    !cmd.starts_with('-') && !cmd.contains('/') && !cmd.contains('\\') && !cmd.contains(':')
}

fn is_valid_argv(argv: &[String]) -> bool {
    if argv.is_empty() || argv.len() > MAX_ARGV_ELEMENTS {
        return false;
    }
    if !is_valid_command(&argv[0]) {
        return false;
    }
    argv.iter().all(|arg| !contains_control_char(arg))
}

/// One line for the restored terminal after a clean TUI exit.
///
/// `None` when no session is bound, so quitting the start menu prints nothing.
/// The command is [`build_argv`], the same argv OSC 7577 reports, so the
/// printed line and the pane record cannot drift.
pub(crate) fn format_resume_line(
    session_id: Option<AgentSessionId>,
    daemon_url: &str,
) -> Option<String> {
    let argv = build_argv(Some(session_id?), daemon_url);
    Some(format!("Resume this chat: {}", argv.join(" ")))
}

/// Build the `ocean` resume argv for the given session and daemon URL.
pub(crate) fn build_argv(session_id: Option<AgentSessionId>, daemon_url: &str) -> Vec<String> {
    let mut argv = vec![AGENT_COMMAND.to_string()];
    if let Some(id) = session_id {
        argv.push("--session".to_string());
        argv.push(id.0.to_string());
    }
    let normalized_url = daemon_url.trim_end_matches('/');
    if !normalized_url.is_empty() && normalized_url != DEFAULT_DAEMON_URL {
        argv.push("--url".to_string());
        argv.push(normalized_url.to_string());
    }
    argv
}

/// Compute the OSC 7577 SHA-256 MAC over `<body_without_mac>:<token>`.
pub(crate) fn compute_mac(body: &str, token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(body.as_bytes());
    hasher.update(b":");
    hasher.update(token.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// Format a complete `ESC ] 7577 ; ... ESC \` resume report, or `None` if any
/// field violates the OSC 7577 spec or exceeds the 2048-byte limit.
pub(crate) fn format_report(
    pid: u32,
    time: u64,
    argv: &[String],
    cwd: Option<&str>,
    token: &str,
) -> Option<String> {
    if pid == 0 || time == 0 || !is_valid_token(token) || !is_valid_argv(argv) {
        return None;
    }
    let encoded_argv = argv
        .iter()
        .map(|arg| BASE64_STANDARD.encode(arg.as_bytes()))
        .collect::<Vec<_>>()
        .join(",");
    let mut body = format!("pid={pid}:time={time}:argv={encoded_argv}");
    if let Some(dir) = cwd {
        if !is_valid_cwd(dir) {
            return None;
        }
        let encoded_cwd = BASE64_STANDARD.encode(dir.as_bytes());
        body.push_str(":cwd=");
        body.push_str(&encoded_cwd);
    }
    let mac = compute_mac(&body, token);
    let seq = format!("\x1b]7577;{body}:mac={mac}\x1b\\");
    (seq.len() <= MAX_SEQUENCE_BYTES).then_some(seq)
}

/// Format a complete `ESC ] 7577 ; pid=...:time=...:clear=1:mac=... ESC \` sequence.
pub(crate) fn format_clear(pid: u32, time: u64, token: &str) -> Option<String> {
    if pid == 0 || time == 0 || !is_valid_token(token) {
        return None;
    }
    let body = format!("pid={pid}:time={time}:clear=1");
    let mac = compute_mac(&body, token);
    let seq = format!("\x1b]7577;{body}:mac={mac}\x1b\\");
    (seq.len() <= MAX_SEQUENCE_BYTES).then_some(seq)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use uuid::Uuid;

    const SPEC_TOKEN: &str = "dummy-token-replace-me";

    #[test]
    fn spec_vector_nvim_report_matches_verbatim() {
        let argv = vec![
            "nvim".to_string(),
            "-S".to_string(),
            "/home/user/.local/state/nvim/sessions/8f2c1d.vim".to_string(),
        ];
        let seq = format_report(74877, 1795543200, &argv, None, SPEC_TOKEN).expect("valid report");
        assert_eq!(
            seq,
            "\x1b]7577;pid=74877:time=1795543200:argv=bnZpbQ==,LVM=,L2hvbWUvdXNlci8ubG9jYWwvc3RhdGUvbnZpbS9zZXNzaW9ucy84ZjJjMWQudmlt:mac=9dbb99bfb856749a87563839d7ce9062818d78cf25909db93f309e0cd3b1909b\x1b\\"
        );
    }

    #[test]
    fn spec_vector_clear_matches_verbatim() {
        let seq = format_clear(74877, 1795543200, SPEC_TOKEN).expect("valid clear");
        assert_eq!(
            seq,
            "\x1b]7577;pid=74877:time=1795543200:clear=1:mac=c30603369f98fef581a4098be889175b0c74f0641e49f8b25f4326cb38f97c93\x1b\\"
        );
    }

    #[test]
    fn spec_vector_cwd_report_matches_verbatim() {
        let argv = vec!["lazygit".to_string()];
        let seq = format_report(
            74877,
            1795543200,
            &argv,
            Some("/home/user/src/project"),
            SPEC_TOKEN,
        )
        .expect("valid report");
        assert_eq!(
            seq,
            "\x1b]7577;pid=74877:time=1795543200:argv=bGF6eWdpdA==:cwd=L2hvbWUvdXNlci9zcmMvcHJvamVjdA==:mac=35cb909805c380336efd3689a125acc774a9dec8422a1d21492ebec06ca758e1\x1b\\"
        );
    }

    #[test]
    fn format_resume_line_covers_default_url_custom_url_and_no_session() {
        let id = AgentSessionId(Uuid::from_u128(0x01234567_89ab_cdef_0123_456789abcdef));
        let uuid = id.0.to_string();

        assert_eq!(
            format_resume_line(Some(id), DEFAULT_DAEMON_URL),
            Some(format!("Resume this chat: ocean --session {uuid}"))
        );
        // A trailing slash on the default host is still the default argv.
        assert_eq!(
            format_resume_line(Some(id), "http://127.0.0.1:4780/"),
            Some(format!("Resume this chat: ocean --session {uuid}"))
        );
        assert_eq!(
            format_resume_line(Some(id), "http://10.0.0.4:4780/"),
            Some(format!(
                "Resume this chat: ocean --session {uuid} --url http://10.0.0.4:4780"
            ))
        );
        assert_eq!(
            format_resume_line(Some(id), "http://10.0.0.4:4780/"),
            Some(format!(
                "Resume this chat: {}",
                build_argv(Some(id), "http://10.0.0.4:4780/").join(" ")
            ))
        );
        assert_eq!(format_resume_line(None, DEFAULT_DAEMON_URL), None);
        assert_eq!(format_resume_line(None, "http://10.0.0.4:4780"), None);
    }

    #[test]
    fn build_argv_includes_session_and_only_non_default_url() {
        let id = AgentSessionId(Uuid::from_u128(0x01234567_89ab_cdef_0123_456789abcdef));

        assert_eq!(build_argv(None, DEFAULT_DAEMON_URL), vec!["ocean"]);
        assert_eq!(
            build_argv(Some(id), DEFAULT_DAEMON_URL),
            vec!["ocean", "--session", &id.0.to_string()]
        );
        assert_eq!(
            build_argv(Some(id), "http://127.0.0.1:4780/"),
            vec!["ocean", "--session", &id.0.to_string()]
        );
        assert_eq!(
            build_argv(Some(id), "http://10.0.0.4:4780/"),
            vec![
                "ocean",
                "--session",
                &id.0.to_string(),
                "--url",
                "http://10.0.0.4:4780",
            ]
        );
    }

    #[test]
    fn rejects_invalid_cwd_control_chars_and_oversized_reports() {
        let argv = vec!["ocean".to_string()];
        assert!(format_report(42, 100, &argv, Some("relative/dir"), SPEC_TOKEN).is_none());
        assert!(format_report(42, 100, &argv, Some("/tmp/bad\ndir"), SPEC_TOKEN).is_none());
        assert!(
            format_report(42, 100, &["./ocean".to_string()], Some("/tmp"), SPEC_TOKEN).is_none()
        );
        assert!(format_report(
            42,
            100,
            &["ocean".to_string(), "arg\x1b[31m".to_string()],
            Some("/tmp"),
            SPEC_TOKEN
        )
        .is_none());

        let huge_cwd = format!("/{}", "a".repeat(2000));
        assert!(format_report(42, 100, &argv, Some(&huge_cwd), SPEC_TOKEN).is_none());
    }

    #[test]
    fn debug_redacts_token() {
        let reporter = Reporter::with_token_and_sink(
            "super-secret-token-value-1234",
            99,
            DEFAULT_DAEMON_URL,
            |_| {},
        );
        let debug = format!("{reporter:?}");
        assert!(!debug.contains("super-secret-token-value-1234"));
        assert!(debug.contains("token_present: true"));
    }

    fn parse_osc_7577(seq: &str, token: &str) -> Vec<(String, String)> {
        let body_and_mac = seq
            .strip_prefix("\x1b]7577;")
            .and_then(|s| s.strip_suffix("\x1b\\"))
            .expect("OSC 7577 framing");
        let (body, mac) = body_and_mac.rsplit_once(":mac=").expect("trailing mac");
        assert_eq!(mac, compute_mac(body, token), "MAC must verify");
        body.split(':')
            .map(|pair| {
                let (k, v) = pair.split_once('=').expect("key=value");
                (k.to_string(), v.to_string())
            })
            .collect()
    }

    fn decode_argv(fields: &[(String, String)]) -> Vec<String> {
        let raw = fields
            .iter()
            .find(|(k, _)| k == "argv")
            .map(|(_, v)| v.as_str())
            .expect("argv field");
        raw.split(',')
            .map(|part| {
                String::from_utf8(BASE64_STANDARD.decode(part).expect("valid b64"))
                    .expect("valid utf8")
            })
            .collect()
    }

    fn decode_cwd(fields: &[(String, String)]) -> String {
        let raw = fields
            .iter()
            .find(|(k, _)| k == "cwd")
            .map(|(_, v)| v.as_str())
            .expect("cwd field");
        String::from_utf8(BASE64_STANDARD.decode(raw).expect("valid b64")).expect("valid utf8")
    }

    #[test]
    fn reporter_dedups_updates_on_bind_cd_new_and_clears_once_on_quit() {
        let sent: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sink_buf = Arc::clone(&sent);
        let mut reporter =
            Reporter::with_token_and_sink(SPEC_TOKEN, 4242, DEFAULT_DAEMON_URL, move |seq| {
                sink_buf.lock().unwrap().push(seq.to_string())
            });

        let dir_a = std::env::temp_dir().join("ocean-osc-a");
        let dir_b = std::env::temp_dir().join("ocean-osc-b");
        let dir_a_str = dir_a.to_string_lossy().into_owned();
        let dir_b_str = dir_b.to_string_lossy().into_owned();
        let session_a = AgentSessionId(Uuid::from_u128(1));
        let session_b = AgentSessionId(Uuid::from_u128(2));

        // 1. Initial unbound launch.
        reporter.sync(None, &dir_a_str);
        // Duplicate state emits nothing.
        reporter.sync(None, &dir_a_str);
        // 2. Session binds.
        reporter.sync(Some(session_a), &dir_a_str);
        // 3. `/cd` moves workspace while keeping bound session.
        reporter.sync(Some(session_a), &dir_b_str);
        // 4. Switch to another session.
        reporter.sync(Some(session_b), &dir_b_str);
        // 5. `/new` unbinds session.
        reporter.sync(None, &dir_b_str);
        // 6. Clean quit emits clear=1 once (second call is idempotent).
        reporter.clear();
        reporter.clear();

        let frames = sent.lock().unwrap();
        assert_eq!(frames.len(), 6);

        let f0 = parse_osc_7577(&frames[0], SPEC_TOKEN);
        assert_eq!(decode_argv(&f0), vec!["ocean"]);
        assert_eq!(decode_cwd(&f0), dir_a_str);

        let f1 = parse_osc_7577(&frames[1], SPEC_TOKEN);
        assert_eq!(
            decode_argv(&f1),
            vec!["ocean", "--session", &session_a.0.to_string()]
        );
        assert_eq!(decode_cwd(&f1), dir_a_str);

        let f2 = parse_osc_7577(&frames[2], SPEC_TOKEN);
        assert_eq!(
            decode_argv(&f2),
            vec!["ocean", "--session", &session_a.0.to_string()]
        );
        assert_eq!(decode_cwd(&f2), dir_b_str);

        let f3 = parse_osc_7577(&frames[3], SPEC_TOKEN);
        assert_eq!(
            decode_argv(&f3),
            vec!["ocean", "--session", &session_b.0.to_string()]
        );
        assert_eq!(decode_cwd(&f3), dir_b_str);

        let f4 = parse_osc_7577(&frames[4], SPEC_TOKEN);
        assert_eq!(decode_argv(&f4), vec!["ocean"]);
        assert_eq!(decode_cwd(&f4), dir_b_str);

        let f5 = parse_osc_7577(&frames[5], SPEC_TOKEN);
        assert!(f5.iter().any(|(k, v)| k == "clear" && v == "1"));
        assert!(!f5.iter().any(|(k, _)| k == "argv"));
    }

    #[test]
    fn unrepresentable_state_emits_clear_instead_of_stale_record() {
        let sent: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sink_buf = Arc::clone(&sent);
        let mut reporter =
            Reporter::with_token_and_sink(SPEC_TOKEN, 4242, DEFAULT_DAEMON_URL, move |seq| {
                sink_buf.lock().unwrap().push(seq.to_string())
            });

        let valid_dir = std::env::temp_dir().to_string_lossy().into_owned();
        reporter.sync(None, &valid_dir);
        reporter.sync(None, "relative/path");

        let frames = sent.lock().unwrap();
        assert_eq!(frames.len(), 2);
        let f1 = parse_osc_7577(&frames[1], SPEC_TOKEN);
        assert!(f1.iter().any(|(k, v)| k == "clear" && v == "1"));
    }
}
