//! Slash-command registry + a tiny inline fuzzy matcher.
//!
//! The composer opens a floating command palette whenever its text starts with
//! `/` (see `components::chat`). This module owns the *data* — the built-in set
//! of commands — and the *ranking* — a small subsequence fuzzy matcher — so both
//! stay pure and unit-testable without a terminal.
//!
//! Adding a command is one line in [`COMMANDS`]. Execution is wired in
//! `chat::run_slash`, keyed on `name`.

/// One entry in the palette. `name` carries the leading `/` (it's what renders
/// and what execution matches on); `desc` is the one-line hint.
pub struct SlashCommand {
    pub name: &'static str,
    pub desc: &'static str,
    /// Breadcrumb group — sections the bare `/` menu and prefixes filtered rows
    /// (`session › /new`). Keep to one short lowercase word.
    pub group: &'static str,
}

/// The built-in command set. One line per command — the palette, the fuzzy
/// filter, and `/help` all read from here, so this is the single source of
/// truth. Keep names short and lower-case; execution matches on `name`.
/// Commands are ordered by group: the bare `/` menu renders these groups as
/// sections (in first-appearance order), so keep each group's lines together.
pub const COMMANDS: &[SlashCommand] = &[
    // ── session ────────────────────────────────────────────────────────────
    SlashCommand {
        name: "/new",
        desc: "start a fresh session",
        group: "session",
    },
    SlashCommand {
        name: "/stop",
        desc: "stop the active turn and clear queued follow-ups, or one helper (/stop <name>)",
        group: "session",
    },
    SlashCommand {
        name: "/abort",
        desc: "alias for /stop",
        group: "session",
    },
    SlashCommand {
        name: "/jobs",
        desc: "commands and waits in the background (/jobs stop <number>)",
        group: "session",
    },
    SlashCommand {
        name: "/restart",
        desc: "reopen this chat on the installed ocean and daemon",
        group: "session",
    },
    SlashCommand {
        name: "/resume",
        desc: "resume a past session",
        group: "session",
    },
    SlashCommand {
        name: "/sessions",
        desc: "focus the session rail",
        group: "session",
    },
    SlashCommand {
        name: "/rewind",
        desc: "take back what a turn changed in the project",
        group: "session",
    },
    SlashCommand {
        name: "/web",
        desc: "open this chat in the web surface (browser)",
        group: "session",
    },
    SlashCommand {
        name: "/desk",
        desc: "open this chat in the desktop app",
        group: "session",
    },
    SlashCommand {
        name: "/beam",
        desc: "open this chat on another device",
        group: "session",
    },
    SlashCommand {
        name: "/connect",
        desc: "connect a phone, a laptop or a machine to Ocean",
        group: "session",
    },
    SlashCommand {
        name: "/devices",
        desc: "connected phones, laptops and machines: what they may do, remove one",
        group: "session",
    },
    SlashCommand {
        name: "/models",
        desc: "pick a model + thinking level (live registry)",
        group: "session",
    },
    SlashCommand {
        name: "/rename",
        desc: "rename this session",
        group: "session",
    },
    SlashCommand {
        name: "/model",
        desc: "set the model directly (/model <id>; bare opens the picker)",
        group: "session",
    },
    SlashCommand {
        name: "/thinking",
        desc: "set thinking directly (/thinking default|off|minimal|low|medium|high|xhigh|max)",
        group: "session",
    },
    SlashCommand {
        name: "/now",
        desc: "let a chat that waits for a provider go on now",
        group: "session",
    },
    SlashCommand {
        name: "/advisor",
        desc: "pick a post-turn advisor model (or off) — a second opinion each turn",
        group: "session",
    },
    SlashCommand {
        name: "/login",
        desc: "provider logins (popup) or /login [claude|codex|chatgpt] [label] browser flow",
        group: "session",
    },
    SlashCommand {
        name: "/logout",
        desc: "sign out of a provider (Claude, Codex, ChatGPT)",
        group: "session",
    },
    // ── workspace ──────────────────────────────────────────────────────────
    SlashCommand {
        name: "/cd",
        desc: "switch the workspace root (/cd <path>; bare shows the current one)",
        group: "workspace",
    },
    SlashCommand {
        name: "/files",
        desc: "focus the file tree",
        group: "workspace",
    },
    SlashCommand {
        name: "/flow",
        desc: "what is running and what needs you",
        group: "workspace",
    },
    SlashCommand {
        name: "/graph",
        desc: "open the graph view",
        group: "workspace",
    },
    SlashCommand {
        name: "/board",
        desc: "open a room's Kanban board (/board <room-key>; bare re-enters)",
        group: "workspace",
    },
    SlashCommand {
        name: "/terminal",
        desc: "focus the terminal",
        group: "workspace",
    },
    SlashCommand {
        name: "/settings",
        desc: "open the settings panel",
        group: "workspace",
    },
    SlashCommand {
        name: "/permissions",
        desc: "choose when Ocean pauses for approval",
        group: "workspace",
    },
    SlashCommand {
        name: "/image",
        desc: "view an image inline (/image [path]; bare = newest in chat)",
        group: "workspace",
    },
    SlashCommand {
        name: "/providers",
        desc: "provider logins & API keys",
        group: "workspace",
    },
    // ── chat ───────────────────────────────────────────────────────────────
    SlashCommand {
        name: "/copy",
        desc: "copy the last reply to the clipboard",
        group: "chat",
    },
    SlashCommand {
        name: "/clear",
        desc: "clear the chat transcript",
        group: "chat",
    },
    SlashCommand {
        name: "/pinned",
        desc: "show or hide the pinned component (/pinned show|hide)",
        group: "chat",
    },
    SlashCommand {
        name: "/help",
        desc: "list all commands",
        group: "chat",
    },
    SlashCommand {
        name: "/quit",
        desc: "exit ocean",
        group: "chat",
    },
    // ── context ────────────────────────────────────────────────────────────
    SlashCommand {
        name: "/compact",
        desc: "summarize older context and keep the recent window",
        group: "context",
    },
    SlashCommand {
        name: "/context",
        desc: "what fills the context window, and what came from the cache",
        group: "context",
    },
    SlashCommand {
        name: "/diff",
        desc: "what this session changed in its folder",
        group: "context",
    },
    SlashCommand {
        name: "/spend",
        desc: "tokens and cost of this chat, today and seven days, and what is left",
        group: "context",
    },
    // ── intel ──────────────────────────────────────────────────────────────
    SlashCommand {
        name: "/lsp",
        desc: "language servers for this project (ready / install state)",
        group: "intel",
    },
    SlashCommand {
        name: "/status",
        desc: "whether everything is all right, and what takes up the disk",
        group: "intel",
    },
    SlashCommand {
        name: "/mcp",
        desc: "tool servers: list, add, login, logout, test, remove, import",
        group: "intel",
    },
    SlashCommand {
        name: "/rules",
        desc: "which instruction files are loaded; trust a project's skills",
        group: "intel",
    },
    // ── agent ──────────────────────────────────────────────────────────────
    SlashCommand {
        name: "/memory",
        desc: "saved notes: search, forget, or /memory add [--personal] <note>",
        group: "agent",
    },
    SlashCommand {
        name: "/extensions",
        desc: "installed extensions, how they are doing and what to do next",
        group: "agent",
    },
    SlashCommand {
        name: "/goal",
        desc: "show the session goal, or set one (done · clear)",
        group: "agent",
    },
    SlashCommand {
        name: "/handoff",
        desc: "hand this chat over (/handoff [what is next]); in a new chat, take over",
        group: "agent",
    },
];

