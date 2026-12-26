use super::*;

mod lessons;

const NOW: i64 = 1_800_000_000;

struct Room(&'static str);

impl RoomMemoryAdmission for Room {
    fn admitted_room_key(&self) -> &str {
        self.0
    }
}

fn words(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_owned).collect()
}

fn save(store: &mut SqliteMemoryStore, reach: &NoteReach, text: &str) -> RetainedFact {
    save_at(store, reach, text, NOW)
}

fn save_at(store: &mut SqliteMemoryStore, reach: &NoteReach, text: &str, at: i64) -> RetainedFact {
    let source = Uuid::nil().into();
    match store.retain_note(reach, false, text, MemoryKind::Fact, source, at) {
        Ok(Retained::New(fact)) => fact,
        other => panic!("{text}: {other:?}"),
    }
}

/// What a chat gets whose files are all there.
fn search(
    store: &SqliteMemoryStore,
    reach: &NoteReach,
    query: &NoteQuery<'_>,
    now: i64,
) -> Vec<FoundNote> {
    let found = store.find_notes(reach, query, now).unwrap();
    store.take_notes(&found, &HashSet::new(), now).unwrap()
}

/// The texts that a question finds, the best first.
fn find(store: &mut SqliteMemoryStore, reach: &NoteReach, question: &str) -> Vec<String> {
    let query = NoteQuery {
        words: &words(question),
        limit: 25,
        ..NoteQuery::default()
    };
    let found = search(store, reach, &query, NOW).into_iter();
    found.map(|note| note.fact.text).collect()
}

fn personal() -> NoteReach {
    SessionMemoryScope::Operator.into()
}

#[test]
fn two_words_from_different_sentences_find_a_note() {
    let mut store = SqliteMemoryStore::open_in_memory().unwrap();
    let whisper = "The Whisper server is for dictation. It listens on port 8178.";
    let both = "Dictation needs FFmpeg; its server keeps recordings in memory.";
    let reach = personal();
    for text in [
        whisper,
        both,
        "Phones are charged at night.",
        "Port the parser.",
    ] {
        save(&mut store, &reach, text);
    }
    // Every word of its own, in any case and form; more words come first.
    assert_eq!(
        find(&mut store, &reach, "DICTATIONS ports servers")[..2],
        [whisper, both]
    );
    assert_eq!(
        find(&mut store, &reach, "phone"),
        ["Phones are charged at night."]
    );
    assert!(find(&mut store, &reach, "zebra").is_empty());
    // No word is an instruction to the search.
    for tricky in ["\"", "NOT", "port\" OR \"phones", "text:", "*", "a AND"] {
        find(&mut store, &reach, tricky);
    }
    assert_eq!(find(&mut store, &reach, "").len(), 4);
}

#[test]
fn a_search_reads_the_project_first_and_no_other_project() {
    let mut store = SqliteMemoryStore::open_in_memory().unwrap();
    let ours = store.project_reach(Uuid::new_v4(), Some("a")).unwrap();
    let theirs = store.project_reach(Uuid::new_v4(), Some("b")).unwrap();
    save(&mut store, &personal(), "Deploys happen on Friday.");
    save(&mut store, &ours, "Deploys need two approvals.");
    save(&mut store, &theirs, "Deploys of the rival cost money.");
    assert_eq!(
        find(&mut store, &ours, "deploys"),
        ["Deploys need two approvals.", "Deploys happen on Friday."]
    );
    // One with more of the words fits better, wherever it is.
    assert_eq!(
        find(&mut store, &ours, "deploys friday")[0],
        "Deploys happen on Friday."
    );
    assert_eq!(find(&mut store, &ours, "").len(), 2);
    assert_eq!(
        find(&mut store, &personal(), "deploys"),
        ["Deploys happen on Friday."]
    );
}

