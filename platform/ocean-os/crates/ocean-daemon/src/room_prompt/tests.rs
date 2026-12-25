use super::*;
use chrono::Utc;
use ocean_core::{RoomArtifactKind, RoomMessageKind, RoomParticipantKind};
use ocean_store::{ArtifactChange, RoomStore as _, RoomWriter, SummaryWrite};

fn newest(rows: impl IntoIterator<Item = RoomMessage>) -> RoomContext {
    RoomContext {
        newest: rows.into_iter().collect(),
        ..RoomContext::default()
    }
}

fn helper() -> RoomParticipant {
    RoomParticipant {
        id: "helper".into(),
        display_name: "Helper".into(),
        kind: RoomParticipantKind::Agent,
    }
}

struct Room {
    store: RoomWriter,
    key: RoomKey,
}

impl Room {
    fn new() -> Self {
        let mut store = RoomWriter::open_in_memory().unwrap();
        let key = RoomKey::new("launch");
        store
            .create(key.clone(), "Launch", None, Utc::now())
            .unwrap();
        let ann = RoomParticipant {
            id: "ann".into(),
            kind: RoomParticipantKind::Human,
            display_name: "Ann".into(),
        };
        store.add_participant(&key, ann, Utc::now()).unwrap();
        Self { store, key }
    }

    fn say(&mut self, body: &str, thread: Option<u64>) -> u64 {
        self.store
            .append_message_threaded(
                &self.key,
                "ann",
                RoomParticipantKind::Human,
                RoomMessageKind::Message,
                body,
                Utc::now(),
                thread,
                None,
            )
            .unwrap()
            .seq
    }

    fn note(&mut self, id: &str, body: &str, pinned: bool) {
        let note = RoomArtifactKind::Note;
        self.store
            .create_artifact(&self.key, id, note, id, body, "ann", Utc::now())
            .unwrap();
        if pinned {
            let pin = ArtifactChange {
                pinned: Some(true),
                ..Default::default()
            };
            self.store
                .amend_artifact(&self.key, id, 1, pin, "ann", Utc::now())
                .unwrap();
        }
    }

    fn summary(&mut self, body: &str, covers_seq: u64) {
        let write = SummaryWrite {
            previous: None,
            body: Some(body),
            covers_seq,
            author: None,
        };
        self.store
            .write_room_summary(&self.key, write, Utc::now())
            .unwrap();
    }

    fn file(&mut self, name: &str, byte_len: u64) {
        self.store
            .add_attachment(
                &self.key,
                &format!("{byte_len:032x}"),
                name,
                "application/pdf",
                byte_len,
                "digest",
                "ann",
                Utc::now(),
            )
            .unwrap();
    }

    /// The prompt of an agent with this right that message `ask` woke.
    fn prompt(&self, policy: ContextPolicy, ask: u64) -> String {
        let context = read(&self.store, &self.key, policy, Some(ask)).unwrap();
        compose(
            &self.key,
            &helper(),
            &context,
            ask,
            AdmissionTrigger::Mention,
            "run-1",
        )
    }
}

#[test]
fn an_agent_reads_what_its_right_allows_and_no_more() {
    let mut room = Room::new();
    let old = room.say("we launch from Berlin", None);
    room.note("House rules", "Only Ann ships", true);
    room.note("Loose note", "nobody pinned this", false);
    room.summary("Berlin was chosen over Lisbon", old);
    room.file("plan.pdf", 12_345);
    let ask = room.say("@helper who ships?", None);

    let history = room.prompt(ContextPolicy::RoomHistory, ask);
    let recent = room.prompt(ContextPolicy::RoomRecent, ask);
    let invocation = room.prompt(ContextPolicy::InvocationOnly, ask);
    for (text, who) in [
        ("## House rules\nOnly Ann ships", [true, true, false]),
        ("plan.pdf (12 KB)", [true, true, false]),
        ("we launch from Berlin", [true, true, false]),
        ("Berlin was chosen over Lisbon", [true, false, false]),
        ("nobody pinned this", [false, false, false]),
        ("ann: @helper who ships?  «— mention", [true, true, true]),
    ] {
        let seen = [&history, &recent, &invocation].map(|prompt| prompt.contains(text));
        assert_eq!(seen, who, "{text}");
    }
    assert!(history.contains(&format!("summary of the room up to #{old} ---")));
}

