//! Background session-title generation (#1709).
//!
//! After a completed turn on an interactive session whose title is still
//! `auto`, a detached task asks the cheapest configured model for a 3-7 word
//! title. Generation never touches the turn's response path: the task decides
//! under the session mutation lane, calls the provider without holding it, and
//! re-checks [`TitleSource`] under a fresh lane before writing. Non-interactive
//! clients (factory workers, headless callers, one-shot CLI, rooms) never spawn
//! a task, so no paid call is ever made for them.

use super::{
    strip_continuation_preamble, strip_injected_turn_prep, truncate_title, Session, TitleSource,
};
use ocean_protocol::{Content, Message};
use ocean_providers::{model_routes_with_readiness, ModelTier, ProviderEnv};

/// The first completed assistant reply fires generation.
pub(crate) const AUTO_TITLE_FIRST_TURN: usize = 1;
/// One more regeneration around turn six, while the title is still `auto`.
pub(crate) const AUTO_TITLE_REGENERATE_TURN: usize = 6;

/// Total excerpt budget handed to the titling model.
const EXCERPT_MAX_CHARS: usize = 2000;
/// Per-message excerpt budget.
const EXCERPT_PER_MESSAGE_MAX_CHARS: usize = 400;

/// Client surfaces a human watches, where a generated session title is useful.
/// Everything else — factory workers, headless callers, one-shot CLI turns,
/// rooms and daemon-internal sessions — is skipped entirely so no paid call is
/// made for them.
const INTERACTIVE_CLIENTS: &[&str] = &[
    "tui",
    "surface-web",
    "surface-extension",
    "surface-tauri",
    "surface-slack",
    "surface-canvas",
    "surface-mobile",
    "acp-zed",
    "leo-voice",
    "call-voice",
];

/// Whether sessions on this client surface get background titling at all.
pub(crate) fn is_interactive_client(client_type: Option<&str>) -> bool {
    matches!(client_type, Some(client) if INTERACTIVE_CLIENTS.contains(&client.trim()))
}

/// Pure trigger decision: fire on the first completed assistant reply and once
/// more around turn six, but only for interactive sessions whose title source
/// is still [`TitleSource::Auto`]. A user-set title is never replaced, an
/// untitled session has nothing to improve yet (its first-turn prompt echo
/// marks it `auto` before this runs), and non-interactive clients never pay.
/// `completed_user_turns` is the persisted user-row count, i.e. completed
/// turns.
pub(crate) fn should_generate_title(
    client_type: Option<&str>,
    title_source: Option<TitleSource>,
    completed_user_turns: usize,
) -> bool {
    title_source == Some(TitleSource::Auto)
        && is_interactive_client(client_type)
        && (completed_user_turns == AUTO_TITLE_FIRST_TURN
            || completed_user_turns == AUTO_TITLE_REGENERATE_TURN)
}

/// Completed user turns in a session: one user row per admitted turn.
pub(crate) fn completed_user_turns(session: &Session) -> usize {
    session
        .messages
        .iter()
        .filter(|message| matches!(message, Message::User { .. }) && !message.is_runtime_note())
        .count()
}

fn user_text(content: &[Content]) -> Option<String> {
    content
        .iter()
        .find_map(|content| content.as_text().map(str::to_string))
}

fn assistant_text(content: &[Content]) -> Option<String> {
    let text = content
        .iter()
        .filter_map(|content| match content {
            Content::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("");
    (!text.is_empty()).then_some(text)
}

/// Bounded, preamble-stripped conversation context for the titling model.
/// Continuation preambles (`<!--earlier-->` blocks, rollover notices) and
/// injected turn-prep layers are stripped so the model sees the operator's
/// own words, then the transcript is trimmed to its last
/// [`EXCERPT_MAX_CHARS`] characters.
pub(crate) fn conversation_excerpt(session: &Session) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut total = 0usize;
    for message in session.messages.iter().rev() {
        let (role, raw) = match message {
            Message::User { content, .. } if !message.is_runtime_note() => {
                ("User", user_text(content))
            }
            Message::Assistant(assistant) => ("Assistant", assistant_text(&assistant.content)),
            _ => continue,
        };
        let Some(raw) = raw else {
            continue;
        };
        let cleaned = strip_continuation_preamble(&raw).trim();
        if cleaned.is_empty() {
            continue;
        }
        let mut body = strip_injected_turn_prep(cleaned).trim().to_string();
        if body.chars().count() > EXCERPT_PER_MESSAGE_MAX_CHARS {
            body = body.chars().take(EXCERPT_PER_MESSAGE_MAX_CHARS).collect();
        }
        let part = format!("{role}: {body}");
        if total + part.len() > EXCERPT_MAX_CHARS && !parts.is_empty() {
            break;
        }
        total += part.len();
        parts.push(part);
    }
    parts.reverse();
    parts.join("\n\n")
}

/// System instructions for the titling call.
pub(crate) fn title_system_prompt() -> &'static str {
    "You write concise session titles. Reply with ONLY a 3-7 word title for the \
     conversation: plain words, no quotes, no trailing punctuation, no explanation."
}