#[test]
fn a_room_shares_with_nobody() {
    let mut store = SqliteMemoryStore::open_in_memory().unwrap();
    let project = store.project_reach(Uuid::new_v4(), Some("a")).unwrap();
    let rooms = ["one", "two"].map(|key| {
        let scope = store.trusted_room_scope(&Room(key)).unwrap();
        NoteReach::from(scope)
    });
    let all = [personal(), project, rooms[0].clone(), rooms[1].clone()];
    // In reverse, because a project also reads the operator's own.
    for (at, reach) in all.iter().enumerate().rev() {
        save(&mut store, reach, &format!("The budget is number {at}."));
    }
    assert_eq!(
        find(&mut store, &all[2], "budget"),
        ["The budget is number 2."]
    );
    assert_eq!(find(&mut store, &all[3], ""), ["The budget is number 3."]);
    assert_eq!(find(&mut store, &all[0], "budget").len(), 1);
    assert_eq!(find(&mut store, &all[1], "budget").len(), 2);

    let own = store.retain_note(
        &rooms[0],
        true,
        "Mine.",
        MemoryKind::Fact,
        Uuid::nil().into(),
        NOW,
    );
    assert!(matches!(own, Err(MemoryError::BadInput(_))));
    let listed = store.list_notes(&[], 100).unwrap();
    assert_eq!(listed.len(), 2, "{listed:?}");
}

#[test]
fn the_owner_searches_all_notes_but_those_of_rooms_and_forgets_one() {
    let mut store = SqliteMemoryStore::open_in_memory().unwrap();
    let id = Uuid::new_v4();
    let project = store.project_reach(id, None).unwrap();
    let room = NoteReach::from(store.trusted_room_scope(&Room("one")).unwrap());
    let secret = save(&mut store, &room, "The room deploys a phone.");
    let phone = save_at(&mut store, &personal(), "Charge the phone.", NOW - 9);
    let both = save_at(&mut store, &project, "Deployments to a phone.", NOW - 20);
    save(&mut store, &project, "Deploys take an hour.");

    let find = |store: &SqliteMemoryStore, typed| -> Vec<_> {
        let found = store.list_notes(&words(typed), 25).unwrap();
        found.into_iter().map(|note| note.text).collect()
    };
    // More of the words first, then the newest. A word that is not yet whole counts.
    assert_eq!(
        find(&store, "deploy pho"),
        [
            "Deployments to a phone.",
            "Deploys take an hour.",
            "Charge the phone."
        ]
    );
    assert_eq!(find(&store, "deploym"), ["Deployments to a phone."]);
    assert_eq!(find(&store, "zebra"), [""; 0]);
    assert_eq!(find(&store, "\""), [""; 0]);
    assert_eq!(store.list_notes(&words("phone"), 1).unwrap().len(), 1);

    let listed = store.listed_note(&both.id).unwrap().unwrap();
    assert_eq!((listed.project, listed.revision), (Some(id), 1));
    let edit = MemoryEdit::Update("Deployments to two phones.");
    let source = || Uuid::nil().into();
    let edited = store.edit_note(&project, &both.id, 1, edit, source(), NOW);
    assert_eq!(edited.unwrap(), 2);
    // Somebody else changed it since the owner saw it.
    let old = store.forget_listed(&both.id, 1, NOW);
    assert!(matches!(old, Err(MemoryError::Conflict)));
    store.forget_listed(&both.id, 2, NOW).unwrap();
    store.forget_listed(&phone.id, 1, NOW).unwrap();
    assert_eq!(find(&store, ""), ["Deploys take an hour."]);
    for gone in [&both.id, &secret.id] {
        let again = store.forget_listed(gone, 1, NOW);
        assert!(matches!(again, Err(MemoryError::NotFound)));
    }
    assert_eq!(self::find(&mut store, &room, "phone").len(), 1);
}