/// Is `name` (with leading `/`) a known command? Used by the composer to decide
/// whether a typed `/foo bar` line is a command invocation or a plain message.
pub fn is_command(name: &str) -> bool {
    COMMANDS.iter().any(|c| c.name == name)
}

/// Filter + rank the registry against `query` (the composer text *after* the
/// leading `/`). Returns matches best-first, each paired with its score. An
/// empty query matches everything (score 0) so the bare `/` shows the full
/// palette. Non-subsequence commands are dropped.
///
/// Ties break toward the shorter name, then alphabetically, so the ordering is
/// deterministic (important for the selection cursor and for tests).
pub fn filter(query: &str) -> Vec<(&'static SlashCommand, i32)> {
    // Bare `/`: keep registry order so the menu renders as contiguous group
    // sections.
    if query.is_empty() {
        return COMMANDS.iter().map(|c| (c, 0)).collect();
    }
    let mut out: Vec<(&'static SlashCommand, i32)> = COMMANDS
        .iter()
        .filter_map(|c| fuzzy_score(query, c).map(|s| (c, s)))
        .collect();
    out.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| a.0.name.len().cmp(&b.0.name.len()))
            .then_with(|| a.0.name.cmp(b.0.name))
    });
    out
}

/// When `name` (with leading `/`) is not a known command, try to find the
/// nearest registered command via fuzzy match. Returns `Some(name)` when the
/// top hit passes the quality floor (start-of-name or very strong match).
/// Returns `None` when nothing is close enough — the caller should fall back
/// to a plain "unknown command" message.
pub fn nearest(name: &str) -> Option<&'static str> {
    let query = name.trim_start_matches('/');
    filter(query)
        .first()
        .filter(|(_, s)| *s >= 10)
        .map(|(c, _)| c.name)
}

