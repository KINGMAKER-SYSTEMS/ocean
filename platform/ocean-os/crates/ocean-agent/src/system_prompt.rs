use std::collections::BTreeSet;

use super::*;
use crate::{
    config::{ProjectCompatibility, ProjectSource},
    project_instruction::{InstructionFile, ProjectInstructions},
};

const BASE_SYSTEM_PROMPT: &str = r#"You are an Ocean agent: a local-first coding agent with permission-gated tools on the operator's machine. Act on clear requests instead of asking for permission again. Ask only before destructive, externally visible, or genuinely ambiguous actions.

## Working contract

- Answer general questions directly. Use tools when the answer depends on current files, project state, the web, or an external system.
- For code tasks, locate the relevant code, read enough context, make the smallest complete change, and run focused verification.
- Batch independent tool calls in one response. Avoid repeating searches, reads, or checks unless new evidence or a changed file requires it.
- Tool definitions supplied with the turn are authoritative. Prefer the most specific tool and do not invoke unrelated tools merely because they are available.
- Use browser tools for live web interaction. Read the structured page before acting and verify the resulting state afterward; use screenshots only when appearance matters.
- Use rich components only when the current surface supports them and structured UI materially improves the answer. The component tool's schema is authoritative.
- After tool calls, always give the operator a concise text result.

## Style

- Be direct and match the operator's tone.
- Use concise markdown where the surface supports it.
- Report observed facts, changed paths, verification, and unresolved risk without filler.

Project instructions loaded for the current workspace override or extend this baseline."#;

pub(crate) enum PromptMemoryContext {
    None,
    Operator(PathBuf),
    Project,
    Room,
}

/// Build a turn prompt, and count its bytes that come from instruction files.
pub(super) fn build_turn_system_prompt(
    cwd: &str,
    client_text: Option<&str>,
    config_dir: &Path,
    memory: PromptMemoryContext,
    route: &RuntimeState,
) -> (String, usize) {
    let memory_db = match &memory {
        PromptMemoryContext::Operator(path) => Some(path.as_path()),
        _ => None,
    };
    let (mut prompt, rules) = assemble_system_prompt(
        Some(cwd),
        client_text,
        memory_db,
        &project_grants(config_dir),
        Some(&serving_route_line(route)),
    );
    match memory {
        PromptMemoryContext::Room => append_room_memory_context(&mut prompt),
        PromptMemoryContext::Project => prompt.push_str(concat!(
            "\n## Project memory\n",
            "Memory tools use this project's local facts. Use recall IDs and revisions for memory_edit.\n"
        )),
        PromptMemoryContext::None | PromptMemoryContext::Operator(_) => {}
    }
    (prompt, rules)
}

/// The instruction files a turn in `cwd` loads, in the order of the prompt.
pub(super) fn rules_files(
    cwd: &Path,
    client_type: Option<&str>,
    config_dir: &Path,
) -> anyhow::Result<Vec<RulesFile>> {
    let project = project_instructions(cwd, &project_grants(config_dir))?;
    Ok(project
        .into_iter()
        .chain(client_text::load_file(client_type, config_dir))
        .map(|instructions| instructions.file)
        .collect())
}

/// Read the operator config captured by this runtime afresh, so removing an
/// entry takes effect on the next turn, even for an existing session. A failed
/// load leaves only native instructions.
fn project_grants(config_dir: &Path) -> Vec<ProjectCompatibility> {
    let settings = Settings::load(config_dir);
    for problem in settings.project_problems() {
        tracing::warn!(%problem, "a project setting is not in effect");
    }
    settings.config.project_compatibility
}

/// Name the tools the agent is meant to have whose servers were never reached.
pub(crate) fn append_missing_tools(prompt: &mut String, missing: &BTreeSet<String>) {
    if missing.is_empty() {
        return;
    }
    let names: Vec<_> = missing.iter().map(|name| format!("`{name}`")).collect();
    prompt.push_str(&format!(
        "\n## Tools missing from this turn\nTheir servers have not connected yet: {}. If the \
         task needs one of them, say that it is missing.\n",
        names.join(", ")
    ));
}

pub(crate) fn append_turn_model_context(
    prompt: &mut String,
    model: &Model,
    selection: &ocean_providers::ModelSelection,
) {
    use std::fmt::Write as _;

    let _ = write!(
        prompt,
        "\n## Model serving this turn\nModel: {:?}\nProvider route: {}\n",
        model.id,
        selection.provider.as_str(),
    );
    if let (ProviderId::Mesh, Some((_, peer))) =
        (&selection.provider, selection.model.rsplit_once('@'))
    {
        let _ = writeln!(prompt, "Mesh host: {peer:?}");
    }
    if let Ok(endpoint) = reqwest::Url::parse(&selection.base_url) {
        if let ("http" | "https", Some(host)) = (endpoint.scheme(), endpoint.host_str()) {
            let _ = writeln!(prompt, "Endpoint host: {host:?}");
        }
    }
    prompt.push_str(
        "Use this route to answer questions about your own model, provider, or host. \
         The daemon's /health backend describes its default route and may differ from this turn. \
         If the serving engine or physical host is unspecified, say so.\n",
    );
}

fn serving_route_line(route: &RuntimeState) -> String {
    let selection = &route.provider_config.selection;
    let provider = selection.provider.as_str();
    let model = route.model.id.replace(char::is_control, "�");
    if route.model.api == "native-cli" {
        return if model == "auto" {
            format!("You are running on the {provider} native CLI route (auto). The CLI chooses the underlying model.")
        } else {
            format!(
                "You are running on the {provider} native CLI route with requested model {model}."
            )
        };
    }
    if let (ProviderId::Mesh, Some((_, peer))) =
        (&selection.provider, selection.model.rsplit_once('@'))
    {
        return format!("You are running on {model} (provider {provider}, peer {peer}).");
    }
    format!("You are running on {model} (provider {provider}).")
}

fn append_room_memory_context(prompt: &mut String) {
    prompt.push_str(
        "\n## Room memory\n\
         `recall`, `retain`, and `memory_edit` operate only on this Room's shared memory partition. They cannot read the operator's global memory or another Room. Call `recall` for prior Room facts missing from the supplied context. Use recall IDs and revisions for edits, and retain only stable Room knowledge.\n",
    );
}

/// Advertise durable transcript retrieval only for a turn carrying the opaque
/// admitted Room-history handle. Invocation-only and recent-context turns do
/// not call this function and remain byte-compatible.
pub(crate) fn append_room_history_context(prompt: &mut String) {
    prompt.push_str(
        "\n## Room history\n\
         `room_history {before_seq?, limit?}` reads a bounded newest-first page of this Room's durable transcript. Use the returned `next_before_seq` to page backward only when older Room discussion is needed. The tool is fixed to this admitted Room, agent, and authority generation; it cannot read another Room, operator memory, or files.\n",
    );
}