/// A repository keeps the notes that it could use, whatever its project is later,
/// and passes none of them on.
#[test]
fn a_repository_that_changes_its_project_keeps_its_notes() {
    let mut store = SqliteMemoryStore::open_in_memory().unwrap();
    let [template, product, registered] = [(); 3].map(|()| Uuid::new_v4());
    let other = store.project_reach(template, Some("other copy")).unwrap();
    let before = store.project_reach(template, Some("copy")).unwrap();
    save(&mut store, &other, "The template builds with make.");
    save(&mut store, &before, "The template needs Python.");

    // Its `origin` is another one now.
    let after = store.project_reach(product, Some("copy")).unwrap();
    let kept = save(&mut store, &after, "The product ships on Monday.");
    save(&mut store, &other, "The template is for sale.");
    assert_eq!(find(&mut store, &after, "template").len(), 2);
    assert_eq!(find(&mut store, &other, "product"), [""; 0]);
    let clone = store.project_reach(product, Some("clone")).unwrap();
    assert_eq!(
        find(&mut store, &clone, "template product"),
        ["The product ships on Monday."]
    );
    // What came to the template since then cannot be edited from here either.
    let later = store.list_notes(&[], 100).unwrap();
    let later = later.iter().find(|note| note.text.contains("sale"));
    let id = &later.unwrap().id;
    let forget = |store: &mut SqliteMemoryStore, id| {
        store.edit_note(&after, id, 1, MemoryEdit::Forget, Uuid::nil().into(), NOW)
    };
    assert!(matches!(forget(&mut store, id), Err(MemoryError::NotFound)));

    // Then somebody registers it, and removes that again.
    let known = store.project_reach(registered, Some("copy")).unwrap();
    save(&mut store, &known, "The registered one has a budget.");
    assert_eq!(
        find(&mut store, &known, "template product registered").len(),
        4
    );
    let back = store.project_reach(product, Some("copy")).unwrap();
    assert_eq!(
        find(&mut store, &back, "template product registered").len(),
        4
    );
    assert_eq!(forget(&mut store, &kept.id).unwrap(), 2);
    assert_eq!(find(&mut store, &back, "product"), [""; 0]);
    assert_eq!(find(&mut store, &clone, "template registered"), [""; 0]);
}

/// Somebody registers a folder of a repository as a project of its own.
#[test]
fn a_part_that_becomes_a_project_takes_older_notes_along_and_no_later_one() {
    let mut store = SqliteMemoryStore::open_in_memory().unwrap();
    let [template, whole, part] = [(); 3].map(|()| Uuid::new_v4());
    let before = store.project_reach(template, Some("copy")).unwrap();
    save(&mut store, &before, "The template builds with make.");
    let whole = store.project_reach(whole, Some("copy")).unwrap();
    save(&mut store, &whole, "The product ships on Monday.");

    for _ in 0..2 {
        let moved = (whole.clone(), part, "copy part");
        store.keep_reach(&[moved]).unwrap();
    }
    let part = store.project_reach(part, Some("copy part")).unwrap();
    save(&mut store, &whole, "The product costs ten.");
    save(&mut store, &part, "The part is secret.");
    let mut found = find(&mut store, &part, "");
    found.sort();
    let kept = [
        "The part is secret.",
        "The product ships on Monday.",
        "The template builds with make.",
    ];
    assert_eq!(found, kept);
    assert_eq!(find(&mut store, &whole, "part"), [""; 0]);
    assert_eq!(find(&mut store, &whole, "").len(), 3);
}

#[test]
fn the_same_note_is_saved_once() {
    let mut store = SqliteMemoryStore::open_in_memory().unwrap();
    let project = store.project_reach(Uuid::new_v4(), None).unwrap();
    let text = "The staging database lives on host alpha in region one.";
    let first = save(&mut store, &project, text);
    let mut retain = |personal, text: &str| {
        let source = Uuid::nil().into();
        let kind = MemoryKind::Fact;
        store.retain_note(&project, personal, text, kind, source, NOW)
    };
    let again = retain(
        false,
        "The staging database lives on\nhost alpha in  region one. ",
    );
    assert_eq!(again.unwrap(), Retained::Known(first.clone()));
    let changed = retain(
        false,
        "The staging database lives on host beta in region one.",
    );
    assert_eq!(changed.unwrap(), Retained::Similar(first));
    for new in [
        "The staging database has nightly backups.",
        "Staging: host alpha.",
        "The staging database lives on host alpha in region one, and nobody but the two \
         people who are on call this week may restart it without a word to the others.",
    ] {
        assert!(matches!(retain(false, new), Ok(Retained::New(_))), "{new}");
    }

    // The operator's own notes are for every project, so one in a project is no
    // reason to refuse. The other way round it is.
    let Ok(Retained::New(own)) = retain(true, text) else {
        panic!("a personal copy")
    };
    assert_eq!(retain(true, text).unwrap(), Retained::Known(own));
    let mut elsewhere = |text| {
        let reach = store.project_reach(Uuid::new_v4(), None).unwrap();
        let source = Uuid::nil().into();
        store.retain_note(&reach, false, text, MemoryKind::Fact, source, NOW)
    };
    assert!(matches!(elsewhere(text), Ok(Retained::Known(_))));
    assert!(matches!(
        elsewhere("Staging: host alpha."),
        Ok(Retained::New(_))
    ));
}

