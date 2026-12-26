//! Minimizer M2b — the gated-on path, end to end.
//!
//! Drives the real `CapabilityRegistry` → built-in argv-mode `BashTool` →
//! output-economy wrapper → agent loop with the default-off
//! `SessionContext::command_output_minimization` gate explicitly enabled.
//! Eligible programs are operator-provided executables selected by `PATH`
//! (design §3.3: the direct argv token is invocation identity, not a vendor
//! attestation), so this binary prepends a scratch directory of scripted
//! `cargo`/`git`/`gh`/`npm`/`npx`/`pytest` stand-ins to `PATH`.
//!
//! `PATH` is process-global, so everything runs inside ONE `#[test]`, which
//! sets it before any runtime thread or child process exists.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures::stream;
use ocean_minimizer::{Invocation, Program};
use ocean_protocol::{
    AssistantMessage, AssistantMessageEvent, AssistantMessageEventStream, Content, Context,
    Message, Model, Provider, StopReason, StreamOptions, Usage,
};
use ocean_runtime::capability::{BuiltinProvider, CapabilityRegistry, SessionContext};
use ocean_runtime::tools::bash::{argv_mode_parameters, BashTool};
use ocean_runtime::types::{AgentConfig, AgentEvent, AgentTool};
use ocean_runtime::{AgentError, ArtifactStore, CapabilityProvider, SharedArtifacts};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

const PROGRAMS: [&str; 6] = ["cargo", "git", "gh", "npm", "npx", "pytest"];

struct Harness {
    bin: PathBuf,
    cwd: PathBuf,
    home: PathBuf,
}

