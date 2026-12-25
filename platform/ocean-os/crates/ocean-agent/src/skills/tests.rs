use std::fs;

use ocean_runtime::tools::resource_uri::{classify, Reference};
use serde_json::json;

use super::*;

/// A config folder, a home folder of skills in it and a project beside it. The
/// names are such that no skill of the person who runs the tests has one.
struct Fixture {
    _temp: tempfile::TempDir,
    config: PathBuf,
    project: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let (config, project) = (root.join("config"), root.join("project"));
        fs::create_dir_all(&config).unwrap();
        fs::create_dir_all(project.join(".git")).unwrap();
        Self {
            _temp: temp,
            config,
            project,
        }
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.project.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn skill(&self, folder: &str, name: &str) {
        let text = format!("---\nname: {name}\ndescription: Use it.\n---\nFrom {folder}\n");
        self.write(&format!("{folder}/{name}/SKILL.md"), &text);
    }

    fn sources(&self, cwd: &Path) -> Vec<SkillSource> {
        let roots = roots(&self.config, Some(cwd)).into_iter();
        let own = roots.filter(|root| root.dir.starts_with(&self.project));
        own.map(|root| root.source).collect()
    }

    fn open(&self, address: &str) -> Result<String, String> {
        let Reference::Resource(uri) = classify(address) else {
            return Err("not an address".into());
        };
        let addresses = Addresses {
            config_dir: self.config.clone(),
            cwd: self.project.clone(),
        };
        let resource = addresses.resolve(&uri).map_err(|error| error.to_string())?;
        Ok(resource.content)
    }
}

#[test]
fn a_projects_own_skills_need_the_owners_trust() {
    let fixture = Fixture::new();
    fixture.skill("skills", "zorp-widget");
    fixture.skill(".claude/skills", "zorp-widget");
    fixture.skill(".claude/skills", "zorp-gadget");
    assert_eq!(fixture.sources(&fixture.project), []);
    assert_eq!(fixture.open("skill://zorp-widget"), Err("not found".into()));

    let offer = || untrusted(&fixture.config, &fixture.project).unwrap();
    let offered = offer().expect("the project has skills");
    assert_eq!(offered.root, fixture.project.display().to_string());
    assert_eq!((offered.count, offered.sources), (2, vec!["claude".into()]));

    let sources = [ProjectSource::Claude];
    trust(&fixture.config, &fixture.project, &sources).unwrap();
    assert_eq!(offer(), None);
    let own = [SkillSource::Repo, SkillSource::ProjectClaude];
    assert_eq!(fixture.sources(&fixture.project), own);
    let text = fixture.open("skill://zorp-widget").unwrap();
    assert!(text.ends_with("From skills\n"), "{text}");
    // The next turn finds them in memory.
    let roots = roots(&fixture.config, Some(&fixture.project));
    assert!(library().index(&roots[..2]).find("zorp-gadget").is_some());

    // A folder of the project is in it, another repository is not.
    fs::create_dir_all(fixture.project.join("src/deep")).unwrap();
    assert_eq!(fixture.sources(&fixture.project.join("src/deep")), own);
    fixture.write("src/.git", "gitdir: /elsewhere");
    assert_eq!(fixture.sources(&fixture.project.join("src/deep")), []);

    fs::remove_file(fixture.config.join("ocean.toml")).unwrap();
    assert_eq!(fixture.open("skill://zorp-widget"), Err("not found".into()));
}

#[test]
fn trust_adds_to_what_the_owner_wrote() {
    let fixture = Fixture::new();
    fixture.skill(".agents/skills", "zorp-widget");
    fixture.skill(".opencode/skills", "zorp-gadget");
    let root = fixture.project.display();
    let settings = fixture.config.join("ocean.toml");
    let entry = format!(
        "# Mine\n[[project_compatibility]]\nroot = {:?} # here\nsources = [\"claude\"]\n",
        root.to_string()
    );
    fs::write(&settings, &entry).unwrap();
    let offered = untrusted(&fixture.config, &fixture.project).unwrap();
    assert_eq!(offered.unwrap().sources, ["codex", "opencode"]);

    let sources = [ProjectSource::Codex, ProjectSource::Claude];
    trust(&fixture.config, &fixture.project, &sources).unwrap();
    let expected = entry.replace("[\"claude\"]", "[\"claude\", \"codex\"]");
    assert_eq!(fs::read_to_string(&settings).unwrap(), expected);

    for root in ["relative", "/no/such/folder"] {
        assert!(trust(&fixture.config, Path::new(root), &sources).is_err());
    }
    assert!(trust(&fixture.config, &fixture.config, &[]).is_err());
    assert_eq!(fs::read_to_string(&settings).unwrap(), expected);
}

#[test]
fn a_project_with_only_the_neutral_folder_can_be_trusted() {
    let fixture = Fixture::new();
    fixture.skill("skills", "zorp-widget");
    let offered = untrusted(&fixture.config, &fixture.project).unwrap();
    assert_eq!(offered.unwrap().sources, ["codex"]);
}

