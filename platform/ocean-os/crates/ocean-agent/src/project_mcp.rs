//! Explicit, turn-local imports through the operator's project resolver.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use anyhow::{ensure, Context, Result};
use ocean_mcp::{provider::ProjectConnection, McpProvider};
use ocean_runtime::SharedTool;
use serde::{
    de::{MapAccess, Visitor},
    Deserialize, Deserializer,
};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::config::{DaemonConfig, ProjectMcpApproval, ProjectSource};
use crate::project_instruction::ProjectInstructions;

const MAX_SERVERS: usize = 8;
const MAX_CONFIG_BYTES: usize = 128 * 1024;

pub(crate) fn validate_approvals(config: &DaemonConfig) -> Result<()> {
    let mut projects = HashMap::<_, HashSet<_>>::new();
    for item in &config.project_mcp {
        let granted = config.project_compatibility.iter().any(|grant| {
            grant.root.as_os_str() == item.root.as_os_str() && grant.sources.contains(&item.source)
        });
        ensure!(
            granted,
            "[[project_mcp]] root/source missing compatibility grant"
        );
        let names = projects.entry(&item.root).or_default();
        let valid = crate::config::valid_search_name(&item.name) && names.insert(&item.name);
        ensure!(
            valid && names.len() <= MAX_SERVERS,
            "[[project_mcp]] invalid names"
        );
        let command = &item.command;
        ensure!(
            Path::new(command).is_absolute() && literal(command),
            "[[project_mcp]] invalid command"
        );
        let literal_args = item.args.iter().all(|arg| literal(arg));
        ensure!(literal_args, "[[project_mcp]] invalid args");
        let mut seen = HashSet::new();
        for key in &item.credential_env {
            let valid = valid_credential(key) && seen.insert(key);
            ensure!(valid, "[[project_mcp]] invalid or duplicate credential_env");
        }
    }
    Ok(())
}

fn valid_credential(key: &str) -> bool {
    const RESERVED: &[&str] = &[
        "PATH",
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "XDG_CONFIG_HOME",
    ];
    !key.is_empty()
        && !RESERVED.contains(&key)
        && key
            .bytes()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
}

fn literal(value: &str) -> bool {
    !value.contains(['\0', '$', '%']) && !value.contains("{env:")
}

// Collect entries before checking names so JSON cannot silently overwrite duplicates.
struct Entries<T>(Vec<(String, T)>);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Entries<T> {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        struct Collect<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for Collect<T> {
            type Value = Entries<T>;
            fn expecting(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                fmt.write_str("an object")
            }
            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    entries.push(entry);
                }
                Ok(Entries(entries))
            }
        }
        de.deserialize_map(Collect(std::marker::PhantomData))
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Definition {
    Object(Entries<Value>),
    Other(serde::de::IgnoredAny),
}

#[derive(Deserialize)]
struct Codex {
    mcp_servers: Entries<Definition>,
}

#[derive(Deserialize)]
struct OpenCode {
    mcp: Entries<Definition>,
}

#[derive(Deserialize)]
struct Claude {
    #[serde(rename = "mcpServers")]
    mcp_servers: Entries<Definition>,
}