/// User message for the titling call: instructions plus the excerpt.
pub(crate) fn title_user_prompt(excerpt: &str) -> String {
    format!(
        "Write the session title for this conversation. Reply with the title only.\n\n{excerpt}"
    )
}

/// Normalize a model reply into a short title: keep the first non-empty line,
/// drop surrounding quotes and trailing punctuation, collapse whitespace, and
/// cap at seven words.
fn normalize_generated_title(generated: &str) -> Option<String> {
    let line = strip_continuation_preamble(generated)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    let line = line
        .trim_matches(|c| c == '"' || c == '\'')
        .trim()
        .trim_end_matches(['.', '!', '?', ':', ';', ','])
        .trim();
    let mut words: Vec<&str> = line.split_whitespace().collect();
    if words.len() > 7 {
        words.truncate(7);
    }
    let title = words.join(" ");
    (!title.is_empty()).then_some(title)
}

/// Write a generated title onto `session`, honoring ownership: only a session
/// whose [`Session::title_source`] is STILL [`TitleSource::Auto`] may be
/// relabeled — a title the user set while the model was generating is never
/// overwritten. The source stays (or is marked) `auto`. Returns whether the
/// title was written.
pub(crate) fn apply_generated_title(session: &mut Session, generated: &str) -> bool {
    if session.title_source != Some(TitleSource::Auto) {
        return false;
    }
    let Some(title) = normalize_generated_title(generated) else {
        return false;
    };
    session.title = Some(truncate_title(&title));
    session.title_source = Some(TitleSource::Auto);
    true
}

/// Cheapness rank for a ready route: local (free) engines first, then the
/// hosted catalog cheapest-first. [`ModelTier::Internal`] routes are utility
/// models (reserve/auto-review) and never serve background work; the `4` rank
/// is the caller's exclusion marker.
fn cheapness_rank(provider: &str, tier: ModelTier) -> u8 {
    match provider {
        "ollama" | "llama-cpp" | "mesh" => 0,
        _ => match tier {
            ModelTier::Standard => 1,
            ModelTier::Legacy => 2,
            ModelTier::Featured => 3,
            ModelTier::Internal => 4,
        },
    }
}