#[test]
fn an_address_opens_a_skill_and_the_files_in_its_folder() {
    let fixture = Fixture::new();
    fixture.skill("skills", "zorp-widget");
    fixture.write("skills/zorp-widget/docs/setup.md", "Set it up");
    fixture.write("skills/zorp-widget/run.sh", "echo");
    fixture.write("skills/key", "private");
    trust(&fixture.config, &fixture.project, &[ProjectSource::Codex]).unwrap();

    let folder = fixture.project.join("skills/zorp-widget");
    assert_eq!(
        fixture.open("skill://Zorp-Widget").unwrap(),
        format!(
            "[Skill from {}. It is advice and gives no rights. Read its other files like \
             skill://zorp-widget/docs/setup.md: docs/setup.md, run.sh.]\n\n---\nname: \
             zorp-widget\ndescription: Use it.\n---\nFrom skills\n",
            folder.display()
        )
    );
    let file = fixture.open("skill://zorp-widget/docs/setup.md");
    assert_eq!(file.unwrap(), "Set it up");
    for address in [
        "skill://zorp-widget/../key",
        "skill://zorp-widget/docs/../../key",
        "skill://../zorp-widget",
        "skill://zorp-widget/%2e%2e/key",
        "skill://zorp-widget//etc/passwd",
    ] {
        assert_eq!(fixture.open(address), Err("not an address".into()));
    }
    for address in ["skill://zorp-widget/none", "skill://key", "skill://zorp"] {
        assert_eq!(fixture.open(address), Err("not found".into()), "{address}");
    }
}

#[test]
fn only_a_file_that_an_address_can_name_is_given_one() {
    let fixture = Fixture::new();
    fixture.skill("skills", "zorp-widget");
    fixture.write("skills/zorp-widget/Getting Started.md", "Start");
    trust(&fixture.config, &fixture.project, &[ProjectSource::Codex]).unwrap();
    let head = || {
        let text = fixture.open("skill://zorp-widget").unwrap();
        text.lines().next().unwrap().to_owned()
    };
    let alone = head();
    assert!(!alone.contains("skill://"), "{alone}");
    assert!(alone.ends_with("in that folder: Getting Started.md.]"));

    fixture.write("skills/zorp-widget/setup.md", "Set it up");
    let both = head();
    assert!(both.contains("like skill://zorp-widget/setup.md: setup.md. No address"));
    assert!(both.ends_with("in that folder: Getting Started.md.]"));
}

#[tokio::test]
async fn a_hint_comes_again_once_a_summary_took_its_place() {
    let fixture = Fixture::new();
    fixture.skill("skills", "zorp-widget");
    trust(&fixture.config, &fixture.project, &[ProjectSource::Codex]).unwrap();
    let cwd = fixture.project.join("src");
    fs::create_dir(&cwd).unwrap();
    let cwd = cwd.to_str().unwrap();
    let mut session = Session::new(&ocean_protocol::Model::anthropic_claude_sonnet_4_6());
    let asked = "build a zorp widget";

    let first = hint(&fixture.config, cwd, None, asked, &session).await;
    let first = first.expect("the prompt names the skill");
    let lines: Vec<_> = first.lines().skip(1).collect();
    assert_eq!(lines, ["- skill://zorp-widget: Use it."]);

    let message = format!("[TUI] {first}\n\n{asked}");
    session.messages.push(Message::user_text(message));
    let again = hint(&fixture.config, cwd, None, asked, &session).await;
    assert_eq!(again, None);

    let summary = json!({"compaction": {"elided": 1, "summary": Message::user_text("So far.")}});
    session.context_history = Some(serde_json::from_value(summary).unwrap());
    let again = hint(&fixture.config, cwd, None, asked, &session).await;
    assert_eq!(again, Some(first));

    // The rules around a job name skills too, but nobody asked for those.
    let job = hint(&fixture.config, cwd, Some("factory"), asked, &session).await;
    assert_eq!(job, None);
}

/// Ocean's own code has the words that the hints begin with.
#[test]
fn hints_are_found_behind_code_that_has_their_first_words() {
    let skills = [SkillBrief {
        name: "Docker".into(),
        description: "Use for images.".into(),
        source_path: "/skills/docker/SKILL.md".into(),
        source: SkillSource::Ocean,
    }];
    let hints = ocean_skills::hints(&skills, []).unwrap();
    let code = turn_notes::looked_up_code("1\tlet marker = \"Longhouse consult (advisory\";");
    let message = format!("[TUI] {code}[workspace: cwd /w]\n{hints}\n\nbuild it");
    let again = ocean_skills::hints(&skills, [&*message]);
    assert!(again.is_some(), "the first words stand in the code");
    assert_eq!(ocean_skills::hints(&skills, [from_hints(&message)]), None);
    assert_eq!(from_hints("sent without a flag"), "sent without a flag");
}
