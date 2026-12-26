//! `ocean hooks add tell-me` and the alert it leads to. A stand-in takes the
//! place of the program that shows alerts, so nothing appears on a screen.
#![cfg(unix)]

use ocean_cli::{call_for_permission, AskingChat, Call};
use ocean_core::SessionKind;
use ocean_hooks::{
    payload::{About, News, Outcome, Payload, Waiting},
    HookEvent, HooksConfig,
};
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Output, Stdio},
};

const ALERT: &str = if cfg!(target_os = "macos") {
    "osascript"
} else {
    "notify-send"
};

/// A home with a stand-in that writes its arguments into the file `shown`.
struct Home(tempfile::TempDir);

impl Home {
    fn new() -> Self {
        let home = Self(tempfile::tempdir().unwrap());
        let bin = home.path().join("bin");
        fs::create_dir(&bin).unwrap();
        let shown = home.path().join("shown");
        let script = format!("#!/bin/sh\nprintf '%s\\n' \"$@\" >> {shown:?}\n");
        let mut file = fs::File::create(bin.join(ALERT)).unwrap();
        file.write_all(script.as_bytes()).unwrap();
        file.set_permissions(fs::Permissions::from_mode(0o755))
            .unwrap();
        home
    }

    fn path(&self) -> &Path {
        self.0.path()
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ocean-rs"));
        command
            .env_clear()
            .env("HOME", self.path())
            .env("OCEAN_CONFIG_DIR", self.path())
            .env(
                "PATH",
                format!("{}/bin:/usr/bin:/bin", self.path().display()),
            );
        command
    }

    fn hooks(&self, args: &[&str]) -> Output {
        let output = self.command().arg("hooks").args(args).output();
        output.unwrap()
    }

    fn settings(&self) -> String {
        fs::read_to_string(self.path().join("ocean.toml")).unwrap_or_default()
    }

    fn config(&self) -> HooksConfig {
        let settings = ocean_agent::Settings::load(self.path());
        assert_eq!(settings.problems, []);
        settings.config.hooks
    }

    /// Show the alert for a payload and return the lines the stand-in got after
    /// the fixed ones.
    fn notify(&self, payload: &Payload) -> Vec<String> {
        let shown = self.path().join("shown");
        let _ = fs::remove_file(&shown);
        let mut child = self
            .command()
            .arg("notify")
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        serde_json::to_writer(stdin, payload).unwrap();
        assert!(child.wait().unwrap().success());
        let shown = fs::read_to_string(shown).unwrap();
        let (_, text) = shown.split_once("\n--\n").unwrap();
        text.lines().map(str::to_owned).collect()
    }
}

fn payload(news: News, title: &str) -> Payload {
    let about = About {
        cwd: "/".into(),
        session_id: "session".into(),
        session_title: title.into(),
        turn_id: "turn".into(),
        client_type: None,
        kind: SessionKind::Chat,
        agent: None,
        model: "model".into(),
        permission_mode: None,
    };
    Payload::new(news, about)
}

fn ended(outcome: Outcome) -> News {
    News::TurnEnd {
        outcome,
        duration_ms: 125_000,
    }
}

#[test]
fn one_command_adds_both_hooks_and_one_removes_them() {
    let home = Home::new();
    let mine = "# mine\n[[hooks.TurnEnd]]\nname = \"other\"\ncommand = \"true\"\n";
    fs::write(home.path().join("ocean.toml"), mine).unwrap();
    for _ in 0..2 {
        let added = home.hooks(&["add", "tell-me"]);
        assert!(added.status.success(), "{added:?}");
    }
    let config = home.config();
    let [other, end] = config.commands_for(HookEvent::TurnEnd) else {
        panic!("{config:?}");
    };
    let [waiting] = config.commands_for(HookEvent::Notification) else {
        panic!("{config:?}");
    };
    assert_eq!(other.name.as_deref(), Some("other"));
    assert_eq!((end.min_secs, waiting.min_secs), (60, 0));
    for hook in [end, waiting] {
        assert_eq!(hook.command, env!("CARGO_BIN_EXE_ocean-rs"));
        assert_eq!(hook.args, ["notify"]);
        assert_eq!(hook.kinds, [SessionKind::Chat, SessionKind::Foreman]);
    }

    assert!(home.hooks(&["remove", "tell-me"]).status.success());
    assert_eq!(home.settings(), mine);
    assert!(!home.hooks(&["remove", "tell-me"]).status.success());
}