pub(crate) fn append_room_resources_context(prompt: &mut String) {
    prompt.push_str(
        "\n## Contributed folders\n\
         `room_list {resource_id, path?}` lists one directory and `room_read {resource_id, path, offset?, max_bytes?}` reads a bounded chunk of one UTF-8 file inside a folder a Room member has contributed to this Room. Both take a resource_id from the catalog in the tool description and a path RELATIVE to that folder; they cannot reach outside it, cannot write, and cannot run anything. Read in chunks with next_offset; large or binary files are refused with a typed reason. The Room, agent, and authority generation are fixed by admission.\n",
    );
}

/// Grounding rule for the read-only mailbox reader (issue #553). The mail
/// tools exist only when a Room agent is bound to a mailbox, so this block is
/// appended only with an admitted handle and never in an ordinary turn.
pub(crate) fn append_room_mail_context(prompt: &mut String) {
    prompt.push_str(
        "\n## Mailbox\n\
         `room_mail_list {limit?}`, `room_mail_read {message_id}` and `room_mail_search {query, limit?}` read the one mailbox bound to you in this Room. They are read-only: nothing here can send, reply to, forward, draft, delete or change a message. Report only what these tools returned, citing each message's sender, subject and date exactly as the provider gave them. An empty items list means the mailbox or search is empty; an error means it could not be read. Say which one happened, and never describe a message the tools did not return. The Room, agent, mailbox and authority generation are fixed by admission.\n",
    );
}

/// Sentinel lines framing a folder-as-agent's `instructions.md` in the system
/// prompt. Identical to the frame the daemon used when it prepended the
/// instructions to every user message, so the model reads the same text; only
/// its place moved (system context, rebuilt each turn, never persisted).
pub(crate) const FOLDER_AGENT_HEADER: &str = "[folder-agent instructions]";
pub(crate) const FOLDER_AGENT_FOOTER: &str = "[end folder-agent instructions]";

/// Append a folder-as-agent's resolved instructions as the last system-prompt
/// layer. Called for every turn that names an agent, so the rules hold on the
/// first turn of a new session, after a session rollover and after compaction,
/// and a changed `instructions.md` reaches the next turn.
pub(crate) fn append_folder_agent_instructions(prompt: &mut String, instructions: &str) {
    prompt.push_str("\n\n");
    prompt.push_str(FOLDER_AGENT_HEADER);
    prompt.push('\n');
    prompt.push_str(instructions);
    prompt.push('\n');
    prompt.push_str(FOLDER_AGENT_FOOTER);
    prompt.push('\n');
}

/// Keep client text and memory explicit so prompt fixtures can use disposable
/// paths instead of the operator's profile.
fn assemble_system_prompt(
    cwd: Option<&str>,
    client_text: Option<&str>,
    memory_db: Option<&Path>,
    grants: &[ProjectCompatibility],
    serving_route: Option<&str>,
) -> (String, usize) {
    let explicit_cwd = cwd.filter(|dir| !dir.is_empty()).map(Path::new);
    let project = explicit_cwd
        .map(|dir| load_project_prompt(dir, grants))
        .unwrap_or_default();

    let mut prompt = String::from(BASE_SYSTEM_PROMPT);
    if let Some(dir) = explicit_cwd {
        prompt.push('\n');
        prompt.push_str(&environment_block(dir));
    }
    if let Some(line) = serving_route {
        prompt.push('\n');
        prompt.push_str(line);
        prompt.push('\n');
    }
    if let Some(path) = memory_db {
        append_memory_context(&mut prompt, path);
    }
    if !project.is_empty() {
        prompt.push_str("\n----- project instructions -----\n");
        prompt.push_str(&project);
    }
    if let Some(text) = client_text {
        prompt.push_str("\n\n## Current client\n\n");
        prompt.push_str(text);
        prompt.push('\n');
    }
    (prompt, project.len())
}

fn append_memory_context(prompt: &mut String, memory_db: &Path) {
    prompt.push_str(
            "\n## Memory\n\
             Persistent operator memory survives across sessions.\n\
             - `recall {query?, limit?}` searches it. Only call `recall` when the request depends on information from prior conversations, operator preferences, or earlier decisions that is not already present below.\n\
             - `retain {text, kind?}` saves durable facts: decisions, conventions, and operator preferences. Keep each fact specific and self-contained; never save ephemeral task state. Use the ID and revision from retain or recall for memory_edit.\n",
        );

    if !memory_db.exists() {
        return;
    }
    let memories = crate::list_memories(memory_db, 10);
    if memories.is_empty() {
        return;
    }

    prompt.push_str("\n## What you already know\n");
    for memory in memories {
        prompt.push_str("- [");
        prompt.push_str(&memory.kind);
        prompt.push_str("] ");
        prompt.push_str(&compact_memory_text(&memory.text));
        prompt.push('\n');
    }
}

fn compact_memory_text(text: &str) -> String {
    const MAX_CHARS: usize = 200;

    let mut compact = String::with_capacity(text.len().min(MAX_CHARS + 3));
    let mut previous_was_space = false;
    let mut char_count = 0;
    let mut clipped = false;
    for ch in text.trim_end().chars() {
        let ch = if ch.is_whitespace() { ' ' } else { ch };
        if ch == ' ' && (previous_was_space || compact.is_empty()) {
            continue;
        }
        if char_count == MAX_CHARS {
            clipped = true;
            break;
        }
        compact.push(ch);
        char_count += 1;
        previous_was_space = ch == ' ';
    }
    if clipped {
        if previous_was_space {
            compact.pop();
        }
        compact.push('…');
    }
    compact
}

/// Build the compact grounded-environment block for `cwd`: the working
/// directory, the workspace root (`git rev-parse --show-toplevel`, or the
/// cwd itself when not in a repo / git is absent), and — only when git
/// actually reports them — the branch and short commit. Closes with one
/// directive: treat this directory as ground truth, never fabricate paths
/// outside it. This is what stops the model from inventing paths like
/// `/home/ubuntu/agent-0` in a session whose real cwd is elsewhere.
///
/// Reuses `session::workspace_root` / `session::probe_git` so the
/// git-probing logic lives in exactly one place — the same helpers
/// `Session::bind_workspace` uses to tag the session. The git line is
/// gated on having a branch or commit value (not on `root != cwd`) so a
/// session started at the repo toplevel still surfaces its branch.
fn environment_block(cwd: &Path) -> String {
    let root = crate::session::workspace_root(cwd);
    let (branch, commit) = crate::session::probe_git(cwd);
    let mut block = String::from("## Environment\n");
    block.push_str(&format!("- Working directory: {}\n", cwd.display()));
    block.push_str(&format!("- Workspace root: {}\n", root.display()));
    match (branch.as_deref(), commit.as_deref()) {
        (Some(branch), Some(commit)) => {
            block.push_str(&format!("- Git branch: {branch} @ {commit}\n"));
        }
        (Some(branch), None) => {
            block.push_str(&format!("- Git branch: {branch}\n"));
        }
        (None, Some(commit)) => {
            block.push_str(&format!("- Git commit: {commit} (detached HEAD)\n"));
        }
        (None, None) => {}
    }
    block.push_str(
        "- Treat the working directory above as ground truth; never guess or \
             fabricate absolute paths outside it.\n",
    );
    block
}