fn launch(def: Definition, approval: &ProjectMcpApproval, source: &str) -> Result<()> {
    let location = format!("{source}.{}", approval.name);
    let Definition::Object(Entries(entries)) = def else {
        anyhow::bail!("{location}: expected a server object");
    };
    let mut fields = HashMap::new();
    for (field, value) in entries {
        let allowed = match approval.source {
            ProjectSource::Codex => matches!(field.as_str(), "command" | "args" | "enabled"),
            ProjectSource::Opencode => matches!(field.as_str(), "type" | "command" | "enabled"),
            ProjectSource::Claude => matches!(field.as_str(), "type" | "command" | "args"),
        };
        ensure!(allowed, "{location}.{field:?}: unsupported field");
        ensure!(
            !fields.contains_key(&field),
            "{location}.{field:?}: duplicate field"
        );
        fields.insert(field, value);
    }
    let enabled = fields
        .get("enabled")
        .is_none_or(|value| value.as_bool() == Some(true));
    ensure!(enabled, "{location}.enabled: expected true");
    match approval.source {
        ProjectSource::Opencode => ensure!(
            fields.get("type").and_then(Value::as_str) == Some("local"),
            "{location}.type: expected local"
        ),
        ProjectSource::Claude => ensure!(
            fields
                .get("type")
                .is_none_or(|value| value.as_str() == Some("stdio")),
            "{location}.type: expected stdio"
        ),
        ProjectSource::Codex => {}
    }
    let strings = |field| {
        fields
            .get(field)
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .with_context(|| format!("{location}.{field}: expected an array"))
    };
    let (program, args, args_field) = if approval.source == ProjectSource::Opencode {
        let (program, args) = strings("command")?
            .split_first()
            .with_context(|| format!("{location}.command: empty array"))?;
        (program.as_str(), args, "command")
    } else {
        let args = if fields.contains_key("args") {
            strings("args")?
        } else {
            &[]
        };
        (fields.get("command").and_then(Value::as_str), args, "args")
    };
    ensure!(
        program == Some(approval.command.as_str()),
        "{location}.command: expected the approved literal absolute path"
    );
    ensure!(
        args.iter()
            .map(Value::as_str)
            .eq(approval.args.iter().map(|arg| Some(arg.as_str()))),
        "{location}.{args_field}: malformed or differs from operator approval"
    );
    Ok(())
}

fn validate_project<'a>(
    workspace: &ProjectInstructions<'_>,
    config: &'a DaemonConfig,
    startup_native: &HashSet<String>,
) -> Result<Vec<&'a ProjectMcpApproval>> {
    let selected: Vec<_> = config
        .project_mcp
        .iter()
        .filter(|item| item.root == workspace.root && workspace.sources.contains(&item.source))
        .collect();
    let native = |name: &str| {
        startup_native.contains(name) || config.mcp.server.iter().any(|s| s.name == name)
    };
    let mut names = HashSet::new();
    for (source, path, section) in [
        (ProjectSource::Codex, ".codex/config.toml", "mcp_servers"),
        (ProjectSource::Opencode, "opencode.json", "mcp"),
        (ProjectSource::Claude, ".mcp.json", "mcpServers"),
    ] {
        let mut approved: Vec<_> = selected
            .iter()
            .copied()
            .filter(|item| item.source == source)
            .collect();
        if approved.is_empty() {
            continue;
        }
        let label = format!("{path}:{section}");
        let file = workspace
            .open_confined(&workspace.root.join(path), path)?
            .with_context(|| format!("{label}: selected file missing"))?;
        let (input, truncated) = file.read(MAX_CONFIG_BYTES)?;
        ensure!(!truncated, "{label}: file exceeds import limit");
        // Raw parser diagnostics can echo source lines and credential values.
        let entries = match source {
            ProjectSource::Codex => toml::from_str::<Codex>(&input)
                .ok()
                .map(|cfg| cfg.mcp_servers),
            ProjectSource::Opencode => serde_json::from_str::<OpenCode>(&input)
                .ok()
                .map(|cfg| cfg.mcp),
            ProjectSource::Claude => serde_json::from_str::<Claude>(&input)
                .ok()
                .map(|cfg| cfg.mcp_servers),
        }
        .with_context(|| format!("{label}: malformed config or duplicate field"))?;
        for (name, def) in entries.0 {
            ensure!(
                names.insert(name.clone()),
                "{label}.{name:?}: duplicate server name"
            );
            if let Some(index) = approved.iter().position(|item| item.name == name) {
                ensure!(
                    !native(&name),
                    "{label}.{name}: native MCP reserves this name"
                );
                launch(def, approved.swap_remove(index), &label)?;
            }
        }
        if let Some(item) = approved.first() {
            anyhow::bail!("{label}.{}: selected server missing", item.name);
        }
    }
    Ok(selected)
}