/// A chat on a hosted model would send there what it finds.
#[test]
fn what_a_local_chat_saves_is_for_local_chats() {
    let mut store = SqliteMemoryStore::open_in_memory().unwrap();
    let hosted = store.project_reach(Uuid::new_v4(), None).unwrap();
    let local = hosted.clone().for_local_chat(true);
    let counts = |store: &mut SqliteMemoryStore, hosted_finds, local_finds| {
        for question in ["", "lemon"] {
            assert_eq!(find(store, &hosted, question).len(), hosted_finds);
            assert_eq!(find(store, &local, question).len(), local_finds);
        }
    };
    let update = |store: &mut SqliteMemoryStore, reach, note: &RetainedFact, text| {
        let (edit, source) = (MemoryEdit::Update(text), Uuid::nil().into());
        store.edit_note(reach, &note.id, 1, edit, source, NOW)
    };
    let shared = save(&mut store, &hosted, "Lemons are yellow.");
    let secret = save(&mut store, &local, "My lemon tree is a secret.");
    counts(&mut store, 1, 2);
    let edited = update(&mut store, &hosted, &secret, "Which lemon tree?");
    assert!(matches!(edited, Err(MemoryError::NotFound)), "{edited:?}");

    // Nobody hears that a local chat knows the same.
    save(&mut store, &hosted, "My lemon tree is a secret.");
    counts(&mut store, 2, 3);
    // What a local chat makes of a note is as private as a new one.
    update(&mut store, &local, &shared, "My lemons are yellow.").unwrap();
    counts(&mut store, 1, 3);

    let listed = store.list_notes(&[], 10).unwrap();
    let private = listed.iter().filter(|note| note.local_only);
    assert_eq!((listed.len(), private.count()), (3, 2));
}

#[test]
fn a_note_that_may_be_wrong_comes_last() {
    let mut store = SqliteMemoryStore::open_in_memory().unwrap();
    let project = store.project_reach(Uuid::new_v4(), None).unwrap();
    let old = NOW - UNUSED - DAY;
    save_at(&mut store, &project, "The parser reads tokens twice.", old);
    save_at(&mut store, &project, "The parser is slow.", NOW - UNUSED);
    let source = NoteSource {
        files: ["src/parser.rs", "parser.md", "/etc/hosts", "src/../../x"]
            .map(str::to_owned)
            .to_vec(),
        client: Some("tui".into()),
        commit: Some("abc1234".into()),
        session: Uuid::nil(),
        ..NoteSource::default()
    };
    let text = "The parser reads from src/parser.rs and tokens twice.";
    let kind = MemoryKind::Skill;
    store
        .retain_note(&project, false, text, kind, source, NOW)
        .unwrap();
    let find = |gone: &[&str], now| {
        let query = NoteQuery {
            words: &words("parser tokens twice"),
            limit: 25,
            ..NoteQuery::default()
        };
        let found = store.find_notes(&project, &query, now).unwrap();
        let gone = found.gone(|file| {
            // Nobody can tell where another one would be.
            assert_eq!(file, "src/parser.rs");
            gone.contains(&file)
        });
        store.take_notes(&found, &gone, now).unwrap()
    };

    let found = find(&[], NOW);
    let [named, slow, unused] = &found[..] else {
        panic!("{found:?}")
    };
    assert_eq!(named.fact.text, text);
    assert_eq!(named.client.as_deref(), Some("tui"));
    assert_eq!(named.commit.as_deref(), Some("abc1234"));
    assert_eq!(named.chat, Some(Uuid::nil().to_string()));
    assert_eq!((&named.doubt, &slow.doubt), (&None, &None));
    assert_eq!(unused.doubt, Some(Doubt::Unused));

    // It was used, so it counts again. The file of the other one is gone.
    let found = find(&["src/parser.rs"], NOW + 1);
    assert_eq!(found[0].fact.text, "The parser reads tokens twice.");
    assert_eq!(found[2].fact.text, text);
    let gone = Doubt::FileGone("src/parser.rs".into());
    assert_eq!(found[2].doubt.as_ref(), Some(&gone));
}

