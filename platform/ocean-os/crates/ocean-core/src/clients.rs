//! What every client name means, in one table.
//!
//! A turn's `client_type` names the program that sent it, and a chat keeps the
//! name of the client it belongs to. Everything Ocean wants to know about a
//! name is a field of its [`Client`]: add a field, never a second list.
//!
//! A name is only what the sender calls itself. It decides how a chat is shown
//! and which tools suit it, never what the sender may do.

use self::HarnessProfile::{Acp, Cli, Tui, Voice, Web};
use crate::SessionKind::{self, Chat, Foreman, Headless};

/// Level of client names this Ocean knows, sent as `clients` by `GET /health`.
/// `1` has the three `agentsworld-*` names.
pub const VERSION: u32 = 1;

/// The flag of a client that has none of its own.
pub const NO_FLAG: &str = "?";

/// Which bundle of tools and output rules a client's turns get. The daemon's
/// `harness_profile` module holds what is in each.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessProfile {
    /// Ocean's terminal and AgentsWorld's chat.
    Tui,
    /// AgentsWorld's factory workers.
    Factory,
    /// The Ocean Surface hosts: browser/PWA, Chrome extension, Tauri desktop.
    Web,
    /// Spoken turns.
    Voice,
    /// The CLI, and every client without a bundle of its own.
    Cli,
    /// Agent Client Protocol bridge (`ocean-acp`, currently Zed).
    Acp,
}

/// What Ocean knows about one client name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Client {
    pub name: &'static str,
    /// Stamped as `[FLAG]` on every message, and the folder of the client's
    /// text file, `assistants/<FLAG>/system.md`.
    pub flag: &'static str,
    /// A person types or speaks here.
    pub person: bool,
    /// Where its chats stand in a list. `None`: the name does not say whose
    /// chat it is, so the messages typed in it decide.
    pub kind: Option<SessionKind>,
    pub harness: HarnessProfile,
    /// `false` when nobody can answer a question the agent asks.
    pub answers: bool,
    /// Its turns only carry on the chat they arrive in. See [`turn_client`].
    pub wakes: bool,
}

const PERSON: Client = Client {
    name: "",
    flag: NO_FLAG,
    person: true,
    kind: Some(Chat),
    harness: Cli,
    answers: true,
    wakes: false,
};
const PROGRAM: Client = Client {
    person: false,
    kind: Some(Headless),
    answers: false,
    ..PERSON
};
/// A name without a row. Nothing says that nobody can answer there.
const UNKNOWN: Client = Client {
    answers: true,
    ..PROGRAM
};
/// No name at all, as in the oldest chats.
const UNNAMED: Client = Client {
    kind: None,
    ..UNKNOWN
};

/// Every client Ocean knows. A row holds what sets it apart from its group.
#[rustfmt::skip]
pub const CLIENTS: &[Client] = &[
    Client { name: "tui", flag: "TUI", harness: Tui, ..PERSON },
    Client { name: "acp-zed", flag: "ACP", harness: Acp, ..PERSON },
    Client { name: "agentsworld-chat", harness: Tui, ..PERSON },
    Client { name: "surface-web", flag: "WEB", harness: Web, ..PERSON },
    Client { name: "surface-tauri", flag: "TAURI", harness: Web, ..PERSON },
    Client { name: "surface-extension", flag: "BRWSR", harness: Web, ..PERSON },
    Client { name: "surface-mobile", flag: "MOBL", ..PERSON },
    Client { name: "surface-canvas", flag: "CNVS", ..PERSON },
    Client { name: "surface-slack", flag: "SLACK", ..PERSON },
    Client { name: "leo-voice", flag: "VOX", harness: Voice, ..PERSON },
    Client { name: "call-voice", harness: Voice, ..PERSON },
    // One command, one answer. A person or a script sent it; neither can reply.
    Client { name: "cli", flag: "CLI", kind: Some(Chat), ..PROGRAM },
    Client { name: "factory", kind: Some(SessionKind::Factory), harness: HarnessProfile::Factory, ..PROGRAM },
    // AgentsWorld's older name for what a person types, for its background
    // chats and for its wake-ups alike.
    Client { name: "factory-console", kind: Some(Foreman), answers: true, ..PROGRAM },
    Client { name: "agentsworld-thread", kind: Some(Foreman), ..PROGRAM },
    Client { name: "agentsworld-wake", kind: Some(Foreman), wakes: true, ..PROGRAM },
    Client { name: "room", answers: true, ..PROGRAM },
    Client { name: "ocean-room", answers: true, ..PROGRAM },
    Client { name: "heartbeat", ..PROGRAM },
    Client { name: "heartbeat-cron", ..PROGRAM },
    // Older daemons gave this name to every chat they continued after a restart.
    Client { name: "ocean-daemon-restart", wakes: true, ..UNNAMED },
];

/// What a client name means. `ocean-room/<id>` is found by the part before the
/// slash.
pub fn client(name: Option<&str>) -> &'static Client {
    let Some(name) = name else {
        return &UNNAMED;
    };
    let name = name.split_once('/').map_or(name, |(before, _)| before);
    CLIENTS
        .iter()
        .find(|client| client.name == name)
        .unwrap_or(&UNKNOWN)
}

/// The client a turn runs as in the chat `chat`: its sender, but a wake runs as
/// the chat it arrives in. Text and tools then stay as they were, and so does
/// the cached start of the prompt.
pub fn turn_client<'a>(chat: Option<&'a str>, sender: Option<&'a str>) -> Option<&'a str> {
    if client(sender).wakes {
        chat
    } else {
        sender
    }
}