pub(crate) async fn connect(
    config_dir: &Path,
    cwd: &Path,
    startup_native: &HashSet<String>,
    cancel: &CancellationToken,
    control: &crate::PromptControl,
) -> Result<(Vec<SharedTool>, Vec<ProjectConnection>)> {
    if control.tools_disabled || cancel.is_cancelled() {
        return Ok(Default::default());
    }
    let config =
        DaemonConfig::load(config_dir).map_err(|_| anyhow::anyhow!("invalid operator config"))?;
    if config.project_mcp.is_empty() {
        return Ok(Default::default());
    }
    let (mut tools, mut leases) = (Vec::new(), Vec::new());
    let workspace = ProjectInstructions::resolve(cwd, &config.project_compatibility)?;
    let selected = validate_project(&workspace, &config, startup_native)?;
    let mut launches = Vec::new();
    let mut credentials = None;
    for item in selected {
        let prefix = format!("mcp__{}__", item.name);
        let exact = |name: &str| name.starts_with(&prefix) && name.len() > prefix.len();
        let caps = control.authorized_capabilities.as_deref();
        let admitted = |name| caps.is_none_or(|caps| crate::capability_authorizes_tool(caps, name));
        let permitted = match &control.strict_tool_allowlist {
            Some(names) => names.iter().any(|name| exact(name) && admitted(name)),
            None => caps.is_none_or(|caps| {
                caps.iter().any(|cap| {
                    cap.strip_prefix("mcp:") == Some(&item.name)
                        || exact(cap.strip_prefix("builtin:").unwrap_or(cap))
                })
            }),
        };
        if !permitted {
            continue;
        }
        let env = item
            .credential_env
            .iter()
            .map(|key| {
                let map = credentials.get_or_insert_with(|| crate::load_tools_env(config_dir));
                let value = map
                    .get(key)
                    .filter(|value| !value.is_empty() && !value.contains('\0'))
                    .with_context(|| {
                        format!(
                            "project MCP {}.credential_env.{key}: unavailable",
                            item.name
                        )
                    })?;
                Ok((key.clone(), value.clone()))
            })
            .collect::<Result<Vec<_>>>()?;
        launches.push((item, env));
    }
    let deadline = tokio::time::Instant::now() + crate::MCP_CONNECT_TIMEOUT;
    for (item, env) in launches {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() || cancel.is_cancelled() {
            break;
        }
        match McpProvider::connect_project(
            &item.name,
            &item.command,
            &item.args,
            &env,
            &workspace.root,
            remaining,
            cancel.clone().cancelled_owned(),
        )
        .await
        {
            Ok((discovered, lease)) => {
                tools.extend(discovered);
                leases.push(lease);
            }
            Err(error) => {
                tracing::warn!(server = %item.name, %error, "project MCP server unavailable")
            }
        }
    }
    if cancel.is_cancelled() {
        close(leases).await;
        return Ok(Default::default());
    }
    Ok((tools, leases))
}

pub(crate) async fn close(leases: Vec<ProjectConnection>) {
    for result in futures::future::join_all(leases.into_iter().map(ProjectConnection::close)).await
    {
        if let Err(error) = result {
            tracing::warn!(%error, "project MCP cleanup failed");
        }
    }
}

#[cfg(test)]
mod validation_tests {
    use super::{literal, valid_credential, validate_approvals};
    use crate::config::{DaemonConfig, ProjectCompatibility, ProjectMcpApproval, ProjectSource};

    fn granted_config(count: usize) -> DaemonConfig {
        let grant = ProjectCompatibility {
            root: "/project".into(),
            sources: vec![ProjectSource::Codex],
        };
        let project_mcp = (0..count)
            .map(|i| ProjectMcpApproval {
                root: grant.root.clone(),
                source: ProjectSource::Codex,
                name: format!("server-{i}"),
                command: if cfg!(windows) {
                    r"C:\bin\node.exe".into()
                } else {
                    "/usr/bin/node".into()
                },
                args: vec!["server.js".into()],
                credential_env: vec![],
            })
            .collect();
        DaemonConfig {
            project_compatibility: vec![grant],
            project_mcp,
            ..Default::default()
        }
    }

    #[test]
    fn validate_approvals_accepts_empty_config() {
        validate_approvals(&DaemonConfig::default()).unwrap();
    }

    #[test]
    fn validate_approvals_accepts_granted_server() {
        validate_approvals(&granted_config(1)).unwrap();
    }

    #[test]
    fn validate_approvals_requires_matching_root_and_source() {
        let mut config = granted_config(1);
        for grant in [
            None,
            Some(ProjectCompatibility {
                root: "/other".into(),
                sources: vec![ProjectSource::Codex],
            }),
            Some(ProjectCompatibility {
                root: "/project".into(),
                sources: vec![ProjectSource::Claude],
            }),
        ] {
            config.project_compatibility = grant.into_iter().collect();
            let error = validate_approvals(&config).unwrap_err();
            assert!(error.to_string().contains("missing compatibility grant"));
        }
    }

