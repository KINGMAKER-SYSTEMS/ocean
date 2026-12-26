//! What every client name means, in one table.
//!
//! A turn's `client_type` names the program that sent it, and a chat keeps the
//! name of the client it belongs to. Everything Ocean wants to know about a
//! name is a field of its [`Client`]: add a field, never a second list.
//!
//! A name is only what the sender calls itself. It decides how a chat is shown
//! and which tools suit it, never what the sender may do. Before a person's client
//! goes ahead of a program, the daemon wants proof (`people.rs` there).

use self::HarnessProfile::{Acp, Cli, Tui, Voice, Web};
use crate::SessionKind::{self, Chat, Foreman, Headless};
use serde::{Deserialize, Serialize};

/// Level of client names this Ocean knows, sent as `clients` by `GET /health`.
/// `1` has the three `agentsworld-*` names.
pub const VERSION: u32 = 1;

/// The client of a session that works on a task of another one. Only Ocean itself starts
/// its turns; the name alone gives a sender nothing.
pub const HELPER: &str = "ocean-helper";

/// The flag of a client that has none of its own.
pub const NO_FLAG: &str = "?";

/// Which bundle of tools and output rules a client's turns get. The
/// `harness_profile` module of ocean-agent holds what is in each.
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
    /// Its commands may go on in the background when their call or turn is over.
    /// Only where a person comes back to the chat and reads how they ended.
    pub jobs: bool,
    /// Its agents may give work to helpers, which are sessions of their own. Only where a
    /// person is there to see what comes of it.
    pub helpers: bool,
    /// Ocean may go on with its chats by itself when something that they waited for has
    /// ended. Only where a person sees turns that the client did not send, what they
    /// ask and how to stop them.
    pub woken: bool,
    /// Its turns are offered the actions of the owner's machines. Only screens of
    /// Ocean itself, where the person sees all of a question before they answer.
    pub machines: bool,
    /// Its turns only carry on the chat they arrive in. See [`turn_client`].
    pub wakes: bool,
    /// It shows that a chat waits until a provider answers again, and can stop that.
    /// The chats of other clients get the refusal instead.
    pub waits: bool,
    /// What the agent is told about it: who reads the chat, on what screen, and
    /// what that screen draws. Facts only, at most 150 words; what to do is up
    /// to the base prompt and the tools. Empty: the agent is told nothing. What it says
    /// about components or the browser tools stands on lines of its own.
    pub text: &'static str,
}

impl Client {
    /// [`Self::text`] for an agent that has none of Ocean's tools.
    pub fn text_without_tools(&self) -> String {
        let is_about_tools =
            |line: &&str| line.contains("omponent") || line.contains("browser tool");
        let paragraphs = self.text.trim_end().split("\n\n").map(|paragraph| {
            let lines = paragraph.lines().filter(|line| !is_about_tools(line));
            lines.collect::<Vec<_>>().join("\n")
        });
        let paragraphs: Vec<_> = paragraphs.filter(|text| !text.is_empty()).collect();
        paragraphs.join("\n\n")
    }
}

const PERSON: Client = Client {
    name: "",
    flag: NO_FLAG,
    person: true,
    kind: Some(Chat),
    harness: Cli,
    answers: true,
    jobs: false,
    helpers: false,
    woken: false,
    machines: false,
    wakes: false,
    waits: false,
    text: "This client is new to Ocean. Use plain text.",
};
const PROGRAM: Client = Client {
    person: false,
    kind: Some(Headless),
    answers: false,
    ..PERSON
};
/// A name without a row. Nothing says that nobody can answer there.
const UNKNOWN: Client = Client {
    name: "unknown",
    answers: true,
    ..PROGRAM
};
/// No name at all, as in the oldest chats.
const UNNAMED: Client = Client {
    kind: None,
    text: "",
    ..UNKNOWN
};

