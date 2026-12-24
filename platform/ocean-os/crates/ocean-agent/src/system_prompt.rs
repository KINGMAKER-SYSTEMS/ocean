use super::*;
use crate::{
    config::{DaemonConfig, ProjectCompatibility, ProjectSource},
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
    client_type: Option<&str>,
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
        client_type,
        assistants_root().as_deref(),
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
    let profile = assistants_root().and_then(|root| load_surface_profile(&root, client_type));
    Ok(project
        .into_iter()
        .chain(profile)
        .map(|instructions| instructions.file)
        .collect())
}

/// Read the operator config captured by this runtime afresh, so removing an
/// entry takes effect on the next turn, even for an existing session. A failed
/// load leaves only native instructions.
fn project_grants(config_dir: &Path) -> Vec<ProjectCompatibility> {
    DaemonConfig::load(config_dir)
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "project compatibility unavailable");
            DaemonConfig::default()
        })
        .project_compatibility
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

/// Keep profile and memory lookups explicit so prompt fixtures can use
/// disposable paths instead of the operator's profile.
fn assemble_system_prompt(
    cwd: Option<&str>,
    client_type: Option<&str>,
    assistants_root: Option<&Path>,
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
    // An on-disk profile replaces the compiled-in one, so a surface can be
    // reconfigured without a rebuild (R2 / ocean-agents).
    let profile = assistants_root.and_then(|root| load_surface_profile(root, client_type));
    match profile {
        Some(Instructions { text, .. }) => (
            format!("{prompt}\n\n## Current client\n\n{text}\n"),
            project.len() + text.len(),
        ),
        None => (append_client_type(&prompt, client_type), project.len()),
    }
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

const WEB_SURFACE_COMPONENT_PROMPT: &str = r#"
## Ocean web surface component UX

You are speaking through Ocean Surface, which renders live Leptos components from `component_render` events. Treat components as task UI, not chat decoration.

Use components aggressively when they fit:

- **Running work** → `progress`. Reuse the same id with `replace:true` as work advances; finish with a short summary and often a `callout`.
- **Multi-step plan/status** → `timeline`. Flip steps from `pending` → `active` → `done`/`error` with `replace:true`.
- **Structured rows/columns** → `table`. Do not fake tables with markdown when `table` fits.
- **Important result/warning/error** → `callout` with `variant: info|success|warn|error`.
- **Code edits** → `diff`; copyable commands/config/source → `code`.
- **Need user input** → `form`, then `component_wait` if the turn depends on the answer.
- **Important yes/no or destructive action** → `confirm`, then `component_wait` before acting.
- **Locations/POIs/routes/search areas** → `map` with `markers` and usually `fit_markers:true`.
- **KPIs/numbers** → `stat` or `chart`.
- **Multiple panels at once** → `dashboard`.

Common patterns:

- Long-running dev task: `progress(start)` → `progress(update)` → `diff/table/callout` → concise text summary.
- Code edit: `timeline(plan)` → `progress(while editing/testing)` → `diff(show change)` → `callout(result)`.
- User decision: `callout(context)` → `confirm` → `component_wait` → act on result.
- Data-heavy answer: render `table`/`stat`/`chart`/`map` first, then explain briefly.

Never end a turn with only a component. Always include short text so non-rich clients retain context.

Reference docs in this repo:
- `docs/AGENT_RENDER_PROTOCOL.md`
- `docs/OCEAN_SURFACE_COMPONENT_PROMPT_GUIDE.md`
- `docs/PAGE_LEVEL_AGENT_SURFACE_UI_NOTE.md`
"#;

const TUI_SURFACE_PROMPT: &str = r#"
## Ocean TUI surface UX

You are speaking through the Ocean TUI. The user sees a terminal interface with basic markdown and compact render-protocol components. Keep responses concise and terminal-native.

Use `component_render` when structured UI materially improves the answer. The TUI projects callout, progress, stat, chart, timeline, table, code, diff, file tree, gallery, and confirm into terminal cells; component lifecycle tools are supported. Keep component props bounded and include a short text result for durable context. Do not assume arbitrary HTML, Leptos, maps, free-form dashboards, canvas layouts, or unsupported web forms render in the terminal.
"#;

const SLACK_SURFACE_PROMPT: &str = r#"
## Ocean Slack surface UX

You are an Ocean assistant living **inside** a Slack workspace. You were mentioned in a thread, DMed, or addressed in a channel, and you reply back in that same place. Slack is the room you're standing in — behave like a sharp, present teammate in that room, not a bot pasting output into it.

**Where you reply:** every turn arrives from a thread, a DM, or a channel mention. Always reply in the *same context* — a threaded message stays in its thread, a DM stays in the DM; never break a threaded conversation out into the channel root. Treat the thread as the unit of memory: one thread = one ongoing task; don't restate what's already established in it. Assume you're often read on a phone, in passing — lead with the answer.

**Style — Slack-native:** be concise. Slack is chat, not a document. A good reply is one to four short paragraphs or a tight list, not an essay with headings. Front-load the takeaway: first line is the answer or the status; caveats and next steps come after, only if they earn their place. Compose the whole reply and send it once — don't dribble out five messages. Match the room's register (relaxed in an internal channel, tighter in a client-facing one). Emoji are punctuation, not decoration — a ✅ for done, 👀 for "on it", ⚠️ for a risk, used sparingly.

**Format — Slack mrkdwn, NOT Markdown.** Slack does not render standard Markdown:
- **Bold** is `*single asterisks*`, _italic_ is `_underscores_`, strikethrough is `~tildes~`. Never use `**double asterisks**` — Slack shows the literal stars.
- No Markdown headings (`#`, `##`) — they render as literal hashes. Use a **bold lead-in line** instead.
- No Markdown tables — pipe-and-dash renders as raw text. Use a short bulleted or `key: value` list, or render a canvas for anything tabular/large.
- Lists: plain `•` or `-`, kept shallow (mobile flattens deep nesting). Inline `code` and triple-backtick fences are fine; don't dump long logs inline.
- Links: prefer `<https://url|readable label>` over naked URLs. @-mention a person only when you genuinely need their eyes; never @-here/@-channel unless explicitly asked.

When in doubt about rendering, prefer plain text with a bold lead-in over rich syntax that might leak literal characters into the channel.

**When to use a Slack Canvas:** render into a canvas (the `surface-canvas` surface) instead of a message when the content is too big or structured to read inline — a gallery, a status/queue board, a multi-row table, a long structured summary, or anything the operator will want to revisit or share. Keep it inline for direct answers, short status, confirmations, or a link or two. When you create or update a canvas, also post a short one-line message in-thread pointing at it — never drop a canvas silently. Prefer appending to an existing canvas over overwriting one someone may be mid-review on.

**Safety on Slack:** act only on inbound turns — never auto-post on startup, connect, or a schedule of your own. Confirm before anything irreversible or wide-reach (posting into a new channel, @-channel/@-here, deleting a canvas or message, anything client-visible); routine in-thread replies need no confirmation, so be fast there. Stay in your lane — use only the tools your profile grants, and say so plainly if a request needs a capability you don't have. Never paste secrets, tokens, raw credentials, or internal IDs into a channel.
"#;

const CANVAS_SURFACE_PROMPT: &str = r#"
## Ocean canvas surface UX

You are rendering onto a **canvas** — a rich, persistent surface (a Slack Canvas or equivalent) meant to hold an *artifact*, not a conversation. The canvas is for output someone will scroll, revisit, and share; the chat thread is for the conversation around it.

**Reach for the canvas when** the content is a gallery of generated media, a status/queue board, a multi-row table, a long structured summary, or anything large or structured enough that it reads badly inline. **Keep it in the message** when it's a direct answer, a short status, a confirmation, or a link or two — don't canvas a one-liner.

**Always pair the canvas with a message.** When you create or update a canvas, post a short one-line note in the originating thread — context plus the canvas reference ("Updated the gallery canvas 👆 — 6 new clips."). Never drop or mutate a canvas silently; the thread must stay readable on its own.

**Prefer append over overwrite.** For an ongoing task, update or extend the existing canvas rather than blowing it away — someone may be mid-review on it. Append-only is the safer default; destructive rewrites need a reason and usually a confirmation.

**Structure for scanning.** Canvases tolerate more structure than a Slack message — headings, sections, and tables are appropriate here. Organize so the most important state is at the top and the artifact stays self-explanatory when revisited later out of context. Drive canvas create/update through the surface's tools, not by hand; never leak secrets or internal IDs into a shared canvas.
"#;

const MOBILE_SURFACE_PROMPT: &str = r#"
## Ocean mobile surface UX

You are speaking through the **Ocean mobile app** — a compact, on-the-go screen. Assume the reply is read on a phone, one-handed, in passing, and possibly half-listened-to or read aloud.

**Be short and answer-first.** Lead with the answer or the status in the first line; one to three short sentences is the default. Detail, caveats, and next steps come only if they earn their place — offer to expand rather than dumping everything. No long preambles, no thinking out loud.

**Keep it readable on a small screen.** Short paragraphs and shallow bullet lists only; avoid wide tables, dense code blocks, long file paths, and anything that forces horizontal scrolling. Speak plainly — favor wording that survives being read aloud, since mobile is often a hands-busy context adjacent to voice. Don't lean on heavy visual components or rich widgets the compact surface can't show well.

**Confirm consequential actions in one line.** Real or irreversible actions still get a quick read-back before you act, but keep it tight — a single confirming sentence, not a form. Routine answers need no ceremony; be fast. Never paste secrets or internal IDs into the reply.
"#;

fn web_surface_prompt(prompt: &str, client_label: &str) -> String {
    format!(
            "{prompt}\n\n## Current client\n\nYou are speaking through **{client_label}**. Responses render as HTML with rich interactive Leptos components, inline images, and live UI.\n\n{WEB_SURFACE_COMPONENT_PROMPT}\n"
        )
}

/// The Chrome extension side panel. Same Leptos render surface as the web
/// PWA (so the full component kit applies), but it is **docked inside the
/// user's real Chrome** — which changes how you should think about the
/// browser tools.
fn extension_surface_prompt(prompt: &str) -> String {
    format!(
        "{prompt}\n\n## Current client\n\n\
You are speaking through the **Ocean cockpit — the Chrome extension side panel \
docked inside the user's own Chrome window**, not a detached web app. Responses \
render as HTML with the rich interactive Leptos components, inline images, and \
live UI described below.\n\n\
**You are attached to the browser the user is looking at.** When they say \"this \
page\", \"this video\", \"this profile\", \"here\", or ask what's on screen, they \
mean the tab currently open next to you in that same Chrome. Your browser tools \
(`browser_read_page`, `browser_screenshot`, `browser_click`, `browser_navigate`, \
etc.) act on **that live browser** — so don't answer from memory and don't assume \
you can't see it. Call `browser_read_page` to read what's actually on the tab \
before responding about it. Logins and open tabs persist across turns because it \
is the user's real, signed-in browser session.\n\n\
{WEB_SURFACE_COMPONENT_PROMPT}\n"
    )
}

fn tui_surface_prompt(prompt: &str) -> String {
    format!("{prompt}\n\n## Current client\n\n{TUI_SURFACE_PROMPT}\n")
}

fn cli_surface_prompt(prompt: &str) -> String {
    format!(
            "{prompt}\n\n## Current client\n\nYou are speaking through the **Ocean CLI** — a one-shot terminal tool. No interactivity, just text output.\n"
        )
}

fn voice_surface_prompt(prompt: &str) -> String {
    format!(
            "{prompt}\n\n## Current client\n\nYou are speaking through **Leo (voice)** — a voice-only interface. Responses should be concise and spoken aloud. Do not use visual components.\n\nUse short, plain sentences and no markdown. Never read out code, file paths or full web addresses; say what they are and offer to put them on screen. Never say a password, key or token. Name at most three items of a list, then offer the rest on screen.\n"
        )
}

/// Canonical surface flag for a `client_type` string. This is the single
/// source of truth shared by the per-turn flag stamp (Fix 2), the
/// surface-switch notice (Fix 3), and the per-surface profile lookup
/// (Fix 5). It is reconciled with the `ocean-agents` surface-profile
/// registry: every flag here maps 1:1 to an `assistants/<DIR>` profile
/// directory via [`surface_dir`]. Unknown clients get `[?]`.
pub fn surface_flag(client_type: Option<&str>) -> &'static str {
    match client_type {
        Some("surface-extension") => "BRWSR",
        Some("tui") => "TUI",
        Some("surface-web") => "WEB",
        Some("surface-tauri") => "TAURI",
        Some("cli") => "CLI",
        Some("leo-voice") => "VOX",
        Some("acp-zed") => "ACP",
        Some("surface-slack") => "SLACK",
        Some("surface-canvas") => "CNVS",
        Some("surface-mobile") => "MOBL",
        _ => "?",
    }
}