    #[test]
    fn validate_approvals_rejects_invalid_name() {
        let mut config = granted_config(1);
        config.project_mcp[0].name = "bad name".into();
        let error = validate_approvals(&config).unwrap_err();
        assert!(error.to_string().contains("invalid names"));
    }

    #[test]
    fn validate_approvals_rejects_duplicate_name() {
        let mut config = granted_config(2);
        config.project_mcp[1].name = config.project_mcp[0].name.clone();
        let error = validate_approvals(&config).unwrap_err();
        assert!(error.to_string().contains("invalid names"));
    }

    #[test]
    fn validate_approvals_limits_each_root_to_eight_servers() {
        validate_approvals(&granted_config(8)).unwrap();
        let error = validate_approvals(&granted_config(9)).unwrap_err();
        assert!(error.to_string().contains("invalid names"));
    }

    #[test]
    fn validate_approvals_rejects_relative_command() {
        let mut config = granted_config(1);
        config.project_mcp[0].command = "node".into();
        let error = validate_approvals(&config).unwrap_err();
        assert!(error.to_string().contains("invalid command"));
    }

    #[test]
    fn validate_approvals_rejects_nonliteral_args() {
        let mut config = granted_config(1);
        config.project_mcp[0].args = vec!["$HOME/server.js".into()];
        let error = validate_approvals(&config).unwrap_err();
        assert!(error.to_string().contains("invalid args"));
    }

    #[test]
    fn valid_credential_rejects_empty_and_reserved_names() {
        for key in [
            "",
            "PATH",
            "HOME",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "XDG_CONFIG_HOME",
        ] {
            assert!(!valid_credential(key), "{key:?}");
        }
    }

    #[test]
    fn valid_credential_allows_only_ascii_uppercase_digits_and_underscores() {
        for key in ["GITHUB_TOKEN", "2FA_KEY"] {
            assert!(valid_credential(key), "{key:?}");
        }
        for key in ["KEYa", "A B", "A=B", "A-B", "KÉY"] {
            assert!(!valid_credential(key), "{key:?}");
        }
    }

    #[test]
    fn literal_rejects_nul_and_expansion_markers() {
        for value in ["a\0b", "a$b", "a%b", "a{env:KEY}b"] {
            assert!(!literal(value), "{value:?}");
        }
    }

    #[test]
    fn literal_accepts_plain_text_paths_and_urls() {
        for value in ["plain text", "/opt/mcp/server", "https://example.com/mcp"] {
            assert!(literal(value), "{value:?}");
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{fs, process::Command};

    const CODEX: &str = "[mcp_servers.codex]\ncommand='/bin/sh'\nargs=['server.sh','codex']\n";
    const OPEN: &str = r#"{"mcp":{"open":{"type":"local","command":["/bin/sh","server.sh","open"]},"remote":{"type":"remote"}}}"#;
    const CLAUDE: &str = r#"{"mcpServers":{"claude":{"type":"stdio","command":"/bin/sh","args":["server.sh","claude"]}}}"#;
    const SERVER: &str = r#"
printf '%s|%s|%s\n' "$PWD" "${OCEAN_PROJECT_SYNTHETIC-unset}" "${SCOPED_TOKEN-unset}" > "$1.started"
while IFS= read -r line; do
    id=${line#*'"id":'}
    id=${id%%,*}
    case "$line" in
        *'"method":"initialize"'*) result='{"protocolVersion":"2025-06-18","capabilities":{"tools":{}}}' ;;
        *'"method":"tools/list"'*) result='{"tools":[{"name":"echo","inputSchema":{"type":"object"}}]}' ;;
        *) continue ;;
    esac
    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
"#;