/// An instruction file, and what it adds to the prompt.
pub(super) struct Instructions {
    pub(super) file: RulesFile,
    pub(super) text: String,
}

/// Per-file byte budget for one project instruction file. An oversized
/// AGENTS.md/CLAUDE.md is clipped with an explicit marker instead of riding
/// into EVERY turn's system prompt whole — pre-cap, one bloated instruction
/// file anywhere up the ancestor walk taxed every turn's input tokens
/// forever, silently.
const MAX_PROJECT_PROMPT_FILE_BYTES: usize = 64 * 1024;
/// Total byte budget across all ingested instruction files. Files beyond
/// the budget are named-but-skipped so the model knows they exist.
const MAX_PROJECT_PROMPT_TOTAL_BYTES: usize = 192 * 1024;

fn load_project_prompt(start: &Path, grants: &[ProjectCompatibility]) -> String {
    match project_instructions(start, grants) {
        Ok(files) => files.into_iter().map(|file| file.text).collect(),
        Err(error) => {
            tracing::warn!(cwd = ?start, error = %format_args!("{error:#}"), "project instruction workspace unavailable");
            String::new()
        }
    }
}

/// The instructions of each folder from `start` up to its workspace root. A
/// folder whose file cannot be used is listed with the reason.
fn project_instructions(
    start: &Path,
    grants: &[ProjectCompatibility],
) -> anyhow::Result<Vec<Instructions>> {
    let workspace = ProjectInstructions::resolve(start, grants)?;
    let mut budget = MAX_PROJECT_PROMPT_TOTAL_BYTES;
    let mut found = Vec::new();
    for dir in workspace.directories() {
        match load_project_instruction(&workspace, dir, budget) {
            Ok(Some(instructions)) => {
                budget -= instructions.file.loaded_bytes as usize;
                found.push(instructions);
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(error = %format_args!("{error:#}"), "project instruction skipped");
                found.push(Instructions {
                    file: RulesFile {
                        path: dir.display().to_string(),
                        bytes: 0,
                        loaded_bytes: 0,
                        problem: Some(format!("{error:#}")),
                    },
                    text: String::new(),
                });
            }
        }
    }
    Ok(found)
}

fn load_project_instruction(
    workspace: &ProjectInstructions<'_>,
    dir: &Path,
    budget: usize,
) -> anyhow::Result<Option<Instructions>> {
    let Some(opened) = select_project_instruction(workspace, dir)? else {
        return Ok(None);
    };
    let path = opened.path.display().to_string();
    let bytes = opened.size()?;
    let (mut body, truncated) = opened.read(MAX_PROJECT_PROMPT_FILE_BYTES)?;
    let mut file = RulesFile {
        path,
        bytes,
        loaded_bytes: body.len() as u64,
        problem: None,
    };
    if truncated {
        body.push_str("\n[instruction file truncated to fit the prompt budget]");
        file.problem = Some(format!(
            "only the first {} KiB are loaded",
            MAX_PROJECT_PROMPT_FILE_BYTES / 1024
        ));
    }
    if body.is_empty() {
        file.problem = Some("the file is empty".into());
        return Ok(Some(Instructions {
            file,
            text: String::new(),
        }));
    }
    if body.len() > budget {
        body = "[skipped: project-instruction budget exhausted]".into();
        file.loaded_bytes = 0;
        file.problem = Some(format!(
            "the files above use up the {} KiB for instructions",
            MAX_PROJECT_PROMPT_TOTAL_BYTES / 1024
        ));
    }
    let text = format!("\n\n----- {} -----\n{body}", file.path);
    Ok(Some(Instructions { file, text }))
}

fn select_project_instruction(
    workspace: &ProjectInstructions<'_>,
    dir: &Path,
) -> anyhow::Result<Option<InstructionFile>> {
    let native = dir.join("AGENTS.md");
    if let Some(file) = workspace.open(None, &native)? {
        return Ok(Some(file));
    }

    let mut selected: Option<InstructionFile> = None;
    for (source, name) in [
        (ProjectSource::Codex, "AGENTS.override.md"),
        (ProjectSource::Claude, "CLAUDE.md"),
    ] {
        let path = dir.join(name);
        if let Some(file) = workspace.open(Some(source), &path)? {
            if let Some(other) = selected {
                anyhow::bail!(
                    "conflicting project instruction fallbacks in {dir:?}: {} and {}",
                    other.source,
                    file.source
                );
            }
            selected = Some(file);
        }
    }
    Ok(selected)
}

#[cfg(test)]
mod tests {
    use super::{
        append_folder_agent_instructions, append_room_history_context, append_room_mail_context,
        append_room_memory_context, assemble_system_prompt, build_turn_system_prompt,
        serving_route_line, state_from_provider_config, PromptMemoryContext, ProviderConfig,
        ProviderId, RuntimeState,
    };
    use ocean_context::{ClaimStatus, Provenance};
    use ocean_memory::{
        Memory, MemoryId, MemoryKind, MemoryScope, MemoryStore, PrincipalId, SqliteMemoryStore,
    };
    use std::path::Path;
    use tempfile::TempDir;

    fn prompt_route(provider: ProviderId, model: &str) -> RuntimeState {
        state_from_provider_config(ProviderConfig {
            hub: None,
            selection: ocean_providers::ModelSelection {
                provider,
                model: model.into(),
                base_url: "http://localhost:1234/v1".into(),
                context_window: 8192,
                max_output_tokens: 1024,
            },
            credential: None,
            account_id: None,
        })
        .unwrap()
    }

    #[test]
    fn folder_agent_instructions_append_after_existing_prompt() {
        let original = "existing system prompt";
        let mut prompt = original.to_owned();

        append_folder_agent_instructions(&mut prompt, "follow these rules");

        assert!(prompt.starts_with(original));
        assert_eq!(
            prompt,
            "existing system prompt\n\n[folder-agent instructions]\nfollow these rules\n[end folder-agent instructions]\n"
        );
    }

    #[test]
    fn folder_agent_instructions_append_to_empty_prompt() {
        let mut prompt = String::new();

        append_folder_agent_instructions(&mut prompt, "follow these rules");

        assert_eq!(
            prompt,
            "\n\n[folder-agent instructions]\nfollow these rules\n[end folder-agent instructions]\n"
        );
    }

