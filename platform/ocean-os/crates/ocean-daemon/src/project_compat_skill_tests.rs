//! Offline compatibility fixtures: no provider, process HOME or live config.
use super::*;
use ocean_agent::{DaemonConfig, ProjectCompatibility, ProjectSource};
use ocean_longhouse::{SkillIndex, SkillRoots, SkillSource, TurnBrief};
use std::path::{Path, PathBuf};

struct Fixture {
    temp: tempfile::TempDir,
    root: PathBuf,
    grants: Vec<ProjectCompatibility>,
}
impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap().join("project");
        std::fs::create_dir_all(root.join(".git")).unwrap();
        let config = temp.path().join("config");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(config.join("ocean.toml"), format!(
            "[[project_compatibility]]\nroot = {:?}\nsources = [\"codex\", \"opencode\", \"claude\"]\n", root.to_str().unwrap()
        )).unwrap();
        let grants = DaemonConfig::load(&config).unwrap().project_compatibility;
        Self { temp, root, grants }
    }
    fn write(&self, relative: &str, body: &str) -> PathBuf {
        let path = self.root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, body).unwrap();
        path
    }
    fn skill(&self, source: &str, name: &str) -> PathBuf {
        self.write(&format!("{source}/skills/{name}/SKILL.md"), &format!(
            "---\nname: {name}\ndescription: Diagnose {name} fixture workflows\n---\n# Inert Markdown\nOnly advisory text.\n"
        ))
    }
    fn roots(&self, cwd: &Path, grants: &[ProjectCompatibility]) -> SkillRoots {
        let mut roots = SkillRoots {
            ocean: None,
            spawner: None,
            codex: None,
            repo: Some(cwd.join("skills")),
            project: Vec::new(),
        };
        longhouse_turn_preparation::add_project_skills(&mut roots, cwd, grants);
        roots
    }
    fn trusted(&self) -> SkillRoots {
        self.roots(&self.root, &self.grants)
    }
}

#[test]
fn project_compat_skill_trusted_ranking_and_fetch_all_sources() {
    let f = Fixture::new();
    for (folder, name, source) in [
        (".agents", "codex-fixture", SkillSource::ProjectCodex),
        (
            ".opencode",
            "opencode-fixture",
            SkillSource::ProjectOpencode,
        ),
        (".claude", "claude-fixture", SkillSource::ProjectClaude),
    ] {
        let path = f.skill(folder, name);
        let roots = f.trusted();
        let index = SkillIndex::load_from(&roots);
        let prep = index.prepare(&TurnBrief::from_prompt(format!(
            "Diagnose {name} fixture workflows"
        )));
        assert!(prep
            .skills
            .iter()
            .any(|s| s.source_path == path && s.source == source));
        match resolve_skill_fetch(path.to_str().unwrap(), &roots) {
            SkillFetchOutcome::Found { brief, body } => {
                assert_eq!(brief.source, source);
                assert!(body.contains("Only advisory text."));
            }
            _ => panic!("trusted query identity must fetch"),
        }
    }
    assert!(SkillIndex::load_from(&f.roots(&f.root, &[])).is_empty());
    let child = f.root.join("src/deep");
    std::fs::create_dir_all(&child).unwrap();
    assert_eq!(SkillIndex::load_from(&f.roots(&child, &f.grants)).len(), 3);
    let codex_only = vec![ProjectCompatibility {
        root: f.root.clone(),
        sources: vec![ProjectSource::Codex],
    }];
    assert_eq!(
        SkillIndex::load_from(&f.roots(&f.root, &codex_only)).len(),
        1
    );
    std::fs::create_dir_all(child.join(".git")).unwrap();
    assert!(SkillIndex::load_from(&f.roots(&child, &f.grants)).is_empty());
    assert_eq!(
        f.grants[0].sources,
        vec![
            ProjectSource::Codex,
            ProjectSource::Opencode,
            ProjectSource::Claude
        ]
    );
}