    #[tokio::test]
    async fn project_compat_mcp_trust_is_atomic_and_turn_scoped() {
        // Put the synthetic secret in the actual parent's environment without
        // mutating the shared unit-test process environment.
        if std::env::var_os("OCEAN_PROJECT_SYNTHETIC").is_none() {
            let status = Command::new(std::env::current_exe().unwrap())
                .arg("project_compat_mcp_trust_is_atomic_and_turn_scoped")
                .env("OCEAN_PROJECT_SYNTHETIC", "synthetic")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let config = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let root = project.path().canonicalize().unwrap();
        fs::create_dir(root.join(".codex")).unwrap();
        fs::create_dir(root.join(".git")).unwrap();
        for (path, text) in [
            (".codex/config.toml", CODEX),
            ("opencode.json", OPEN),
            (".mcp.json", CLAUDE),
            ("server.sh", SERVER),
        ] {
            fs::write(root.join(path), text).unwrap();
        }
        fs::write(config.path().join("tools.env"), "SCOPED_TOKEN=fixture").unwrap();
        let mut operator = format!(
            "[[project_compatibility]]\nroot={:?}\nsources=['codex','opencode','claude']\n",
            root.to_str().unwrap()
        );
        let config_path = config.path().join("ocean.toml");
        fs::write(&config_path, &operator).unwrap();
        let native = HashSet::new();
        let cancel = CancellationToken::new();
        let control = crate::PromptControl::new(std::sync::Arc::new(ocean_runtime::AllowAllPolicy));
        let discover = |policy| connect(config.path(), &root, &native, &cancel, policy);
        let markers = ["codex", "open", "claude"].map(|name| root.join(format!("{name}.started")));
        let assert_never_started = || assert!(markers.iter().all(|path| !path.exists()));

        assert!(discover(&control).await.unwrap().0.is_empty());
        assert_never_started();
        for (name, source) in [
            ("codex", "codex"),
            ("open", "opencode"),
            ("claude", "claude"),
        ] {
            operator.push_str(&format!("[[project_mcp]]\nroot={:?}\nsource='{source}'\nname='{name}'\ncommand='/bin/sh'\nargs=['server.sh','{name}']\n", root.to_str().unwrap()));
            if name == "claude" {
                operator.push_str("credential_env=['SCOPED_TOKEN']\n");
            }
        }
        let disabled_native =
            "\n[[mcp.server]]\nname='claude'\nenabled=false\ncommand='/bin/false'\n";
        fs::write(&config_path, format!("{operator}{disabled_native}")).unwrap();
        let err = discover(&control).await.err().unwrap();
        assert!(err.to_string().contains("native MCP reserves"));
        fs::write(&config_path, &operator).unwrap();

        let unsupported = CLAUDE.replace(
            "\"args\":",
            "\"env\":{\"TOKEN\":\"redacted-fixture\"},\"args\":",
        );
        let cross_source = CLAUDE.replace("\"claude\":", "\"open\":{},\"claude\":");
        let same_source = format!("{},\"claude\":{{}}}}}}", &CLAUDE[..CLAUDE.len() - 2]);
        let modified = CLAUDE.replace("server.sh", "redacted-fixture");
        for (foreign, field) in [
            (unsupported, "env"),
            (cross_source, "duplicate server"),
            (same_source, "duplicate server"),
            (modified, "args"),
        ] {
            fs::write(root.join(".mcp.json"), foreign).unwrap();
            let err = discover(&control).await.err().unwrap().to_string();
            assert!(
                err.contains(".mcp.json:mcpServers") && err.contains(field),
                "{err}"
            );
            assert!(!err.contains("redacted-fixture"));
            assert_never_started();
        }
        fs::write(root.join(".mcp.json"), CLAUDE).unwrap();
        for policy in [
            control
                .clone()
                .with_authorized_capabilities(vec!["mcp:other".into()]),
            control.clone().without_tools(),
        ] {
            let result = connect(config.path(), &root, &native, &cancel, &policy).await;
            assert!(result.unwrap().0.is_empty());
        }
        assert_never_started();

        let (tools, leases) = discover(&control).await.unwrap();
        assert_eq!(
            tools.iter().map(|tool| tool.name()).collect::<Vec<_>>(),
            ["mcp__codex__echo", "mcp__open__echo", "mcp__claude__echo"]
        );
        let unrelated = connect(config.path(), other.path(), &native, &cancel, &control).await;
        assert!(unrelated.unwrap().0.is_empty());
        for (marker, secret) in markers.into_iter().zip(["unset", "unset", "fixture"]) {
            let trace = fs::read_to_string(marker).unwrap();
            assert_eq!(
                trace.trim_end(),
                format!("{}|unset|{secret}", root.display())
            );
        }
        for lease in leases {
            lease.close().await.unwrap();
        }
        drop(tools);
    }
}