/// Each question can take long on a slow disk.
#[test]
fn only_files_that_matter_are_looked_for() {
    let mut store = SqliteMemoryStore::open_in_memory().unwrap();
    let project = store.project_reach(Uuid::new_v4(), None).unwrap();
    for n in 0..30 {
        let source = NoteSource {
            files: vec!["src/lib.rs".into(), format!("src/f{n}.rs")],
            ..NoteSource::default()
        };
        let text = format!("Lemon number{n} has{n} words{n} of{n} its{n} own{n}.");
        store
            .retain_note(&project, false, &text, MemoryKind::Fact, source, NOW)
            .unwrap();
    }
    let query = NoteQuery {
        words: &words("lemon"),
        limit: 5,
        ..NoteQuery::default()
    };
    let found = store.find_notes(&project, &query, NOW).unwrap();
    assert_eq!(found.notes.len(), 30);
    // Which one is gone, by the order of the questions, and how many there are.
    for (gone, questions) in [(None, 6), (Some(1), 7), (Some(0), 1)] {
        let asked = std::cell::RefCell::new(Vec::new());
        let lost = found.gone(|file| {
            let mut asked = asked.borrow_mut();
            asked.push(file.to_owned());
            gone == Some(asked.len() - 1)
        });
        let asked = asked.into_inner();
        assert_eq!(asked.len(), questions, "{asked:?}");
        assert_eq!(asked[0], "src/lib.rs");
        assert_eq!(lost, gone.map(|at| asked[at].clone()).into_iter().collect());
    }

    // The three best notes have not been used for half a year, and the next two have lost
    // a file. That gives the same notes as asking for every file.
    let mut found = found;
    for old in &mut found.notes[..3] {
        old.note.doubt = Some(Doubt::Unused);
    }
    let lost_files: Vec<_> = found.notes[3..5]
        .iter()
        .map(|n| n.files[1].clone())
        .collect();
    let is_gone = |file: &str| lost_files.iter().any(|lost| lost == file);
    let asked = std::cell::RefCell::new(HashSet::new());
    let lost = found.gone(|file| {
        assert!(asked.borrow_mut().insert(file.to_owned()), "{file} twice");
        is_gone(file)
    });
    // Those of two notes that lost one, and of five that did not.
    assert_eq!(asked.into_inner().len(), 1 + 2 + 5);
    let every_file = found.notes.iter().flat_map(|found| &found.files);
    let every_lost = every_file.filter(|file| is_gone(file)).cloned().collect();
    assert_eq!(lost, every_lost);
    let taken = store.take_notes(&found, &lost, NOW).unwrap();
    assert!(taken.iter().all(|note| note.doubt.is_none()));
    assert_eq!(taken, store.take_notes(&found, &every_lost, NOW).unwrap());
}

/// The agents of a Room work in different folders.
#[test]
fn a_room_does_not_miss_the_files_of_one_agent() {
    let mut store = SqliteMemoryStore::open_in_memory().unwrap();
    let room = NoteReach::from(store.trusted_room_scope(&Room("one")).unwrap());
    let source = NoteSource {
        files: vec!["src/budget.rs".into()],
        ..NoteSource::default()
    };
    let text = "The budget is in src/budget.rs.";
    store
        .retain_note(&room, false, text, MemoryKind::Fact, source, NOW)
        .unwrap();
    let query = NoteQuery {
        limit: 5,
        ..NoteQuery::default()
    };
    let found = store.find_notes(&room, &query, NOW).unwrap();
    assert_eq!((found.notes.len(), found.name_files()), (1, false));
}

