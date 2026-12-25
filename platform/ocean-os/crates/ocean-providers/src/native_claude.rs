//! Native Claude login discovery and compare-before-publish file renewal.
use std::{fs::File, io::Read, path::PathBuf};

use crate::{CredentialKind, CredentialSource, ProviderEnv, ResolvedCredential, SecretString};

const MAX_BYTES: u64 = 32 * 1024;

fn token(bytes: &[u8], now_secs: i64) -> Option<SecretString> {
    if bytes.len() as u64 > MAX_BYTES {
        return None;
    }
    let json: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let oauth = json.get("claudeAiOauth")?;
    if oauth.get("expiresAt")?.as_i64()? / 1000 <= now_secs
        || !oauth
            .get("scopes")?
            .as_array()?
            .iter()
            .any(|scope| scope.as_str() == Some("user:inference"))
    {
        return None;
    }
    SecretString::new(oauth.get("accessToken")?.as_str()?)
}

pub(crate) fn resolve(env: &ProviderEnv) -> Option<ResolvedCredential> {
    let custom = env.get("CLAUDE_CONFIG_DIR");
    if custom.is_some_and(|directory| directory.trim().is_empty()) {
        return None;
    }
    #[cfg(target_os = "macos")]
    if custom.is_none()
        && env.get("HOME") == std::env::var("HOME").ok().as_deref()
        && env.get("HOME").is_some()
    {
        let mut command = std::process::Command::new("/usr/bin/security");
        command.args([
            "find-generic-password",
            "-s",
            "Claude Code-credentials",
            "-w",
        ]);
        if let Some(secret) = bounded_output(command, std::time::Duration::from_secs(2))
            .and_then(|bytes| token(&bytes, crate::unix_epoch_secs()))
        {
            return Some(ResolvedCredential {
                secret,
                source: CredentialSource::ClaudeCodeKeychain,
                kind: CredentialKind::OAuthBearer,
            });
        }
    }
    // A custom CLI config selects only its own file; never borrow the default account.
    let directory = custom.map(PathBuf::from).or_else(|| {
        crate::home_dir_with(
            env.get("HOME").map(std::ffi::OsStr::new),
            env.get("USERPROFILE").map(std::ffi::OsStr::new),
        )
        .map(|home| home.join(".claude"))
    })?;
    let path = directory.join(".credentials.json");
    let mut bytes = Vec::new();
    File::open(&path)
        .ok()?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(ResolvedCredential {
        secret: token(&bytes, crate::unix_epoch_secs())?,
        source: CredentialSource::ClaudeCodeCliAuthFile {
            path: path.display().to_string(),
        },
        kind: CredentialKind::OAuthBearer,
    })
}

/// An opaque snapshot of an expiring CLI file login. Never Debug/Serialize it.
/// Network exchange belongs to the caller; no filesystem custody crosses it.
pub struct NativeClaudeRefresh {
    path: PathBuf,
    expected_oauth: serde_json::Value,
    refresh: SecretString,
}

impl NativeClaudeRefresh {
    /// Resolved file identity for renewal singleflight; never log this path.
    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// The token that a renewal replaces. A secret.
    pub fn access_token(&self) -> Option<&str> {
        self.expected_oauth["accessToken"].as_str()
    }

    /// Secret used only at the issuer's token endpoint.
    pub fn refresh_token(&self) -> &str {
        self.refresh.expose()
    }

