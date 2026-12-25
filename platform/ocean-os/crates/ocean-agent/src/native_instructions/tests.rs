use super::*;
use tempfile::TempDir;

/// The folders of a project, the root first, and Ocean's settings beside it.
struct Project {
    home: TempDir,
    cwd: PathBuf,
}

impl Project {
    /// Each folder lies in the one before it and has a file with so many characters.
    fn with_rules(sizes: &[usize]) -> Self {
        let home = TempDir::new().unwrap();
        let mut cwd = home.path().canonicalize().unwrap().join("project");
        std::fs::create_dir_all(cwd.join(".git")).unwrap();
        for (depth, size) in sizes.iter().enumerate() {
            if depth > 0 {
                cwd.push(format!("in{depth}"));
            }
            std::fs::create_dir_all(&cwd).unwrap();
            let rules = format!("rules at {depth} {}", "x".repeat(*size));
            std::fs::write(cwd.join("AGENTS.md"), rules).unwrap();
        }
        Self { home, cwd }
    }

    fn told(
        &self,
        provider: ProviderId,
        client: Option<&str>,
        agent: Option<&str>,
    ) -> NativeInstructions {
        let route = state_from_provider_config(ProviderConfig {
            hub: None,
            selection: ocean_providers::ModelSelection {
                provider,
                model: "auto".into(),
                base_url: "native-cli://fixture".into(),
                context_window: 200_000,
                max_output_tokens: 1_000,
            },
            credential: None,
            account_id: None,
        });
        let cwd = self.cwd.to_str().unwrap();
        build(cwd, client, agent, self.home.path(), &route)
    }
}

#[test]
fn rules_that_fit_are_all_there_the_nearest_first() {
    let told = Project::with_rules(&[100, 100]).told(
        ProviderId::Grok,
        Some("On a phone."),
        Some("Be kind."),
    );
    assert!(told.to_read.is_empty());
    let places = [
        BASE,
        "[workspace: cwd",
        "grok native CLI route",
        PROJECT_HEADER,
        "----- in1/AGENTS.md -----\nrules at 1",
        "----- AGENTS.md -----\nrules at 0",
        "## Current client\n\nOn a phone.",
        "[folder-agent instructions]\nBe kind.",
    ];
    let places = places.map(|part| told.text.find(part).expect(part));
    assert!(places.is_sorted(), "{places:?}");
}

#[test]
fn a_file_without_room_leaves_its_path_and_the_others_stay() {
    let project = Project::with_rules(&[2_000, 30_000, 30_000]);
    for (provider, limit, to_read) in [
        (ProviderId::Grok, 49_000, vec!["in1/AGENTS.md"]),
        (ProviderId::Cursor, 49_000, vec!["in1/AGENTS.md"]),
        (ProviderId::Antigravity, 75_000, vec![]),
    ] {
        let told = project.told(provider.clone(), None, None);
        let has_room = provider == ProviderId::Antigravity;
        let provider = provider.as_str();
        assert_eq!(told.to_read, to_read, "{provider}");
        assert!(sent_bytes(&told.text) <= limit, "{provider}");
        for depth in 0..3 {
            let is_there = told.text.contains(&format!("rules at {depth} x"));
            assert_eq!(is_there, has_room || depth != 1, "{provider}");
        }
        let path = project.cwd.parent().unwrap().join("AGENTS.md");
        let line = format!("\nRead this first: {}\n", path.display());
        assert_eq!(told.text.contains(&line), !has_room, "{provider}");
    }
}

/// The bytes count as they are sent, where a line break or a quote takes two.
#[test]
fn every_file_is_named_however_little_room_there_is() {
    let project = Project::with_rules(&[10, 10, 10]);
    let quotes = "\"".repeat(24_000);
    let told = project.told(ProviderId::Grok, None, Some(&quotes));
    assert_eq!(told.to_read.len(), 3);
    assert_eq!(told.text.matches("Read this first: /").count(), 3);
    assert!(told.text.contains(&quotes), "the owner's words are not cut");

    // More than Ocean reads of one file, or of all of them.
    let told = Project::with_rules(&[70_000]).told(ProviderId::Antigravity, None, None);
    assert_eq!(told.to_read, ["AGENTS.md"]);
    let told = Project::with_rules(&[60_000; 5]).told(ProviderId::Antigravity, None, None);
    assert_eq!(told.to_read.len(), 4);
    assert_eq!(told.text.matches("Read this first: /").count(), 4);
}

#[test]
fn the_text_names_no_tool_of_ocean() {
    let project = Project::with_rules(&[10]);
    for client in clients::CLIENTS.iter() {
        let text = client_text::load(Some(client.name), false, project.home.path());
        let text = text.map(|(text, _)| text);
        let told = project.told(ProviderId::Grok, text.as_deref(), None).text;
        for tool in [
            "`recall",
            "`retain",
            "omponent",
            "browser_",
            "browser tool",
            "## Memory",
        ] {
            assert!(!told.contains(tool), "{}: {tool}", client.name);
        }
    }
}