/// The version before knows the table of notes only.
#[test]
fn what_an_older_ocean_writes_is_found() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let store = SqliteMemoryStore::open(file.path()).unwrap();
    let drop_words = "DROP TRIGGER memory_text_added; DROP TRIGGER memory_text_changed;
                      DROP TRIGGER memory_text_removed; DROP TABLE memory_text;";
    store.conn.execute_batch(drop_words).unwrap();
    let insert = |text: &str| {
        let older = Connection::open(file.path()).unwrap();
        let next = "(SELECT count(*) + 1 FROM memories)";
        let sql = format!(
            "INSERT INTO memories (id, scope, owner, kind, body, provenance, trust, seq,
                                   written_at, updated_at)
             VALUES ('n' || {next}, 'operator', 'operator', 'fact', ?1,
                     '{{\"anchors\":[],\"tickets\":[],\"commit_sha\":\"\"}}', 'asserted',
                     {next}, 1, 1)"
        );
        older.execute(&sql, [text]).unwrap();
        older
    };
    // Saved before there was a table of words, one of them not as a note.
    insert(r#"{"text": "Bananas are yellow."}"#);
    insert(r#"{"text": 7}"#);
    insert("no JSON");
    let mut store = SqliteMemoryStore::open(file.path()).unwrap();
    let reach = personal();
    assert_eq!(find(&mut store, &reach, "bananas"), ["Bananas are yellow."]);

    let older = insert(r#"{"text": "Cherries are red."}"#);
    assert_eq!(find(&mut store, &reach, "red"), ["Cherries are red."]);
    older
        .execute(
            "UPDATE memories SET body = '{\"text\": \"Cherries are dark.\"}' WHERE id = 'n4'",
            [],
        )
        .unwrap();
    assert_eq!(find(&mut store, &reach, "dark"), ["Cherries are dark."]);
    assert!(find(&mut store, &reach, "red").is_empty());
    older
        .execute("UPDATE memories SET deleted_at = 1 WHERE id = 'n1'", [])
        .unwrap();
    assert!(find(&mut store, &reach, "bananas").is_empty());
    let version: i64 = older
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, 1, "an older Ocean refuses a higher one");
}

#[test]
fn a_forgotten_note_leaves_no_word_behind() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let mut store = SqliteMemoryStore::open(file.path()).unwrap();
    let reach = personal();
    let note = save(&mut store, &reach, "The launch is called zanzibarino.");
    let there = |word: &str| {
        let bytes = std::fs::read(file.path()).unwrap();
        bytes.windows(word.len()).any(|at| at == word.as_bytes())
    };
    // The index keeps the stem of a word.
    assert!(there("zanzibarin"));
    let forget = MemoryEdit::Forget;
    store
        .edit_note(&reach, &note.id, 1, forget, Uuid::nil().into(), NOW)
        .unwrap();
    assert!(!there("zanzibarin"));
}

#[test]
fn the_tables_come_back_after_a_rollback() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let project = Uuid::new_v4();
    let mut store = SqliteMemoryStore::open(file.path()).unwrap();
    let reach = store.project_reach(project, Some("copy")).unwrap();
    save(&mut store, &reach, "The project uses blue.");
    save(&mut store, &personal(), "The operator likes green.");
    store.prepare_legacy_rollback().unwrap();
    let left: i64 = store
        .conn
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE name LIKE 'memory_text%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(left, 0);
    drop(store);
    let mut store = SqliteMemoryStore::open(file.path()).unwrap();
    assert_eq!(find(&mut store, &reach, "blue green").len(), 2);
}

/// What `recall` found nothing for before: whole questions, among as many notes as
/// a store has after half a year.
#[test]
fn questions_find_their_notes() {
    let notes = include_str!("questions.txt").lines();
    let notes: Vec<_> = notes.map(|line| line.split_once(" | ").unwrap()).collect();
    let mut store = SqliteMemoryStore::open_in_memory().unwrap();
    let reach = personal();
    for (_, text) in &notes {
        save(&mut store, &reach, text);
    }
    let parts = ["parser", "daemon", "terminal", "installer", "scheduler"];
    let facts = [
        "reads its settings from a file on every start",
        "writes a log line for every request that fails",
        "keeps the last ten results and drops the older ones",
        "was moved to a crate of its own in spring",
        "must not run twice on one computer",
        "asks for a token before it answers",
        "needs four gigabytes of free space for a build",
        "has tests that start a server on a free port",
        "sends its version with every answer",
        "stops after thirty seconds without a word",
    ];
    for (number, part) in parts.iter().enumerate() {
        for (at, fact) in facts.iter().enumerate() {
            let source = Uuid::nil().into();
            let text = format!("Job {number}{at}: the {part} {fact}.");
            let _ = store.retain_note(&reach, false, &text, MemoryKind::Fact, source, NOW);
        }
    }
    let missed: Vec<_> = notes
        .iter()
        .filter(|(question, text)| {
            let found = find(&mut store, &reach, question);
            !found.iter().take(5).any(|one| one == text)
        })
        .collect();
    assert_eq!(notes.len(), 20);
    assert!(missed.len() <= 4, "{missed:#?}");
}