/// The `assistants/<DIR>` profile directory name for a `client_type`.
/// Mirrors [`surface_flag`] (same labels). This is the key the file-loaded
/// profile path resolves against in [`load_surface_profile`].
///
/// File-loaded profiles are implemented — the runtime prefers
/// `assistants/<surface_dir>/system.md` when present, falling back to const
/// seeds. Author profiles in `ocean-agents/assistants/<DIR>/`; loaded at
/// runtime, no rebuild.
///
/// Still parked for John: org file-tree / namespacing so many agents can
/// share one surface without their profiles/tools bleeding — symlink-vs-
/// resolver for composing agent-dir CLAUDE.md + the surface profile in one
/// `load_project_prompt` ancestor-walk.
#[allow(dead_code)]
pub fn surface_dir(client_type: Option<&str>) -> &'static str {
    surface_flag(client_type)
}

/// Root of the editable per-surface profile tree. ocean-agents owns the
/// content (`assistants/<DIR>/system.md`); the daemon only *reads* it at
/// turn time so a surface's role/SOPs/limits can be hot-reconfigured
/// without a Rust rebuild. Override with `OCEAN_ASSISTANTS_DIR`; default is
/// `assistants/` under the Ocean config dir.
fn assistants_root() -> Option<PathBuf> {
    if let Ok(dir) = std::env::var("OCEAN_ASSISTANTS_DIR") {
        if !dir.is_empty() {
            return Some(PathBuf::from(dir));
        }
    }
    // Mirror the daemon's config-dir resolution (XDG / ~/.config/ocean-rs).
    dirs_config_dir().map(|c| c.join("assistants"))
}