/// Score `query` against one command's name (leading `/` ignored, case-folded).
/// Subsequence match required — returns `None` if any needle char is missing in
/// order. Score rewards start-of-name hits, contiguous runs, and a whole-query
/// prefix, so `/model` beats a scattered match for `mod`.
fn fuzzy_score(query: &str, cmd: &SlashCommand) -> Option<i32> {
    subseq_score(query, cmd.name.trim_start_matches('/'))
}

/// Subsequence fuzzy scorer over an arbitrary haystack (case-folded). Shared by
/// the `/` palette and the ⌃R prompt-history search so both rank identically.
/// Returns `None` when `query` is not an in-order subsequence of `hay`; an empty
/// query scores 0 (matches everything). Rewards start-of-string hits, contiguous
/// runs, and a whole-query prefix.
pub(crate) fn subseq_score(query: &str, hay: &str) -> Option<i32> {
    let name = hay.to_lowercase();
    let q = query.to_lowercase();
    if q.is_empty() {
        return Some(0);
    }
    let hay: Vec<char> = name.chars().collect();
    let mut score = 0i32;
    let mut hi = 0usize;
    let mut last_match: Option<usize> = None;
    for nc in q.chars() {
        let mut matched_at = None;
        while hi < hay.len() {
            if hay[hi] == nc {
                matched_at = Some(hi);
                break;
            }
            hi += 1;
        }
        let mi = matched_at?;
        score += 2; // base per matched char
        if mi == 0 {
            score += 8; // start-of-name hit
        }
        if let Some(lm) = last_match {
            if mi == lm + 1 {
                score += 6; // contiguous with previous match
            }
        }
        last_match = Some(mi);
        hi = mi + 1;
    }
    if name.starts_with(&q) {
        score += 12; // whole-query prefix bonus
    }
    Some(score)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_is_non_empty() {
        assert!(!COMMANDS.is_empty());
        // Names must carry the leading slash — execution matches on it.
        assert!(COMMANDS.iter().all(|c| c.name.starts_with('/')));
    }

    #[test]
    fn empty_query_matches_all() {
        assert_eq!(filter("").len(), COMMANDS.len());
    }

    #[test]
    fn mod_ranks_model_first() {
        let ranked = filter("mod");
        assert_eq!(
            ranked[0].0.name, "/model",
            "\"mod\" should rank /model first"
        );
    }

    #[test]
    fn login_is_registered_and_log_ranks_it_first() {
        assert!(
            is_command("/login"),
            "/login should be a live slash command"
        );

        let ranked = filter("log");

        assert_eq!(
            ranked.first().map(|(cmd, _)| cmd.name),
            Some("/login"),
            "\"log\" should rank /login first"
        );
    }

    #[test]
    fn board_is_registered_and_boa_ranks_it_first() {
        assert!(
            is_command("/board"),
            "/board should be a live slash command"
        );
        let ranked = filter("boa");
        assert_eq!(
            ranked[0].0.name, "/board",
            "\"boa\" should rank /board first"
        );
    }

    #[test]
    fn beam_is_registered_and_bea_ranks_it_first() {
        assert!(is_command("/beam"), "/beam should be a live slash command");
        let ranked = filter("bea");
        assert_eq!(ranked[0].0.name, "/beam", "\"bea\" should rank /beam first");
    }

    #[test]
    fn prefix_beats_scattered() {
        // "ses" is a prefix of /sessions but appears only scattered elsewhere.
        // Single "s" deliberately surfaces the critical /stop control first.
        let ranked = filter("ses");
        assert_eq!(ranked[0].0.name, "/sessions");
    }

    #[test]
    fn prefix_completion_picks_help() {
        // Typing "hel" should surface /help as the top completion.
        let ranked = filter("hel");
        assert_eq!(ranked[0].0.name, "/help");
    }

    #[test]
    fn contiguous_outranks_gapped() {
        // "term" is contiguous in /terminal; no other command out-scores it.
        let ranked = filter("term");
        assert_eq!(ranked[0].0.name, "/terminal");
    }

    #[test]
    fn non_subsequence_is_dropped() {
        // "zzz" is a subsequence of nothing in the registry.
        assert!(filter("zzz").is_empty());
    }

    #[test]
    fn bare_menu_keeps_groups_contiguous() {
        // The bare `/` menu renders as group SECTIONS, so every group's
        // commands must be contiguous in registry order (a group can't appear,
        // yield to another, then resume — that would split a section header).
        let bare = filter("");
        let mut seen = std::collections::HashSet::new();
        let mut last = "";
        for (c, _) in &bare {
            if c.group != last {
                assert!(
                    seen.insert(c.group),
                    "group {:?} is not contiguous in the bare menu",
                    c.group
                );
                last = c.group;
            }
        }
    }

    #[test]
    fn is_command_recognizes_registry_only() {
        assert!(is_command("/model"));
        assert!(is_command("/stop"));
        assert!(is_command("/abort"));
        assert!(is_command("/restart"));
        assert!(is_command("/permissions"));
        assert!(is_command("/compact"));
        assert!(!is_command("/home")); // a path, not a command
        assert!(!is_command("/nope"));
    }

    #[test]
    fn ranking_is_deterministic() {
        // Same query, same order, every call.
        assert_eq!(
            filter("e").iter().map(|(c, _)| c.name).collect::<Vec<_>>(),
            filter("e").iter().map(|(c, _)| c.name).collect::<Vec<_>>(),
        );
    }

    #[test]
    fn nearest_typo_suggests_close_match() {
        // Typing "/provder" (missing 'i' in /providers) should still suggest.
        assert_eq!(nearest("/provder"), Some("/providers"));
    }

    #[test]
    fn nearest_nonsense_returns_none() {
        // "/notacommand" is not a subsequence of any command name, so no
        // near-match should fire — the caller tells the user it's unknown.
        assert_eq!(nearest("/notacommand"), None);
    }

    #[test]
    fn nearest_partial_match_suggests_top_hit() {
        // "/prov" — prefix of /providers, strong enough to suggest.
        assert_eq!(nearest("/prov"), Some("/providers"));
    }

    #[test]
    fn nearest_short_scattered_returns_none() {
        // "/zzz" — not a subsequence of anything, filter empty → None.
        assert_eq!(nearest("/zzz"), None);
    }

    #[test]
    fn nearest_empty_query_strips_slash_and_returns_none() {
        // Bare "/" — filter matches everything (score 0), below threshold → None.
        assert_eq!(nearest("/"), None);
    }

    #[test]
    fn subseq_score_empty_query_is_zero() {
        assert_eq!(subseq_score("", "anything"), Some(0));
        assert_eq!(subseq_score("", ""), Some(0));
    }

    #[test]
    fn subseq_score_non_subsequence_is_none() {
        assert_eq!(subseq_score("xz", "model"), None);
        // Letters present but out of order.
        assert_eq!(subseq_score("dm", "model"), None);
        assert_eq!(subseq_score("ldo", "model"), None);
    }

    #[test]
    fn subseq_score_prefix_and_contiguity_bonuses() {
        // 3 chars * 2 + 8 (hit at index 0) + 6 * 2 (contiguous) + 12 (prefix).
        assert_eq!(subseq_score("mod", "model"), Some(2 * 3 + 8 + 6 * 2 + 12));
        assert_eq!(subseq_score("mod", "model"), Some(38));
        // Non-prefix, non-contiguous: only the base 2 per char.
        assert_eq!(subseq_score("oe", "model"), Some(4));
    }

    #[test]
    fn subseq_score_is_case_insensitive() {
        assert_eq!(subseq_score("MOD", "model"), subseq_score("mod", "model"));
        assert_eq!(subseq_score("mod", "MODEL"), subseq_score("mod", "model"));
    }

    #[test]
    fn subseq_score_prefix_outranks_scattered_match() {
        let prefix = subseq_score("md", "md-file").unwrap();
        let scattered = subseq_score("md", "model").unwrap();
        assert!(prefix > scattered, "{prefix} should beat {scattered}");
    }
}