/// Every client Ocean knows. A row holds what sets it apart from its group.
#[rustfmt::skip]
pub const CLIENTS: &[Client] = &[
    Client { name: "tui", flag: "TUI", harness: Tui, jobs: true, helpers: true, woken: true, machines: true, waits: true, text: include_str!("clients/tui.md"), ..PERSON },
    Client { name: "acp-zed", flag: "ACP", harness: Acp, jobs: true, helpers: true, text: include_str!("clients/acp-zed.md"), ..PERSON },
    Client { name: "agentsworld-chat", harness: Tui, jobs: true, woken: true, text: include_str!("clients/agentsworld-chat.md"), ..PERSON },
    Client { name: "surface-web", flag: "WEB", harness: Web, jobs: true, helpers: true, woken: true, machines: true, waits: true, text: include_str!("clients/surface-web.md"), ..PERSON },
    Client { name: "surface-tauri", flag: "TAURI", harness: Web, jobs: true, helpers: true, woken: true, machines: true, waits: true, text: include_str!("clients/surface-tauri.md"), ..PERSON },
    Client { name: "surface-extension", flag: "BRWSR", harness: Web, jobs: true, helpers: true, woken: true, machines: true, waits: true, text: include_str!("clients/surface-extension.md"), ..PERSON },
    Client { name: "surface-mobile", flag: "MOBL", woken: true, text: include_str!("clients/surface-mobile.md"), ..PERSON },
    Client { name: "surface-canvas", flag: "CNVS", text: include_str!("clients/surface-canvas.md"), ..PERSON },
    Client { name: "surface-slack", flag: "SLACK", text: include_str!("clients/surface-slack.md"), ..PERSON },
    Client { name: "leo-voice", flag: "VOX", harness: Voice, text: include_str!("clients/leo-voice.md"), ..PERSON },
    Client { name: "call-voice", harness: Voice, text: include_str!("clients/call-voice.md"), ..PERSON },
    // One command, one answer. A person or a script sent it; neither can reply.
    Client { name: "cli", flag: "CLI", kind: Some(Chat), text: include_str!("clients/cli.md"), ..PROGRAM },
    Client { name: "factory", kind: Some(SessionKind::Factory), harness: HarnessProfile::Factory, text: include_str!("clients/factory.md"), ..PROGRAM },
    // AgentsWorld's older name for what a person types, for its background
    // chats and for its wake-ups alike.
    Client { name: "factory-console", kind: Some(Foreman), answers: true, text: include_str!("clients/factory-console.md"), ..PROGRAM },
    Client { name: "agentsworld-thread", kind: Some(Foreman), text: include_str!("clients/agentsworld-thread.md"), ..PROGRAM },
    Client { name: "agentsworld-wake", kind: Some(Foreman), wakes: true, text: include_str!("clients/agentsworld-wake.md"), ..PROGRAM },
    Client { name: "room", answers: true, text: include_str!("clients/room.md"), ..PROGRAM },
    Client { name: "ocean-room", text: include_str!("clients/ocean-room.md"), ..PROGRAM },
    Client { name: "heartbeat", text: include_str!("clients/heartbeat.md"), ..PROGRAM },
    Client { name: "heartbeat-cron", text: include_str!("clients/heartbeat.md"), ..PROGRAM },
    // The bridge writes for a teammate, who answers with the next text.
    Client { name: "ocean-imessage", answers: true, text: include_str!("clients/ocean-imessage.md"), ..PROGRAM },
    Client { name: HELPER, text: include_str!("clients/ocean-helper.md"), ..PROGRAM },
    // The plugin that started helpers before. Its chats are still there, and copies of it that
    // somebody has changed still run.
    Client { name: "ocean-subagent", text: include_str!("clients/ocean-subagent.md"), ..PROGRAM },
    Client { name: "grokbot", answers: true, text: include_str!("clients/grokbot.md"), ..PROGRAM },
    // Ocean's own name for a new chat whose sender gave none.
    Client { name: "headless", text: "", ..UNKNOWN },
    // Older daemons gave this name to every chat they continued after a restart.
    Client { name: "ocean-daemon-restart", wakes: true, ..UNNAMED },
    Client { name: "ocean-wake", wakes: true, ..UNNAMED },
];

/// Which text about its client a turn's agent was given.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientProfile {
    /// The client's name in [`CLIENTS`], or `unknown`.
    pub name: String,
    pub source: ProfileSource,
    /// The first 8 hex digits of the text's SHA-256.
    pub hash: String,
}

