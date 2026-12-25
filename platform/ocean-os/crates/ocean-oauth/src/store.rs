//! Atomic read-merge-write of Ocean's auth JSON.
//!
//! The auth file is a single JSON object keyed by provider. Unrelated blocks
//! (deepseek, kimi, …) MUST be preserved. Every fresh read/merge/publication holds
//! the shared Providers custody lease; unique create-new temporary files are
//! restricted to 0600 at creation on Unix.

use std::path::Path;

use anyhow::{bail, Context, Result};
use ocean_providers::AuthFileGuard;
use serde_json::{json, Value};

/// Merge `block` under `key`, preserving every other key, and write atomically.
pub(crate) fn merge_and_write(auth_file: &Path, key: &str, block: Value) -> Result<()> {
    merge_and_write_if(auth_file, key, block, |_| Ok(()))
}

/// [`merge_and_write`], unless `check` refuses what the file holds now.
pub(crate) fn merge_and_write_if(
    auth_file: &Path,
    key: &str,
    block: Value,
    check: impl FnOnce(&Value) -> Result<()>,
) -> Result<()> {
    let guard = ocean_providers::lock_auth_file(auth_file).context("auth file custody failed")?;
    let mut root = read_root(&guard)?;
    check(&root)?;
    let map = root
        .as_object_mut()
        .context("auth file root is not a JSON object")?;
    map.insert(key.to_string(), block);
    let serialized = serde_json::to_string_pretty(&root)?;
    guard.publish(serialized.as_bytes())?;
    Ok(())
}

/// Remove the block under `key`, preserving every other key, and return it. A
/// missing file is "nothing to remove", not an error, and is left missing rather
/// than created.
pub(crate) fn remove_and_write(auth_file: &Path, key: &str) -> Result<Option<Value>> {
    let guard = ocean_providers::lock_auth_file(auth_file).context("auth file custody failed")?;
    let mut root = read_root(&guard)?;
    let map = root
        .as_object_mut()
        .context("auth file root is not a JSON object")?;
    let Some(removed) = map.remove(key) else {
        return Ok(None);
    };
    let serialized = serde_json::to_string_pretty(&root)?;
    guard.publish(serialized.as_bytes())?;
    Ok(Some(removed))
}

/// Persist installation identity before exposing a first authorization URL, and
/// return the registration of the login `key`: the installation's, and what an
/// earlier sign-in of that login left. The identity lives in the main block, and a
/// backup login shares it. The read and conditional write share custody, including
/// concurrent attempts.
pub(crate) fn ensure_chatgpt_host(auth_file: &Path, key: &str) -> Result<Value> {
    let guard = ocean_providers::lock_auth_file(auth_file).context("auth file custody failed")?;
    let mut root = read_root(&guard)?;
    let block = root
        .as_object_mut()
        .unwrap()
        .entry("openai-chatgpt")
        .or_insert_with(|| json!({}));
    let object = block
        .as_object_mut()
        .context("ChatGPT registration is not an object")?;
    let saved = object.get("ext_agent_host_id").and_then(Value::as_str);
    let saved = saved.filter(|value| !value.trim().is_empty());
    let known = saved.is_some();
    let host = match saved {
        Some(host) => host.to_owned(),
        None => format!("urn:uuid:{}", uuid::Uuid::new_v4()),
    };
    object.insert("ext_agent_host_id".into(), json!(host));
    let mut registration = root.get(key).cloned().unwrap_or_else(|| json!({}));
    registration
        .as_object_mut()
        .context("ChatGPT registration is not an object")?
        .insert("ext_agent_host_id".into(), json!(host));
    if !known {
        guard.publish(serde_json::to_vec_pretty(&root)?.as_slice())?;
    }
    Ok(registration)
}

/// Atomically remove credential usability, returning the detached token set
/// only to the in-memory logout operation. In-flight refresh publication is
/// compare-fenced against this changed block. No lock spans network work.
pub(crate) fn detach_chatgpt_tokens(auth_file: &Path) -> Result<Option<Value>> {
    let guard = ocean_providers::lock_auth_file(auth_file).context("auth file custody failed")?;
    let mut root = read_root(&guard)?;
    let Some(prior) = root.get("openai-chatgpt").cloned() else {
        return Ok(None);
    };
    let mut registration = serde_json::Map::new();
    for key in [
        "ext_agent_host_id",
        "client_id",
        "issuer",
        "subject",
        "email",
    ] {
        if let Some(value) = prior.get(key).and_then(Value::as_str) {
            registration.insert(key.into(), json!(value));
        }
    }
    let retained = Value::Object(registration);
    if retained != prior {
        root["openai-chatgpt"] = retained;
        guard.publish(serde_json::to_vec_pretty(&root)?.as_slice())?;
    }
    Ok(Some(prior))
}

