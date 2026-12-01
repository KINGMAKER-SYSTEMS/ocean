//! Canary-only GitHub merge gate. GitHub remains the final authority for branch
//! protection; this module never uses admin bypass or enables auto-merge.
use std::{collections::BTreeSet, future::Future, pin::Pin, process::Stdio};

use serde_json::Value;

pub type CommandFuture<'a> =
    Pin<Box<dyn Future<Output = Result<CommandOutput, String>> + Send + 'a>>;

#[derive(Debug)]
pub struct CommandOutput {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
}

/// A fake runner can exercise the entire gate without network access or GitHub credentials.
pub trait CommandRunner: Send + Sync {
    fn run<'a>(&'a self, args: &'a [String]) -> CommandFuture<'a>;

    /// The implementation must check ancestry and atomically compare the remote base.
    fn push_cas<'a>(
        &'a self,
        _repo: &'a str,
        _base: &'a str,
        _old: &'a str,
        _head: &'a str,
    ) -> CommandFuture<'a> {
        Box::pin(async { Err("CAS push is not supported by this runner".into()) })
    }
}

pub struct GhCommand;
impl CommandRunner for GhCommand {
    fn run<'a>(&'a self, args: &'a [String]) -> CommandFuture<'a> {
        Box::pin(async move {
            let output = tokio::process::Command::new("gh")
                .args(args)
                .stdin(Stdio::null())
                .kill_on_drop(true)
                .output()
                .await
                .map_err(|e| format!("could not run gh: {e}"))?;
            Ok(CommandOutput {
                success: output.status.success(),
                stdout: String::from_utf8(output.stdout)
                    .map_err(|_| "gh returned non-UTF-8 output".to_owned())?,
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            })
        })
    }

    fn push_cas<'a>(
        &'a self,
        repo: &'a str,
        base: &'a str,
        old: &'a str,
        head: &'a str,
    ) -> CommandFuture<'a> {
        Box::pin(async move {
            let url = format!("https://github.com/{repo}.git");
            push_git_cas(&url, base, old, head).await
        })
    }
}