/// Where the text about a client comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProfileSource {
    /// [`Client::text`].
    BuiltIn,
    /// `assistants/<FLAG>/system.md`, which takes its place.
    File,
}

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

    /// The integrations of this repository, and its old plugin. Their chats stay
    /// background work, and only two of them can bring an answer back.
    #[test]
    fn programs_that_ship_with_ocean_are_known() {
        for (name, answers) in [
            ("ocean-imessage", true),
            ("grokbot", true),
            ("ocean-subagent", false),
        ] {
            let program = client(Some(name));
            assert_eq!((program.name, program.answers), (name, answers));
            assert!(!program.person && program.kind == Some(Headless), "{name}");
        }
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

    /// A worker or a call has one turn, and nobody would read what comes later.
    #[test]
    fn only_the_chats_of_people_keep_commands_in_the_background() {
        let with_jobs = CLIENTS.iter().filter(|client| client.jobs);
        let with_jobs: Vec<_> = with_jobs.map(|client| client.name).collect();
        let expected = [
            "tui",
            "acp-zed",
            "agentsworld-chat",
            "surface-web",
            "surface-tauri",
            "surface-extension",
        ];
        assert_eq!(with_jobs, expected);
        assert!(!client(Some("somebody-else")).jobs && !client(None).jobs);
    }

    #[test]
    fn helpers_are_sent_only_where_a_person_is_present() {
        let sends = CLIENTS.iter().filter(|client| client.helpers);
        let sends: Vec<_> = sends.map(|client| client.name).collect();
        let expected = [
            "tui",
            "acp-zed",
            "surface-web",
            "surface-tauri",
            "surface-extension",
        ];
        assert_eq!(sends, expected);
        let helper = client(Some(HELPER));
        assert!(!helper.person && !helper.answers && !helper.jobs && !helper.woken);
    }

    /// The bridge to Zed shows only the turns that it sends, and nobody hears what a
    /// call says after it is over.
    #[test]
    fn a_chat_goes_on_by_itself_only_where_a_person_would_see_it() {
        let woken = CLIENTS.iter().filter(|client| client.woken);
        let woken: Vec<_> = woken.map(|client| client.name).collect();
        let expected = [
            "tui",
            "agentsworld-chat",
            "surface-web",
            "surface-tauri",
            "surface-extension",
            "surface-mobile",
        ];
        assert_eq!(woken, expected);
        assert!(CLIENTS.iter().all(|client| client.person || !client.woken));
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

    /// Every turn pays for its text, so it stays short. It says who reads and
    /// on what screen: whether to ask and which tool to use is said elsewhere.
    #[test]
    fn every_client_has_a_short_text_of_its_own() {
        for (at, row) in CLIENTS.iter().enumerate() {
            let name = row.name;
            if ["headless", "ocean-daemon-restart", "ocean-wake"].contains(&name) {
                assert_eq!(row.text, "", "{name} stands for no client");
                continue;
            }
            let words = row.text.split_whitespace().count();
            assert!((1..=150).contains(&words), "{name}: {words} words");
            assert_ne!(row.text, UNKNOWN.text, "{name}");
            // A checkout with CRLF would give another text and another hash.
            assert!(!row.text.contains('\r'), "{name}");
            let again = CLIENTS[..at].iter().any(|other| other.text == row.text);
            assert_eq!(again, name == "heartbeat-cron", "{name}");
            for order in ["unknown client", "fetch,", "without asking"] {
                assert!(!row.text.contains(order), "{name}: {order}");
            }
        }
        assert_eq!(client(None).text, "");
        let new = "This client is new to Ocean. Use plain text.";
        assert_eq!(client(Some("somebody-else")).text, new);
    }

    #[test]
    fn a_text_for_a_model_without_oceans_tools_names_none_of_them() {
        for row in CLIENTS.iter().filter(|row| !row.text.is_empty()) {
            let text = row.text_without_tools();
            for word in ["omponent", "_wait", "browser_", "browser tool", "\n\n\n"] {
                assert!(!text.contains(word), "{}: {word}", row.name);
            }
            // Only whole sentences are left, and who reads the chat is among them.
            assert!(text.ends_with(['.', '`']), "{}: {text}", row.name);
            let first = row.text.split(['.', ':']).next().unwrap();
            assert!(text.starts_with(first), "{}", row.name);
        }
        let web = client(Some("surface-web")).text_without_tools();
        assert!(web.ends_with("raw HTML shows as text."), "{web}");
        let chat = client(Some("agentsworld-chat")).text_without_tools();
        assert!(chat.ends_with("show only the text."), "{chat}");
    }

    /// One program draws the chats of all Surface hosts, and one page those of
    /// both AgentsWorld names.
    #[test]
    fn clients_that_share_a_screen_describe_it_in_the_same_words() {
        let screen = |name| client(Some(name)).text.rsplit("\n\n").next().unwrap();
        for (name, same) in [
            ("surface-web", "surface-tauri"),
            ("surface-web", "surface-extension"),
            ("agentsworld-chat", "factory-console"),
        ] {
            assert!(screen(name).contains("Markdown"), "{name}");
            assert_eq!(screen(name), screen(same));
        }
    }

    #[test]
    fn a_profile_names_its_client_its_source_and_its_text() {
        for (source, name) in [
            (ProfileSource::BuiltIn, "built-in"),
            (ProfileSource::File, "file"),
        ] {
            let profile = ClientProfile {
                name: "tui".into(),
                source,
                hash: "0a1b2c3d".into(),
            };
            let json = serde_json::json!({"name": "tui", "source": name, "hash": "0a1b2c3d"});
            assert_eq!(serde_json::to_value(&profile).unwrap(), json);
            assert_eq!(
                serde_json::from_value::<ClientProfile>(json).unwrap(),
                profile
            );
        }
    }

    #[test]
    fn a_wake_runs_as_the_chat_it_arrives_in_and_renames_nothing() {
        for wake in ["agentsworld-wake", "ocean-daemon-restart", "ocean-wake"] {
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