#[test]
fn project_compat_skill_duplicate_errors_malformed_metadata_and_native_wins() {
    let f = Fixture::new();
    let a = f.skill(".agents", "duplicate");
    let b = f.skill(".claude", "duplicate");
    let malformed = f.write(
        ".opencode/skills/bad/SKILL.md",
        "---\nname: bad\ndescription: [broken\n---\n# Heading must not rescue malformed YAML\n",
    );
    let numeric = f.write(
        ".opencode/skills/numeric/SKILL.md",
        "---\nname: 42\ndescription: true\n---\n",
    );
    let roots = f.trusted();
    let index = SkillIndex::load_from(&roots);
    assert!(index.is_empty());
    assert_eq!(index.diagnostics().len(), 4);
    for path in [&a, &b, &malformed, &numeric] {
        assert!(index.diagnostics().iter().any(|d| d.source_path == *path));
        assert!(matches!(
            resolve_skill_fetch(path.to_str().unwrap(), &roots),
            SkillFetchOutcome::Rejected { .. }
        ));
    }
    let native = f.write(
        "skills/duplicate/SKILL.md",
        "---\nname: duplicate\ndescription: native fixture workflows\n---\nNative wins.\n",
    );
    let roots = f.trusted();
    ocean_longhouse::clear_index_cache();
    let index = SkillIndex::load_from(&roots);
    assert_eq!(index.len(), 1);
    assert_eq!(index.skills()[0].source_path, native);
    assert!(matches!(
        resolve_skill_fetch(a.to_str().unwrap(), &roots),
        SkillFetchOutcome::Unknown
    ));
    assert!(matches!(
        resolve_skill_fetch(native.to_str().unwrap(), &roots),
        SkillFetchOutcome::Found { .. }
    ));
}

#[test]
fn project_compat_skill_cross_project_revocation_and_markdown_bounds() {
    let f = Fixture::new();
    let path = f.skill(".agents", "confined");
    let roots = f.trusted();
    assert!(matches!(
        resolve_skill_fetch(path.to_str().unwrap(), &roots),
        SkillFetchOutcome::Found { .. }
    ));
    let other = f.temp.path().join("other");
    std::fs::create_dir_all(other.join(".git")).unwrap();
    for roots in [f.roots(&other, &f.grants), f.roots(&f.root, &[])] {
        assert!(matches!(
            resolve_skill_fetch(path.to_str().unwrap(), &roots),
            SkillFetchOutcome::Unknown
        ));
        assert!(read_skill_body_guarded(&path, &roots).is_err());
    }
    f.write(".agents/skills/confined/scripts/run.sh", "not imported");
    f.write(".agents/skills/confined/extra.md", "not imported");
    assert_eq!(f.trusted().project.len(), 1);
    std::fs::write(
        &path,
        "x".repeat(ocean_agent::project_instruction::PROJECT_SKILL_BYTES + 1),
    )
    .unwrap();
    let roots = f.trusted();
    assert!(SkillIndex::load_from(&roots).is_empty());
    assert!(matches!(
        resolve_skill_fetch(path.to_str().unwrap(), &roots),
        SkillFetchOutcome::Rejected { .. }
    ));
}

#[cfg(unix)]
#[test]
fn project_compat_skill_symlink_denial_and_cached_path_retarget() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new();
    let path = f.skill(".agents", "retarget");
    let roots = f.trusted();
    let _ = ocean_longhouse::cached_index_for(&roots);
    let outside = f.temp.path().join("outside.md");
    std::fs::write(&outside, "outside secret must never be returned").unwrap();
    std::fs::remove_file(&path).unwrap();
    symlink(&outside, &path).unwrap();
    let roots = f.trusted();
    assert!(read_skill_body_guarded(&path, &roots).is_err());
    assert!(matches!(
        resolve_skill_fetch(path.to_str().unwrap(), &roots),
        SkillFetchOutcome::Rejected { .. }
    ));
    let external = f.temp.path().join("external-skills");
    std::fs::create_dir_all(external.join("linked")).unwrap();
    std::fs::write(
        external.join("linked/SKILL.md"),
        "---\nname: linked\ndescription: forbidden\n---\n",
    )
    .unwrap();
    std::fs::create_dir_all(f.root.join(".claude")).unwrap();
    symlink(&external, f.root.join(".claude/skills")).unwrap();
    let roots = f.trusted();
    assert!(SkillIndex::load_from(&roots).is_empty());
    assert!(roots.project.iter().all(|file| file.markdown.is_err()));
}