async fn push_git_cas(
    url: &str,
    base: &str,
    old: &str,
    head: &str,
) -> Result<CommandOutput, String> {
    let dir = tempfile::tempdir().map_err(|e| format!("create isolated git repository: {e}"))?;
    let base_ref = format!("refs/heads/{base}");
    let lease = format!("--force-with-lease={base_ref}:{old}");
    let refspec = format!("{head}:{base_ref}");
    let git = |args: Vec<String>| {
        let mut command = tokio::process::Command::new("git");
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", std::env::var_os("HOME").unwrap_or_default())
            .current_dir(dir.path())
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "credential.helper=",
                "-c",
                "credential.helper=!gh auth git-credential",
            ])
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ASKPASS", "/usr/bin/false")
            .stdin(Stdio::null())
            .kill_on_drop(true);
        for key in [
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "GH_CONFIG_DIR",
            "XDG_CONFIG_HOME",
        ] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        command
    };
    for args in [
        vec!["init".into(), "--bare".into(), ".".into()],
        vec![
            "fetch".into(),
            "--no-tags".into(),
            "--".into(),
            url.to_owned(),
            old.into(),
            head.into(),
        ],
        vec![
            "merge-base".into(),
            "--is-ancestor".into(),
            old.into(),
            head.into(),
        ],
    ] {
        let output = git(args)
            .output()
            .await
            .map_err(|e| format!("could not run git: {e}"))?;
        if !output.status.success() {
            return Err("cannot establish that tested head fast-forwards the observed base".into());
        }
    }
    let output = git(vec![
        "push".into(),
        "--porcelain".into(),
        lease,
        "--".into(),
        url.to_owned(),
        refspec,
    ])
    .output()
    .await
    .map_err(|e| format!("could not run git push: {e}"))?;
    Ok(CommandOutput {
        success: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

/// The configured repo and base are a canary allowlist, not job-supplied authority.
pub struct GithubGate<R> {
    runner: R,
    repo: String,
    base: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum GateResult {
    Waiting(String),
    Merged { head: String },
}

impl<R: CommandRunner> GithubGate<R> {
    pub fn new(runner: R, canary_repo: String, base_branch: String) -> Result<Self, String> {
        let mut parts = canary_repo.split('/');
        let valid_part = |s: &str| {
            !s.is_empty()
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        };
        if !matches!((parts.next(), parts.next(), parts.next()), (Some(a), Some(b), None) if valid_part(a) && valid_part(b))
            || base_branch.is_empty()
            || base_branch.starts_with(['-', '/', '.'])
            || base_branch.ends_with(['/', '.'])
            || base_branch.contains("..")
            || base_branch.contains("//")
            || base_branch.contains("@{")
            || base_branch
                .split('/')
                .any(|s| s.starts_with('.') || s.ends_with(".lock"))
            || base_branch
                .bytes()
                .any(|b| b <= b' ' || b == 127 || b"~^:?*[\\".contains(&b))
        {
            return Err("invalid canary repository or base branch".into());
        }
        Ok(Self {
            runner,
            repo: canary_repo,
            base: base_branch,
        })
    }

    /// Query current PR and branch policy, then merge only that observed head.
    /// Errors leave the PR untouched; callers may retry after resolving them.
    pub async fn try_merge(&self, pr: u64) -> Result<GateResult, String> {
        if pr == 0 {
            return Err("invalid pull request number".into());
        }
        let args = vec![
            "pr".into(),
            "view".into(),
            pr.to_string(),
            "--repo".into(),
            self.repo.clone(),
            "--json".into(),
            "state,isDraft,baseRefName,baseRefOid,headRefOid,statusCheckRollup".into(),
        ];
        let out = self.runner.run(&args).await?;
        if !out.success {
            return Err(format!("could not read PR: {}", out.stderr.trim()));
        }
        let pr_data: Value =
            serde_json::from_str(&out.stdout).map_err(|e| format!("invalid PR response: {e}"))?;
        if pr_data["state"] != "OPEN"
            || pr_data["isDraft"] != false
            || pr_data["baseRefName"] != self.base
        {
            return Ok(GateResult::Waiting(
                "PR must be open, ready, and target the configured base".into(),
            ));
        }
        let head = pr_data["headRefOid"]
            .as_str()
            .filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or("PR has no valid observed head")?;
        let old = pr_data["baseRefOid"]
            .as_str()
            .filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or("PR has no valid observed base")?;
        let branch = percent_encode(&self.base);
        let protection = self
            .api(
                &format!(
                    "repos/{}/branches/{branch}/protection/required_status_checks",
                    self.repo
                ),
                true,
            )
            .await?;
        let rules = self
            .api(
                &format!("repos/{}/rules/branches/{branch}?per_page=100", self.repo),
                false,
            )
            .await?;
        let required = required_contexts(
            protection.as_ref(),
            rules.as_ref().ok_or("missing branch rules")?,
        )?;
        if required.is_empty() {
            return Ok(GateResult::Waiting(
                "no required CI checks configured on base branch".into(),
            ));
        }
        if let Some(reason) = check_rollup(&required, &pr_data["statusCheckRollup"]) {
            return Ok(GateResult::Waiting(reason));
        }
        // The exact tested object is pushed to the configured base, only if the
        // base is still the one observed and the update is a fast-forward.
        // Server-side protection still applies and may reject direct pushes.
        let out = self
            .runner
            .push_cas(&self.repo, &self.base, old, head)
            .await?;
        if !out.success {
            return Err(format!("CAS push rejected: {}", out.stderr.trim()));
        }
        Ok(GateResult::Merged {
            head: head.to_owned(),
        })
    }

    async fn api(&self, path: &str, allow_not_found: bool) -> Result<Option<Value>, String> {
        let args = vec!["api".into(), "--include".into(), path.into()];
        let out = self.runner.run(&args).await?;
        // --include exposes the status independently of gh's diagnostics. A 404
        // for classic branch protection is expected when only rulesets apply.
        let (headers, body) = out
            .stdout
            .split_once("\r\n\r\n")
            .or_else(|| out.stdout.split_once("\n\n"))
            .ok_or("malformed GitHub HTTP response")?;
        let status = headers
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|s| s.parse::<u16>().ok())
            .ok_or("missing GitHub HTTP status")?;
        if status == 404 && allow_not_found {
            return Ok(None);
        }
        if !out.success || !(200..300).contains(&status) {
            return Err(format!("GitHub policy lookup failed (HTTP {status})"));
        }
        let value = serde_json::from_str(body)
            .map_err(|e| format!("invalid GitHub policy response: {e}"))?;
        Ok(Some(value))
    }
}

fn percent_encode(input: &str) -> String {
    input
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn required_contexts(
    protection: Option<&Value>,
    rules: &Value,
) -> Result<BTreeSet<String>, String> {
    let mut result = BTreeSet::new();
    if let Some(p) = protection {
        let p = p.as_object().ok_or("invalid protection response")?;
        if let Some(contexts) = p.get("contexts") {
            for c in contexts.as_array().ok_or("invalid protection contexts")? {
                let name = c
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or("invalid required context")?;
                result.insert(name.to_owned());
            }
        }
        if let Some(checks) = p.get("checks") {
            for c in checks.as_array().ok_or("invalid protection checks")? {
                add_context(&mut result, c)?;
            }
        }
        if !p.contains_key("contexts") && !p.contains_key("checks") {
            return Err("missing protection checks".into());
        }
    }
    let rules = rules.as_array().ok_or("invalid rules response")?;
    // Do not silently truncate a policy response at the requested page limit.
    if rules.len() >= 100 {
        return Err("too many branch rules to verify safely".into());
    }
    for rule in rules {
        let kind = rule
            .get("type")
            .and_then(Value::as_str)
            .ok_or("invalid branch rule")?;
        if kind == "required_status_checks" {
            let checks = rule
                .pointer("/parameters/required_status_checks")
                .and_then(Value::as_array)
                .ok_or("invalid required status rule")?;
            for c in checks {
                add_context(&mut result, c)?;
            }
        }
    }
    Ok(result)
}
fn add_context(set: &mut BTreeSet<String>, check: &Value) -> Result<(), String> {
    // The PR rollup identifies contexts by name, but does not prove which app
    // supplied them. Leave app-bound rules to a future verified app-ID lookup.
    for key in ["app_id", "integration_id"] {
        if let Some(value) = check.get(key) {
            if !value.is_null() && value.as_i64() != Some(-1) {
                return Err("app-bound required check cannot be verified from PR rollup".into());
            }
        }
    }
    let name = check
        .get("context")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or("invalid required check")?;
    set.insert(name.to_owned());
    Ok(())
}

fn check_rollup(required: &BTreeSet<String>, rollup: &Value) -> Option<String> {
    let checks = match rollup.as_array() {
        Some(c) => c,
        None => return Some("CI checks unavailable".into()),
    };
    // gh's GraphQL projection may be capped. A full page cannot establish
    // that a later duplicate context is absent or failing.
    if checks.len() >= 100 {
        return Some("CI rollup may be truncated".into());
    }
    let mut success = false;
    for name in required {
        let matching: Vec<_> = checks
            .iter()
            .filter(|c| {
                c.get("name")
                    .or_else(|| c.get("context"))
                    .and_then(Value::as_str)
                    == Some(name)
            })
            .collect();
        if matching.is_empty() {
            return Some(format!("required check {name} has not reported"));
        }
        for check in matching {
            let passed = match check.get("status").and_then(Value::as_str) {
                Some("COMPLETED") => match check.get("conclusion").and_then(Value::as_str) {
                    Some("SUCCESS") => {
                        success = true;
                        true
                    }
                    _ => false,
                },
                Some(_) => false,
                None => match check.get("state").and_then(Value::as_str) {
                    Some("SUCCESS") => {
                        success = true;
                        true
                    }
                    _ => false,
                },
            };
            if !passed {
                return Some(format!("required check {name} is not green"));
            }
        }
    }
    if !success {
        return Some("no required CI check succeeded".into());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Mutex;

    struct Fake {
        pr: Value,
        protection: Option<Value>,
        rules: Value,
        merge_ok: bool,
        commands: Mutex<Vec<Vec<String>>>,
    }
    impl CommandRunner for Fake {
        fn run<'a>(&'a self, args: &'a [String]) -> CommandFuture<'a> {
            Box::pin(async move {
                self.commands.lock().unwrap().push(args.to_vec());
                let (success, stdout, stderr) = match args[0].as_str() {
                    "pr" if args[1] == "view" => (true, self.pr.to_string(), String::new()),
                    "pr" if args[1] == "merge" => {
                        (self.merge_ok, String::new(), "head changed".into())
                    }
                    "api" if args[2].contains("protection/") => match &self.protection {
                        Some(v) => (true, format!("HTTP/2.0 200 OK\r\n\r\n{v}"), String::new()),
                        None => (
                            false,
                            "HTTP/2.0 404 Not Found\r\n\r\n{}".into(),
                            String::new(),
                        ),
                    },
                    "api" => (
                        true,
                        format!("HTTP/2.0 200 OK\r\n\r\n{}", self.rules),
                        String::new(),
                    ),
                    _ => panic!("unexpected command"),
                };
                Ok(CommandOutput {
                    success,
                    stdout,
                    stderr,
                })
            })
        }
        fn push_cas<'a>(
            &'a self,
            repo: &'a str,
            base: &'a str,
            old: &'a str,
            head: &'a str,
        ) -> CommandFuture<'a> {
            Box::pin(async move {
                self.commands.lock().unwrap().push(vec![
                    "cas".into(),
                    repo.into(),
                    base.into(),
                    old.into(),
                    head.into(),
                ]);
                Ok(CommandOutput {
                    success: self.merge_ok,
                    stdout: String::new(),
                    stderr: "lease rejected".into(),
                })
            })
        }
    }
    fn fake(checks: Value) -> Fake {
        Fake {
            pr: json!({"state":"OPEN", "isDraft":false,"baseRefName":"main", "baseRefOid":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", "headRefOid":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "statusCheckRollup":checks}),
            protection: Some(json!({"contexts":["build"],"checks":[]})),
            rules: json!([]),
            merge_ok: true,
            commands: Mutex::new(vec![]),
        }
    }
    fn green() -> Value {
        json!([{ "name":"build", "status":"COMPLETED", "conclusion":"SUCCESS" }])
    }
    fn gate(fake: Fake) -> GithubGate<Fake> {
        GithubGate::new(fake, "owner/canary".into(), "main".into()).unwrap()
    }

    #[tokio::test]
    async fn git_cas_rejects_stale_base_on_a_real_remote() {
        use std::process::Command;
        let temp = tempfile::tempdir().unwrap();
        let remote = temp.path().join("remote.git");
        let work = temp.path().join("work");
        std::fs::create_dir(&work).unwrap();
        let git = |cwd: &std::path::Path, args: &[&str]| -> String {
            let output = Command::new("git")
                .current_dir(cwd)
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "git {:?}: {}",
                args,
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap().trim().to_owned()
        };
        git(temp.path(), &["init", "--bare", remote.to_str().unwrap()]);
        git(&work, &["init"]);
        git(&work, &["config", "user.name", "Test"]);
        git(&work, &["config", "user.email", "test@example.invalid"]);
        let mut commits = Vec::new();
        for i in 0..3 {
            std::fs::write(work.join("file"), i.to_string()).unwrap();
            git(&work, &["add", "file"]);
            git(&work, &["commit", "-m", &format!("commit {i}")]);
            commits.push(git(&work, &["rev-parse", "HEAD"]));
        }
        let url = remote.to_str().unwrap();
        git(
            &work,
            &[
                "push",
                url,
                &format!("{}:refs/heads/main", commits[0]),
                &format!("{}:refs/heads/work", commits[2]),
            ],
        );
        assert!(
            push_git_cas(url, "main", &commits[0], &commits[1])
                .await
                .unwrap()
                .success
        );
        assert!(
            !push_git_cas(url, "main", &commits[0], &commits[2])
                .await
                .unwrap()
                .success
        );
        assert_eq!(git(&remote, &["rev-parse", "refs/heads/main"]), commits[1]);
        assert!(
            push_git_cas(url, "main", &commits[1], &commits[2])
                .await
                .unwrap()
                .success
        );
        assert_eq!(git(&remote, &["rev-parse", "refs/heads/main"]), commits[2]);
        assert!(push_git_cas(url, "main", &commits[2], &commits[0])
            .await
            .is_err());
    }
    #[tokio::test]
    async fn green_pushes_exact_head_with_expected_base() {
        let g = gate(fake(green()));
        assert_eq!(
            g.try_merge(42).await.unwrap(),
            GateResult::Merged {
                head: "a".repeat(40)
            }
        );
        let commands = g.runner.commands.lock().unwrap();
        let cas = commands.last().unwrap();
        assert_eq!(
            cas,
            &vec![
                "cas".to_owned(),
                "owner/canary".into(),
                "main".into(),
                "b".repeat(40),
                "a".repeat(40)
            ]
        );
    }
    #[tokio::test]
    async fn failed_lease_is_not_reported_as_a_merge() {
        let mut f = fake(green());
        f.merge_ok = false;
        assert!(gate(f)
            .try_merge(42)
            .await
            .unwrap_err()
            .contains("CAS push rejected"));
    }
    #[tokio::test]
    async fn missing_pending_failed_and_absent_required_checks_block_merge() {
        for checks in [
            json!([]),
            json!([{ "name":"build", "status":"IN_PROGRESS" }]),
            json!([{ "name":"build", "status":"COMPLETED", "conclusion":"FAILURE" }]),
            json!(null),
        ] {
            let g = gate(fake(checks));
            assert!(matches!(
                g.try_merge(42).await.unwrap(),
                GateResult::Waiting(_)
            ));
            assert!(!g
                .runner
                .commands
                .lock()
                .unwrap()
                .iter()
                .any(|c| c[0] == "cas"));
        }
        let mut f = fake(green());
        f.protection = None;
        let g = gate(f);
        assert!(matches!(
            g.try_merge(42).await.unwrap(),
            GateResult::Waiting(_)
        ));
    }
    #[tokio::test]
    async fn ruleset_checks_are_also_required() {
        let mut f = fake(green());
        f.rules = json!([{ "type":"required_status_checks", "parameters": { "required_status_checks": [{"context":"test"}] } }]);
        let g = gate(f);
        assert!(matches!(
            g.try_merge(42).await.unwrap(),
            GateResult::Waiting(_)
        ));
    }
    #[tokio::test]
    async fn app_bound_checks_and_truncated_rules_fail_closed() {
        let mut f = fake(green());
        f.protection =
            Some(json!({"contexts": [], "checks":[{"context":"build", "app_id":15368}]}));
        let g = gate(f);
        assert!(g.try_merge(42).await.unwrap_err().contains("app-bound"));
        let mut f = fake(green());
        f.rules = Value::Array(vec![json!({"type":"creation"}); 100]);
        let g = gate(f);
        assert!(g.try_merge(42).await.unwrap_err().contains("too many"));
    }
    #[tokio::test]
    async fn full_ci_page_fails_closed() {
        let checks = Value::Array(vec![green()[0].clone(); 100]);
        assert!(
            matches!(gate(fake(checks)).try_merge(42).await.unwrap(), GateResult::Waiting(reason) if reason.contains("truncated"))
        );
    }
    #[tokio::test]
    async fn draft_and_wrong_base_never_merge() {
        for (field, value) in [("isDraft", json!(true)), ("baseRefName", json!("other"))] {
            let mut f = fake(green());
            f.pr[field] = value;
            let g = gate(f);
            assert!(matches!(
                g.try_merge(42).await.unwrap(),
                GateResult::Waiting(_)
            ));
            assert_eq!(g.runner.commands.lock().unwrap().len(), 1);
        }
    }
}