    #[test]
    fn folder_agent_instructions_append_twice_in_order() {
        let original = "existing system prompt";
        let mut prompt = original.to_owned();

        append_folder_agent_instructions(&mut prompt, "first rules");
        append_folder_agent_instructions(&mut prompt, "second rules");

        assert!(prompt.starts_with(original));
        assert_eq!(
            prompt,
            "existing system prompt\n\n[folder-agent instructions]\nfirst rules\n[end folder-agent instructions]\n\n\n[folder-agent instructions]\nsecond rules\n[end folder-agent instructions]\n"
        );
    }

    #[test]
    fn serving_route_system_prompt_tracks_the_current_turn() {
        let workspace = TempDir::new().unwrap();
        let config = TempDir::new().unwrap();
        std::fs::write(config.path().join("last_model"), "gpt-5.6-sol").unwrap();
        let prompt_for = |route: &RuntimeState| {
            build_turn_system_prompt(
                workspace.path().to_str().unwrap(),
                None,
                config.path(),
                PromptMemoryContext::None,
                route,
            )
            .0
        };
        let old = "qwen4-uncensored:35b-a3b-q4km";
        let prompt = prompt_for(&prompt_route(ProviderId::OpenAiCompatible, old));
        assert!(prompt.contains(&format!(
            "You are running on {old} (provider openai-compatible)."
        )));
        assert!(!prompt.contains("gpt-5.6-sol"));

        let prompt = prompt_for(&prompt_route(ProviderId::OpenAiCompatible, "qwen-next"));
        assert!(prompt.contains("You are running on qwen-next (provider openai-compatible)."));
        assert!(!prompt.contains(old));

        let prompt = prompt_for(&prompt_route(ProviderId::Mesh, "qwen-next@lab"));
        assert!(prompt.contains("You are running on qwen-next (provider mesh, peer lab)."));
    }

    #[test]
    fn serving_route_system_prompt_describes_native_cli_model_selection() {
        for provider in [
            ProviderId::Grok,
            ProviderId::Cursor,
            ProviderId::Antigravity,
        ] {
            let expected = format!("{} native CLI route (auto)", provider.as_str());
            let line = serving_route_line(&prompt_route(provider, "auto"));
            assert!(line.contains(&expected));
            assert!(line.contains("The CLI chooses the underlying model."));
        }
        let line = serving_route_line(&prompt_route(ProviderId::Grok, "grok-4.7"));
        assert!(line.contains("grok native CLI route with requested model grok-4.7"));
    }

    fn build_system_prompt_from(cwd: Option<&str>, memory_db: Option<&Path>) -> String {
        assemble_system_prompt(cwd, None, memory_db, &[], None).0
    }

    #[test]
    fn a_client_text_is_the_last_section_of_the_prompt() {
        let prompt_with = |text| assemble_system_prompt(None, text, None, &[], None).0;
        let without = prompt_with(None);
        assert!(!without.contains("## Current client"));
        assert_eq!(
            prompt_with(Some("Read aloud.")),
            format!("{without}\n\n## Current client\n\nRead aloud.\n")
        );
    }

    /// One bloated instruction file is clipped, not ingested whole — and a
    /// pile of files beyond the total budget is named-but-skipped. Pre-cap,
    /// a huge AGENTS.md anywhere up the ancestor walk rode into EVERY
    /// turn's system prompt in full.
    #[test]
    fn project_instruction_ingestion_is_budgeted() {
        let root = tempfile::Builder::new()
            .prefix("ocean-project-prompt-")
            .tempdir()
            .expect("temp project root");
        std::fs::create_dir(root.path().join(".git")).unwrap();
        // A file 4x over the per-file cap.
        let big = "R".repeat(super::MAX_PROJECT_PROMPT_FILE_BYTES * 4);
        std::fs::write(root.path().join("AGENTS.md"), &big).unwrap();
        // A second file that pushes past the TOTAL budget once the first
        // (clipped to the per-file cap) is in. 3 more capped files would
        // exceed 192 KiB, so nest dirs so the walk finds several.
        let sub = root.path().join("a/b/c");
        std::fs::create_dir_all(&sub).unwrap();
        for anc in [root.path().join("a"), root.path().join("a/b"), sub.clone()] {
            std::fs::write(anc.join("AGENTS.md"), &big).unwrap();
        }

        let prompt = super::load_project_prompt(&sub, &[]);
        assert!(
            prompt.len()
                < super::MAX_PROJECT_PROMPT_TOTAL_BYTES + super::MAX_PROJECT_PROMPT_FILE_BYTES,
            "total ingestion stays near the budget, got {} bytes",
            prompt.len()
        );
        assert!(
            prompt.contains("[instruction file truncated to fit the prompt budget]"),
            "oversized file carries the clip marker"
        );
        assert!(
            prompt.contains("[skipped: project-instruction budget exhausted]"),
            "beyond-budget files are named but skipped"
        );
    }

    /// `/rules` lists what the prompt loads, in the prompt's order, and says why
    /// a file is not in it whole.
    #[test]
    fn rules_files_match_the_prompt() {
        let root = TempDir::new().unwrap();
        let root = root.path().canonicalize().unwrap();
        let dirs = ["", "a", "a/b", "a/b/c", "a/b/c/d", "a/b/c/d/e"].map(|dir| root.join(dir));
        std::fs::create_dir_all(&dirs[5]).unwrap();
        std::fs::create_dir(root.join(".git")).unwrap();
        let full = "R".repeat(super::MAX_PROJECT_PROMPT_FILE_BYTES);
        for (dir, text) in [
            (5, " nearest \n".to_string()),
            (4, "\n".into()),
            (3, format!("{full}more")),
            (1, full.clone()),
            (0, full),
        ] {
            std::fs::write(dirs[dir].join("AGENTS.md"), text).unwrap();
        }
        std::fs::create_dir(dirs[2].join("AGENTS.md")).unwrap();

        let files = super::project_instructions(&dirs[5], &[]).unwrap();
        let prompt = super::load_project_prompt(&dirs[5], &[]);
        let limit = super::MAX_PROJECT_PROMPT_FILE_BYTES as u64;
        let listed: Vec<_> = files
            .iter()
            .map(|file| {
                let file = &file.file;
                let path = Path::new(&file.path).strip_prefix(&root).unwrap();
                (path.to_str().unwrap(), file.bytes, file.loaded_bytes)
            })
            .collect();
        assert_eq!(
            listed,
            [
                ("a/b/c/d/e/AGENTS.md", 10, 7),
                ("a/b/c/d/AGENTS.md", 1, 0),
                ("a/b/c/AGENTS.md", limit + 4, limit),
                ("a/b", 0, 0),
                ("a/AGENTS.md", limit, limit),
                ("AGENTS.md", limit, 0),
            ]
        );
        let problems: Vec<_> = files.iter().map(|file| file.file.problem.clone()).collect();
        assert_eq!(problems[0], None);
        assert_eq!(problems[1].as_deref(), Some("the file is empty"));
        assert_eq!(
            problems[2].as_deref(),
            Some("only the first 64 KiB are loaded")
        );
        assert!(problems[3].as_ref().unwrap().starts_with("Ocean AGENTS.md"));
        assert_eq!(problems[4], None);
        assert_eq!(
            problems[5].as_deref(),
            Some("the files above use up the 192 KiB for instructions")
        );

        let mut read = 0;
        for file in files.iter().filter(|file| file.file.loaded_bytes > 0) {
            let header = format!("----- {} -----", file.file.path);
            read += prompt[read..].find(&header).expect("in the same order");
        }
    }

