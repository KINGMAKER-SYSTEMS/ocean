//! Turns that are taken back.

use ocean_agent_sdk::undo::{FileChange, UndoAction, UndoPlan};

use super::super::plan::Step;
use super::super::{files as project_files, Refusal};
use super::*;

impl World {
    /// Plans to take these calls' turns back, and does it.
    pub(super) async fn undo(&self, calls: &[&RecordedCall]) -> UndoPlan {
        let turns: Vec<Uuid> = calls.iter().map(|call| call.turn).collect();
        self.undo_turns(calls[0].session, &turns).await
    }

    async fn undo_turns(&self, chat: Uuid, turns: &[Uuid]) -> UndoPlan {
        let plan = self.store.plan_undo(chat, turns).await.unwrap();
        let done = self.store.undo(chat, turns, &plan.digest).await.unwrap();
        assert_eq!(done.files, plan.files);
        done
    }

    async fn sh_call(&self, chat: Uuid, script: &str) -> RecordedCall {
        let call = self.call(chat, "bash", || self.sh(script)).await;
        call.expect("the script changes something")
    }

    fn read(&self, path: &str) -> String {
        std::fs::read_to_string(self.project.join(path)).unwrap()
    }
}

fn actions(plan: &UndoPlan) -> Vec<(&str, UndoAction)> {
    let files = plan.files.iter();
    files.map(|file| (&file.path[..], file.action)).collect()
}

/// The files that the plan leaves alone, and why.
fn alone(plan: &UndoPlan) -> Vec<(&str, &str)> {
    let files = plan.left_alone.iter();
    files.map(|f| (&f.path[..], &f.reason[..])).collect()
}

#[tokio::test]
async fn a_turn_comes_back_byte_for_byte_and_so_does_the_undo() {
    let world = World::new(&[("a.txt", "one\n"), ("sub/b.txt", "one\ntwo\n")]);
    difficult_files(&world);
    world.write("swap", "a file\n");
    world.write("tree/x/y", "in a folder\n");
    world.write("tree/z", "in a folder\n");
    world.write("moved/x", "in a folder\n");
    world.write("moved/y/z", "in a folder\n");
    world.write(
        "script.sh",
        "for n in $(seq 20); do echo $n > made/$n; done\n",
    );
    world.write(".gitignore", "*.log\n");
    world.git(&["add", "a.txt"]);
    let index = world.project.join(".git/index");
    let (before, git_before) = (files(&world.project), std::fs::read(&index).unwrap());

    let (chat, turn) = (Uuid::new_v4(), Uuid::new_v4());
    let recorder = world.store.recorder(chat, turn, &world.project, "do it");
    for script in [
        "sed s/one/three/ sub/b.txt > b && cat b > sub/b.txt && rm b",
        "rm crlf.txt binary && rm -r deep",
        "mv mixed.txt moved.txt && mv run.sh sub/",
        "mkdir made && sh script.sh",
        "chmod +x lines.txt && ln -sfn elsewhere link && rm dangling && echo x > dangling",
        "rm swap && mkdir swap && echo x > swap/inside && rm -r tree && echo x > tree",
        "mkdir ../shared && mv moved ../shared && ln -s ../shared/moved moved",
        "mkdir same && mv sub/run.sh same && rm -r sub && ln -s same sub",
        "echo log > new.log; printf 'more\\r\\n' >> wide.utf16; echo x > -dash",
    ] {
        let call = recorder.before("bash", "call").await.unwrap();
        world.sh(script);
        drop(call);
    }
    world.store.settle().await;
    let after = files(&world.project);
    assert!(differences(&before, &after).len() > 35);

    let done = world.undo_turns(chat, &[turn]).await;
    std::fs::remove_file(world.project.join("new.log")).unwrap();
    let expect_log = [("new.log", "Git ignores it, so Ocean has no copy")];
    assert_eq!(alone(&done), expect_log);
    let modes = "Deleted files come back with the usual permissions.";
    assert_eq!(done.stays.last().unwrap(), modes);
    assert_eq!(files(&world.project), before);
    assert_eq!(std::fs::read(&index).unwrap(), git_before);
    // Nothing else is left, not even an empty folder.
    assert!(!world.project.join("made").exists());
    let names = std::fs::read_dir(&world.project).unwrap();
    let names: Vec<_> = names.map(|entry| entry.unwrap().file_name()).collect();
    assert!(!names
        .iter()
        .any(|n| n.to_str().unwrap().starts_with(".ocean-undo")));

    // The undo is a turn of its own.
    let undo = done.undo_turn_id.unwrap();
    let listed = world.store.turns(chat).await.unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(
        (listed[0].turn_id, &listed[0].undoes[..]),
        (undo, &[turn][..])
    );
    assert_eq!((listed[1].turn_id, listed[1].taken_back), (turn, true));
    assert_eq!(listed[0].prompt, "do it");
    let again = world.store.plan_undo(chat, &[turn]).await.unwrap();
    assert_eq!(again.files, []);
    let again = world.store.undo(chat, &[turn], &again.digest).await;
    assert_eq!(again.unwrap_err(), Refusal::Nothing);

    world.undo_turns(chat, &[undo]).await;
    let mut after = after;
    after.remove("new.log");
    assert_eq!(files(&world.project), after);
    let listed = world.store.turns(chat).await.unwrap();
    let taken_back: Vec<_> = listed.iter().map(|turn| turn.taken_back).collect();
    assert_eq!(taken_back, [false, true, false]);
}