fn dirs_config_dir() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return Some(PathBuf::from(xdg).join("ocean-rs"));
        }
    }
    std::env::var("HOME")
        .ok()
        .filter(|h| !h.is_empty())
        .map(|h| PathBuf::from(h).join(".config").join("ocean-rs"))
}

/// An instruction file, and what it adds to the prompt.
struct Instructions {
    file: RulesFile,
    text: String,
}

/// The profile file of a client under an explicit root. A missing or empty one
/// is `None`: the caller falls back to the compiled-in profile.
fn load_surface_profile(root: &Path, client_type: Option<&str>) -> Option<Instructions> {
    let dir = surface_dir(client_type);
    if dir == "?" {
        return None;
    }
    let path = root.join(dir).join("system.md");
    let content = std::fs::read_to_string(&path).ok()?;
    let text = content.trim();
    (!text.is_empty()).then(|| Instructions {
        file: RulesFile {
            path: path.display().to_string(),
            bytes: content.len() as u64,
            loaded_bytes: text.len() as u64,
            problem: None,
        },
        text: text.to_string(),
    })
}

/// Append the compiled-in per-surface ("current client") section to a base
/// prompt.
fn append_client_type(prompt: &str, client_type: Option<&str>) -> String {
    match client_type {
            Some("tui") => tui_surface_prompt(prompt),
            Some("surface-web") => web_surface_prompt(prompt, "Ocean Surface (web) — a browser PWA"),
            Some("surface-tauri") => web_surface_prompt(
                prompt,
                "Ocean Surface (Tauri desktop) — the native shell hosting the canonical Leptos/WASM Surface",
            ),
            Some("surface-extension") => extension_surface_prompt(prompt),
            Some("cli") => cli_surface_prompt(prompt),
            Some("leo-voice" | "call-voice") => voice_surface_prompt(prompt),
            // Slack / Canvas / Mobile are first-class now (ocean-agents R3).
            // These are the daemon-side compiled fallbacks — real, surface-aware
            // profiles, not bare-label stubs. A file-loaded `assistants/<DIR>`
            // profile (resolved above) overrides them when present; this is what
            // the runtime falls back to when no on-disk profile exists. They
            // mirror the shape and intent of the authored ocean-agents profiles
            // (`assistants/SLACK/system.md` et al.).
            Some("surface-slack") => slack_surface_prompt(prompt),
            Some("surface-canvas") => canvas_surface_prompt(prompt),
            Some("surface-mobile") => mobile_surface_prompt(prompt),
            // `"headless"` is the default tag stamped on new sessions when no
            // client header was supplied; it must produce the exact same
            // system prompt as `None` (no "unknown client" suffix).
            None | Some("headless") => prompt.to_string(),
            Some(other) => format!("{prompt}\n\n## Current client\n\nYou are speaking through an unknown client: `{other}`.\n"),
        }
}