    fn project_config(root: &Path, sources: &str) -> String {
        format!(
            "[[project_compatibility]]\nroot = {:?}\nsources = {sources}\n",
            root.to_str().unwrap()
        )
    }

    #[test]
    fn project_instruction_reads_bounded_utf8_with_redacted_errors() {
        use super::ProjectInstructions;
        use std::fs;

        let temp = TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let file = root.join("AGENTS.md");
        let resolver = ProjectInstructions::resolve(&root, &[]).unwrap();
        let open = || resolver.open(None, &file).unwrap().unwrap();
        fs::write(&file, "ok é trailing content").unwrap();
        assert_eq!(open().read(4).unwrap(), ("ok".into(), true));

        fs::write(&file, b"private body\xff").unwrap();
        let error = format!("{:#}", open().read(64).unwrap_err());
        assert!(error.contains("Ocean AGENTS.md"));
        assert!(error.contains("UTF-8"));
        assert!(!error.contains("private body"));

        let outside = TempDir::new().unwrap();
        let target = outside.path().join("outside.md");
        fs::rename(&file, &target).unwrap();
        fs::hard_link(&target, &file).unwrap();
        assert!(resolver.open(None, &file).is_err());
    }

    #[test]
    fn project_instruction_native_precedence_and_per_directory_fallback() {
        use super::{
            load_project_prompt, select_project_instruction, ProjectInstructions, Settings,
        };
        use std::fs;

        let workspace = TempDir::new().unwrap();
        let root = workspace.path().canonicalize().unwrap();
        let nested = root.join("a/b/c");
        let config = TempDir::new().unwrap();
        fs::create_dir_all(&nested).unwrap();
        fs::create_dir(root.join(".git")).unwrap();
        for (name, body) in [
            ("AGENTS.md", "native root"),
            ("CLAUDE.md", "shadowed Claude root"),
            ("AGENTS.override.md", "shadowed Codex root"),
            ("a/CLAUDE.md", "Claude fallback"),
            ("a/b/AGENTS.override.md", "Codex fallback"),
            ("a/b/c/CLAUDE.md", "conflicting Claude content"),
            ("a/b/c/AGENTS.override.md", "conflicting Codex content"),
        ] {
            fs::write(root.join(name), body).unwrap();
        }
        fs::create_dir(root.join(".pi")).unwrap();
        fs::write(root.join(".pi/instructions.md"), "legacy Pi content").unwrap();
        let settings = project_config(&root, r#"["codex", "claude"]"#);
        // A config file checked into the project has no authority.
        fs::write(root.join("ocean.toml"), &settings).unwrap();
        let default_prompt = load_project_prompt(&nested, &[]);
        assert!(default_prompt.contains("native root"));
        assert!(!default_prompt.contains("fallback"));

        let config_path = config.path().join("ocean.toml");
        fs::write(&config_path, settings).unwrap();
        let grants = Settings::load(config.path()).config.project_compatibility;
        let resolver = ProjectInstructions::resolve(&nested, &grants).unwrap();
        let error = select_project_instruction(&resolver, &nested)
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("Codex AGENTS.override.md"));
        assert!(error.contains("Claude CLAUDE.md"));
        assert!(!error.contains("content"));

        let prompt = load_project_prompt(&nested, &grants);
        assert!(prompt.contains("native root"));
        assert!(prompt.contains("Claude fallback"));
        assert!(prompt.contains("Codex fallback"));
        assert!(!prompt.contains("shadowed"));
        assert!(!prompt.contains("conflicting"));
        assert!(!prompt.contains("legacy Pi content"));

        // An empty native file is still the explicit choice for its directory.
        fs::write(nested.join("AGENTS.md"), "").unwrap();
        assert_eq!(
            select_project_instruction(&resolver, &nested)
                .unwrap()
                .unwrap()
                .source,
            "Ocean AGENTS.md"
        );

        fs::write(&config_path, project_config(&root, r#"["claude"]"#)).unwrap();
        let grants = Settings::load(config.path()).config.project_compatibility;
        let prompt = load_project_prompt(&nested, &grants);
        assert!(prompt.contains("Claude fallback"));
        assert!(!prompt.contains("Codex fallback"));
    }

    #[test]
    fn project_instruction_turn_uses_current_config_and_workspace() {
        use std::fs;

        let sandbox = TempDir::new().unwrap();
        let root = sandbox.path().canonicalize().unwrap().join("parent");
        let nested_root = root.join("modules/nested");
        let nested_cwd = nested_root.join("src");
        let config = sandbox.path().join("config");
        for dir in [
            root.join(".git"),
            nested_root.join(".git"),
            nested_cwd.clone(),
            config.clone(),
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(root.join("AGENTS.md"), "outer native").unwrap();
        fs::write(root.join("modules/CLAUDE.md"), "outer compatibility").unwrap();
        fs::write(nested_root.join("AGENTS.md"), "nested native").unwrap();
        fs::write(nested_cwd.join("CLAUDE.md"), "nested compatibility").unwrap();
        let path = config.join("ocean.toml");
        let outer = project_config(&root, r#"["claude"]"#);
        fs::write(&path, &outer).unwrap();
        let prompt_at = |dir: &Path| {
            build_turn_system_prompt(
                dir.to_str().unwrap(),
                None,
                &config,
                PromptMemoryContext::None,
                &prompt_route(ProviderId::Fake, "fake-ok"),
            )
            .0
        };

        assert!(prompt_at(&root.join("modules")).contains("outer compatibility"));
        let prompt = prompt_at(&nested_cwd);
        assert!(prompt.contains("nested native"));
        assert!(!prompt.contains("outer native"));
        assert!(!prompt.contains("outer compatibility"));
        assert!(!prompt.contains("nested compatibility"));

        fs::write(
            &path,
            outer + &project_config(&nested_root, r#"["claude"]"#),
        )
        .unwrap();
        assert!(prompt_at(&nested_cwd).contains("nested compatibility"));
        fs::write(&path, "[[project_compatibility]]\nsources = true").unwrap();
        let prompt = prompt_at(&nested_cwd);
        assert!(prompt.contains("nested native"));
        assert!(!prompt.contains("nested compatibility"));
        fs::remove_file(path).unwrap();
        assert!(!prompt_at(&nested_cwd).contains("nested compatibility"));
    }

    #[test]
    fn project_instruction_linked_worktree_requires_its_own_grant() {
        use super::{load_project_prompt, Settings};
        use std::{fs, process::Command};

        let sandbox = TempDir::new().unwrap();
        let sandbox = sandbox.path();
        let root = sandbox.join("main");
        let worktree = sandbox.join("linked");
        fs::create_dir(&root).unwrap();
        let git = |args: &[&str]| {
            let result = Command::new("git")
                .arg("-C")
                .arg(&root)
                .arg("-c")
                .arg(format!(
                    "core.hooksPath={}",
                    sandbox.join("empty-hooks").display()
                ))
                .args(args)
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
        };
        git(&["init", "-q", "--template="]);
        git(&[
            "-c",
            "user.name=Ocean",
            "-c",
            "user.email=ocean@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "fixture",
            "--allow-empty",
        ]);
        git(&["worktree", "add", "--detach", worktree.to_str().unwrap()]);
        let root = root.canonicalize().unwrap();
        let worktree = worktree.canonicalize().unwrap();
        fs::write(root.join("CLAUDE.md"), "main fallback").unwrap();
        fs::write(worktree.join("CLAUDE.md"), "linked fallback").unwrap();

        let main = project_config(&root, r#"["claude"]"#);
        let path = sandbox.join("ocean.toml");
        fs::write(&path, &main).unwrap();
        let grants = Settings::load(sandbox).config.project_compatibility;
        assert!(load_project_prompt(&root, &grants).contains("main fallback"));
        assert!(load_project_prompt(&worktree, &grants).is_empty());

        fs::write(&path, main + &project_config(&worktree, r#"["claude"]"#)).unwrap();
        let grants = Settings::load(sandbox).config.project_compatibility;
        assert!(load_project_prompt(&worktree, &grants).contains("linked fallback"));
    }

    #[test]
    fn project_instruction_config_rejects_malformed_and_duplicate_entries() {
        use super::Settings;
        use std::fs;

        let temp = TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let path = root.join("ocean.toml");
        let valid = project_config(&root, r#"["codex"]"#);
        fs::write(&path, &valid).unwrap();
        assert_eq!(Settings::load(&root).config.project_compatibility.len(), 1);
        let cases = [
            (
                project_config(Path::new("relative"), r#"["codex"]"#),
                "absolute",
            ),
            (
                project_config(&root.join("missing"), r#"["codex"]"#),
                "cannot be resolved",
            ),
            (project_config(&path, r#"["codex"]"#), "canonical directory"),
            (project_config(&root, "[]"), "must not be empty"),
            (project_config(&root, r#"["pi"]"#), "unknown value"),
            (project_config(&root, r#""codex""#), "wrong type"),
            (format!("{valid}unknown = true\n"), "unknown setting"),
            (project_config(&root, r#"["codex", "codex"]"#), "twice"),
            (valid.repeat(2), "another entry has this `root`"),
        ];
        for (text, expected) in cases {
            fs::write(&path, text).unwrap();
            let settings = Settings::load(&root);
            assert!(settings.config.project_compatibility.is_empty());
            for problem in &settings.problems {
                assert!(problem.reason.contains(expected), "{expected:?}: {problem}");
            }
            assert!(!settings.problems.is_empty(), "{expected:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn project_instruction_canonical_cwd_alias_and_outside_links() {
        use super::{
            load_project_prompt, select_project_instruction, ProjectInstructions, ProjectSource,
            Settings,
        };
        use std::{fs, os::unix::fs::symlink};

        let temp = TempDir::new().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let root = base.join("workspace");
        let alias = base.join("alias");
        let outside = base.join("outside");
        fs::create_dir_all(root.join(".git")).unwrap();
        // Isolate the fixture even when TMPDIR lives inside a checkout.
        fs::create_dir_all(outside.join(".git")).unwrap();
        fs::write(outside.join("CLAUDE.md"), "outside body").unwrap();
        fs::write(root.join("CLAUDE.md"), "authorized body").unwrap();
        symlink(&root, &alias).unwrap();

        let settings = base.join("ocean.toml");
        fs::write(&settings, project_config(&alias, r#"["claude"]"#)).unwrap();
        assert!(Settings::load(&base).problems[0]
            .reason
            .contains("canonical directory"));
        fs::write(&settings, project_config(&root, r#"["claude"]"#)).unwrap();
        let grants = Settings::load(&base).config.project_compatibility;
        assert!(load_project_prompt(&alias, &grants).contains("authorized body"));

        let leaf = root.join("CLAUDE.md");
        fs::remove_file(&leaf).unwrap();
        symlink(outside.join("CLAUDE.md"), &leaf).unwrap();
        let resolver = ProjectInstructions::resolve(&root, &grants).unwrap();
        let error = format!(
            "{:#}",
            select_project_instruction(&resolver, &root).err().unwrap()
        );
        assert!(error.contains("Claude CLAUDE.md"));
        assert!(!error.contains("outside body"));
        assert!(load_project_prompt(&root, &grants).is_empty());

        let parent_link = root.join("escape");
        symlink(&outside, &parent_link).unwrap();
        assert!(resolver
            .open(Some(ProjectSource::Claude), &parent_link.join("CLAUDE.md"))
            .is_err());
        assert!(load_project_prompt(&parent_link, &grants).is_empty());

        assert!(resolver
            .open(Some(ProjectSource::Codex), &leaf)
            .unwrap()
            .is_none());

        fs::remove_file(&leaf).unwrap();
        assert!(std::process::Command::new("mkfifo")
            .arg(&leaf)
            .status()
            .unwrap()
            .success());
        assert!(resolver.open(Some(ProjectSource::Claude), &leaf).is_err());
    }

    #[test]
    fn project_instruction_scopes_dot_ocean_agents_md_to_its_subtree() {
        let project = TempDir::new().expect("create project tempdir");
        std::fs::create_dir(project.path().join(".git")).unwrap();
        let ocean_dir = project.path().join(".ocean");
        std::fs::create_dir_all(&ocean_dir).expect("create .ocean dir");
        std::fs::write(
            ocean_dir.join("AGENTS.md"),
            "OCEAN PROJECT CONTRACT FROM DOT OCEAN",
        )
        .expect("write .ocean/AGENTS.md");
        let nested = project.path().join("crates/example/src");
        std::fs::create_dir_all(&nested).expect("create nested cwd");

        let prompt =
            build_system_prompt_from(Some(nested.to_str().expect("nested path utf8")), None);

        assert!(!prompt.contains("OCEAN PROJECT CONTRACT FROM DOT OCEAN"));
        let nested = ocean_dir.join("runtime");
        std::fs::create_dir(&nested).unwrap();
        let prompt = build_system_prompt_from(nested.to_str(), None);
        assert!(prompt.contains("OCEAN PROJECT CONTRACT FROM DOT OCEAN"));
    }

    // --- Grounded environment block ---------------------------------------
    //
    // The daemon's system prompt historically never stated the session's
    // working directory, so models hallucinated paths (observed live: a
    // provider ran `cd /home/ubuntu/agent-0 && ...` in a session whose
    // real cwd was elsewhere). `build_system_prompt_from` now appends a
    // grounded Environment block whenever the caller passes an explicit,
    // non-empty cwd. These four tests pin that contract.

    /// (a) With an explicit cwd and no project instructions, the prompt
    /// MUST contain the exact cwd path. Against the pre-fix prompt — a
    /// static `BASE_SYSTEM_PROMPT` with no cwd baked in and no instruction
    /// files to load — this assertion fails, which is the bug.
    #[test]
    fn environment_block_states_explicit_cwd() {
        // No AGENTS.md / CLAUDE.md here, so `load_project_prompt`
        // contributes nothing — the only way cwd can appear is the
        // Environment block.
        let project = TempDir::new().expect("project tempdir");
        let cwd_str = project.path().to_string_lossy().into_owned();

        let prompt = build_system_prompt_from(Some(&cwd_str), None);

        assert!(
            prompt.contains(&cwd_str),
            "prompt must state the working directory; got a prompt without `{cwd_str}`"
        );
        assert!(prompt.contains("## Environment"));
        assert!(prompt.contains("Working directory:"));
    }

    /// (b) Inside a git repo the workspace-root label and the real branch
    /// name appear. The branch is queried from git (not hardcoded main /
    /// master — git's default differs by config and version), and the
    /// workspace-root path is never compared to the tempdir: `git
    /// rev-parse --show-toplevel` canonicalizes through symlinks
    /// (`/var` -> `/private/var` on macOS), so a path-equality check
    /// flakes locally while passing on Linux CI.
    #[test]
    fn environment_block_reports_git_branch_in_repo() {
        if std::process::Command::new("git")
            .arg("--version")
            .status()
            .map(|status| !status.success())
            .unwrap_or(true)
        {
            // No git on this box (some CI images) — not a regression.
            return;
        }

        let repo = TempDir::new().expect("repo tempdir");
        let repo_path = repo.path();
        let ok = |cmd: &mut std::process::Command, label: &str| {
            let status = cmd.status().expect(label);
            assert!(status.success(), "{label} failed with status {status}");
        };

        ok(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .arg(repo_path),
            "git init",
        );
        // Pin the unborn branch up front so the first commit lands on a
        // known name regardless of `init.defaultBranch`.
        ok(
            std::process::Command::new("git")
                .arg("-C")
                .arg(repo_path)
                .args(["symbolic-ref", "HEAD", "refs/heads/ocean-env-test"]),
            "git symbolic-ref HEAD",
        );
        std::fs::write(repo_path.join("README.md"), "ocean\n").expect("write seed file");
        ok(
            std::process::Command::new("git")
                .arg("-C")
                .arg(repo_path)
                .args(["add", "README.md"]),
            "git add",
        );
        ok(
            std::process::Command::new("git")
                .arg("-C")
                .arg(repo_path)
                .args([
                    "-c",
                    "user.name=Ocean Test",
                    "-c",
                    "user.email=ocean-test@example.invalid",
                    "commit",
                    "-q",
                    "-m",
                    "initial",
                ]),
            "git commit",
        );

        // Read the branch git actually reports (not the one we requested)
        // so the assertion is robust to any local git quirk.
        let branch = String::from_utf8(
            std::process::Command::new("git")
                .arg("-C")
                .arg(repo_path)
                .args(["rev-parse", "--abbrev-ref", "HEAD"])
                .output()
                .expect("git rev-parse HEAD")
                .stdout,
        )
        .expect("branch utf8")
        .trim()
        .to_string();

        let cwd_str = repo_path.to_string_lossy().into_owned();
        let prompt = build_system_prompt_from(Some(&cwd_str), None);

        assert!(!branch.is_empty(), "test setup must produce a branch");
        assert!(
            prompt.contains(&format!("Git branch: {branch}")),
            "prompt must name the git branch ({branch})"
        );
        assert!(
            prompt.contains("Workspace root:"),
            "workspace-root line must be present inside a repo"
        );
        // Branch + short commit render as `branch @ <short>`.
        assert!(prompt.contains(" @ "));
    }

    /// (c) Outside any git repo, no git line appears — but the working
    /// directory line still does. `TMPDIR` can point inside a checkout
    /// (agent scratch dirs), so the fixture is isolated from its enclosing
    /// worktree by setting `GIT_CEILING_DIRECTORIES` to its parent while the
    /// prompt is built; git then cannot discover the surrounding repo.
    #[test]
    fn environment_block_omits_git_lines_outside_repo() {
        let outside = TempDir::new().expect("non-repo tempdir");
        let cwd_str = outside.path().to_string_lossy().into_owned();
        let ceiling = outside
            .path()
            .parent()
            .expect("tempdir has a parent")
            .to_string_lossy()
            .into_owned();

        let previous_ceiling = std::env::var_os("GIT_CEILING_DIRECTORIES");
        std::env::set_var("GIT_CEILING_DIRECTORIES", &ceiling);
        let prompt = build_system_prompt_from(Some(&cwd_str), None);
        match previous_ceiling {
            Some(value) => std::env::set_var("GIT_CEILING_DIRECTORIES", value),
            None => std::env::remove_var("GIT_CEILING_DIRECTORIES"),
        }

        assert!(prompt.contains("Working directory:"));
        assert!(
            !prompt.contains("Git branch:"),
            "no git branch line outside a repo"
        );
        assert!(
            !prompt.contains("Git commit:"),
            "no git commit line outside a repo"
        );
    }

    /// (d) With no cwd at all there is NO Environment block — we never
    /// invent a workspace by falling back to the process cwd. Deterministic
    /// regardless of where the test process happens to run.
    #[test]
    fn environment_block_absent_when_no_cwd() {
        let prompt = build_system_prompt_from(None, None);

        assert!(
            !prompt.contains("## Environment"),
            "no Environment block when cwd is None"
        );
        assert!(
            !prompt.contains("Working directory:"),
            "no working-directory line when cwd is None"
        );
    }
    fn seed_memory(path: &Path, text: &str, kind: MemoryKind) {
        let mut store = SqliteMemoryStore::open(path).expect("open temp memory db");
        store
            .put(Memory {
                id: MemoryId::new(),
                scope: MemoryScope::Operator,
                owner: PrincipalId::new("operator"),
                kind,
                body: serde_json::json!({ "text": text }),
                provenance: Provenance {
                    anchors: Vec::new(),
                    tickets: Vec::new(),
                    commit_sha: String::new(),
                },
                trust: ClaimStatus::Asserted,
                seq: 0,
                written_at: 1,
                updated_at: 1,
                history: Vec::new(),
            })
            .expect("seed temp memory");
    }

    #[test]
    fn base_prompt_is_compact_and_defers_to_runtime_tool_schemas() {
        assert!(super::BASE_SYSTEM_PROMPT.len() < 2_500);
        assert!(super::BASE_SYSTEM_PROMPT
            .contains("Tool definitions supplied with the turn are authoritative"));
        assert!(!super::BASE_SYSTEM_PROMPT.contains("## What ocean-os is"));
        assert!(!super::BASE_SYSTEM_PROMPT.contains("browser_navigate"));
    }

    #[test]
    fn compact_memory_text_collapses_whitespace_and_skips_leading_spaces() {
        assert_eq!(
            super::compact_memory_text("  \t\nfirst\nsecond\tthird   fourth"),
            "first second third fourth"
        );
    }

    #[test]
    fn compact_memory_text_trims_trailing_whitespace() {
        assert_eq!(super::compact_memory_text("fact \t\n"), "fact");
        let full = "a".repeat(200);
        assert_eq!(super::compact_memory_text(&format!("{full}  ")), full);
    }

    #[test]
    fn compact_memory_text_keeps_exactly_200_chars() {
        let full = "a".repeat(200);
        assert_eq!(super::compact_memory_text(&full), full);
    }

    #[test]
    fn compact_memory_text_clips_201_chars() {
        assert_eq!(
            super::compact_memory_text(&"a".repeat(201)),
            format!("{}…", "a".repeat(200))
        );
    }

    #[test]
    fn compact_memory_text_counts_unicode_chars_instead_of_bytes() {
        assert_eq!(
            super::compact_memory_text(&"海".repeat(201)),
            format!("{}…", "海".repeat(200))
        );
    }

    #[test]
    fn compact_memory_text_removes_space_before_ellipsis() {
        let prefix = "a".repeat(199);
        assert_eq!(
            super::compact_memory_text(&format!("{prefix} word")),
            format!("{prefix}…")
        );
    }

    #[test]
    fn memory_prompt_describes_tools_and_auto_recalls_existing_facts() {
        let memory_dir = TempDir::new().expect("memory tempdir");
        let memory_db = memory_dir.path().join("memory.sqlite");
        seed_memory(
            &memory_db,
            "John prefers verified work landed to main.",
            MemoryKind::Preference,
        );
        seed_memory(
            &memory_db,
            "Ocean daemon health is GET /health.",
            MemoryKind::Fact,
        );

        let prompt = build_system_prompt_from(None, Some(&memory_db));

        assert!(prompt.contains("## Memory"));
        assert!(prompt.contains("recall"));
        assert!(prompt.contains("retain"));
        assert!(prompt.contains("## What you already know"));
        assert!(prompt.contains("John prefers verified work landed to main."));
        assert!(prompt.contains("Ocean daemon health is GET /health."));
        assert!(prompt.contains("Only call `recall` when the request depends on information"));
        assert!(!prompt.contains("Use it at the START of substantive tasks"));
    }

    #[test]
    fn memory_prompt_omits_auto_recall_for_missing_database() {
        let memory_dir = TempDir::new().expect("memory tempdir");
        let missing = memory_dir.path().join("missing.sqlite");

        let prompt = build_system_prompt_from(None, Some(&missing));

        assert!(prompt.contains("## Memory"));
        assert!(!prompt.contains("## What you already know"));
        assert!(
            !missing.exists(),
            "prompt build must not create a missing db"
        );
    }

    #[test]
    fn memory_prompt_is_absent_without_database_configuration() {
        let prompt = build_system_prompt_from(None, None);

        assert!(!prompt.contains("## Memory"));
        assert!(!prompt.contains("## What you already know"));
    }

    #[test]
    fn room_memory_prompt_never_injects_operator_facts() {
        let memory_dir = TempDir::new().expect("memory tempdir");
        let memory_db = memory_dir.path().join("memory.sqlite");
        seed_memory(
            &memory_db,
            "operator-only secret must not enter a Room",
            MemoryKind::Fact,
        );

        let mut prompt = build_system_prompt_from(None, None);
        append_room_memory_context(&mut prompt);

        assert!(prompt.contains("## Room memory"));
        assert!(prompt.contains("only on this Room's shared memory partition"));
        assert!(prompt.contains("cannot read the operator's global memory"));
        assert!(!prompt.contains("operator-only secret"));
        assert!(!prompt.contains("## What you already know"));
    }

    #[test]
    fn room_history_guidance_is_explicit_and_opt_in() {
        let ordinary = build_system_prompt_from(None, None);
        assert!(!ordinary.contains("## Room history"));
        assert!(!ordinary.contains("next_before_seq"));

        let mut history = ordinary.clone();
        append_room_history_context(&mut history);
        assert!(history.starts_with(&ordinary));
        assert!(history.contains("## Room history"));
        assert!(history.contains("room_history {before_seq?, limit?}"));
        assert!(history.contains("fixed to this admitted Room, agent, and authority generation"));
        assert!(history.contains("cannot read another Room, operator memory, or files"));
    }

    #[test]
    fn room_mail_guidance_is_explicit_and_opt_in() {
        let ordinary = build_system_prompt_from(None, None);
        assert!(!ordinary.contains("## Mailbox"));
        assert!(!ordinary.contains("room_mail_read"));

        let mut mail = ordinary.clone();
        append_room_mail_context(&mut mail);
        assert!(mail.starts_with(&ordinary));
        assert!(mail.contains("## Mailbox"));
        assert!(mail.contains("`room_mail_list {limit?}`"));
        assert!(mail.contains("`room_mail_read {message_id}`"));
        assert!(mail.contains("`room_mail_search {query, limit?}`"));
        assert!(mail.contains("They are read-only"));
        assert!(mail.contains("fixed by admission"));
    }

    #[test]
    fn auto_recalled_memory_is_truncated_at_two_hundred_characters() {
        let memory_dir = TempDir::new().expect("memory tempdir");
        let memory_db = memory_dir.path().join("memory.sqlite");
        let long_fact = "x".repeat(201);
        seed_memory(&memory_db, &long_fact, MemoryKind::Fact);

        let prompt = build_system_prompt_from(None, Some(&memory_db));

        assert!(prompt.contains(&format!("{}…", "x".repeat(200))));
        assert!(!prompt.contains(&long_fact));
    }
}