#[tokio::test]
async fn edits_that_somebody_else_made_stay() {
    let lines = "1\n2\n3\n4\n5\n6\n7\n8\n9\n";
    let world = World::new(&[("a.txt", lines), ("b.txt", lines)]);
    let (chat, other) = (Uuid::new_v4(), Uuid::new_v4());
    let mine = "sed s/2/mine/ a.txt > x; mv x a.txt";
    let mine = world.sh_call(chat, mine).await;
    let theirs = "sed s/8/theirs/ a.txt > x; mv x a.txt";
    world.sh_call(other, theirs).await;
    let done = world.undo(&[&mine]).await;
    assert_eq!(actions(&done), [("a.txt", UndoAction::Merge)]);
    assert_eq!(world.read("a.txt"), lines.replace('8', "theirs"));

    // A person changes the file between two turns that are taken back together,
    // and makes it unreadable for others.
    let first = "sed s/1/first/ b.txt > x; mv x b.txt";
    let first = world.sh_call(chat, first).await;
    world.sh("sed s/5/person/ b.txt > x; mv x b.txt; chmod 640 b.txt");
    let second = "sed s/9/second/ b.txt > x; cat x > b.txt; rm x";
    let second = world.sh_call(chat, second).await;
    let done = world.undo(&[&first, &second]).await;
    assert_eq!(actions(&done), [("b.txt", UndoAction::Merge)]);
    assert_eq!(world.read("b.txt"), lines.replace('5', "person"));
    let mode = world.project.join("b.txt").metadata().unwrap().mode();
    assert_eq!(mode & 0o777, 0o640);

    // Two turns that cancel each other out leave nothing to take back.
    let there = world.sh_call(chat, "mv a.txt c.txt").await;
    let back = world.sh_call(chat, "mv c.txt a.txt").await;
    world.sh("rm a.txt");
    let turns = [there.turn, back.turn];
    let plan = world.store.plan_undo(chat, &turns).await.unwrap();
    assert_eq!((actions(&plan), alone(&plan)), (vec![], vec![]));
}

#[tokio::test]
async fn what_cannot_be_taken_back_is_named_and_not_touched() {
    let world = World::new(&[
        ("line.txt", "one\n"),
        ("gone.txt", "one\n"),
        ("binary", "\0one"),
        ("folder/file.txt", "one\n"),
        ("name", "one\n"),
        ("good.txt", "one\n"),
        ("big.txt", "one\n"),
    ]);
    let chat = Uuid::new_v4();
    let script = "for f in line.txt gone.txt binary good.txt; do echo two >> $f; done
        rm name big.txt folder/file.txt; echo x > hidden.txt; echo KEY=1 > .env
        git commit -qam one; git commit -q --allow-empty -m two";
    let call = world.sh_call(chat, script).await;
    // A person goes on.
    let outside = world.home.join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("file.txt"), "theirs\n").unwrap();
    world.sh("echo three > line.txt; echo three >> binary; rm gone.txt hidden.txt");
    world.sh("mkdir name; echo mine > name/mine; rmdir folder");
    let big = File::create(world.project.join("big.txt")).unwrap();
    big.set_len(33 * 1024 * 1024).unwrap();
    symlink(&outside, world.project.join("folder")).unwrap();
    symlink("/dev/null", world.project.join("hidden.txt")).unwrap();
    let before = files(&world.project);

    let done = world.undo(&[&call]).await;
    assert_eq!(actions(&done), [("good.txt", UndoAction::Restore)]);
    assert_eq!(world.read("good.txt"), "one\n");
    assert_eq!(
        alone(&done),
        [
            (".env", "it may hold credentials, so Ocean has no copy"),
            ("big.txt", "there is a file now that Ocean does not copy"),
            ("binary", "it is not a text file, and it was changed later"),
            ("folder/file.txt", "its folder is a link now"),
            ("gone.txt", "it was deleted or replaced later"),
            ("hidden.txt", "it was deleted or replaced later"),
            ("line.txt", "the same lines were changed later"),
            ("name", "something else is in its place now"),
        ]
    );
    assert_eq!(done.stays[0], "2 commits stay.");
    let changed = differences(&before, &files(&world.project));
    assert_eq!(changed, BTreeSet::from(["good.txt".to_string()]));
    let theirs = std::fs::read_to_string(outside.join("file.txt"));
    assert_eq!(theirs.unwrap(), "theirs\n");
}