/// One question makes one alert: the hook speaks, or the terminal does.
#[tokio::test]
async fn the_terminal_calls_only_where_the_hook_does_not() {
    let home = Home::new();
    let of_kind = |kind| {
        let cwd = "/work/app".to_string();
        let ran_ms = 0;
        Some(AskingChat { kind, cwd, ran_ms })
    };
    let chat = || of_kind(SessionKind::Chat);
    let factory = || of_kind(SessionKind::Factory);
    let call = async |told| {
        call_for_permission(home.path().into(), "Fix\n the \u{1b}]9;build\u{7}", told).await
    };
    let both = Some(Call {
        bell: true,
        desktop: Some("Ocean needs you: Fix the ]9;build".into()),
    });
    assert_eq!(call(chat()).await, both);

    assert!(home.hooks(&["add", "tell-me"]).status.success());
    assert_eq!(call(chat()).await, None);
    // The hook hears nothing of this chat, or alerts on another computer.
    assert_eq!(call(factory()).await, both);
    assert_eq!(call(None).await, both);

    let settings = home.path().join("ocean.toml");
    let hook = "[[hooks.Notification]]\ncommand = \"ocean\"\nargs = [\"notify\"]\n";
    for (more, speaks) in [
        ("", true),
        ("enabled = false", false),
        ("match = [\"question\"]", false),
        ("min_secs = 60", false),
        ("projects = [\"/work\"]", true),
        ("projects = [\"/home\"]", false),
    ] {
        fs::write(&settings, format!("{hook}{more}\n")).unwrap();
        assert_eq!(call(chat()).await.is_none(), speaks, "{more}");
    }
    // What another program does with the news is its own affair.
    fs::write(&settings, "[[hooks.Notification]]\ncommand = \"x\"\n").unwrap();
    assert_eq!(call(chat()).await, both);

    for (alerts, bell, desktop) in [
        ("desktop = false", true, false),
        ("bell = false", false, true),
    ] {
        fs::write(&settings, format!("[alerts]\n{alerts}\n")).unwrap();
        let call = call_for_permission(home.path().into(), " ", chat())
            .await
            .unwrap();
        let text = desktop.then_some("Ocean needs you");
        assert_eq!((call.bell, call.desktop.as_deref()), (bell, text));
    }
    fs::write(&settings, "[alerts]\nbell = false\ndesktop = false\n").unwrap();
    assert_eq!(call(chat()).await, None);
}

#[test]
fn a_computer_without_alerts_gets_no_hook() {
    let home = Home::new();
    let output = home
        .command()
        .env("PATH", home.path())
        .args(["hooks", "add", "tell-me"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(error.contains(ALERT), "{error}");
    assert_eq!(home.settings(), "");
}

#[test]
fn an_alert_says_which_chat_and_what_happened() {
    let home = Home::new();
    let waits = |notification_type| News::Notification {
        notification_type,
        duration_ms: 125_000,
    };
    for (news, message) in [
        (ended(Outcome::Completed), "Finished after 2 min"),
        (ended(Outcome::Failed), "Failed after 2 min"),
        (
            ended(Outcome::Interrupted),
            "Interrupted: Ocean was restarted",
        ),
        (
            waits(Waiting::PermissionPrompt),
            "Waits for your permission",
        ),
        (waits(Waiting::Silent), "Has been silent for a long time"),
    ] {
        let shown = home.notify(&payload(news, "Fix the build"));
        assert_eq!(shown, ["Fix the build", message]);
    }
    // A title is never an option or a script.
    for title in ["-e do shell script \"touch x\"", "--help", "\" & beep & \""] {
        let shown = home.notify(&payload(ended(Outcome::Completed), title));
        assert_eq!(shown, [title, "Finished after 2 min"]);
    }
}

#[tokio::test]
async fn the_added_hook_shows_the_alert() {
    let home = Home::new();
    assert!(home.hooks(&["add", "tell-me"]).status.success());
    // Only this test starts a hook, and the hook takes its PATH from here.
    std::env::set_var(
        "PATH",
        format!("{}/bin:/usr/bin:/bin", home.path().display()),
    );
    let told = payload(ended(Outcome::Completed), "Fix the build");
    let verdict = ocean_hooks::run(&home.config(), &told).await;
    assert_eq!(verdict.reports, Vec::<String>::new());
    let shown = fs::read_to_string(home.path().join("shown")).unwrap();
    assert!(shown.ends_with("--\nFix the build\nFinished after 2 min\n"));
}