/// Read one block without writing anything. `None` when the file or the key is
/// absent. Read after acquiring custody, so a status read never observes a
/// mid-merge snapshot.
pub(crate) fn read_block(auth_file: &Path, key: &str) -> Result<Option<Value>> {
    let guard = ocean_providers::lock_auth_file(auth_file).context("auth file custody failed")?;
    Ok(read_root(&guard)?.get(key).cloned())
}

/// Read the existing root object, or an empty object when the file is missing
/// or blank.
fn read_root(guard: &AuthFileGuard) -> Result<Value> {
    match guard.read() {
        Ok(bytes) => {
            if bytes.iter().all(|b| b.is_ascii_whitespace()) {
                return Ok(json!({}));
            }
            let value: Value =
                serde_json::from_slice(&bytes).context("auth file is not valid JSON")?;
            if !value.is_object() {
                bail!("auth file root is not a JSON object");
            }
            Ok(value)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(err) => Err(err).context("failed to read auth file"),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        detach_chatgpt_tokens, ensure_chatgpt_host, merge_and_write, read_block, remove_and_write,
    };
    use serde_json::{json, Value};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    /// RAII temp dir; cleaned up even on panic.
    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn fresh() -> (TempDir, PathBuf) {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir =
            std::env::temp_dir().join(format!("ocean-oauth-store-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let auth = dir.join("auth.json");
        (TempDir(dir), auth)
    }

    #[cfg(unix)]
    fn mode_is_0600(path: &std::path::Path) -> bool {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|m| m.permissions().mode() & 0o777 == 0o600)
            .unwrap_or(false)
    }

    #[test]
    fn remove_does_not_create_a_missing_file() {
        let (_guard, auth) = fresh();
        assert_eq!(remove_and_write(&auth, "claude-code").unwrap(), None);
        assert!(!auth.exists());
    }

    #[test]
    fn remove_deletes_only_the_requested_block() {
        let (_guard, auth) = fresh();
        let other = json!({"access": "fake-other"});
        merge_and_write(&auth, "openai-codex", other.clone()).unwrap();
        let block = json!({"access": "fake-access"});
        merge_and_write(&auth, "claude-code", block.clone()).unwrap();

        assert_eq!(remove_and_write(&auth, "claude-code").unwrap(), Some(block));
        let root: Value = serde_json::from_slice(&std::fs::read(&auth).unwrap()).unwrap();
        assert_eq!(root, json!({"openai-codex": other}));
    }

    #[test]
    fn read_block_handles_missing_file_missing_key_and_present_key() {
        let (_guard, auth) = fresh();
        assert_eq!(read_block(&auth, "claude-code").unwrap(), None);

        let block = json!({"access": "fake-access"});
        merge_and_write(&auth, "claude-code", block.clone()).unwrap();
        assert_eq!(read_block(&auth, "openai-codex").unwrap(), None);
        assert_eq!(read_block(&auth, "claude-code").unwrap(), Some(block));
    }

    #[test]
    fn chatgpt_host_is_persisted_and_reused() {
        let (_guard, auth) = fresh();
        std::fs::write(&auth, "").unwrap();
        let first = ensure_chatgpt_host(&auth, "openai-chatgpt").unwrap();
        let id = first["ext_agent_host_id"].as_str().unwrap();
        assert!(id.starts_with("urn:uuid:"));
        assert_eq!(
            read_block(&auth, "openai-chatgpt").unwrap(),
            Some(first.clone())
        );
        let again = ensure_chatgpt_host(&auth, "openai-chatgpt").unwrap();
        assert_eq!(again, first);
    }

    #[test]
    fn a_chatgpt_backup_shares_the_host_and_keeps_its_own_registration() {
        let (_guard, auth) = fresh();
        let backup = "openai-chatgpt#2";
        let first = ensure_chatgpt_host(&auth, backup).unwrap();
        // Nothing but the installation is known before the backup signs in.
        assert_eq!(first.as_object().unwrap().len(), 1);
        let host = &first["ext_agent_host_id"];
        let main = read_block(&auth, "openai-chatgpt").unwrap().unwrap();
        assert_eq!(&main["ext_agent_host_id"], host);
        assert_eq!(read_block(&auth, backup).unwrap(), None);

        merge_and_write(&auth, backup, json!({"client_id": "second"})).unwrap();
        let again = ensure_chatgpt_host(&auth, backup).unwrap();
        assert_eq!(again["client_id"], "second");
        assert_eq!(&again["ext_agent_host_id"], host);
    }

    #[test]
    fn detach_returns_none_without_a_chatgpt_block() {
        let (_guard, auth) = fresh();
        merge_and_write(&auth, "claude-code", json!({"access": "fake-access"})).unwrap();
        assert_eq!(detach_chatgpt_tokens(&auth).unwrap(), None);
    }

    #[test]
    fn detach_returns_full_chatgpt_block_and_keeps_only_registration() {
        let (_guard, auth) = fresh();
        let registration = json!({
            "ext_agent_host_id": "urn:uuid:fake-host",
            "client_id": "fake-client",
            "issuer": "https://issuer.example",
            "subject": "fake-subject",
            "email": "user@example.com"
        });
        let mut prior = registration.clone();
        prior["access_token"] = json!("fake-access");
        prior["refresh_token"] = json!("fake-refresh");
        prior["id_token"] = json!("fake-id");
        merge_and_write(&auth, "openai-chatgpt", prior.clone()).unwrap();

        assert_eq!(detach_chatgpt_tokens(&auth).unwrap(), Some(prior));
        assert_eq!(
            read_block(&auth, "openai-chatgpt").unwrap(),
            Some(registration)
        );
    }

    #[test]
    fn preserves_unrelated_keys_and_replaces_same_key_block() {
        let (_guard, auth) = fresh();
        std::fs::write(
            &auth,
            r#"{"deepseek":{"k":"v"},"claude-code":{"old":true}}"#,
        )
        .unwrap();
        merge_and_write(
            &auth,
            "claude-code",
            json!({"type":"oauth","access":"a","refresh":"r","expires":1}),
        )
        .unwrap();

        let v: Value = serde_json::from_str(&std::fs::read_to_string(&auth).unwrap()).unwrap();
        // Unrelated key preserved byte-for-value.
        assert_eq!(v["deepseek"]["k"], "v");
        // Same-key block fully replaced — no leftover "old".
        assert_eq!(v["claude-code"]["type"], "oauth");
        assert_eq!(v["claude-code"]["access"], "a");
        assert!(
            v["claude-code"].get("old").is_none(),
            "old block not replaced"
        );
    }

    #[test]
    fn creates_parent_dirs_and_file_when_absent() {
        let (_guard, auth) = fresh();
        // Remove the dir so the file's parent doesn't exist yet.
        let parent = auth.parent().unwrap();
        std::fs::remove_dir_all(parent).unwrap();
        assert!(!parent.exists());

        merge_and_write(
            &auth,
            "claude-code",
            json!({"type":"oauth","access":"a","refresh":"r","expires":7}),
        )
        .unwrap();

        assert!(auth.exists(), "auth file should have been created");
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&auth).unwrap()).unwrap();
        assert_eq!(v["claude-code"]["expires"], 7);
        #[cfg(unix)]
        assert!(
            mode_is_0600(&auth),
            "expected 0600 permissions on auth file"
        );
    }

    #[test]
    fn whitespace_only_file_is_treated_as_empty() {
        let (_guard, auth) = fresh();
        std::fs::write(&auth, "   \n  ").unwrap(); // blank -> treated as {}
        merge_and_write(
            &auth,
            "openai-codex",
            json!({"type":"oauth","access":"a","refresh":"r","expires":9}),
        )
        .unwrap();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&auth).unwrap()).unwrap();
        assert_eq!(v["openai-codex"]["access"], "a");
    }

    #[test]
    fn invalid_json_errors_without_clobbering() {
        let (_guard, auth) = fresh();
        let garbage = "{not valid json";
        std::fs::write(&auth, garbage).unwrap();
        let err = merge_and_write(&auth, "claude-code", json!({"type":"oauth"})).unwrap_err();
        assert!(err.to_string().contains("not valid JSON"), "err: {err}");
        // Original bytes untouched.
        assert_eq!(std::fs::read_to_string(&auth).unwrap(), garbage);
    }

    #[test]
    fn output_is_pretty_printed() {
        let (_guard, auth) = fresh();
        merge_and_write(
            &auth,
            "claude-code",
            json!({"type":"oauth","access":"a","refresh":"r","expires":1}),
        )
        .unwrap();
        let contents = std::fs::read_to_string(&auth).unwrap();
        assert!(
            contents.contains("\n  \"claude-code\""),
            "not pretty printed"
        );
    }

    #[test]
    fn concurrent_provider_writers_preserve_every_committed_block() {
        let (_guard, auth) = fresh();
        let start = std::sync::Arc::new(std::sync::Barrier::new(8));
        let writers: Vec<_> = (0..8)
            .map(|index| {
                let auth = auth.clone();
                let start = start.clone();
                std::thread::spawn(move || {
                    start.wait();
                    merge_and_write(&auth, &format!("fixture-{index}"), json!({"present": true}))
                        .unwrap();
                })
            })
            .collect();
        for writer in writers {
            writer.join().unwrap();
        }
        let root: Value = serde_json::from_slice(&std::fs::read(&auth).unwrap()).unwrap();
        assert!(root.as_object().unwrap().len() == 8);
        assert!((0..8).all(|index| root[format!("fixture-{index}")]["present"] == true));
        #[cfg(unix)]
        assert!(mode_is_0600(&auth));
    }
}