#[test]
fn project_compat_skill_ocean_native_wins_and_binary_is_denied() {
    let f = Fixture::new();
    let imported = f.skill(".agents", "native-winner");
    let native = f.write(
        "ocean-skills/native/SKILL.md",
        "---\nname: native-winner\ndescription: native fixture workflows\n---\nOcean native.\n",
    );
    let mut roots = f.trusted();
    roots.ocean = Some(f.root.join("ocean-skills"));
    let index = SkillIndex::load_from(&roots);
    assert_eq!(index.len(), 1);
    assert_eq!(index.skills()[0].source, SkillSource::Ocean);
    assert!(matches!(
        resolve_skill_fetch(native.to_str().unwrap(), &roots),
        SkillFetchOutcome::Found { .. }
    ));
    assert!(matches!(
        resolve_skill_fetch(imported.to_str().unwrap(), &roots),
        SkillFetchOutcome::Unknown
    ));
    std::fs::write(
        imported,
        b"---\nname: binary\ndescription: binary fixture\n---\n\0payload",
    )
    .unwrap();
    let roots = f.trusted();
    assert!(SkillIndex::load_from(&roots).is_empty());
    assert!(roots.project[0].markdown.is_err());
}

#[test]
fn project_compat_skill_directory_limit_refuses_partial_index() {
    let f = Fixture::new();
    let path = f.skill(".agents", "would-have-ranked");
    for entry in 0..256 {
        std::fs::create_dir_all(f.root.join(format!(".agents/skills/extra-{entry}"))).unwrap();
    }
    let roots = f.trusted();
    let index = SkillIndex::load_from(&roots);
    assert!(
        index.is_empty(),
        "overflow must not hide ambiguous definitions"
    );
    assert_eq!(index.diagnostics().len(), 1);
    assert!(index.diagnostics()[0].diagnostic.contains("entry limit"));
    assert!(matches!(
        resolve_skill_fetch(path.to_str().unwrap(), &roots),
        SkillFetchOutcome::Unknown
    ));
}

#[test]
fn project_compat_skill_combined_index_preserves_consult_name_evidence() {
    assert_combined_index_consult_name_evidence(false);
}

#[test]
fn project_compat_skill_cached_combined_index_preserves_consult_name_evidence() {
    assert_combined_index_consult_name_evidence(true);
}

fn assert_combined_index_consult_name_evidence(cached: bool) {
    let f = Fixture::new();
    // Four native plus four project briefs cross the generic-term floor only
    // after combining the libraries. Neither input alone can classify "shared".
    for number in 0..8 {
        let folder = if number < 4 {
            "skills"
        } else {
            ".agents/skills"
        };
        f.write(
            &format!("{folder}/filler-{number}/SKILL.md"),
            &format!("---\nname: Filler {number}\ndescription: shared deployment workflows\n---\n"),
        );
    }
    f.write(
        ".agents/skills/release-notes/SKILL.md",
        "---\nname: Release Notes\ndescription: shared deployment workflows\n---\n",
    );
    let roots = f.trusted();
    // Both cold load and cached-native plus fresh-project composition must use
    // the complete accepted library for the current main's scoring contract.
    let index = if cached {
        (*ocean_longhouse::cached_index_for(&roots)).clone()
    } else {
        SkillIndex::load_from(&roots)
    };
    let inspection = index.inspect(&TurnBrief::from_prompt("release shared notes"));
    assert_eq!(inspection.selected_skills.len(), 1);
    assert_eq!(inspection.selected_skills[0].brief.name, "Release Notes");
    assert_eq!(
        inspection.selected_skills[0].matched_prompt_terms,
        ["release", "notes"]
    );
    assert!(index
        .prepare(&TurnBrief::from_prompt("shared deployment workflows"))
        .is_empty());
    assert!(index
        .prepare(&TurnBrief::from_prompt(
            "[folder-agent instructions]\nRelease Notes\n[end folder-agent instructions]\n\nhello"
        ))
        .is_empty());
}

