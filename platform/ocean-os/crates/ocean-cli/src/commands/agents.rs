//! `ocean agents`: checks agent folders, without a daemon.

use std::process::ExitCode;

use anyhow::Context;
use clap::Subcommand;

/// Sub-commands of `ocean agents`.
#[derive(Debug, Subcommand)]
pub enum AgentsCmd {
    /// Lint one or all agent folders under the agents root. Exits non-zero
    /// when any error-severity diagnostic is found.
    ///
    /// Checks performed:
    ///   error  — agent.toml does not parse or has an unknown key
    ///   error  — instructions.md missing or empty (no system prompt)
    ///   error  — model alias not in known Ocean models catalogue
    ///   warn   — tool name not a known builtin, or outside `capabilities`
    ///   warn   — `yolo = true`, which gives nothing
    ///   warn   — subagent folder listed but fails to resolve
    ///   warn   — skill file exists but is blank
    ///
    /// The agents root is $OCEAN_AGENTS_DIR, else `./agents`.
    Lint {
        /// Lint a single agent folder at this path instead of scanning the
        /// entire agents root. The folder name becomes the agent name.
        #[arg(value_name = "PATH")]
        path: Option<std::path::PathBuf>,
    },
}

/// Where folder-as-agent definitions live: `$OCEAN_AGENTS_DIR`, else `./agents`.
fn agents_root() -> std::path::PathBuf {
    std::env::var("OCEAN_AGENTS_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from("agents"))
}

/// One printed `ocean agents lint` line per diagnostic.
fn lint_lines(name: &str, diags: &[ocean_agent::agentdir::Diagnostic]) -> Vec<String> {
    diags
        .iter()
        .map(|d| {
            let loc = d
                .path
                .as_ref()
                .map(|p| format!(" ({})", p.display()))
                .unwrap_or_default();
            format!("{name}: {}{loc}: {}", d.severity, d.message)
        })
        .collect()
}

/// Handler for `ocean agents lint [path]` — synchronous, no daemon required.
pub(crate) fn run(subcmd: AgentsCmd) -> anyhow::Result<ExitCode> {
    use ocean_agent::agentdir::{discover, resolve, validate, Severity};

    let AgentsCmd::Lint { path } = subcmd;

    // Collect (root, agent_name) pairs to lint.
    let targets: Vec<(std::path::PathBuf, String)> = match path {
        Some(p) => {
            // Single-path mode: parent dir is the "agents root", folder name is
            // the agent name — matches how resolve() interprets the on-disk tree.
            let p = p
                .canonicalize()
                .with_context(|| format!("path does not exist: {}", p.display()))?;
            let name = p
                .file_name()
                .and_then(|n| n.to_str())
                .map(|s| s.to_string())
                .with_context(|| {
                    format!("cannot determine agent name from path: {}", p.display())
                })?;
            let parent = p
                .parent()
                .unwrap_or(std::path::Path::new("."))
                .to_path_buf();
            vec![(parent, name)]
        }
        None => {
            let root = agents_root();
            let names = discover(&root);
            names.into_iter().map(|name| (root.clone(), name)).collect()
        }
    };

    if targets.is_empty() {
        eprintln!("[ocean agents lint] no agent folders found");
        return Ok(ExitCode::SUCCESS);
    }

    let mut any_error = false;
    for (root, name) in &targets {
        let def = match resolve(root, name) {
            Ok(d) => d,
            Err(e) => {
                println!("error: {name}: {e}");
                any_error = true;
                continue;
            }
        };
        let diags = validate(&def);
        if diags.is_empty() {
            println!("{name}: ok");
        } else {
            for line in lint_lines(name, &diags) {
                println!("{line}");
            }
            if diags.iter().any(|d| d.severity == Severity::Error) {
                any_error = true;
            }
        }
    }

    Ok(if any_error {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_lint_reports_unknown_tool_as_warning() {
        use ocean_agent::agentdir::{resolve, validate};
        let root = std::env::temp_dir().join(format!("ocean-cli-lint-{}", std::process::id()));
        std::fs::create_dir_all(root.join("bot")).unwrap();
        std::fs::write(root.join("bot/agent.toml"), "tools = ['raed']\n").unwrap();
        std::fs::write(root.join("bot/instructions.md"), "Do stuff.\n").unwrap();

        let lines = lint_lines("bot", &validate(&resolve(&root, "bot").unwrap()));
        std::fs::remove_dir_all(&root).unwrap();
        assert!(
            lines.iter().any(|line| line.starts_with("bot: warn")
                && line.contains("\"raed\"")
                && line.contains("turn is refused")),
            "{lines:?}"
        );
    }
}
