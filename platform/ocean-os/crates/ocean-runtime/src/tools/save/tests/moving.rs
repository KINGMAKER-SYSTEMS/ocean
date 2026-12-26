//! A file that gets another name, alone or together with new texts.

use super::*;

impl Project {
    /// Gives `from` the name `to`, both in the root, and saves [`NEW`] in `names`.
    async fn save_and_move(
        &self,
        names: &[&str],
        [from, to]: [&str; 2],
        mut interfere: impl FnMut(Step),
    ) -> Result<Vec<String>, SaveError> {
        let moved = Move::new(&self.root.join(from), &self.root.join(to)).await?;
        let files = names.iter().map(|name| (self.found(name), NEW.to_owned()));
        let files: Vec<_> = files.collect();
        let progress = ToolProgress::heard_by(vec![self.written.clone()]);
        let is_over = Mutex::new(false);
        save(&files, Some(&moved), &progress, &is_over, &mut interfere)
    }

    /// Everything is as [`Project::new`] made it, except `theirs`.
    fn assert_as_before(&self, theirs: &[&str]) {
        for name in ["a.txt", "b.txt", "c.txt"] {
            if !theirs.contains(&name) {
                assert_eq!(self.read(name), OLD, "{name}");
            }
        }
        self.assert_no_traces();
        assert!(self.reported().is_empty());
    }
}

#[tokio::test]
async fn a_file_moves_with_its_new_text_and_the_others() {
    let project = Project::new();
    let moved = project.root.join("made/here/new.txt");
    set_mode(&project.path("c.txt"), 0o444);
    let id = project.path("c.txt").metadata().unwrap().ino();
    let names = ["src/a.txt", "made/here/new.txt"];
    let saved = project.save_and_move(&["b.txt", "a.txt"], names, |_| {});
    assert_eq!(saved.await, Ok(vec![]));
    assert_eq!(std::fs::read_to_string(&moved).unwrap(), NEW);
    assert_eq!(project.read("b.txt"), NEW);
    assert!(!project.path("a.txt").exists());
    let [a, b] = ["a.txt", "b.txt"].map(|name| project.path(name));
    assert_eq!(project.reported(), [b, a.clone(), a, moved]);

    // Without a new text it stays the same file, and needs no right to be written.
    let names = ["src/c.txt", "src/new.txt"];
    project.save_and_move(&[], names, |_| {}).await.unwrap();
    assert_eq!(project.path("new.txt").metadata().unwrap().ino(), id);
    let left = Project::names_in(&project.root.join("src"));
    assert_eq!(left, ["b.txt", "new.txt"]);
}

/// Somebody else is faster, at each step: at the new name, at the file itself, whether
/// it gets a new text or not, and at a file that names it.
#[tokio::test]
async fn a_move_and_its_texts_happen_together_or_not_at_all() {
    let names = ["src/a.txt", "outside.txt"];
    for step in [Step::Check, Step::Rename] {
        for edited in [&["a.txt", "b.txt"][..], &["b.txt"]] {
            let project = Project::new();
            let new = project.root.join("outside.txt");
            let theirs = |now| {
                if now == step {
                    std::fs::write(&new, "theirs\n").unwrap();
                }
            };
            let saved = project.save_and_move(edited, names, theirs).await;
            assert_eq!(saved, Err(SaveError::Changed(new.display().to_string())));
            assert_eq!(std::fs::read_to_string(&new).unwrap(), "theirs\n");
            project.assert_as_before(&[]);

            for changed in ["a.txt", "b.txt"] {
                let project = Project::new();
                let theirs = |now| {
                    if now == step {
                        std::fs::write(project.path(changed), "theirs\n").unwrap();
                    }
                };
                let saved = project.save_and_move(edited, names, theirs).await;
                assert!(matches!(saved, Err(SaveError::Changed(_))), "{saved:?}");
                assert_eq!(project.read(changed), "theirs\n");
                assert!(!project.root.join("outside.txt").exists());
                project.assert_as_before(&[changed]);
            }
        }
    }
}

#[tokio::test]
async fn a_folder_that_becomes_a_link_leads_no_move_out_of_the_project() {
    for step in [Step::Check, Step::Rename] {
        let project = Project::new();
        let [to, outside] = [project.root.join("to"), project.around.join("outside")];
        std::fs::create_dir(&to).unwrap();
        let swap = |now| {
            if now == step {
                std::fs::remove_dir(&to).unwrap();
                symlink(&outside, &to).unwrap();
            }
        };
        let saved = project
            .save_and_move(&["b.txt"], ["src/a.txt", "to/new.txt"], swap)
            .await;
        assert!(saved.is_err());
        project.assert_as_before(&[]);
    }
}

#[tokio::test]
async fn a_name_that_is_taken_and_a_link_are_refused() {
    let project = Project::new();
    symlink("a.txt", project.path("link.txt")).unwrap();
    symlink("nothing", project.path("dangling.txt")).unwrap();
    std::fs::create_dir(project.root.join("folder")).unwrap();
    for (from, to, why) in [
        ("src/a.txt", "src/b.txt", "there is a file with this name"),
        ("src/a.txt", "src/a.txt", "there is a file with this name"),
        ("src/a.txt", "folder", "there is a file with this name"),
        (
            "src/a.txt",
            "src/link.txt",
            "there is a file with this name",
        ),
        (
            "src/a.txt",
            "src/dangling.txt",
            "there is a file with this name",
        ),
        ("src/link.txt", "src/new.txt", "it is a link"),
    ] {
        let error = project.save_and_move(&[], [from, to], |_| {}).await;
        let error = error.unwrap_err().to_string();
        assert!(error.ends_with(why), "{from} {to}: {error}");
    }
    for name in ["link.txt", "dangling.txt"] {
        std::fs::remove_file(project.path(name)).unwrap();
    }
    project.assert_as_before(&[]);
}

/// Where the disk ignores case, the new name is there already, and it is the same file.
#[tokio::test]
async fn a_name_can_change_only_its_case() {
    let project = Project::new();
    let names = ["src/a.txt", "src/A.txt"];
    project
        .save_and_move(&["a.txt", "b.txt"], names, |_| {})
        .await
        .unwrap();
    let left = Project::names_in(&project.root.join("src"));
    assert_eq!(left, ["A.txt", "b.txt", "c.txt"]);
    assert_eq!(project.read("A.txt"), NEW);
}