/// The cheapest configured model that is ready right now, as a qualified
/// `provider/model` alias resolvable through the normal provider-config path.
/// `None` when nothing is ready — background titling is best-effort and never
/// forces a paid call.
pub(crate) fn cheapest_ready_alias(env: &ProviderEnv) -> Option<String> {
    let mut best: Option<(u8, String)> = None;
    for route in model_routes_with_readiness(env) {
        if !route.ready {
            continue;
        }
        let rank = cheapness_rank(&route.provider, route.tier());
        if rank >= 4 {
            continue;
        }
        if best.as_ref().is_none_or(|(best_rank, _)| rank < *best_rank) {
            best = Some((rank, route.id));
        }
    }
    best.map(|(_, id)| id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocean_core::SessionId;

    fn session_with(
        client: Option<&str>,
        title: Option<&str>,
        source: Option<TitleSource>,
    ) -> Session {
        let mut session = Session::new_with_route(
            SessionId::new_v4(),
            "test-model".into(),
            "test-provider".into(),
        );
        session.client_type = client.map(str::to_string);
        session.title = title.map(str::to_string);
        session.title_source = source;
        session
    }

    #[test]
    fn first_completed_reply_fires_once() {
        assert!(should_generate_title(
            Some("tui"),
            Some(TitleSource::Auto),
            1
        ));
        assert!(!should_generate_title(
            Some("tui"),
            Some(TitleSource::Auto),
            2
        ));
        assert!(!should_generate_title(
            Some("tui"),
            Some(TitleSource::Auto),
            3
        ));
    }

    #[test]
    fn regeneration_fires_once_at_turn_six() {
        assert!(should_generate_title(
            Some("surface-web"),
            Some(TitleSource::Auto),
            AUTO_TITLE_REGENERATE_TURN
        ));
        for turns in [2, 3, 4, 5, 7, 20] {
            assert!(
                !should_generate_title(Some("surface-web"), Some(TitleSource::Auto), turns),
                "turn {turns} must not fire"
            );
        }
    }

    #[test]
    fn user_titled_sessions_never_fire() {
        for turns in [1, 6, 9] {
            assert!(!should_generate_title(
                Some("tui"),
                Some(TitleSource::User),
                turns
            ));
        }
    }

    #[test]
    fn untitled_sessions_never_fire() {
        assert!(!should_generate_title(Some("tui"), None, 1));
        assert!(!should_generate_title(Some("tui"), None, 6));
    }

    #[test]
    fn non_interactive_sessions_never_fire() {
        for client in [
            Some("factory"),
            Some("cli"),
            Some("headless"),
            Some("room"),
            None,
        ] {
            for turns in [1, 6] {
                assert!(
                    !should_generate_title(client, Some(TitleSource::Auto), turns),
                    "{client:?} at turn {turns} must not fire"
                );
            }
        }
    }

    #[test]
    fn interactive_surfaces_are_recognized() {
        for client in [
            "tui",
            "surface-web",
            "surface-tauri",
            "acp-zed",
            " leo-voice ",
        ] {
            assert!(is_interactive_client(Some(client)), "{client}");
        }
    }

    #[test]
    fn title_system_prompt_requires_a_plain_three_to_seven_word_title() {
        assert_eq!(
            title_system_prompt(),
            "You write concise session titles. Reply with ONLY a 3-7 word title for the \
             conversation: plain words, no quotes, no trailing punctuation, no explanation."
        );
    }

    #[test]
    fn title_user_prompt_appends_multiline_excerpt_verbatim() {
        let excerpt = "User: ship the patch\n\nAssistant: on it";
        let prompt = title_user_prompt(excerpt);

        assert!(prompt.starts_with(
            "Write the session title for this conversation. Reply with the title only.\n\n"
        ));
        assert!(prompt.ends_with(excerpt));
    }

    #[test]
    fn title_user_prompt_preserves_empty_excerpt() {
        assert_eq!(
            title_user_prompt(""),
            "Write the session title for this conversation. Reply with the title only.\n\n"
        );
    }

    #[test]
    fn generated_title_writes_and_marks_auto() {
        let mut session = session_with(Some("tui"), Some("old echo"), Some(TitleSource::Auto));
        assert!(apply_generated_title(
            &mut session,
            "\"Fix the flaky parser test.\""
        ));
        assert_eq!(session.title.as_deref(), Some("Fix the flaky parser test"));
        assert_eq!(session.title_source, Some(TitleSource::Auto));
    }

    #[test]
    fn generated_title_caps_at_seven_words_and_one_line() {
        let mut session = session_with(Some("tui"), None, Some(TitleSource::Auto));
        assert!(apply_generated_title(
            &mut session,
            "one two three four five six seven eight\nsecond line ignored"
        ));
        assert_eq!(
            session.title.as_deref(),
            Some("one two three four five six seven")
        );
    }

    /// The generation race: the trigger fired while the source was still
    /// `auto`, the user renamed the session while the model was generating,
    /// and the generated title must NOT be written.
    #[test]
    fn generated_title_not_written_when_source_became_user_during_generation() {
        let mut session = session_with(
            Some("tui"),
            Some("first turn echo"),
            Some(TitleSource::Auto),
        );
        session
            .messages
            .push(Message::user_text("rename this session"));
        assert!(should_generate_title(
            session.client_type.as_deref(),
            session.title_source,
            completed_user_turns(&session)
        ));
        // The user renames while the model call is in flight.
        session.set_user_title("My own name");
        assert!(!apply_generated_title(
            &mut session,
            "model generated title"
        ));
        assert_eq!(session.title.as_deref(), Some("My own name"));
        assert_eq!(session.title_source, Some(TitleSource::User));
    }

    #[test]
    fn empty_generated_title_is_ignored() {
        let mut session = session_with(Some("tui"), Some("keep me"), Some(TitleSource::Auto));
        assert!(!apply_generated_title(&mut session, "   \n  "));
        assert_eq!(session.title.as_deref(), Some("keep me"));
    }

    #[test]
    fn excerpt_strips_continuation_preamble_and_turn_prep() {
        let mut session = session_with(Some("tui"), None, Some(TitleSource::Auto));
        session.messages = vec![
            Message::user_text(
                "<!--earlier-->\nThis chat moved to a fresh session.\n<!--/earlier-->\nship the patch",
            ),
            Message::Assistant(ocean_protocol::AssistantMessage {
                content: vec![Content::text("on it")],
                api: "test".into(),
                provider: "test".into(),
                model: "test".into(),
                usage: Default::default(),
                stop_reason: ocean_protocol::StopReason::Stop,
                error_message: None,
                timestamp: 0,
            }),
            Message::user_text("[TUI] what about the linter"),
        ];
        let excerpt = conversation_excerpt(&session);
        assert!(excerpt.contains("User: ship the patch"), "{excerpt}");
        assert!(excerpt.contains("Assistant: on it"), "{excerpt}");
        assert!(excerpt.contains("User: what about the linter"), "{excerpt}");
        assert!(!excerpt.contains("earlier"), "{excerpt}");
        assert!(!excerpt.contains("[TUI]"), "{excerpt}");
    }

    #[test]
    fn a_runtime_note_is_neither_a_turn_nor_part_of_the_excerpt() {
        let mut session = session_with(Some("tui"), None, Some(TitleSource::Auto));
        session.messages = vec![
            Message::user_text("[TUI] ship the patch"),
            Message::runtime_note("3 more rounds."),
        ];
        assert_eq!(completed_user_turns(&session), 1);
        assert_eq!(conversation_excerpt(&session), "User: ship the patch");
    }

    #[test]
    fn cheapness_prefers_local_then_standard_then_legacy_then_featured() {
        assert!(
            cheapness_rank("ollama", ModelTier::Legacy)
                < cheapness_rank("deepseek", ModelTier::Standard)
        );
        assert!(
            cheapness_rank("deepseek", ModelTier::Standard)
                < cheapness_rank("deepseek", ModelTier::Legacy)
        );
        assert!(
            cheapness_rank("deepseek", ModelTier::Legacy)
                < cheapness_rank("openai", ModelTier::Featured)
        );
    }

    #[test]
    fn cheapest_ready_alias_is_none_without_ready_providers() {
        // An empty environment has no credentials, so no catalog route is
        // ready: background titling skips instead of forcing a paid call.
        assert_eq!(cheapest_ready_alias(&ProviderEnv::default()), None);
    }

    fn normalized(raw: &str) -> Option<String> {
        normalize_generated_title(raw)
    }

    #[test]
    fn normalize_takes_first_non_empty_line() {
        assert_eq!(
            normalized("\n\n  Fix login bug\nmore"),
            Some("Fix login bug".to_string())
        );
    }

    #[test]
    fn normalize_strips_surrounding_quotes() {
        assert_eq!(
            normalized("\"Quoted title.\""),
            Some("Quoted title".to_string())
        );
        assert_eq!(
            normalized("'Single quoted'"),
            Some("Single quoted".to_string())
        );
    }

    #[test]
    fn normalize_drops_trailing_punctuation() {
        assert_eq!(normalized("Why?!"), Some("Why".to_string()));
        assert_eq!(normalized("Next steps:;"), Some("Next steps".to_string()));
    }

    #[test]
    fn normalize_collapses_whitespace() {
        assert_eq!(normalized("a   b\tc"), Some("a b c".to_string()));
    }

    #[test]
    fn normalize_caps_title_at_seven_words() {
        assert_eq!(
            normalized("one two three four five six seven eight nine ten"),
            Some("one two three four five six seven".to_string())
        );
        assert_eq!(
            normalized("one two three four five six seven"),
            Some("one two three four five six seven".to_string())
        );
    }

    #[test]
    fn normalize_returns_none_for_blank_or_punctuation_only() {
        assert_eq!(normalized(""), None);
        assert_eq!(normalized("  \n "), None);
        assert_eq!(normalized("\"...\""), None);
    }
}