/// A member may pin the summary like any note. It still covers messages that an
/// agent without the right to the history may not read.
#[test]
fn pinning_the_summary_shows_it_to_nobody_new() {
    let mut room = Room::new();
    let old = room.say("before", None);
    room.summary("secret of the past", old);
    let pin = ArtifactChange {
        pinned: Some(true),
        ..Default::default()
    };
    room.store
        .amend_artifact(&room.key, ROOM_SUMMARY_ID, 1, pin, "ann", Utc::now())
        .unwrap();
    let ask = room.say("@helper hello", None);
    assert!(!room
        .prompt(ContextPolicy::RoomRecent, ask)
        .contains("secret of the past"));
    let history = room.prompt(ContextPolicy::RoomHistory, ask);
    assert_eq!(history.matches("secret of the past").count(), 1);
}

#[test]
fn a_full_room_fits_and_the_message_that_asks_is_never_cut() {
    let mut room = Room::new();
    for i in 0..5 {
        room.note(&format!("note-{i}"), &"n".repeat(5_000), true);
    }
    for i in 0..60 {
        room.file(&format!("file-{i}-{}.pdf", "f".repeat(80)), i + 1);
    }
    let root = room.say(&"root ".repeat(10_000), None);
    room.summary(&"s".repeat(9_000), root);
    for i in 0..60 {
        room.say(&format!("reply-{i} {}", "r".repeat(3_000)), Some(root));
        room.say(&format!("talk-{i} {}", "t".repeat(3_000)), None);
    }
    let long = format!("@helper {} END", "please ".repeat(5_000));
    let ask = room.say(&long, Some(root));
    room.say("the very latest", None);

    let prompt = room.prompt(ContextPolicy::RoomHistory, ask);
    assert!(prompt.contains(&long), "the request stands there whole");
    let around = prompt.chars().count() - long.chars().count();
    assert!((20_000..26_000).contains(&around), "{around} characters");
    for part in [
        "pinned notes",
        "summary of the room",
        "files, newest first",
        "the thread you were called in",
        "recent room transcript",
    ] {
        assert!(prompt.contains(&format!("--- {part}")), "{part} is missing");
    }
    assert!(prompt.contains("the very latest"));
    assert!(prompt.contains("reply-59") && !prompt.contains("reply-0 "));
    assert!(prompt.contains("more characters]"));
    // What changes with every turn stands behind what does not.
    let order: Vec<_> = [
        "## note-0",
        "ssss",
        "file-59",
        "root root",
        "the very latest",
        "Room agent run: run-1",
    ]
    .iter()
    .map(|text| prompt.find(text).unwrap_or_else(|| panic!("{text}")))
    .collect();
    assert!(order.is_sorted(), "{order:?}");
}

#[test]
fn an_empty_room_has_no_empty_parts() {
    let mut room = Room::new();
    let ask = room.say("@helper hello", None);
    let prompt = room.prompt(ContextPolicy::RoomHistory, ask);
    assert_eq!(prompt.matches("--- ").count(), 2, "{prompt}");
}

#[test]
fn room_prompt_distinguishes_scheduled_wakes_from_mentions() {
    let room = RoomKey::new("scheduled");
    let agent = RoomParticipant {
        id: "helper".into(),
        display_name: "Helper".into(),
        kind: RoomParticipantKind::Agent,
    };
    let context = newest([RoomMessage {
        seq: 7,
        author_id: "helper".into(),
        author_kind: RoomParticipantKind::Agent,
        kind: RoomMessageKind::Message,
        body: "Previous update".into(),
        created_at: Utc::now(),
        federated: None,
        thread_parent_seq: None,
        session_id: None,
        attachment_id: None,
    }]);
    let scheduled = compose(
        &room,
        &agent,
        &context,
        7,
        AdmissionTrigger::Schedule,
        "scheduled-run",
    );
    assert!(scheduled.contains("scheduled wake requested by your owner"));
    assert!(scheduled.contains("Carry out your standing instructions"));
    assert!(scheduled.contains("Previous update"));
    assert!(scheduled.contains("new top-level message"));
    assert!(scheduled
        .lines()
        .any(|line| line == "Room agent run: scheduled-run"));
    assert!(!scheduled.contains("You were just @-mentioned"));
    assert!(!scheduled.contains("«— mention"));
    let mention = compose(
        &room,
        &agent,
        &context,
        7,
        AdmissionTrigger::Mention,
        "mention-run",
    );
    assert!(mention.contains("You were just @-mentioned"));
    assert!(mention.contains("«— mention"));
    assert!(!mention.contains("scheduled wake"));
    let empty = compose(
        &room,
        &agent,
        &context,
        SCHEDULED_TURN_SEQ,
        AdmissionTrigger::Schedule,
        "empty-run",
    );
    assert!(empty.contains("scheduled wake"));
    assert!(empty
        .lines()
        .any(|line| line == "Room agent run: empty-run"));
    assert!(!empty.contains("«— mention"));
}