#[tokio::test]
async fn a_plan_that_no_longer_fits_writes_nothing() {
    let world = World::new(&[("a.txt", "one\n"), ("sub/b.txt", "one\n")]);
    let chat = Uuid::new_v4();
    let change = "echo two > a.txt; echo two > sub/b.txt";
    let turns = [world.sh_call(chat, change).await.turn];
    let plan = world.store.plan_undo(chat, &turns).await.unwrap();
    world.write("a.txt", "by hand\n");
    let before = everything(&world.project);
    let refused = world.store.undo(chat, &turns, &plan.digest).await;
    assert_eq!(refused.unwrap_err(), Refusal::Changed);
    assert_eq!(everything(&world.project), before);
    assert_eq!(world.store.turns(chat).await.unwrap().len(), 1);

    // The file changes after the last look at the plan: the first copy of it is
    // already made.
    let git = world.repository();
    let id = |text: &str| {
        let git = git.git().args(["hash-object", "-w", "--stdin"]);
        git.input(text.to_string()).line()
    };
    let state = |id: String| {
        let mode = "100644".into();
        Some(FileState { mode, id })
    };
    let (one, two) = (id("one\n").await.unwrap(), id("two\n").await.unwrap());
    let step = |path: &str| Step::new(path, state(two.clone()), state(one.clone()));
    let steps = [step("a.txt"), step("sub/b.txt")];
    let (seen, new) = (world.home.join("seen"), world.home.join("new"));
    for (folder, text) in [(&seen, "two\n"), (&new, "one\n")] {
        std::fs::create_dir(folder).unwrap();
        for n in ["0", "1"] {
            std::fs::write(folder.join(n), text).unwrap();
        }
    }
    let same = |n: usize| {
        let seen = seen.join(n.to_string());
        project_files::is_unchanged(&world.project, &steps[n], &seen)
    };
    assert_eq!([same(0), same(1)], [false, true]);
    // A folder is swapped for a link to one with the same file.
    let moved = world.home.join("moved");
    std::fs::rename(world.project.join("sub"), &moved).unwrap();
    symlink(&moved, world.project.join("sub")).unwrap();
    assert!(!same(1));
    // A file or a link takes the place of the folder of a file that comes back.
    for path in ["a.txt/x", "sub/c.txt"] {
        let step = Step::new(path, None, state(one.clone()));
        assert!(!project_files::is_unchanged(&world.project, &step, &seen));
    }
    let failed = project_files::replace(&world.project, &steps, &seen, &new);
    let failed: Vec<usize> = failed.unwrap().into_iter().map(|(n, _)| n).collect();
    assert_eq!(failed, [0, 1]);
    assert_eq!(world.read("a.txt"), "by hand\n");
    let behind = std::fs::read_to_string(moved.join("b.txt")).unwrap();
    assert_eq!(behind, "two\n");
}

#[tokio::test]
async fn a_change_that_may_be_somebody_elses_is_left_alone() {
    let world = World::new(&[("a.txt", "one\n"), ("b.txt", "one\n")]);
    let (chat, other) = (Uuid::new_v4(), Uuid::new_v4());
    let mine = world.turn(chat);
    let call = mine.before("bash", "1").await.unwrap();
    let theirs = world.turn(other).before("bash", "2").await.unwrap();
    world.write("a.txt", "two\n");
    drop(theirs);
    world.store.settle().await;
    world.write("b.txt", "two\n");
    drop(call);
    let plan = world.store.plan_undo(chat, &[mine.turn]).await.unwrap();
    assert_eq!(actions(&plan), [("b.txt", UndoAction::Restore)]);
    let why = "another chat may have changed it at the same time";
    assert_eq!(alone(&plan), [("a.txt", why)]);
    assert_eq!(plan.left_alone[0].chats, [other]);

    // Ocean stopped during this call.
    let turn = world.turn(chat);
    std::mem::forget(turn.before("bash", "3").await);
    world.write("b.txt", "three\n");
    let next = open(&world.home);
    next.recover().await.unwrap();
    let plan = next.plan_undo(chat, &[turn.turn]).await.unwrap();
    assert_eq!(actions(&plan), []);
    let why = "Ocean stopped before this call ended";
    assert_eq!(alone(&plan), [("b.txt", why)]);
    assert_eq!(
        next.turns(chat).await.unwrap()[0].unsure.as_deref(),
        Some(why)
    );
}