    /// Fresh-read under Ocean writer custody; do not resurrect a removed or
    /// changed login. External Claude CLI writers do not share this lease.
    pub fn publish(
        self,
        access: &str,
        refresh: Option<&str>,
        expires_ms: i64,
        scope: Option<&str>,
    ) -> anyhow::Result<bool> {
        anyhow::ensure!(
            !access.trim().is_empty() && expires_ms / 1000 > crate::unix_epoch_secs(),
            "invalid renewal"
        );
        let guard = crate::lock_auth_file(&self.path)?;
        let mut latest =
            read_json(&self.path).ok_or_else(|| anyhow::anyhow!("native login unavailable"))?;
        if latest.get("claudeAiOauth") != Some(&self.expected_oauth) {
            return Ok(false);
        }
        let oauth = &mut latest["claudeAiOauth"];
        oauth["accessToken"] = access.into();
        if let Some(refresh) = refresh.filter(|value| !value.trim().is_empty()) {
            oauth["refreshToken"] = refresh.into();
        }
        oauth["expiresAt"] = expires_ms.into();
        if let Some(scope) = scope {
            oauth["scopes"] = scope.split_whitespace().collect::<Vec<_>>().into();
        }
        anyhow::ensure!(
            token(&serde_json::to_vec(&latest)?, crate::unix_epoch_secs()).is_some(),
            "invalid renewal scope"
        );
        guard.publish(&serde_json::to_vec(&latest)?)?;
        Ok(true)
    }
}

fn read_json(path: &std::path::Path) -> Option<serde_json::Value> {
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= MAX_BYTES)
        .then(|| serde_json::from_slice(&bytes).ok())
        .flatten()
}

/// Find only the selected CLI file login when no higher-precedence credential
/// is serving. Keychain-backed logins remain keychain-owned and read-only.
pub fn native_claude_refresh(env: &ProviderEnv, margin_secs: i64) -> Option<NativeClaudeRefresh> {
    match crate::resolve_credential(env, &crate::ProviderId::ClaudeCode).ok()? {
        Some(credential)
            if !matches!(
                credential.source,
                CredentialSource::ClaudeCodeCliAuthFile { .. }
            ) =>
        {
            return None
        }
        _ => {}
    }
    let directory = match env.get("CLAUDE_CONFIG_DIR") {
        Some(value) if value.trim().is_empty() => return None,
        Some(value) => PathBuf::from(value),
        None => crate::home_dir_with(
            env.get("HOME").map(std::ffi::OsStr::new),
            env.get("USERPROFILE").map(std::ffi::OsStr::new),
        )?
        .join(".claude"),
    };
    // Bind reads and replacement to the same target, preserving profile symlinks.
    let path = directory.join(".credentials.json").canonicalize().ok()?;
    let guard = crate::lock_auth_file(&path).ok()?;
    guard.check_publishable().ok()?;
    let json = read_json(&path)?;
    drop(guard);
    let oauth = json.get("claudeAiOauth")?;
    if oauth.get("expiresAt")?.as_i64()? / 1000
        > crate::unix_epoch_secs().saturating_add(margin_secs.max(0))
        || !oauth
            .get("scopes")?
            .as_array()?
            .iter()
            .any(|scope| scope.as_str() == Some("user:inference"))
    {
        return None;
    }
    Some(NativeClaudeRefresh {
        path,
        refresh: SecretString::new(oauth.get("refreshToken")?.as_str()?)?,
        expected_oauth: oauth.clone(),
    })
}

