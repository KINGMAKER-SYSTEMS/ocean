//! Who hears what a job learned, and when.

use super::*;

const LEARNED: &str = "The parser tests need Python 3.12.";

fn keep(store: &mut SqliteMemoryStore, reach: &NoteReach, message: &str) -> Uuid {
    let job = Uuid::new_v4();
    keep_of(store, reach, message, job);
    job
}

fn keep_of(store: &mut SqliteMemoryStore, reach: &NoteReach, message: &str, job: Uuid) {
    let lessons = lessons_in(message).map(|text| (text.to_owned(), Vec::new()));
    store
        .keep_lessons(reach, lessons.collect(), &job.into(), NOW)
        .unwrap();
}

fn merged(store: &mut SqliteMemoryStore, job: Uuid) -> usize {
    store
        .settle_lessons(job, true, None, Some("abc1234"), NOW + DAY)
        .unwrap()
}

fn not_merged(store: &mut SqliteMemoryStore, job: Uuid) {
    let usable = store.settle_lessons(job, false, None, None, NOW);
    assert_eq!(usable.unwrap(), 0);
}

fn all(store: &mut SqliteMemoryStore, reach: &NoteReach) -> Vec<String> {
    find(store, reach, "")
}

#[test]
fn a_lesson_is_offered_once_its_work_is_merged() {
    let mut store = SqliteMemoryStore::open_in_memory().unwrap();
    let project = store.project_reach(Uuid::new_v4(), None).unwrap();
    let elsewhere = store.project_reach(Uuid::new_v4(), None).unwrap();
    let message = format!("Fixed.\nlesson: {LEARNED}");
    let [good, bad, open] = [(); 3].map(|()| keep(&mut store, &project, &message));

    let nobody_has_one = |store: &mut SqliteMemoryStore| {
        assert_eq!(all(store, &project), [""; 0]);
        assert_eq!(find(store, &project, "parser"), [""; 0]);
        assert_eq!(store.list_notes(&[], 10).unwrap(), []);
        // What an Ocean from before the table of words reads.
        let live = "SELECT count(*) FROM memories WHERE deleted_at IS NULL";
        let live: i64 = store.conn.query_row(live, [], |row| row.get(0)).unwrap();
        assert_eq!(live, 0);
    };
    nobody_has_one(&mut store);
    not_merged(&mut store, bad);
    nobody_has_one(&mut store);
    assert_eq!(merged(&mut store, Uuid::new_v4()), 0);
    nobody_has_one(&mut store);

    assert_eq!(merged(&mut store, good), 1);
    assert_eq!(merged(&mut store, good), 1);
    assert_eq!(all(&mut store, &elsewhere), [""; 0]);
    let query = NoteQuery {
        words: &words("parser python"),
        limit: 5,
        ..NoteQuery::default()
    };
    let found = search(&store, &project, &query, NOW + DAY);
    let [note] = &found[..] else {
        panic!("{found:?}")
    };
    assert_eq!(note.fact.text, LEARNED);
    assert_eq!(note.chat, Some(good.to_string()));
    assert_eq!(
        (note.merged, note.commit.as_deref()),
        (true, Some("abc1234"))
    );
    assert_eq!(note.written_at, NOW + DAY);

    // The last word counts, for each job by itself.
    not_merged(&mut store, open);
    assert_eq!(all(&mut store, &project), [LEARNED]);
    not_merged(&mut store, good);
    nobody_has_one(&mut store);
    assert_eq!(merged(&mut store, good), 1);
    assert_eq!(all(&mut store, &project), [LEARNED]);
}

/// Ten jobs that learned the same must not fill what a chat is told.
#[test]
fn what_many_jobs_learned_is_one_note() {
    let mut store = SqliteMemoryStore::open_in_memory().unwrap();
    let project = store.project_reach(Uuid::new_v4(), None).unwrap();
    let jobs = [LEARNED, LEARNED, "The parser tests need Python 3.13."]
        .map(|text| keep(&mut store, &project, &format!("lesson: {text}")));
    assert_eq!(jobs.map(|job| merged(&mut store, job)), [1, 0, 0]);
    assert_eq!(all(&mut store, &project), [LEARNED]);

    // What one of them knows is still true when the work of another is taken back.
    let other = keep(&mut store, &project, "lesson: Whales sleep.");
    assert_eq!(merged(&mut store, other), 1);
    not_merged(&mut store, other);
    assert_eq!(all(&mut store, &project), [LEARNED]);
    for (job, left) in [
        (jobs[0], LEARNED),
        (jobs[1], "The parser tests need Python 3.13."),
    ] {
        not_merged(&mut store, job);
        assert_eq!(all(&mut store, &project), [left]);
    }
    not_merged(&mut store, jobs[2]);
    assert_eq!(all(&mut store, &project), [""; 0]);
}