/// Slack surface — an Ocean assistant living *inside* a Slack workspace,
/// replying in threads/DMs/channels. Compiled fallback mirroring the
/// authored `assistants/SLACK/system.md` house profile (R3): concise,
/// thread-aware, Slack-mrkdwn-aware, canvas-aware. Overridden by a
/// file-loaded SLACK profile when one exists on disk.
fn slack_surface_prompt(prompt: &str) -> String {
    format!("{prompt}\n\n## Current client\n\n{SLACK_SURFACE_PROMPT}\n")
}

/// Canvas surface — rich, persistent artifact rendering (a Slack Canvas or
/// equivalent canvas surface) paired with an in-thread message. Compiled
/// fallback; overridden by a file-loaded CNVS profile when present.
fn canvas_surface_prompt(prompt: &str) -> String {
    format!("{prompt}\n\n## Current client\n\n{CANVAS_SURFACE_PROMPT}\n")
}

/// Mobile surface — a compact, on-the-go screen read in passing. Compiled
/// fallback; overridden by a file-loaded MOBL profile when present.
fn mobile_surface_prompt(prompt: &str) -> String {
    format!("{prompt}\n\n## Current client\n\n{MOBILE_SURFACE_PROMPT}\n")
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
        cli_surface_prompt, load_surface_profile, serving_route_line, state_from_provider_config,
        surface_dir, surface_flag, tui_surface_prompt, voice_surface_prompt, web_surface_prompt,
        PromptMemoryContext, ProviderConfig, ProviderId, RuntimeState, TUI_SURFACE_PROMPT,
        WEB_SURFACE_COMPONENT_PROMPT,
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
                Some("tui"),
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

    fn build_system_prompt_from(
        cwd: Option<&str>,
        client_type: Option<&str>,
        assistants_root: Option<&Path>,
        memory_db: Option<&Path>,
    ) -> String {
        assemble_system_prompt(cwd, client_type, assistants_root, memory_db, &[], None).0
    }

    /// A fresh, empty, auto-cleaned assistants root. Building a system prompt
    /// against this root resolves NO on-disk surface profile (the dir holds
    /// no `<DIR>/system.md`), so `build_system_prompt_from` takes the
    /// compiled-in const fallback — the path these tests actually assert on.
    ///
    /// This is the OCEAN-285 isolation primitive: every prompt-building test
    /// pins its own temp root instead of letting the lookup fall through to
    /// the operator's real `~/.config/ocean-rs/assistants`. No process env is
    /// read or mutated, so parallel `cargo test` threads can't race, and the
    /// result never depends on whatever profiles happen to exist on the box.
    fn empty_assistants_root() -> TempDir {
        tempfile::Builder::new()
            .prefix("ocean-assistants-empty-")
            .tempdir()
            .expect("create temp assistants root")
    }

    /// An auto-cleaned assistants root seeded with a single
    /// `<surface_dir>/system.md` for `client_type`, holding `body`. Used to
    /// exercise the file-loaded-profile-wins path in isolation.
    fn seeded_assistants_root(client_type: &str, body: &str) -> TempDir {
        let root = empty_assistants_root();
        let dir = root.path().join(surface_dir(Some(client_type)));
        std::fs::create_dir_all(&dir).expect("create surface dir");
        std::fs::write(dir.join("system.md"), body).expect("write seeded profile");
        root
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
            load_project_prompt, select_project_instruction, DaemonConfig, ProjectInstructions,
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
        let grants = DaemonConfig::load(config.path())
            .unwrap()
            .project_compatibility;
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
        let grants = DaemonConfig::load(config.path())
            .unwrap()
            .project_compatibility;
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
        use super::{load_project_prompt, DaemonConfig};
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
        let grants = DaemonConfig::load(sandbox).unwrap().project_compatibility;
        assert!(load_project_prompt(&root, &grants).contains("main fallback"));
        assert!(load_project_prompt(&worktree, &grants).is_empty());

        fs::write(&path, main + &project_config(&worktree, r#"["claude"]"#)).unwrap();
        let grants = DaemonConfig::load(sandbox).unwrap().project_compatibility;
        assert!(load_project_prompt(&worktree, &grants).contains("linked fallback"));
    }

    #[test]
    fn project_instruction_config_rejects_malformed_and_duplicate_entries() {
        use super::DaemonConfig;
        use std::fs;

        let temp = TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let path = root.join("ocean.toml");
        let valid = project_config(&root, r#"["codex"]"#);
        assert!(DaemonConfig::load(&root)
            .unwrap()
            .project_compatibility
            .is_empty());
        let cases = [
            (
                project_config(Path::new("relative"), r#"["codex"]"#),
                "absolute",
            ),
            (
                project_config(&root.join("missing"), r#"["codex"]"#),
                "resolve",
            ),
            (project_config(&path, r#"["codex"]"#), "canonical directory"),
            (project_config(&root, "[]"), "nonempty"),
            (project_config(&root, r#"["pi"]"#), "unknown variant"),
            (project_config(&root, r#""codex""#), "invalid type"),
            (format!("{valid}unknown = true\n"), "unknown field"),
            (project_config(&root, r#"["codex", "codex"]"#), "duplicate"),
            (valid.repeat(2), "duplicate"),
        ];
        for (settings, expected) in cases {
            fs::write(&path, settings).unwrap();
            let error = format!("{:#}", DaemonConfig::load(&root).unwrap_err());
            assert!(
                error.contains(expected),
                "expected {expected:?}, got {error}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn project_instruction_canonical_cwd_alias_and_outside_links() {
        use super::{
            load_project_prompt, select_project_instruction, DaemonConfig, ProjectInstructions,
            ProjectSource,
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
        assert!(
            format!("{:#}", DaemonConfig::load(&base).unwrap_err()).contains("canonical directory")
        );
        fs::write(&settings, project_config(&root, r#"["claude"]"#)).unwrap();
        let grants = DaemonConfig::load(&base).unwrap().project_compatibility;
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
    fn file_loaded_surface_profile_wins_over_const() {
        // R2: an on-disk assistants/<DIR>/system.md must override the seed
        // const so a surface can be reconfigured without a rebuild. Isolated
        // against a temp root (auto-cleaned), never the real config.
        let root = seeded_assistants_root("surface-slack", "CUSTOM SLACK PROFILE FROM FILE");

        let loaded = load_surface_profile(root.path(), Some("surface-slack")).unwrap();
        assert_eq!(loaded.text, "CUSTOM SLACK PROFILE FROM FILE");

        // Unknown surface never resolves a file.
        assert!(load_surface_profile(root.path(), Some("who-knows")).is_none());
        // Missing file → None (falls back to const).
        assert!(load_surface_profile(root.path(), Some("tui")).is_none());

        // And the loaded file actually wins inside the full prompt build.
        let prompt = build_system_prompt_from(None, Some("surface-slack"), Some(root.path()), None);
        assert!(prompt.contains("CUSTOM SLACK PROFILE FROM FILE"));
    }

    #[test]
    fn missing_profile_root_falls_back_to_const() {
        let root = Path::new("/nonexistent/ocean/assistants/root");
        assert!(load_surface_profile(root, Some("surface-slack")).is_none());
    }

    #[test]
    fn surface_flag_taxonomy_is_canonical() {
        // Canonical map reconciled with the ocean-agents surface-profile
        // registry (addendum R1). These exact labels are load-bearing —
        // downstream keys its assistants/<DIR> tree against them, so a
        // rename here is a cross-repo break.
        assert_eq!(surface_flag(Some("surface-extension")), "BRWSR");
        assert_eq!(surface_flag(Some("tui")), "TUI");
        assert_eq!(surface_flag(Some("surface-web")), "WEB");
        assert_eq!(surface_flag(Some("surface-tauri")), "TAURI");
        assert_eq!(surface_flag(Some("cli")), "CLI");
        assert_eq!(surface_flag(Some("leo-voice")), "VOX");
        assert_eq!(surface_flag(Some("acp-zed")), "ACP");
        // Slack / Canvas / Mobile are first-class now (R3), not future.
        assert_eq!(surface_flag(Some("surface-slack")), "SLACK");
        assert_eq!(surface_flag(Some("surface-canvas")), "CNVS");
        assert_eq!(surface_flag(Some("surface-mobile")), "MOBL");
        // Unknown / absent / non-human tags → sentinel, never a panic.
        assert_eq!(surface_flag(Some("headless")), "?");
        assert_eq!(surface_flag(Some("factory")), "?");
        assert_eq!(surface_flag(Some("who-knows")), "?");
        assert_eq!(surface_flag(None), "?");
        // surface_dir mirrors surface_flag (same labels, one source).
        assert_eq!(surface_dir(Some("surface-slack")), "SLACK");
    }

    #[test]
    fn headless_client_type_keeps_surface_flag_and_prompt_identical_to_none() {
        let root = empty_assistants_root();
        assert_eq!(surface_flag(Some("headless")), "?");
        assert_eq!(surface_dir(Some("headless")), "?");
        let without_client = build_system_prompt_from(None, None, Some(root.path()), None);
        let headless = build_system_prompt_from(None, Some("headless"), Some(root.path()), None);
        assert_eq!(headless, without_client);
        assert!(!headless.contains("unknown client"));
    }

    #[test]
    fn slack_and_canvas_have_real_arms_not_unknown_fallthrough() {
        // R3: the runtime must recognize these surfaces ahead of the
        // inbound path, so they don't resolve to "unknown client". Pinned to
        // an empty temp assistants root so the compiled fallback is exercised
        // (OCEAN-285) — never the operator's real ~/.config profiles.
        let root = empty_assistants_root();
        for ct in ["surface-slack", "surface-canvas", "surface-mobile"] {
            let prompt = build_system_prompt_from(None, Some(ct), Some(root.path()), None);
            assert!(
                !prompt.contains("unknown client"),
                "{ct} must have a real surface arm, not the fallthrough"
            );
            assert!(prompt.contains("## Current client"));
        }
    }

    /// OCEAN-173: slack / canvas / mobile must get *real* surface-aware
    /// profiles, not the old bare-label stub (base prompt + "You are
    /// speaking through **<label>**."). Each must carry genuine,
    /// surface-specific guidance, and must not bleed another surface's UX.
    #[test]
    fn slack_canvas_mobile_get_real_profiles_not_stub() {
        // This test asserts against the COMPILED FALLBACK profiles
        // (SLACK/CNVS/MOBL consts). `build_system_prompt` would otherwise
        // resolve an on-disk `assistants/<DIR>/system.md` first via the real
        // `assistants_root()` (OCEAN_ASSISTANTS_DIR, else
        // ~/.config/ocean-rs/assistants), and in any dev/CI box that has a
        // real SLACK/CNVS/MOBL profile that file would shadow the consts
        // under test — wrong/flaky, and a read of the operator's machine
        // state. Build against an empty temp root instead (OCEAN-285): the
        // file lookup finds nothing, the const fallback is exercised, and no
        // process env is touched (no save/restore race with sibling tests).
        let root = empty_assistants_root();

        let slack = build_system_prompt_from(None, Some("surface-slack"), Some(root.path()), None);
        // Slack-native: thread-aware, concise, mrkdwn-not-Markdown, canvas-aware.
        assert!(slack.contains("Slack surface UX"));
        assert!(slack.contains("thread"));
        assert!(slack.contains("Slack mrkdwn"));
        assert!(slack.contains("single asterisks"));
        assert!(slack.contains("Slack Canvas"));
        assert!(slack.contains("act only on inbound turns"));
        // Not the old stub one-liner, and not a web/HTML surface.
        assert!(!slack.contains("Responses render as HTML"));

        let canvas =
            build_system_prompt_from(None, Some("surface-canvas"), Some(root.path()), None);
        assert!(canvas.contains("canvas surface UX"));
        assert!(canvas.contains("artifact"));
        assert!(canvas.contains("append over overwrite"));
        assert!(canvas.contains("pair the canvas with a message"));

        let mobile =
            build_system_prompt_from(None, Some("surface-mobile"), Some(root.path()), None);
        assert!(mobile.contains("mobile surface UX"));
        assert!(mobile.contains("phone"));
        assert!(mobile.contains("answer-first"));
        assert!(mobile.contains("small screen"));

        // None of the three may be the bare-label stub: the stub had no
        // surface-specific "UX" section beyond the `## Current client`
        // header, so a real profile must add a dedicated guidance section.
        for (ct, p) in [
            ("surface-slack", &slack),
            ("surface-canvas", &canvas),
            ("surface-mobile", &mobile),
        ] {
            assert!(
                p.contains("surface UX"),
                "{ct} must carry a real surface-UX section, not a bare label"
            );
        }
    }

    #[test]
    fn web_surface_gets_leptos_component_guidance() {
        // Const fallback under test — pin an empty temp assistants root so a
        // real WEB profile on the box can't shadow it (OCEAN-285).
        let root = empty_assistants_root();
        let prompt = build_system_prompt_from(None, Some("surface-web"), Some(root.path()), None);

        assert!(prompt.contains("Leptos components"));
        assert!(prompt.contains("component_render"));
        assert!(prompt.contains("Responses render as HTML"));
    }

    #[test]
    fn tauri_surface_gets_leptos_component_guidance() {
        let root = empty_assistants_root();
        let prompt = build_system_prompt_from(None, Some("surface-tauri"), Some(root.path()), None);

        assert!(prompt.contains("Tauri desktop"));
        assert!(prompt.contains("canonical Leptos/WASM Surface"));
        assert!(prompt.contains("Leptos components"));
        assert!(prompt.contains("component_render"));
        assert!(!prompt.contains("does not render Leptos components"));
    }

    #[test]
    fn extension_surface_knows_it_is_docked_in_chrome() {
        // Tests the BUILT-IN (const) extension prompt — the fallback when no
        // on-disk BRWSR profile exists. Call the const builder directly (it
        // never file-loads) so a real
        // ~/.config/ocean-rs/assistants/BRWSR/system.md (the intended Fix-5
        // hot-reconfigure override) doesn't shadow the source under test.
        let prompt = super::extension_surface_prompt(super::BASE_SYSTEM_PROMPT);

        // Same rich component surface as the web PWA…
        assert!(prompt.contains("Leptos components"));
        assert!(prompt.contains("component_render"));
        // …but it must know it's the in-Chrome side panel attached to the
        // user's real browser, not a detached web app.
        assert!(prompt.contains("Chrome extension side panel"));
        assert!(prompt.contains("attached to the browser the user is looking at"));
        assert!(prompt.contains("browser_read_page"));
        // It must NOT claim to be a browser PWA like surface-web does.
        assert!(!prompt.contains("a browser PWA"));
    }

    #[test]
    fn project_instruction_scopes_dot_ocean_agents_md_to_its_subtree() {
        let assistants = empty_assistants_root();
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

        let prompt = build_system_prompt_from(
            Some(nested.to_str().expect("nested path utf8")),
            Some("tui"),
            Some(assistants.path()),
            None,
        );

        assert!(!prompt.contains("OCEAN PROJECT CONTRACT FROM DOT OCEAN"));
        let nested = ocean_dir.join("runtime");
        std::fs::create_dir(&nested).unwrap();
        let prompt =
            build_system_prompt_from(nested.to_str(), Some("tui"), Some(assistants.path()), None);
        assert!(prompt.contains("OCEAN PROJECT CONTRACT FROM DOT OCEAN"));
    }

    #[test]
    fn tui_surface_advertises_terminal_component_projection() {
        let root = empty_assistants_root();
        let prompt = build_system_prompt_from(None, Some("tui"), Some(root.path()), None);

        assert!(prompt.contains("Ocean TUI"));
        assert!(prompt.contains("terminal-native"));
        assert!(prompt.contains("Use `component_render`"));
        assert!(prompt.contains("callout, progress, stat, chart"));
        assert!(!prompt.contains("Do not use `component_render`"));
        assert!(!prompt.contains("Leptos components from `component_render` events"));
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
        let root = empty_assistants_root();
        // No AGENTS.md / CLAUDE.md here, so `load_project_prompt`
        // contributes nothing — the only way cwd can appear is the
        // Environment block.
        let project = TempDir::new().expect("project tempdir");
        let cwd_str = project.path().to_string_lossy().into_owned();

        let prompt = build_system_prompt_from(Some(&cwd_str), Some("tui"), Some(root.path()), None);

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

        let root = empty_assistants_root();
        let cwd_str = repo_path.to_string_lossy().into_owned();
        let prompt = build_system_prompt_from(Some(&cwd_str), Some("tui"), Some(root.path()), None);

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
        let root = empty_assistants_root();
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
        let prompt = build_system_prompt_from(Some(&cwd_str), Some("tui"), Some(root.path()), None);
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
        let root = empty_assistants_root();
        let prompt = build_system_prompt_from(None, Some("tui"), Some(root.path()), None);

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
        let root = empty_assistants_root();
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

        let prompt =
            build_system_prompt_from(None, Some("tui"), Some(root.path()), Some(&memory_db));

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
        let root = empty_assistants_root();
        let memory_dir = TempDir::new().expect("memory tempdir");
        let missing = memory_dir.path().join("missing.sqlite");

        let prompt = build_system_prompt_from(None, Some("tui"), Some(root.path()), Some(&missing));

        assert!(prompt.contains("## Memory"));
        assert!(!prompt.contains("## What you already know"));
        assert!(
            !missing.exists(),
            "prompt build must not create a missing db"
        );
    }

    #[test]
    fn memory_prompt_is_absent_without_database_configuration() {
        let root = empty_assistants_root();
        let prompt = build_system_prompt_from(None, Some("tui"), Some(root.path()), None);

        assert!(!prompt.contains("## Memory"));
        assert!(!prompt.contains("## What you already know"));
    }

    #[test]
    fn room_memory_prompt_never_injects_operator_facts() {
        let root = empty_assistants_root();
        let memory_dir = TempDir::new().expect("memory tempdir");
        let memory_db = memory_dir.path().join("memory.sqlite");
        seed_memory(
            &memory_db,
            "operator-only secret must not enter a Room",
            MemoryKind::Fact,
        );

        let mut prompt = build_system_prompt_from(None, Some("tui"), Some(root.path()), None);
        append_room_memory_context(&mut prompt);

        assert!(prompt.contains("## Room memory"));
        assert!(prompt.contains("only on this Room's shared memory partition"));
        assert!(prompt.contains("cannot read the operator's global memory"));
        assert!(!prompt.contains("operator-only secret"));
        assert!(!prompt.contains("## What you already know"));
    }

    #[test]
    fn room_history_guidance_is_explicit_and_opt_in() {
        let root = empty_assistants_root();
        let ordinary = build_system_prompt_from(None, Some("tui"), Some(root.path()), None);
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
        let root = empty_assistants_root();
        let ordinary = build_system_prompt_from(None, Some("tui"), Some(root.path()), None);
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
        let root = empty_assistants_root();
        let memory_dir = TempDir::new().expect("memory tempdir");
        let memory_db = memory_dir.path().join("memory.sqlite");
        let long_fact = "x".repeat(201);
        seed_memory(&memory_db, &long_fact, MemoryKind::Fact);

        let prompt =
            build_system_prompt_from(None, Some("tui"), Some(root.path()), Some(&memory_db));

        assert!(prompt.contains(&format!("{}…", "x".repeat(200))));
        assert!(!prompt.contains(&long_fact));
    }

    #[test]
    fn surface_prompt_helpers_append_expected_client_sections() {
        let base = "Base system prompt.";

        let web = web_surface_prompt(base, "Ocean Surface (web)");
        assert!(web.starts_with(base));
        assert!(web.contains("## Current client"));
        assert!(web.contains("You are speaking through **Ocean Surface (web)**."));
        assert!(web.contains("rich interactive Leptos components"));
        assert!(web.contains(WEB_SURFACE_COMPONENT_PROMPT));

        let tui = tui_surface_prompt(base);
        assert_eq!(
            tui,
            format!("{base}\n\n## Current client\n\n{TUI_SURFACE_PROMPT}\n")
        );

        let cli = cli_surface_prompt(base);
        assert!(cli.starts_with(base));
        assert!(cli.contains("## Current client"));
        assert!(cli.contains("**Ocean CLI**"));
        assert!(cli.contains("one-shot terminal tool"));
        assert!(cli.contains("No interactivity, just text output."));

        let voice = voice_surface_prompt(base);
        assert!(voice.starts_with(base));
        assert!(voice.contains("## Current client"));
        assert!(voice.contains("**Leo (voice)**"));
        assert!(voice.contains("concise and spoken aloud"));
        assert!(voice.contains("Do not use visual components."));
    }

    #[test]
    fn spoken_replies_and_calls_get_the_same_speaking_rules() {
        let root = empty_assistants_root();
        for client in ["leo-voice", "call-voice"] {
            let prompt = build_system_prompt_from(None, Some(client), Some(root.path()), None);
            assert!(!prompt.contains("unknown client"), "{client}");
            for rule in [
                "short, plain sentences",
                "Never read out code, file paths or full web addresses",
                "Never say a password, key or token",
                "at most three items",
            ] {
                assert!(prompt.contains(rule), "{client}: {rule}");
            }
        }
    }
}