#[cfg(any(target_os = "macos", all(test, unix)))]
fn bounded_output(
    mut command: std::process::Command,
    deadline: std::time::Duration,
) -> Option<Vec<u8>> {
    use std::{process::Stdio, sync::mpsc, time::Instant};
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let (sender, receiver) = mpsc::sync_channel(1);
    // The trusted security executable owns this pipe. At most MAX_BYTES+1 are retained.
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = stdout
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        let _ = sender.send(result);
    });
    let start = Instant::now();
    let result = receiver.recv_timeout(deadline).ok().and_then(Result::ok);
    let bytes = match result {
        Some(bytes) if bytes.len() as u64 <= MAX_BYTES => bytes,
        _ => {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
    };
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success().then_some(bytes),
            Ok(None) if start.elapsed() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(5))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(expires: i64, scopes: serde_json::Value) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({"claudeAiOauth": {"accessToken":"synthetic-token", "expiresAt":expires,"scopes":scopes}})).unwrap()
    }

    #[test]
    fn native_token_requires_expiry_and_inference_scope() {
        assert!(token(
            &fixture(200_000, serde_json::json!(["user:inference"])),
            100
        )
        .is_some());
        assert!(token(
            &fixture(100_000, serde_json::json!(["user:inference"])),
            100
        )
        .is_none());
        assert!(token(&fixture(200_000, serde_json::json!(["user:profile"])), 100).is_none());
        assert!(token(b"{}", 100).is_none());
        assert!(token(b"invalid", 100).is_none());
        assert!(token(&vec![b' '; MAX_BYTES as usize + 1], 100).is_none());
    }

    #[test]
    fn custom_native_file_preserves_precedence_and_api_isolation() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(".credentials.json"),
            fixture(i64::MAX, serde_json::json!(["user:inference"])),
        )
        .unwrap();
        let mut env = ProviderEnv {
            vars: Default::default(),
            auth_file: None,
            codex_auth_file: None,
        };
        env.vars
            .insert("CLAUDE_CONFIG_DIR".into(), dir.path().display().to_string());
        let native = crate::resolve_credential(&env, &crate::ProviderId::ClaudeCode)
            .unwrap()
            .unwrap();
        assert!(matches!(
            native.source,
            CredentialSource::ClaudeCodeCliAuthFile { .. }
        ));
        assert!(
            crate::resolve_credential(&env, &crate::ProviderId::Anthropic)
                .unwrap()
                .is_none()
        );
        env.vars
            .insert("CLAUDE_CODE_ACCESS_TOKEN".into(), "explicit-token".into());
        let explicit = crate::resolve_credential(&env, &crate::ProviderId::ClaudeCode)
            .unwrap()
            .unwrap();
        assert!(matches!(explicit.source, CredentialSource::Env { .. }));
        env.vars.remove("CLAUDE_CODE_ACCESS_TOKEN");
        let ocean_path = dir.path().join("auth.json");
        env.auth_file = Some(ocean_path.clone());
        std::fs::write(&ocean_path, r#"{"claude-code":{"type":"oauth","access":"ocean-token","expires":9223372036854775807}}"#).unwrap();
        assert!(matches!(
            crate::resolve_credential(&env, &crate::ProviderId::ClaudeCode)
                .unwrap()
                .unwrap()
                .source,
            CredentialSource::OceanAuthFile { .. }
        ));
        std::fs::write(
            &ocean_path,
            r#"{"claude-code":{"type":"oauth","access":"expired","expires":1}}"#,
        )
        .unwrap();
        assert!(matches!(
            crate::resolve_credential(&env, &crate::ProviderId::ClaudeCode)
                .unwrap()
                .unwrap()
                .source,
            CredentialSource::ClaudeCodeCliAuthFile { .. }
        ));
        std::fs::write(&ocean_path, "invalid").unwrap();
        assert!(crate::resolve_credential(&env, &crate::ProviderId::ClaudeCode).is_err());
        env.vars.clear();
        env.vars.insert(
            "CLAUDE_CONFIG_DIR".into(),
            dir.path().join("missing").display().to_string(),
        );
        assert!(resolve(&env).is_none());
    }

    #[test]
    fn renewal_preserves_metadata_and_rejects_changed_or_removed_login() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".credentials.json");
        let mut env = ProviderEnv::default();
        env.vars
            .insert("CLAUDE_CONFIG_DIR".into(), dir.path().display().to_string());
        let initial = serde_json::json!({"other":"preserved", "claudeAiOauth": {
            "accessToken":"expired", "refreshToken":"refresh", "expiresAt":1,
            "scopes":["user:inference"], "subscriptionType":"max"
        }});
        #[cfg(unix)]
        {
            let target = dir.path().join("shared-login.json");
            std::fs::write(&target, initial.to_string()).unwrap();
            std::os::unix::fs::symlink(target, &path).unwrap();
        }
        for field in ["refreshToken", "scopes"] {
            let mut invalid = initial.clone();
            invalid["claudeAiOauth"][field] = serde_json::Value::Null;
            std::fs::write(&path, invalid.to_string()).unwrap();
            assert!(native_claude_refresh(&env, 300).is_none());
        }
        std::fs::write(&path, initial.to_string()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
            let refused = native_claude_refresh(&env, 300).is_none();
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
            assert!(
                refused,
                "must refuse renewal before spending a rotating token"
            );
        }
        env.vars
            .insert("CLAUDE_CODE_ACCESS_TOKEN".into(), "explicit".into());
        assert!(native_claude_refresh(&env, 300).is_none());
        env.vars.remove("CLAUDE_CODE_ACCESS_TOKEN");
        let login = native_claude_refresh(&env, 300).unwrap();
        assert_eq!(login.refresh_token(), "refresh");
        let mut edited = initial.clone();
        edited["other"] = "latest".into();
        std::fs::write(&path, edited.to_string()).unwrap();
        assert!(login
            .publish("fresh", Some("rotated"), i64::MAX, None)
            .unwrap());
        let round = read_json(&path).unwrap();
        assert_eq!(round["other"], "latest");
        assert_eq!(round["claudeAiOauth"]["refreshToken"], "rotated");
        assert_eq!(round["claudeAiOauth"]["subscriptionType"], "max");
        assert!(native_claude_refresh(&env, 300).is_none());
        assert_eq!(resolve(&env).unwrap().secret.expose(), "fresh");
        #[cfg(unix)]
        assert!(std::fs::symlink_metadata(&path)
            .unwrap()
            .file_type()
            .is_symlink());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        #[cfg(unix)]
        std::fs::remove_file(&path).unwrap(); // Compare/remove checks below use a regular file.
        for change in ["changed", "removed"] {
            std::fs::write(&path, initial.to_string()).unwrap();
            let login = native_claude_refresh(&env, 300).unwrap();
            if change == "changed" {
                std::fs::write(&path, "{}").unwrap();
            } else {
                std::fs::remove_file(&path).unwrap();
            }
            assert!(!login
                .publish("fresh", None, i64::MAX, None)
                .unwrap_or(false));
            if change == "changed" {
                assert_eq!(std::fs::read_to_string(&path).unwrap(), "{}");
            } else {
                assert!(!path.exists());
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn subprocess_rejects_failed_and_oversized_output() {
        let mut valid = std::process::Command::new("/usr/bin/printf");
        valid.arg("synthetic");
        assert_eq!(
            bounded_output(valid, std::time::Duration::from_secs(1)),
            Some(b"synthetic".to_vec())
        );
        let failed = std::process::Command::new("/usr/bin/false");
        assert!(bounded_output(failed, std::time::Duration::from_secs(1)).is_none());
        let mut oversized = std::process::Command::new("/usr/bin/printf");
        oversized.arg("%040000d").arg("0");
        assert!(bounded_output(oversized, std::time::Duration::from_secs(1)).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn subprocess_deadline_is_bounded() {
        let mut command = std::process::Command::new("/bin/sleep");
        command.arg("10");
        let start = std::time::Instant::now();
        assert!(bounded_output(command, std::time::Duration::from_millis(30)).is_none());
        assert!(start.elapsed() < std::time::Duration::from_secs(1));
    }
    #[cfg(windows)]
    #[test]
    fn windows_profile_native_login_uses_only_the_selected_home() {
        let profile = tempfile::tempdir().unwrap();
        let native = profile.path().join(".claude");
        std::fs::create_dir(&native).unwrap();
        let bytes = fixture(i64::MAX, serde_json::json!(["user:inference"]));
        std::fs::write(native.join(".credentials.json"), &bytes).unwrap();
        let mut env = ProviderEnv::default();
        env.vars
            .insert("USERPROFILE".into(), profile.path().display().to_string());
        assert!(resolve(&env).is_some());
        let other = tempfile::tempdir().unwrap();
        env.vars
            .insert("HOME".into(), other.path().display().to_string());
        assert!(
            resolve(&env).is_none(),
            "must not borrow the profile account after HOME selected another"
        );
        env.vars.remove("HOME");
        env.vars.insert(
            "CLAUDE_CONFIG_DIR".into(),
            other.path().display().to_string(),
        );
        assert!(
            resolve(&env).is_none(),
            "explicit CLI config must remain exclusive"
        );
        assert_eq!(
            std::fs::read(native.join(".credentials.json")).unwrap(),
            bytes
        );
    }
}