/// The next note gets the number of a lesson that another one replaced.
#[test]
fn who_left_a_project_does_not_get_the_note_after_a_lesson() {
    let mut store = SqliteMemoryStore::open_in_memory().unwrap();
    let [project, next] = [(); 2].map(|()| Uuid::new_v4());
    let stays = store.project_reach(project, Some("stays")).unwrap();
    store.project_reach(project, Some("leaves")).unwrap();
    save(&mut store, &stays, "Deploys take an hour.");
    let many = "lesson: Phones charge at noon.\nlesson: Read first.\nlesson: Tabs are out.";
    let job = keep(&mut store, &stays, many);
    let left = store.project_reach(next, Some("leaves")).unwrap();
    keep_of(&mut store, &stays, "lesson: Whales sleep.", job);
    save(&mut store, &stays, "The budget is secret.");
    assert_eq!(all(&mut store, &left), ["Deploys take an hour."]);
}

#[test]
fn a_lesson_that_somebody_changed_is_theirs() {
    let mut store = SqliteMemoryStore::open_in_memory().unwrap();
    let project = store.project_reach(Uuid::new_v4(), None).unwrap();
    let lessons = "lesson: Phones charge at night.\nlesson: Deploys take an hour.\n\
                   lesson: Whales sleep.";
    let job = keep(&mut store, &project, lessons);
    assert_eq!(merged(&mut store, job), 3);
    for (word, edit) in [
        ("phones", MemoryEdit::Forget),
        ("deploys", MemoryEdit::Invalidate),
        ("whales", MemoryEdit::Update("Whales sleep upright.")),
    ] {
        let query = NoteQuery {
            words: &words(word),
            limit: 1,
            ..NoteQuery::default()
        };
        let note = search(&store, &project, &query, NOW).remove(0);
        store
            .edit_note(&project, &note.fact.id, 1, edit, Uuid::nil().into(), NOW)
            .unwrap();
    }
    assert_eq!(merged(&mut store, job), 0);
    not_merged(&mut store, job);
    assert_eq!(all(&mut store, &project), ["Whales sleep upright."]);
}

/// A job that is sent back to its work says at the end what it knows then.
#[test]
fn the_last_message_with_lessons_counts() {
    let mut store = SqliteMemoryStore::open_in_memory().unwrap();
    let project = store.project_reach(Uuid::new_v4(), None).unwrap();
    let other = keep(&mut store, &project, "lesson: Deploys take an hour.");
    let job = keep(&mut store, &project, "lesson: Phones charge at noon.");
    keep_of(&mut store, &project, "lesson: Whales sleep.", job);
    keep_of(&mut store, &project, "Now the tests pass.", job);
    assert_eq!(merged(&mut store, job), 1);
    assert_eq!(all(&mut store, &project), ["Whales sleep."]);
    // What is offered already stays.
    keep_of(&mut store, &project, "lesson: Phones charge at night.", job);
    assert_eq!(merged(&mut store, job), 2);
    assert_eq!(merged(&mut store, other), 1);
    assert_eq!(all(&mut store, &project).len(), 3);
}

#[test]
fn a_lesson_from_a_local_model_is_for_local_chats() {
    let mut store = SqliteMemoryStore::open_in_memory().unwrap();
    let hosted = store.project_reach(Uuid::new_v4(), None).unwrap();
    let local = hosted.clone().for_local_chat(true);
    let message = format!("lesson: {LEARNED}");
    let job = keep(&mut store, &local, &message);
    assert_eq!(merged(&mut store, job), 1);
    assert_eq!(all(&mut store, &hosted), [""; 0]);
    assert_eq!(all(&mut store, &local), [LEARNED]);

    // Another job learned it on a hosted model, so everybody may know.
    let job = keep(&mut store, &hosted, &message);
    assert_eq!(merged(&mut store, job), 1);
    assert_eq!(all(&mut store, &hosted), [LEARNED]);
}

/// It would count in every project, and a Room keeps what is said in it.
#[test]
fn a_job_outside_a_project_keeps_no_lesson() {
    let mut store = SqliteMemoryStore::open_in_memory().unwrap();
    let room = store.trusted_room_scope(&Room("a")).unwrap().into();
    for reach in [personal(), room] {
        let job = keep(&mut store, &reach, "lesson: Whales sleep.");
        assert_eq!(merged(&mut store, job), 0);
        assert_eq!(all(&mut store, &reach), [""; 0]);
    }
}

#[test]
fn a_lesson_is_a_line_that_says_so() {
    let mut store = SqliteMemoryStore::open_in_memory().unwrap();
    let project = store.project_reach(Uuid::new_v4(), None).unwrap();
    let message = "A lesson: not at the start.\n\
                   - **Lesson:** Read `src/*` first.\n\
                   lessons: none\n\
                   lesson:\n\
                   lesson: the password is hunter2\n\
                   > **lesson: *.rs has no tabs.**\n\
                   LESSON: Whales sleep.\n\
                   lesson: One too many.\n\
                   lektion: ä";
    let job = keep(&mut store, &project, message);
    assert_eq!(merged(&mut store, job), 3);
    let mut found = all(&mut store, &project);
    found.sort();
    let expected = ["*.rs has no tabs.", "Read `src/*` first.", "Whales sleep."];
    assert_eq!(found, expected);
}