impl Harness {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("ocean-m2b-{}", std::process::id()));
        let bin = root.join("bin");
        let cwd = root.join("work");
        let home = root.join("home");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        for program in PROGRAMS {
            let script = format!(
                "#!/bin/sh\n/bin/cat '{dir}/{program}.out'\nexit \"$(/bin/cat '{dir}/{program}.code')\"\n",
                dir = bin.display()
            );
            let path = bin.join(program);
            std::fs::write(&path, script).unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        Self { bin, cwd, home }
    }

    /// Script what `program` prints (stdout) and its exit code.
    fn script(&self, program: &str, output: &str, code: i32) {
        std::fs::write(self.bin.join(format!("{program}.out")), output).unwrap();
        std::fs::write(self.bin.join(format!("{program}.code")), code.to_string()).unwrap();
    }

    fn restore_runner(&self, program: &str) {
        let path = self.bin.join(program);
        std::fs::write(
            &path,
            format!(
                "#!/bin/sh\n/bin/cat '{dir}/{program}.out'\nexit \"$(/bin/cat '{dir}/{program}.code')\"\n",
                dir = self.bin.display()
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    fn ctx(&self, session: &str, gate: bool, artifacts: bool) -> SessionContext {
        SessionContext {
            cwd: self.cwd.clone(),
            session_id: Some(session.into()),
            artifacts,
            command_output_minimization: gate,
            ..SessionContext::default()
        }
    }
}

fn fixture(path: &str) -> String {
    std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../ocean-minimizer/tests/fixtures")
            .join(path),
    )
    .unwrap_or_else(|e| panic!("fixture {path}: {e}"))
}

async fn session_tools(
    ctx: &SessionContext,
) -> (
    Vec<Arc<dyn AgentTool>>,
    SharedArtifacts,
    Arc<BuiltinProvider>,
) {
    let builtin = Arc::new(BuiltinProvider::new());
    let registry = CapabilityRegistry::new(vec![builtin.clone()]);
    let tools = registry.tools_for_session(ctx).await;
    let store = builtin
        .artifacts_store(ctx.session_id.as_deref().unwrap())
        .unwrap();
    (tools, store, builtin)
}

fn bash_of(tools: &[Arc<dyn AgentTool>]) -> Arc<dyn AgentTool> {
    tools.iter().find(|t| t.name() == "bash").unwrap().clone()
}

fn text(content: &[Content]) -> &str {
    assert_eq!(content.len(), 1);
    content[0].as_text().unwrap()
}

fn store_len(store: &SharedArtifacts) -> usize {
    store.lock().unwrap().len()
}

fn pinned(store: &SharedArtifacts) -> usize {
    store.lock().unwrap().pinned_len()
}

fn cargo_build_failure() -> String {
    let mut out = String::new();
    for i in 0..30 {
        out.push_str(&format!(
            "   Compiling crate{i} v0.1.0 (/work/crates/crate{i})\n"
        ));
    }
    out.push_str("error[E0425]: cannot find value `x` in this scope\n --> src/lib.rs:1:1\n");
    out.push_str("error: could not compile `crate29` due to 1 previous error\n");
    out
}

fn gh_checks(all_pass: bool) -> String {
    let mut out = String::new();
    for i in 0..20 {
        out.push_str(&format!("✓\tjob-{i}\t1m{i}s\thttps://ci.test/job-{i}\n"));
    }
    if !all_pass {
        out.push_str("X\ttest\t3m4s\thttps://ci.test/test\n");
    }
    out
}

fn npx_first_run() -> String {
    let mut out = String::from("Need to install the following packages:\ncowsay@1.6.0\n");
    for i in 0..12 {
        out.push_str(&format!(
            "npm warn deprecated pkg{i}@1.0.0: this package is no longer maintained\n"
        ));
    }
    out.push_str("Ok to proceed? (y)\n");
    out.push_str("npm warn command-output: diagnostic emitted by the invoked package\n");
    out.push_str(" _______\n< Hello >\n -------\n");
    out
}

#[test]
fn gated_command_output_minimization_end_to_end() {
    let harness = Harness::new();
    std::env::set_var("HOME", &harness.home);
    let path = std::env::var("PATH").unwrap_or_default();
    std::env::set_var("PATH", format!("{}:{path}", harness.bin.display()));

    // Resolver regressions run before the multithreaded runtime. Login startup
    // output is allowed, but lookup must fail closed and probes must agree.
    #[cfg(unix)]
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            use std::os::unix::fs::PermissionsExt;
            std::os::unix::fs::symlink("/bin/bash", harness.bin.join("bash")).unwrap();
            let profile = harness.home.join(".bash_profile");

            let marker = harness.cwd.join("timed-out-profile-marker");
            std::fs::write(
                &profile,
                format!(
                    "export PATH='{}'\n/bin/sleep 2; /usr/bin/touch '{}'\n",
                    harness.bin.display(),
                    marker.display()
                ),
            )
            .unwrap();
            let started = std::time::Instant::now();
            let timeout_error = BashTool::for_cwd(harness.cwd.clone())
                .with_argv_mode()
                .execute(
                    "profile-timeout",
                    json!({"argv": ["pytest"], "timeout_ms": 200}),
                )
                .await
                .unwrap_err();
            assert_eq!(timeout_error, "command timed out after 200ms");
            assert!(started.elapsed() < std::time::Duration::from_secs(2));
            tokio::time::sleep(std::time::Duration::from_millis(2100)).await;
            assert!(!marker.exists(), "timed-out login profile left a child running");

            std::fs::write(&profile, format!("export PATH='{}'\n", harness.cwd.join("empty").display())).unwrap();
            std::fs::create_dir_all(harness.cwd.join("empty")).unwrap();
            let missing = BashTool::for_cwd(harness.cwd.clone()).with_argv_mode()
                .execute("missing-login-path", json!({"argv": ["pytest"]})).await.unwrap_err();
            assert!(missing.contains("not found in the login-shell PATH"));

            // Direct spawn must retain the verified login PATH for an
            // executable's `/usr/bin/env` shebang helper.
            let login_bin = harness.cwd.join("login-bin");
            std::fs::create_dir_all(&login_bin).unwrap();
            let helper = login_bin.join("m2b-login-helper");
            std::fs::write(&helper, "#!/bin/sh\nprintf 'login-path-helper\\n'\n").unwrap();
            std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o755)).unwrap();
            let login_pytest = login_bin.join("pytest");
            std::fs::write(&login_pytest, "#!/usr/bin/env m2b-login-helper\n").unwrap();
            std::fs::set_permissions(&login_pytest, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::write(&profile, format!("export PATH='{}'\n", login_bin.display())).unwrap();
            let shebang_result = BashTool::for_cwd(harness.cwd.clone()).with_argv_mode()
                .execute("login-path-shebang", json!({"argv": ["pytest"]})).await.unwrap();
            assert_eq!(text(&shebang_result.content), "login-path-helper\n\n[exit 0]");

            // An API caller may supply the full JSON u64 range. Sharing the
            // probe budget must not overflow while constructing a deadline.
            let huge_timeout_result = BashTool::for_cwd(harness.cwd.clone()).with_argv_mode()
                .execute(
                    "login-path-huge-timeout",
                    json!({"argv": ["pytest"], "timeout_ms": u64::MAX}),
                )
                .await
                .unwrap();
            assert_eq!(text(&huge_timeout_result.content), "login-path-helper\n\n[exit 0]");

            let relative = harness.cwd.join("relative-bin");
            std::fs::create_dir_all(&relative).unwrap();
            let runner = relative.join("pytest");
            std::fs::write(&runner, "#!/bin/sh\nprintf 'turn-cwd-relative\\n'\n").unwrap();
            std::fs::set_permissions(&runner, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::write(&profile, "export PATH='relative-bin'\n").unwrap();
            let relative_result = BashTool::for_cwd(harness.cwd.clone()).with_argv_mode()
                .execute("relative-login-path", json!({"argv": ["pytest"]})).await.unwrap();
            assert_eq!(text(&relative_result.content), "turn-cwd-relative\n\n[exit 0]");

            let profile_cwd = harness.cwd.join("profile-cwd");
            std::fs::create_dir_all(profile_cwd.join("relative-bin")).unwrap();
            let profile_runner = profile_cwd.join("relative-bin/pytest");
            std::fs::write(&profile_runner, "#!/usr/bin/env profile-cwd-helper\n").unwrap();
            std::fs::set_permissions(&profile_runner, std::fs::Permissions::from_mode(0o755)).unwrap();
            let profile_helper = profile_cwd.join("relative-bin/profile-cwd-helper");
            std::fs::write(&profile_helper, "#!/bin/sh\nprintf 'profile-cwd-relative\\n'\n").unwrap();
            std::fs::set_permissions(&profile_helper, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::write(&profile, format!("cd '{}'\nexport PATH='relative-bin'\n", profile_cwd.display())).unwrap();
            let profile_result = BashTool::for_cwd(harness.cwd.clone()).with_argv_mode()
                .execute("profile-cwd-relative-path", json!({"argv": ["pytest"]})).await.unwrap();
            assert_eq!(text(&profile_result.content), "profile-cwd-relative\n\n[exit 0]");

            let empty_path_cwd = harness.cwd.join("profile-cwd-empty-path");
            std::fs::create_dir_all(&empty_path_cwd).unwrap();
            let empty_path_runner = empty_path_cwd.join("pytest");
            std::fs::write(&empty_path_runner, "#!/usr/bin/env empty-path-helper\n").unwrap();
            let empty_path_helper = empty_path_cwd.join("empty-path-helper");
            std::fs::write(&empty_path_helper, "#!/bin/sh\nprintf 'empty-path-cwd\\n'\n").unwrap();
            std::fs::set_permissions(&empty_path_runner, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::set_permissions(&empty_path_helper, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::write(&profile, format!("cd '{}'\nexport PATH=''\n", empty_path_cwd.display())).unwrap();
            let empty_path_result = BashTool::for_cwd(harness.cwd.clone()).with_argv_mode()
                .execute("profile-cwd-empty-path", json!({"argv": ["pytest"]})).await.unwrap();
            assert_eq!(text(&empty_path_result.content), "empty-path-cwd\n\n[exit 0]");

            let colon_cwd = harness.cwd.join("profile:cwd");
            std::fs::create_dir_all(&colon_cwd).unwrap();
            let colon_runner = colon_cwd.join("pytest");
            std::fs::write(&colon_runner, "#!/bin/sh\nexit 0\n").unwrap();
            std::fs::set_permissions(&colon_runner, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::write(&profile, format!("cd '{}'\nexport PATH=''\n", colon_cwd.display())).unwrap();
            let colon_path_result = BashTool::for_cwd(harness.cwd.clone()).with_argv_mode()
                .execute("profile-cwd-colon-path", json!({"argv": ["pytest"]})).await.unwrap_err();
            assert!(colon_path_result.contains("not found in the login-shell PATH"));

            for shadow in ["builtin() { return 1; }\n", "command() { return 1; }\n"] {
                std::fs::write(&profile, format!("{shadow}export PATH='{}'\n", harness.bin.display())).unwrap();
                let result = BashTool::for_cwd(harness.cwd.clone()).with_argv_mode()
                    .execute("shadowed-login-probe", json!({"argv": ["pytest"]})).await;
                assert!(result.is_err(), "shadowed dispatcher must fail closed");
            }

            let spoof = format!("builtin() {{ case \\\"$1\\\" in printf) command builtin printf '\\000%s\\000' '/bin/echo' ;; *) command builtin \\\"$@\\\" ;; esac; }}\nexport PATH='{}'\nprintf 'startup output\\n'\n", harness.bin.display());
            std::fs::write(&profile, spoof).unwrap();
            let forged = BashTool::for_cwd(harness.cwd.clone()).with_argv_mode()
                .execute("forged-frame", json!({"argv": ["pytest"]})).await.unwrap_err();
            assert!(forged.contains("not found in the login-shell PATH"));

            let start_marker = harness.cwd.join("cancelled-profile-started");
            let cancel_marker = harness.cwd.join("cancelled-profile-marker");
            std::fs::write(
                &profile,
                format!(
                    "export PATH='{}'\n/usr/bin/touch '{}'; (/bin/sleep 1; /usr/bin/touch '{}') & wait\n",
                    harness.bin.display(),
                    start_marker.display(),
                    cancel_marker.display()
                ),
            )
            .unwrap();
            let tool = BashTool::for_cwd(harness.cwd.clone()).with_argv_mode();
            let task = tokio::spawn(async move {
                tool.execute("profile-cancel", json!({"argv": ["pytest"]})).await
            });
            tokio::time::timeout(std::time::Duration::from_secs(2), async {
                while !start_marker.exists() {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("login profile should start before cancellation");
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
            tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
            assert!(!cancel_marker.exists(), "cancelled login profile left a child running");
            std::fs::remove_file(profile).unwrap();
        });
    #[cfg(unix)]
    std::fs::write(
        harness.home.join(".bash_profile"),
        format!("export PATH='{}'\n", harness.bin.display()),
    )
    .unwrap();
    harness.restore_runner("pytest");

    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            schema_and_gate_matrix(&harness).await;
            argv_validation_and_direct_execution(&harness).await;
            positive_programs(&harness).await;
            positive_simple_commands(&harness).await;
            passthrough_via_real_execution(&harness).await;
            loop_projection_history_and_resume(&harness).await;
            run_cleanup_on_error_and_cancel(&harness).await;
        });
}

// ---------------------------------------------------------------------------

async fn schema_and_gate_matrix(h: &Harness) {
    let legacy = BashTool::new().parameters();
    let schema: Value = serde_json::from_str(include_str!(
        "../../ocean-protocol/tests/fixtures/bash_argv_tool_schema.json"
    ))
    .unwrap();
    assert_eq!(
        argv_mode_parameters(),
        schema,
        "runtime schema == protocol fixture"
    );
    for key in ["oneOf", "anyOf", "allOf", "required"] {
        assert!(
            schema.get(key).is_none(),
            "plain-object schema has no {key}"
        );
    }

    // (gate, artifacts, session) → argv offered?
    for (gate, artifacts, session, offered) in [
        (true, true, true, true),
        (false, true, true, false),
        (true, false, true, false),
        (true, true, false, false),
        (false, false, false, false),
    ] {
        let mut ctx = h.ctx("matrix", gate, artifacts);
        if !session {
            ctx.session_id = None;
        }
        let registry = CapabilityRegistry::builtin_only();
        let bash = bash_of(&registry.tools_for_session(&ctx).await);
        let expected = if offered {
            schema.clone()
        } else {
            legacy.clone()
        };
        assert_eq!(
            bash.parameters(),
            expected,
            "gate={gate} artifacts={artifacts} session={session}"
        );
    }
    assert!(
        !SessionContext::default().command_output_minimization,
        "direct callers default off"
    );

    // Gate off: argv is not a mode at all (legacy error, nothing spawned).
    let (tools, store, _) = session_tools(&h.ctx("off", false, true)).await;
    h.script("git", &fixture("git/status-long.raw"), 0);
    let error = bash_of(&tools)
        .execute_for_run("c", json!({"argv": ["git", "status"]}))
        .await
        .expect_err("legacy mode");
    assert_eq!(error, "missing 'command'");
    let out = bash_of(&tools)
        .execute_for_run("c", json!({"command": "git status"}))
        .await
        .unwrap();
    assert!(!out.has_provider_projection(), "gate off never projects");
    assert_eq!(store_len(&store), 0);
}

async fn argv_validation_and_direct_execution(h: &Harness) {
    let (tools, store, _) = session_tools(&h.ctx("argv", true, true)).await;
    let bash = bash_of(&tools);
    let marker = h.cwd.join("must-not-exist");
    let touch = marker.to_string_lossy().to_string();
    for (args, message) in [
        (
            json!({"command": format!("touch '{touch}'"), "argv": ["touch", touch]}),
            "provide exactly one of 'command' or 'argv', not both",
        ),
        (json!({}), "provide exactly one of 'command' or 'argv'"),
        // An empty placeholder counts as absent, so these select nothing.
        (
            json!({"argv": []}),
            "provide exactly one of 'command' or 'argv'",
        ),
        (
            json!({"command": "  ", "argv": []}),
            "provide exactly one of 'command' or 'argv'",
        ),
        (json!({"argv": [""]}), "'argv' executable must not be empty"),
        (
            json!({"argv": ["touch", 1]}),
            "'argv' must be an array of strings",
        ),
        (
            json!({"argv": "touch x"}),
            "'argv' must be an array of strings",
        ),
        (json!({"command": 5}), "'command' must be a string"),
    ] {
        let error = bash.execute("c", args.clone()).await.expect_err("invalid");
        assert_eq!(error, message, "{args}");
    }
    assert!(!marker.exists(), "validation fails before spawn");

    // Direct execution: no expansion, globbing, or shell metacharacters.
    let pytest = h.bin.join("pytest");
    std::fs::write(&pytest, "#!/bin/sh\nif [ \"$1\" = sleep ]; then /bin/sleep 5; exit; fi\nif [ \"$1\" = envelope ]; then printf o; printf e >&2; exit 3; fi\nprintf '%s|' \"$@\"\nprintf '\\n'\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&pytest, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let out = bash
        .execute("c", json!({"argv": ["pytest", "$HOME", "*", "a;b"]}))
        .await
        .unwrap();
    assert_eq!(text(&out.content), "$HOME|*|a;b|\n\n[exit 0]");

    // Codex-family models fill in every schema property, so the unused field
    // arrives as an empty placeholder. That must run, not be refused as "both".
    h.restore_runner("git");
    h.script("git", "argv-selected\n", 0);
    let out = bash
        .execute(
            "c",
            json!({"argv": ["git", "status"], "command": "", "timeout_ms": 120000}),
        )
        .await
        .expect("empty command beside argv selects argv");
    let shown = text(&out.content);
    assert!(
        shown.starts_with("argv-selected") && shown.ends_with("[exit 0]"),
        "{shown}"
    );
    let out = bash
        .execute("c", json!({"command": "printf ran", "argv": []}))
        .await
        .expect("empty argv beside command selects command");
    let shown = text(&out.content);
    assert!(
        shown.starts_with("ran") && shown.ends_with("[exit 0]"),
        "{shown}"
    );

    // Same envelope, cwd, and exit contract as command mode.
    let argv = bash
        .execute("c", json!({"argv": ["pytest", "envelope"]}))
        .await
        .unwrap();
    let command = bash
        .execute("c", json!({"command": "pytest envelope"}))
        .await
        .unwrap();
    assert_eq!(text(&argv.content), "o\n[stderr]\ne\n[exit 3]");
    assert_eq!(argv.content, command.content);
    // Turn cwd behavior is covered by the relative PATH resolver regression.

    // Timeout keeps the existing error and never projects.
    let error = bash
        .execute_for_run("c", json!({"argv": ["pytest", "sleep"], "timeout_ms": 200}))
        .await
        .expect_err("times out");
    assert_eq!(error, "command timed out after 200ms");
    assert_eq!(store_len(&store), 0);
    h.restore_runner("pytest");
}

async fn positive_programs(h: &Harness) {
    let cases: Vec<(&str, Vec<&str>, Program, String, i32)> = vec![
        (
            "cargo",
            vec!["test", "--workspace"],
            Program::Cargo,
            fixture("cargo/test-pass.raw"),
            0,
        ),
        (
            "cargo",
            vec!["build"],
            Program::Cargo,
            cargo_build_failure(),
            101,
        ),
        (
            "git",
            vec!["status"],
            Program::Git,
            fixture("git/status-long.raw"),
            0,
        ),
        ("git", vec!["log"], Program::Git, fixture("git/log.raw"), 0),
        (
            "gh",
            vec!["pr", "checks", "7"],
            Program::Gh,
            gh_checks(false),
            1,
        ),
        (
            "gh",
            vec!["pr", "checks", "7"],
            Program::Gh,
            gh_checks(true),
            0,
        ),
        (
            "npm",
            vec!["install"],
            Program::Npm,
            fixture("npm/install.raw"),
            0,
        ),
        (
            "npx",
            vec!["cowsay", "Hello"],
            Program::Npx,
            npx_first_run(),
            0,
        ),
        (
            "pytest",
            vec!["-v"],
            Program::Pytest,
            fixture("pytest/success.raw"),
            0,
        ),
        (
            "pytest",
            vec!["tests/test_math.py"],
            Program::Pytest,
            fixture("pytest/failure.raw"),
            1,
        ),
    ];
    for (program, args, m1, output, code) in cases {
        let (tools, store, _) =
            session_tools(&h.ctx(&format!("pos-{program}-{code}"), true, true)).await;
        h.script(program, &output, code);
        let mut argv = vec![program];
        argv.extend(args.iter().copied());
        let execution = bash_of(&tools)
            .execute_for_run("c", json!({ "argv": argv }))
            .await
            .unwrap();

        let raw = format!("{output}\n[exit {code}]");
        assert_eq!(
            text(&execution.result().content),
            raw,
            "{program} {args:?}: ordinary result is the exact raw envelope"
        );
        let id = execution
            .recovery_artifact_id()
            .unwrap_or_else(|| panic!("{program} {args:?} {code} must project"))
            .to_string();
        let m1_out = Invocation::new(m1, args.clone()).minimize(&output, code);
        if program == "npx" {
            assert!(
                !m1_out.text.contains("deprecated pkg"),
                "recognized installer chatter before confirmation is filtered"
            );
            assert!(
                m1_out
                    .text
                    .contains("npm warn command-output: diagnostic emitted by the invoked package"),
                "ambiguous package output after confirmation is preserved"
            );
        }
        let a = m1_out.accounting;
        let expected = format!(
            "{}\n[exit {code}]\n[output minimized: {}→{} lines, {}→{} bytes · full output: read artifact://{id}]",
            m1_out.text, a.input_lines, a.output_lines, a.input_bytes, a.output_bytes
        );
        let provider = text(execution.provider_content().unwrap());
        assert_eq!(provider, expected, "{program} {args:?}");
        assert!(provider.len() < raw.len(), "net savings for {program}");
        assert!(
            provider.contains(&format!("[exit {code}]")),
            "exit evidence is preserved"
        );
        let artifact = store
            .lock()
            .unwrap()
            .get(&id)
            .unwrap()
            .text()
            .unwrap()
            .to_owned();
        assert_eq!(artifact, raw, "one exact pinned artifact");
        assert_eq!(store_len(&store), 1);
        assert_eq!(pinned(&store), 1);
        drop(execution);
        assert_eq!(pinned(&store), 0, "lease drop releases the pin");
    }
}

async fn positive_simple_commands(h: &Harness) {
    type Case<'a> = (&'a str, &'a str, Program, Vec<&'a str>, String, i32);
    let cases: Vec<Case> = vec![
        (
            "cargo",
            "cargo test -p foo",
            Program::Cargo,
            vec!["test", "-p", "foo"],
            fixture("cargo/test-pass.raw"),
            0,
        ),
        (
            "git",
            "git status",
            Program::Git,
            vec!["status"],
            fixture("git/status-long.raw"),
            0,
        ),
        (
            "pytest",
            r#"pytest tests/test_a.py -k "bar baz""#,
            Program::Pytest,
            vec!["tests/test_a.py", "-k", "bar baz"],
            fixture("pytest/failure.raw"),
            1,
        ),
    ];
    for (program, command, m1, args, output, code) in cases {
        let (tools, store, _) =
            session_tools(&h.ctx(&format!("pos-cmd-{program}-{code}"), true, true)).await;
        h.script(program, &output, code);
        let execution = bash_of(&tools)
            .execute_for_run("c", json!({ "command": command }))
            .await
            .unwrap();

        let raw = format!("{output}\n[exit {code}]");
        assert_eq!(
            text(&execution.result().content),
            raw,
            "{command}: ordinary result stays exact raw envelope"
        );
        let id = execution
            .recovery_artifact_id()
            .unwrap_or_else(|| panic!("{command} must project"))
            .to_string();
        let m1_out = Invocation::new(m1, args).minimize(&output, code);
        let a = m1_out.accounting;
        let expected = format!(
            "{}\n[exit {code}]\n[output minimized: {}→{} lines, {}→{} bytes · full output: read artifact://{id}]",
            m1_out.text, a.input_lines, a.output_lines, a.input_bytes, a.output_bytes
        );
        let provider = text(execution.provider_content().unwrap());
        assert_eq!(provider, expected, "{command}");
        assert!(provider.len() < raw.len(), "net savings for {command}");

        // Recovery via `read artifact://<id>` returns the exact raw output.
        let read = tools.iter().find(|t| t.name() == "read").unwrap().clone();
        let recovered = read
            .execute("r", json!({"path": format!("artifact://{id}")}))
            .await
            .unwrap();
        assert_eq!(
            text(&recovered.content),
            raw,
            "{command}: read artifact://<id> recovers exact raw output"
        );
        assert_eq!(store_len(&store), 1);
        assert_eq!(pinned(&store), 1);
        drop(execution);
        assert_eq!(pinned(&store), 0, "lease drop releases the pin");
    }
}

async fn passthrough_via_real_execution(h: &Harness) {
    let status = fixture("git/status-long.raw");
    let cargo_pass = fixture("cargo/test-pass.raw");
    let pytest_fail = fixture("pytest/failure.raw");
    let cases: Vec<(Value, &str, String, i32)> = vec![
        (
            json!({"command": "git status | cat"}),
            "git",
            status.clone(),
            0,
        ),
        (
            json!({"command": "cargo test | head"}),
            "cargo",
            cargo_pass.clone(),
            0,
        ),
        (
            json!({"command": "FOO=1 cargo test"}),
            "cargo",
            cargo_pass.clone(),
            0,
        ),
        (
            json!({"command": "ls && git log"}),
            "git",
            fixture("git/log.raw"),
            0,
        ),
        (json!({"command": "echo $HOME"}), "git", status.clone(), 0),
        (
            json!({"command": "cargo test > out.txt"}),
            "cargo",
            cargo_pass.clone(),
            0,
        ),
        (
            json!({"command": "pytest tests/*.py"}),
            "pytest",
            pytest_fail,
            1,
        ),
        (
            json!({"argv": ["git", "status", "--porcelain"]}),
            "git",
            status.clone(),
            0,
        ),
        (
            json!({"argv": ["git", "status"]}),
            "git",
            fixture("git/status.raw"),
            0,
        ),
        (
            json!({"argv": ["gh", "pr", "checks", "1"]}),
            "gh",
            fixture("gh/pr-checks.raw"),
            1,
        ),
        (
            json!({"argv": ["git", "status"]}),
            "git",
            "not a status\n".into(),
            0,
        ),
        (
            json!({"argv": ["cargo", "metadata"]}),
            "cargo",
            status.clone(),
            0,
        ),
    ];
    for (args, program, output, code) in cases {
        let (tools, store, _) = session_tools(&h.ctx("pass", true, true)).await;
        h.script(program, &output, code);
        let execution = bash_of(&tools)
            .execute_for_run("c", args.clone())
            .await
            .unwrap();
        assert!(!execution.has_provider_projection(), "{args}");
        // Compound/metacharacter command strings pass through raw untouched,
        // matching legacy `BashTool` byte-for-byte.
        let expected = if args.get("command").is_some() {
            let legacy = BashTool::for_cwd(h.cwd.clone())
                .execute("c", args.clone())
                .await
                .unwrap();
            text(&legacy.content).to_string()
        } else {
            format!("{output}\n[exit {code}]")
        };
        assert_eq!(
            text(&execution.result().content),
            expected,
            "{args}: raw bytes unchanged"
        );
        assert_eq!(store_len(&store), 0, "{args}: no artifact");
    }

    // Over the spill threshold: separate stream artifacts, no projection.
    let mut big = String::from("On branch main\n\nChanges not staged for commit:\n");
    while big.len() <= 30_000 {
        big.push_str("\tmodified:   some/long/path/file.rs\n");
    }
    let (tools, store, _) = session_tools(&h.ctx("spill", true, true)).await;
    h.script("git", &big, 0);
    let execution = bash_of(&tools)
        .execute_for_run("c", json!({"argv": ["git", "status"]}))
        .await
        .unwrap();
    assert!(!execution.has_provider_projection());
    assert!(text(&execution.result().content).contains("[stdout: bytes"));
    assert_eq!(store_len(&store), 2);
    assert_eq!(pinned(&store), 0);
}

// ---------------------------------------------------------------------------
// Agent loop: raw authority everywhere, projection only in active requests.
// ---------------------------------------------------------------------------

struct Scripted {
    turns: Mutex<VecDeque<Vec<AssistantMessageEvent>>>,
    contexts: Mutex<Vec<Context>>,
    cancel_on: Option<(usize, CancellationToken)>,
}

impl Scripted {
    fn new(turns: Vec<Vec<AssistantMessageEvent>>) -> Self {
        Self {
            turns: Mutex::new(turns.into()),
            contexts: Mutex::new(Vec::new()),
            cancel_on: None,
        }
    }
}

#[async_trait]
impl Provider for Scripted {
    async fn stream(
        &self,
        _model: &Model,
        context: &Context,
        _options: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        let round = {
            let mut contexts = self.contexts.lock().unwrap();
            contexts.push(context.clone());
            contexts.len() - 1
        };
        if let Some((at, token)) = &self.cancel_on {
            if *at == round {
                // Halt while the provider is silent: the loop's biased cancel
                // race must unwind with `Cancelled`.
                token.cancel();
                return Ok(Box::pin(stream::pending()));
            }
        }
        let turn = self.turns.lock().unwrap().pop_front().expect("turn");
        Ok(Box::pin(stream::iter(turn.into_iter().map(Ok))))
    }
}

fn done(content: Vec<Content>, stop: StopReason) -> AssistantMessageEvent {
    AssistantMessageEvent::Done {
        reason: stop,
        message: AssistantMessage {
            content,
            api: "mock".into(),
            provider: "mock".into(),
            model: "mock".into(),
            usage: Usage::default(),
            stop_reason: stop,
            error_message: None,
            native_run: None,
            timestamp: 0,
        },
    }
}

fn bash_call(id: &str, args: Value) -> AssistantMessageEvent {
    done(
        vec![Content::ToolCall {
            id: id.into(),
            name: "bash".into(),
            arguments: args,
            thought_signature: None,
        }],
        StopReason::ToolUse,
    )
}

fn tool_results(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .filter_map(|m| match m {
            Message::ToolResult(r) => Some(text(&r.content).to_string()),
            _ => None,
        })
        .collect()
}

async fn loop_projection_history_and_resume(h: &Harness) {
    h.script("git", &fixture("git/status-long.raw"), 0);
    let raw = format!("{}\n[exit 0]", fixture("git/status-long.raw"));
    let (tools, store, _) = session_tools(&h.ctx("loop", true, true)).await;
    let provider = Arc::new(Scripted::new(vec![
        vec![bash_call("call_1", json!({"argv": ["git", "status"]}))],
        // A later round reuses the provider id with an ineligible call.
        vec![bash_call(
            "call_1",
            json!({"argv": ["git", "status", "--porcelain"]}),
        )],
        // A simple `command` string also projects provider-only while keeping
        // live events and saved transcript history raw.
        vec![bash_call("call_2", json!({"command": "git status"}))],
        // A compound/env-prefixed `command` passes through raw everywhere.
        vec![bash_call("call_3", json!({"command": "FOO=1 git status"}))],
        vec![done(vec![Content::text("done")], StopReason::Stop)],
    ]));
    let config = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "sys")
        .with_provider(provider.clone())
        .with_tools(tools)
        .with_session_id("loop");
    let (tx, mut rx) = mpsc::unbounded_channel();
    let run = ocean_runtime::run_agent(&config, Message::user_text("go"), Some(tx))
        .await
        .expect("run");

    let mut live = Vec::new();
    let mut checkpointed = Vec::new();
    let mut ended = None;
    while let Ok(event) = rx.try_recv() {
        match event {
            AgentEvent::ToolExecutionEnd {
                content, details, ..
            } => live.push((text(&content).to_string(), details)),
            AgentEvent::TurnCheckpoint { messages, .. } => checkpointed.extend(messages),
            AgentEvent::AgentEnd { messages, .. } => ended = Some(messages),
            _ => {}
        }
    }
    let four_raw = vec![raw.clone(), raw.clone(), raw.clone(), raw.clone()];
    assert_eq!(
        live,
        vec![
            (raw.clone(), Value::Null),
            (raw.clone(), Value::Null),
            (raw.clone(), Value::Null),
            (raw.clone(), Value::Null),
        ],
        "live ToolExecutionEnd content/details stay raw"
    );
    assert_eq!(tool_results(&checkpointed), four_raw);
    assert_eq!(tool_results(&run.messages), four_raw);
    assert_eq!(tool_results(&ended.unwrap()), four_raw);
    let saved = serde_json::to_string(&run.messages).unwrap();
    assert!(
        !saved.contains("artifact://"),
        "saved history has no M2 URI"
    );

    let contexts = provider.contexts.lock().unwrap().clone();
    let round2 = tool_results(&contexts[1].messages);
    assert_eq!(round2.len(), 1);
    assert!(
        round2[0].contains("[output minimized:"),
        "active request projects argv"
    );
    let (id_argv, id_cmd) = {
        let locked = store.lock().unwrap();
        let artifacts = locked.list();
        assert_eq!(
            artifacts.len(),
            2,
            "only the two eligible calls pin artifacts"
        );
        (artifacts[0].id.clone(), artifacts[1].id.clone())
    };
    assert!(round2[0].contains(&format!("read artifact://{id_argv}]")));
    let round3 = tool_results(&contexts[2].messages);
    assert_eq!(round3.len(), 2);
    assert_eq!(round3[0], round2[0], "projection bound to its own ordinal");
    assert_eq!(round3[1], raw, "repeated call_1 id is not retargeted");
    let round5 = tool_results(&contexts[4].messages);
    assert_eq!(round5.len(), 4);
    assert_eq!(round5[0], round2[0]);
    assert_eq!(round5[1], raw);
    assert!(
        round5[2].contains("[output minimized:")
            && round5[2].contains(&format!("read artifact://{id_cmd}]")),
        "simple command projects provider-only with artifact recovery"
    );
    assert_eq!(round5[3], raw, "env-prefixed command passes through raw");

    assert_eq!(pinned(&store), 0, "run end releases every lease");
    assert!(
        store.lock().unwrap().get(&id_argv).is_some()
            && store.lock().unwrap().get(&id_cmd).is_some(),
        "artifacts return to ordinary eviction, not deleted"
    );

    // Daemon restart + resume: fresh provider/store, raw history only.
    let (tools, _, _) = session_tools(&h.ctx("loop", true, true)).await;
    let resumed = Arc::new(Scripted::new(vec![vec![done(
        vec![Content::text("resumed")],
        StopReason::Stop,
    )]]));
    let mut history = run.messages.clone();
    history.push(Message::user_text("continue"));
    let config = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "sys")
        .with_provider(resumed.clone())
        .with_tools(tools)
        .with_session_id("loop");
    ocean_runtime::run_agent_with_history(&config, history, None)
        .await
        .expect("resume");
    let request = resumed.contexts.lock().unwrap()[0].clone();
    assert_eq!(tool_results(&request.messages), four_raw);
    assert!(!serde_json::to_string(&request.messages)
        .unwrap()
        .contains("artifact://"));
}

async fn run_cleanup_on_error_and_cancel(h: &Harness) {
    h.script("git", &fixture("git/status-long.raw"), 0);

    // Provider error after a projected round.
    let (tools, store, _) = session_tools(&h.ctx("error", true, true)).await;
    let provider = Arc::new(Scripted::new(vec![
        vec![bash_call("call_1", json!({"argv": ["git", "status"]}))],
        vec![AssistantMessageEvent::Error {
            reason: StopReason::Error,
            error: AssistantMessage {
                content: vec![],
                api: "mock".into(),
                provider: "mock".into(),
                model: "mock".into(),
                usage: Usage::default(),
                stop_reason: StopReason::Error,
                error_message: Some("boom".into()),
                native_run: None,
                timestamp: 0,
            },
        }],
    ]));
    let config = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "sys")
        .with_provider(provider)
        .with_tools(tools)
        .with_session_id("error");
    let error = ocean_runtime::run_agent(&config, Message::user_text("go"), None).await;
    assert!(error.is_err());
    assert_eq!(pinned(&store), 0, "error return releases leases");
    assert_eq!(store_len(&store), 1);

    // Cancellation after a projected round.
    let (tools, store, _) = session_tools(&h.ctx("cancel", true, true)).await;
    let token = CancellationToken::new();
    let mut provider = Scripted::new(vec![vec![bash_call(
        "call_1",
        json!({"argv": ["git", "status"]}),
    )]]);
    provider.cancel_on = Some((1, token.clone()));
    let mut config = AgentConfig::new(Model::anthropic_claude_sonnet_4_6(), "sys")
        .with_provider(Arc::new(provider))
        .with_tools(tools)
        .with_session_id("cancel");
    config.stream_options.cancel = Some(token);
    let result = ocean_runtime::run_agent(&config, Message::user_text("go"), None).await;
    assert!(
        matches!(result, Err(AgentError::Cancelled)),
        "{:?}",
        result.err()
    );
    assert_eq!(pinned(&store), 0, "cancellation releases leases");

    // Pin budget pressure inside one run cannot evict a pinned artifact.
    let tiny: SharedArtifacts = Arc::new(Mutex::new(ArtifactStore::new(64, 2)));
    let budget = ocean_runtime::PinBudget::default();
    let lease = budget.pin(&tiny, "bash", "pinned raw".into()).unwrap();
    for i in 0..5 {
        tiny.lock()
            .unwrap()
            .put("bash", format!("spill-{i}-{}", "x".repeat(40)));
    }
    assert!(tiny.lock().unwrap().get(lease.id()).is_some());
}