#[tokio::test]
async fn a_file_that_two_chats_edited_at_once_is_left_alone() {
    let world = World::new(&[("a.txt", "1\n2\n3\n"), ("b.txt", "1\n")]);
    let (chat, other) = (Uuid::new_v4(), Uuid::new_v4());
    let (mine, theirs) = (world.turn(chat), world.turn(other));
    let my_call = mine.before("edit", "1").await.unwrap();
    let their_call = theirs.before("edit", "2").await.unwrap();
    world.edit(&mine, "a.txt", "mine\n2\n3\n");
    world.write("a.txt", "mine\n2\ntheirs\n");
    // Only their call can say that it wrote this, and it still runs.
    world.edit(&mine, "b.txt", "mine\n");
    drop(my_call);
    tokio::time::sleep(Duration::from_millis(200)).await;
    world.edit(&theirs, "a.txt", "mine\n2\ntheirs\n");
    drop(their_call);
    let plan = world.store.plan_undo(chat, &[mine.turn]).await.unwrap();
    assert_eq!(actions(&plan), [("b.txt", UndoAction::Restore)]);
    let why = "another chat may have changed it at the same time";
    assert_eq!(alone(&plan), [("a.txt", why)]);
    assert_eq!(plan.left_alone[0].chats, [other]);
    let plan = world.store.plan_undo(other, &[theirs.turn]).await.unwrap();
    assert_eq!(
        (actions(&plan), alone(&plan)),
        (vec![], vec![("a.txt", why)])
    );
    assert_eq!(plan.left_alone[0].chats, [chat]);
    assert!(calls_in_mind(&world.store) <= 1);
}

#[tokio::test]
async fn an_undo_is_not_the_work_of_a_chat_that_runs_meanwhile() {
    let world = World::new(&[("a.txt", "one\n")]);
    let (chat, other) = (Uuid::new_v4(), Uuid::new_v4());
    let call = world.sh_call(chat, "echo two > a.txt").await;
    let theirs = world.turn(other);
    let running = theirs.before("bash", "1").await.unwrap();
    world.undo(&[&call]).await;
    world.store.settle().await;
    world.write("b.txt", "theirs\n");
    drop(running);
    world.store.settle().await;
    let calls = world.store.calls(other).await.unwrap();
    assert_eq!(changed(&calls[0]).await, ["b.txt"]);
    assert_eq!(calls[0].record.shared, BTreeMap::new());
}

#[tokio::test]
async fn a_turn_without_a_record_says_why() {
    let world = World::new(&[("a.txt", "one\n")]);
    let chat = Uuid::new_v4();
    let unknown = world.store.plan_undo(chat, &[Uuid::new_v4()]).await;
    assert_eq!(unknown.unwrap_err(), Refusal::NotRecorded);

    let elsewhere = world.home.join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    let turn = Uuid::new_v4();
    let prompt = "\n write it down \nplease";
    let recorder = world.store.recorder(chat, turn, &elsewhere, prompt);
    assert!(recorder.before("bash", "1").await.is_none());
    let refused = world.store.plan_undo(chat, &[turn]).await.unwrap_err();
    assert_eq!(refused, Refusal::Store(UndoError::NoRepository));
    let off = world.store.off(&elsewhere).await;
    assert_eq!(off, Some(UndoError::NoRepository));
    assert_eq!(world.store.off(&world.project).await, None);

    let call = world
        .sh_call(chat, "echo two > a.txt; echo new > b.txt")
        .await;
    let listed = world.store.turns(chat).await.unwrap();
    let files: Vec<_> = listed[0]
        .files
        .iter()
        .map(|f| (&f.path[..], f.change))
        .collect();
    let expected = [
        ("a.txt", FileChange::Changed),
        ("b.txt", FileChange::Created),
    ];
    assert_eq!(files, expected);
    assert_eq!(
        (listed[1].turn_id, &listed[1].prompt[..]),
        (turn, "write it down")
    );
    let why = UndoError::NoRepository.to_string();
    assert_eq!(listed[1].not_recorded, Some(why));
    assert_eq!(world.store.turns(Uuid::new_v4()).await.unwrap(), []);

    world.git(&["worktree", "add", "-q", "../other"]);
    let other = world.home.join("dev/other");
    let there = world.store.recorder(chat, Uuid::new_v4(), &other, "");
    let open_call = there.before("bash", "1").await;
    std::fs::write(other.join("c.txt"), "c").unwrap();
    drop(open_call);
    let both = world.store.plan_undo(chat, &[call.turn, there.turn]).await;
    assert_eq!(both.unwrap_err(), Refusal::SeveralFolders);
    std::fs::remove_dir_all(other).unwrap();
    let gone = world.store.plan_undo(chat, &[there.turn]).await;
    assert_eq!(gone.unwrap_err(), Refusal::FolderGone);
}