#[test]
fn project_compat_skill_runtime_config_is_authoritative_and_fresh() {
    let f = Fixture::new();
    let path = f.skill(".agents", "runtime-authority");
    std::fs::write(f.temp.path().join("config/last_model"), "fake-ok").unwrap();
    let runtime = ocean_agent::AgentRuntime::with_config_dir(f.temp.path().join("config")).unwrap();
    assert_ne!(runtime.config_dir(), ocean_agent::config_dir_from_env());
    let roots = longhouse_turn_preparation::skill_roots(f.root.to_str(), runtime.config_dir());
    assert!(
        matches!(
            resolve_skill_fetch(path.to_str().unwrap(), &roots),
            SkillFetchOutcome::Found { .. }
        ),
        "runtime-owned grants must be used instead of process config"
    );
    std::fs::write(runtime.config_dir().join("ocean.toml"), "").unwrap();
    let roots = longhouse_turn_preparation::skill_roots(f.root.to_str(), runtime.config_dir());
    assert!(
        matches!(
            resolve_skill_fetch(path.to_str().unwrap(), &roots),
            SkillFetchOutcome::Unknown
        ),
        "revocation must refresh the runtime-owned config"
    );
}

#[test]
fn project_compat_skill_overflow_withholds_combined_project_set() {
    for overflowing in [".agents", ".opencode", ".claude"] {
        let f = Fixture::new();
        let mut paths = Vec::new();
        let other = if overflowing == ".claude" {
            ".agents"
        } else {
            ".claude"
        };
        for source in [overflowing, other] {
            paths.push(f.skill(source, "duplicate"));
        }
        for entry in 0..256 {
            std::fs::create_dir_all(f.root.join(format!("{overflowing}/skills/extra-{entry}")))
                .unwrap();
        }
        let roots = f.trusted();
        let index = SkillIndex::load_from(&roots);
        assert!(
            index.is_empty(),
            "partial {overflowing} listing must not hide a duplicate"
        );
        assert!(index
            .diagnostics()
            .iter()
            .any(|d| d.diagnostic.contains("entry limit")));
        for path in &paths {
            assert!(!matches!(
                resolve_skill_fetch(path.to_str().unwrap(), &roots),
                SkillFetchOutcome::Found { .. }
            ));
        }
        let native = f.write(
            "skills/native/SKILL.md",
            "---\nname: native\ndescription: native fixture\n---\nNative remains.\n",
        );
        let roots = f.trusted();
        let index = SkillIndex::load_from(&roots);
        assert_eq!(index.len(), 1);
        assert_eq!(index.skills()[0].source_path, native);
    }
}

#[tokio::test]
async fn project_compat_skill_http_adapters_use_captured_grants() {
    let f = Fixture::new();
    let path = f.skill(".agents", "runtime-authority");
    let config = f.temp.path().join("config");
    let state = || State(LonghouseConfigDir(config.clone()));
    let query = || SkillQueryRequest {
        query: "runtime-authority".into(),
        cwd: Some(f.root.to_string_lossy().into_owned()),
        top_n: None,
    };
    let brief = || LonghousePrepareRequest {
        prompt: "runtime-authority".into(),
        cwd: Some(f.root.to_string_lossy().into_owned()),
        session_id: None,
        client_type: None,
        top_n: None,
    };
    let Json(body) = skills_query(state(), Json(query())).await;
    assert!(body["skills"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["id"] == path.to_str().unwrap()));
    let (status, _) = skills_fetch(
        state(),
        Json(SkillFetchRequest {
            id: path.to_string_lossy().into_owned(),
            cwd: Some(f.root.to_string_lossy().into_owned()),
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let Json(body) = longhouse_prepare(state(), Json(brief())).await;
    assert!(body["prep"]["skills"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["name"] == "runtime-authority"));
    let Json(body) = longhouse_inspect(state(), Json(brief())).await;
    assert!(body.to_string().contains("runtime-authority"));
    std::fs::write(config.join("ocean.toml"), "").unwrap();
    let (status, _) = skills_fetch(
        state(),
        Json(SkillFetchRequest {
            id: path.to_string_lossy().into_owned(),
            cwd: Some(f.root.to_string_lossy().into_owned()),
        }),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