/// The client the chat `chat` belongs to after a turn from `sender`. The last
/// sender names it, but a wake never does, and a program does not take a
/// person's chat.
pub fn chat_client<'a>(chat: Option<&'a str>, sender: Option<&'a str>) -> Option<&'a str> {
    let unnamed = sender.is_none_or(|name| name.trim().is_empty());
    let from = client(sender);
    if unnamed || from.wakes || (client(chat).person && !from.person) {
        chat
    } else {
        sender
    }
}

/// Whether `tag` is a flag Ocean stamps on messages, or once did: `GUI` was a
/// desktop client that is gone, and saved chats still carry it.
pub fn is_flag(tag: &str) -> bool {
    [NO_FLAG, "GUI"].contains(&tag) || CLIENTS.iter().any(|client| client.flag == tag)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::is_interactive_session;

    /// Flags and harness are part of the prompts of saved chats, and the flag
    /// names a client's text file: a change here costs every one of them.
    #[test]
    fn known_names_keep_their_flag_harness_and_place_in_the_list() {
        for (name, flag, harness, listed) in [
            ("tui", "TUI", Tui, true),
            ("acp-zed", "ACP", Acp, true),
            ("surface-web", "WEB", Web, true),
            ("surface-tauri", "TAURI", Web, true),
            ("surface-extension", "BRWSR", Web, true),
            ("surface-mobile", "MOBL", Cli, true),
            ("surface-canvas", "CNVS", Cli, true),
            ("surface-slack", "SLACK", Cli, true),
            ("leo-voice", "VOX", Voice, true),
            ("cli", "CLI", Cli, true),
            ("factory", "?", HarnessProfile::Factory, false),
            ("factory-console", "?", Cli, false),
            ("room", "?", Cli, false),
            ("heartbeat", "?", Cli, false),
            ("headless", "?", Cli, false),
            ("surface-gpui", "?", Cli, false),
            ("", "?", Cli, false),
        ] {
            let client = client(Some(name));
            assert_eq!((client.flag, client.harness), (flag, harness), "{name}");
            assert_eq!(client.kind == Some(Chat), listed, "{name}");
        }
        assert_eq!(client(None).flag, "?");
        assert_eq!(client(None).harness, Cli);
    }

    /// A call was a person's for titles and nobody's for the lists of chats.
    #[test]
    fn a_call_is_a_persons_chat_everywhere() {
        let call = client(Some("call-voice"));
        assert!(call.person && call.answers);
        assert_eq!(call.harness, client(Some("leo-voice")).harness);
        assert!(is_interactive_session(Some(call.name), 0, "/tmp/project"));
    }

    #[test]
    fn agentsworld_names_tell_a_person_from_its_background_work() {
        let [chat, thread, wake, before] = [
            "agentsworld-chat",
            "agentsworld-thread",
            "agentsworld-wake",
            "factory-console",
        ]
        .map(|name| client(Some(name)));
        assert!(chat.person && chat.answers);
        assert_eq!((chat.kind, chat.harness), (Some(Chat), Tui));
        for program in [thread, wake] {
            assert!(!program.person && !program.answers);
            assert_eq!(program.kind, Some(Foreman));
        }
        assert!(wake.wakes && !thread.wakes);
        assert_eq!((before.kind, before.person), (Some(Foreman), false));
        assert!(before.answers, "a person may have typed it");
    }

    #[test]
    fn a_name_with_a_slash_is_found_by_its_first_part() {
        assert_eq!(client(Some("ocean-room/planning/2")).name, "ocean-room");
        for name in ["/tui", "agentsworld/worker", "tuissimo", " tui"] {
            assert_eq!(client(Some(name)), &UNKNOWN, "{name}");
        }
    }

    #[test]
    fn rows_are_unique_and_no_person_is_a_wake() {
        for (at, row) in CLIENTS.iter().enumerate() {
            assert!(!CLIENTS[..at].iter().any(|r| r.name == row.name));
            assert!(!row.name.contains('/') && !(row.person && row.wakes));
        }
    }

    #[test]
    fn a_wake_runs_as_the_chat_it_arrives_in_and_renames_nothing() {
        for wake in ["agentsworld-wake", "ocean-daemon-restart"] {
            for chat in [None, Some("tui"), Some("agentsworld-thread"), Some("mine")] {
                assert_eq!(turn_client(chat, Some(wake)), chat);
                assert_eq!(chat_client(chat, Some(wake)), chat);
            }
        }
        for sender in [None, Some(""), Some("tui"), Some("heartbeat")] {
            assert_eq!(turn_client(Some("surface-web"), sender), sender);
        }
    }

    #[test]
    fn only_a_persons_client_renames_a_persons_chat() {
        let phone = Some("surface-mobile");
        let program = Some("agentsworld-thread");
        assert_eq!(chat_client(Some("tui"), phone), phone);
        assert_eq!(chat_client(program, phone), phone, "typing takes it over");
        for sender in ["agentsworld-thread", "factory-console", "cli", "mine"] {
            assert_eq!(chat_client(phone, Some(sender)), phone, "{sender}");
            for chat in [None, Some("headless"), Some("factory")] {
                assert_eq!(chat_client(chat, Some(sender)), Some(sender));
            }
        }
        for unnamed in [None, Some(""), Some("  ")] {
            assert_eq!(chat_client(program, unnamed), program);
        }
    }

    #[test]
    fn flags_of_every_client_and_of_old_chats_are_recognised() {
        for tag in ["TUI", "BRWSR", "MOBL", "GUI", "?"] {
            assert!(is_flag(tag), "{tag}");
        }
        for tag in ["TODO", "tui", "", "TUI "] {
            assert!(!is_flag(tag), "{tag}");
        }
    }
}
