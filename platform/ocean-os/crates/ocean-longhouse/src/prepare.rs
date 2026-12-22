//! `prepare()` — the read-only **pre-turn preparation step** for the Longhouse
//! consult-before-acting loop (`docs/LONGHOUSE.md` §"First safe integration
//! slice", lines 101-115).
//!
//! Before a turn runs, the daemon can send Longhouse a compact [`TurnBrief`]
//! (the prompt + a little session context). Longhouse answers with a
//! [`TurnPrep`]: the handful of **skills / SOPs / workflows** most relevant to
//! that prompt, each as a *compact* brief (name + one-line when-to-use, never
//! the full body). The daemon injects those briefs into the main agent prompt;
//! the agent still routes every real action back through daemon permission
//! gates. Nothing here mutates the hive — this module is **read-only** and
//! **fail-open**: if no skills load or nothing matches, it returns an empty
//! [`TurnPrep`] rather than erroring, so a missing/garbled skill library can
//! never block a turn.
//!
//! ## What this is
//!
//! * **Loaders** that index the documented skill sources
//!   (`docs/LONGHOUSE.md` §"Skill Librarian"):
//!   - `~/.config/ocean-rs/skills/**` (Ocean's native user library, either
//!     format; `OCEAN_SKILLS_DIR` overrides),
//!   - `~/.spawner/skills/**/skill.yaml` (spawner format),
//!   - `~/.codex/skills/**/SKILL.md` (codex format, YAML frontmatter),
//!   - repo-local `./skills/**` (either format).
//!
//!   Missing dirs are skipped, malformed files are skipped + logged — a bad
//!   file never fails the whole load.
//! * A [`SkillIndex`] that caches the loaded [`SkillBrief`]s once (not per-call).
//! * A **process-wide TTL cache** ([`cached_index_for`]) so the disk walk runs
//!   at most once per [`CACHE_TTL`] window per root-set — not on every turn.
//!   Now that the daemon's prepare-hook is **default-on** (OCEAN-283), a turn
//!   must never re-walk `~/.spawner` / `~/.codex` from scratch; the cache makes
//!   the steady-state cost of a consult a couple of string scans over an
//!   already-loaded `Vec<SkillBrief>`.
//! * [`SkillIndex::prepare`] — a **cheap, deterministic** relevance match
//!   between the brief's prompt and each skill's name + description (OCEAN-283
//!   ranking: exact metadata-token overlap, name-weighted, with a distinct-
//!   coverage bonus and an exact multiword-name phrase bonus, de-duplicated,
//!   and a minimum-score floor so a single weak common-word hit never injects
//!   noise), returning the top-N most relevant skills. The per-turn consult
//!   ranks only the operator's own words ([`operator_text`]) and selects only
//!   skills the prompt *names* (a majority of the name's words); description
//!   words only corroborate and order. No
//!   embeddings, no LLM — the `docs/LONGHOUSE.md` "cheap fast model reranker"
//!   remains the named follow-up; this is the bounded deterministic prefilter
//!   (step 1 of the documented selection path) that it would sit on top of.
//!
//! SOPs have no real on-disk source yet; their briefs are intentionally always
//! empty (the type exists so the daemon contract is stable; we do not fabricate
//! SOP sources).
//!
//! Workflows **are** now populated: [`WorkflowIndex`] scans
//! `{cwd}/docs/orchestrator/workflows/` (or any explicit dir set in
//! [`WorkflowRoots`]), parses each `.md` file's YAML frontmatter (`name:` +
//! `description:`), and surfaces ranked [`WorkflowBrief`] entries. The same
//! fail-open and TTL-cache discipline applies: a missing dir returns empty,
//! malformed files are skipped, and the scan runs at most once per TTL window
//! per root via [`cached_workflows_for`] (a sibling cache keyed by
//! [`WorkflowRoots`], separate from the skill cache to prevent cross-stale
//! invalidation).
//!
//! The daemon hook + prompt injection live in `main.rs` (default-on, fail-open,
//! time-bounded); this module is the read-only library half it calls.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

/// How many skill briefs `prepare` returns at most. `docs/LONGHOUSE.md`
/// §"Skill Librarian" calls for "3–7 compact skill briefs". The automatic
/// consult is prepended to EVERY turn, so it takes the low end: three briefs
/// at most, and none at all when nothing clears the relevance bar.
pub const DEFAULT_TOP_N: usize = 3;

/// How long a cached [`SkillIndex`] stays fresh before the next consult re-walks
/// disk. A skill library changes rarely (an operator edits a `skill.yaml` now
/// and then), so a coarse TTL keeps default-on consults off the disk almost
/// always while still picking up edits within a minute — no file-watcher needed.
/// Override with `OCEAN_LONGHOUSE_SKILL_TTL_SECS` (0 disables caching entirely,
/// e.g. for a test that wants a guaranteed-fresh scan).
pub const CACHE_TTL: Duration = Duration::from_secs(60);

/// The compact task/session brief the daemon sends Longhouse before a turn.
///
/// This mirrors the daemon's own turn request shape (`POST /v1/agent/turns`)
/// minus the heavy bits — Longhouse only needs the prompt to rank skills, plus
/// a little context for future SOP/workflow selection.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnBrief {
    /// The daemon session this turn belongs to (opaque to Longhouse).
    #[serde(default)]
    pub session_id: String,
    /// The user/agent prompt for the upcoming turn — the text we rank against.
    pub prompt: String,
    /// Working directory of the turn, if known (reserved for repo-local skill
    /// scoping + future SOP selection).
    #[serde(default)]
    pub cwd: Option<String>,
    /// Which client is steering (e.g. `"tui"`, `"surface"`, `"voice"`).
    /// Reserved for future client-aware SOP reminders; unused in v1 ranking.
    #[serde(default)]
    pub client_type: Option<String>,
}

impl TurnBrief {
    /// Convenience constructor for the common "just a prompt" case.
    pub fn from_prompt(prompt: impl Into<String>) -> Self {
        Self {
            prompt: prompt.into(),
            ..Default::default()
        }
    }
}

/// Where a loaded skill came from — useful for the daemon to fetch the full body
/// later and for debugging which library a brief was sourced from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillSource {
    /// `~/.config/ocean-rs/skills/**` — Ocean's own user library (either format).
    Ocean,
    /// `~/.spawner/skills/**/skill.yaml`
    Spawner,
    /// `~/.codex/skills/**/SKILL.md`
    Codex,
    /// Repo-local `./skills/**`
    Repo,
    ProjectCodex,
    #[serde(alias = "project_opencode")]
    ProjectOpenCode,
    ProjectClaude,
}

/// A *compact* skill brief: name + one-line when-to-use, plus where the full
/// body lives. Deliberately NOT the full skill body — the prep loop surfaces
/// candidates; the daemon fetches the body on demand if a skill is selected.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillBrief {
    /// Human-facing skill name (spawner `name`, codex frontmatter `name`).
    pub name: String,
    /// One-line "when to use" / description (spawner `description`, codex
    /// frontmatter `description`). May be empty if the file omitted it.
    pub description: String,
    /// Absolute path to the source file the brief was parsed from.
    pub source_path: PathBuf,
    /// Which library this came from.
    pub source: SkillSource,
}

/// A compact SOP reminder. **No real on-disk source exists yet** — present so
/// the daemon contract is stable; always empty until a SOP loader is added.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SopBrief {
    pub name: String,
    pub description: String,
    pub source_path: PathBuf,
}

/// A compact workflow/routine suggestion sourced from a `.md` file with YAML
/// frontmatter (`name:` + `description:`). Populated by [`WorkflowIndex`]
/// scanning `docs/orchestrator/workflows/` (or any configured dir).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkflowBrief {
    pub name: String,
    pub description: String,
    pub source_path: PathBuf,
}

/// The read-only result of a pre-turn preparation: the compact briefs the daemon
/// injects into the main agent prompt.
///
/// `Default` is the **fail-open** result: all empty. `prepare` returns this when
/// nothing loaded or nothing was relevant, so the prep loop never blocks a turn.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnPrep {
    pub skills: Vec<SkillBrief>,
    pub sops: Vec<SopBrief>,
    pub workflows: Vec<WorkflowBrief>,
}

impl TurnPrep {
    /// True when there is nothing to inject (the fail-open / no-op case).
    pub fn is_empty(&self) -> bool {
        self.skills.is_empty() && self.sops.is_empty() && self.workflows.is_empty()
    }
}

/// One selected skill together with the exact deterministic ranking evidence.
/// Only compact metadata is exposed; the skill body is never loaded or returned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExplainedSkillMatch {
    pub brief: SkillBrief,
    pub score: u32,
    pub matched_prompt_terms: Vec<String>,
    /// Whether the complete retained multiword name occurred contiguously in
    /// the prompt and contributed the exact-name phrase bonus.
    #[serde(default)]
    pub exact_name_phrase: bool,
}

/// One selected workflow together with the exact deterministic ranking evidence.
/// Only frontmatter-derived compact metadata is exposed; the body is never returned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExplainedWorkflowMatch {
    pub brief: WorkflowBrief,
    pub score: u32,
    pub matched_prompt_terms: Vec<String>,
    /// Whether the complete retained multiword name occurred contiguously in
    /// the prompt and contributed the exact-name phrase bonus.
    #[serde(default)]
    pub exact_name_phrase: bool,
}

/// Read-only inspection of the ordinary preparation ranking.
///
/// `prep` is the exact ordinary [`TurnPrep`] for the same brief and cap. Candidate
/// counts are the de-duplicated entries that cleared the ordinary relevance floor,
/// before `top_n` truncation; indexed counts are all compact briefs in each index.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnPrepInspection {
    pub skills_indexed: usize,
    pub skill_candidates: usize,
    pub workflows_indexed: usize,
    pub workflow_candidates: usize,
    pub selected_skills: Vec<ExplainedSkillMatch>,
    pub selected_workflows: Vec<ExplainedWorkflowMatch>,
    pub prep: TurnPrep,
}

/// Configurable roots for the skill index. Defaults to the documented sources
/// (`docs/LONGHOUSE.md` §"Skill Librarian"). Any root may be absent on disk — the
/// loader skips missing dirs silently.
///
/// `Hash`/`Eq` so it can key the process-wide [`cached_index_for`] cache: two
/// turns with the same roots share one loaded index.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SkillRoots {
    /// `~/.config/ocean-rs/skills` — Ocean's native user skill library
    /// (`OCEAN_SKILLS_DIR` overrides). Accepts both `skill.yaml` and `SKILL.md`.
    pub ocean: Option<PathBuf>,
    /// `~/.spawner/skills` — spawner `skill.yaml` files.
    pub spawner: Option<PathBuf>,
    /// `~/.codex/skills` — codex `SKILL.md` files.
    pub codex: Option<PathBuf>,
    /// Repo-local `./skills` (relative to a cwd, if provided).
    pub repo: Option<PathBuf>,
    /// Confined, bounded project manifests supplied by the operator resolver.
    pub project: Vec<ProjectSkill>,
}

/// Project snapshots use exact name identity and discovered SKILL.md fetch paths.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProjectSkill {
    pub source_path: PathBuf,
    pub source: SkillSource,
    pub markdown: Result<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillDiagnostic {
    pub source_path: PathBuf,
    pub source: SkillSource,
    pub diagnostic: String,
}

impl Default for SkillRoots {
    /// The documented default roots, with `~` expanded from `$HOME`.
    fn default() -> Self {
        Self {
            ocean: ocean_root_from(std::env::var_os("OCEAN_SKILLS_DIR")),
            spawner: home_join(".spawner/skills"),
            codex: home_join(".codex/skills"),
            // Repo-local skills are cwd-relative and the daemon supplies the cwd
            // per-turn; the global default index does not assume one.
            repo: None,
            project: Vec::new(),
        }
    }
}

impl SkillRoots {
    /// Roots scoped to a specific repo cwd: the documented home roots plus the
    /// repo's `./skills` dir. Used when the daemon knows the turn's cwd.
    pub fn for_cwd(cwd: impl AsRef<Path>) -> Self {
        Self {
            repo: Some(cwd.as_ref().join("skills")),
            ..Self::default()
        }
    }
}

/// Expand `~/<rest>` against `$HOME`. Returns `None` if `$HOME` is unset (the
/// loader then simply has no home root — fail-open).
fn home_join(rest: &str) -> Option<PathBuf> {
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(rest))
}

/// Resolve the Ocean-native skill root: an explicit non-empty
/// `OCEAN_SKILLS_DIR` wins; otherwise `~/.config/ocean-rs/skills`. Pure in its
/// argument so tests can exercise both branches without touching the process
/// environment (env mutation races parallel tests).
fn ocean_root_from(env_override: Option<std::ffi::OsString>) -> Option<PathBuf> {
    match env_override {
        Some(dir) if !dir.is_empty() => Some(PathBuf::from(dir)),
        _ => home_join(".config/ocean-rs/skills"),
    }
}

/// The loaded, cached skill index. Built once via [`SkillIndex::load`] /
/// [`SkillIndex::load_from`], then queried per-turn via [`SkillIndex::prepare`]
/// — the scan does NOT re-run on every prepare call.
#[derive(Debug, Clone, Default)]
pub struct SkillIndex {
    skills: Vec<SkillBrief>,
    diagnostics: Vec<SkillDiagnostic>,
    /// Lowercase terms so common across the library's descriptions that a
    /// description-only hit on them says nothing about fit (see
    /// [`generic_description_terms`]).
    generic_terms: std::collections::HashSet<String>,
}

impl SkillIndex {
    /// Load the index from the documented default roots
    /// (`~/.config/ocean-rs/skills`, `~/.spawner/skills`, `~/.codex/skills`).
    /// Never errors: missing dirs and malformed files are skipped (the latter
    /// logged at `warn`/`debug`).
    pub fn load() -> Self {
        Self::load_from(&SkillRoots::default())
    }

    /// Load the index from explicit roots (used by tests + cwd-scoped loads).
    pub fn load_from(roots: &SkillRoots) -> Self {
        let mut skills = Vec::new();

        // Ocean's native library scans first — product-owned packs lead the
        // index; foreign libraries (spawner/codex) follow.
        if let Some(dir) = &roots.ocean {
            scan_dir(dir, SkillSource::Ocean, &mut skills);
        }
        if let Some(dir) = &roots.spawner {
            scan_dir(dir, SkillSource::Spawner, &mut skills);
        }
        if let Some(dir) = &roots.codex {
            scan_dir(dir, SkillSource::Codex, &mut skills);
        }
        if let Some(dir) = &roots.repo {
            scan_dir(dir, SkillSource::Repo, &mut skills);
        }

        let mut index = Self::from_briefs(skills);
        index.add_project_skills(&roots.project);
        index
    }

    fn add_project_skills(&mut self, project: &[ProjectSkill]) {
        let mut diagnostics = Vec::new();
        let mut foreign = Vec::new();
        for file in project {
            let parsed = file.markdown.as_ref().ok().and_then(|text| {
                let metadata: serde_yaml_ng::Value =
                    serde_yaml_ng::from_str(&extract_frontmatter(text)?).ok()?;
                let name = Some(metadata.get("name")?.as_str()?.to_owned()).filter(|s| {
                    !s.trim().is_empty() && s.len() <= 128 && !s.chars().any(char::is_control)
                })?;
                let description =
                    Some(metadata.get("description")?.as_str()?.to_owned()).filter(|s| {
                        !s.trim().is_empty()
                            && s.len() <= 4096
                            && !s.chars().any(|c| c.is_control() && c != '\n' && c != '\t')
                    })?;
                Some(SkillBrief {
                    name,
                    description,
                    source_path: file.source_path.clone(),
                    source: file.source,
                })
            });
            match parsed {
                Some(brief) => foreign.push(brief),
                None => diagnostics.push(SkillDiagnostic {
                    source_path: file.source_path.clone(),
                    source: file.source,
                    diagnostic:
                        "invalid SKILL.md metadata: expected bounded name and description strings"
                            .to_owned(),
                }),
            }
        }
        // Filter every cached/home and project definition of supplied exact names.
        let identities: std::collections::HashSet<_> =
            foreign.iter().map(|s| s.name.clone()).collect();
        self.skills.append(&mut foreign);
        let mut counts = HashMap::new();
        for skill in &self.skills {
            let identity = skill.name.clone();
            if identities.contains(&identity) {
                let (native, foreign) = counts.entry(identity).or_insert((false, 0));
                if matches!(skill.source, SkillSource::Ocean | SkillSource::Repo) {
                    *native = true;
                } else {
                    *foreign += 1;
                }
            }
        }
        self.skills.retain(|skill| {
            if matches!(skill.source, SkillSource::Ocean | SkillSource::Repo) {
                return true;
            }
            match counts.get(&skill.name) {
                Some((true, _)) => false,
                Some((false, count)) if *count > 1 => {
                    diagnostics.push(SkillDiagnostic {
                        source_path: skill.source_path.clone(),
                        source: skill.source,
                        diagnostic: "ambiguous foreign skill name; no definition exposed"
                            .to_owned(),
                    });
                    false
                }
                _ => true,
            }
        });
        for diagnostic in &diagnostics {
            tracing::warn!(path = ?diagnostic.source_path, source = ?diagnostic.source, diagnostic = %diagnostic.diagnostic, "project skill rejected");
        }
        tracing::debug!(count = self.skills.len(), "longhouse skill index loaded");
        self.diagnostics = diagnostics;
        self.generic_terms = generic_description_terms(&self.skills);
    }

    pub fn diagnostics(&self) -> &[SkillDiagnostic] {
        &self.diagnostics
    }

    /// Build an index directly from already-parsed briefs (test/embed helper).
    pub fn from_briefs(skills: Vec<SkillBrief>) -> Self {
        let generic_terms = generic_description_terms(&skills);
        Self {
            skills,
            diagnostics: Vec::new(),
            generic_terms,
        }
    }

    /// The number of skills currently indexed.
    pub fn len(&self) -> usize {
        self.skills.len()
    }

    /// True when no skills are indexed.
    pub fn is_empty(&self) -> bool {
        self.skills.is_empty()
    }

    /// Read-only view of the loaded briefs.
    pub fn skills(&self) -> &[SkillBrief] {
        &self.skills
    }

    /// The pre-turn preparation step. Returns the top [`DEFAULT_TOP_N`] skills
    /// most relevant to the brief's prompt by cheap keyword overlap, plus ranked
    /// [`WorkflowBrief`]s sourced from `{cwd}/docs/orchestrator/workflows/`
    /// when the brief carries a `cwd`. SOPs remain empty (no on-disk source yet).
    ///
    /// Deterministic + fail-open: an empty/irrelevant prompt, an empty skill
    /// index, or a missing workflow dir all yield empty results without error.
    pub fn prepare(&self, brief: &TurnBrief) -> TurnPrep {
        self.prepare_top_n(brief, DEFAULT_TOP_N)
    }

    /// Same as [`prepare`](Self::prepare) but with an explicit result cap
    /// applied to both skills and workflows.
    ///
    /// Only the operator's own words are ranked ([`operator_text`]): carried-over
    /// chat history, folder-agent instructions and earlier consult blocks are
    /// set aside first, so a consult can never feed on its own output.
    pub fn prepare_top_n(&self, brief: &TurnBrief, top_n: usize) -> TurnPrep {
        let brief = &operator_brief(brief);
        let workflows = workflows_for_brief(brief, top_n);
        TurnPrep {
            skills: self.rank_skills(&brief.prompt, top_n, self.consult_scoring()),
            sops: Vec::new(),
            workflows,
        }
    }

    /// The consult's selection rule for this library.
    fn consult_scoring(&self) -> Scoring<'_> {
        Scoring::consult(&self.generic_terms)
    }

    /// Rank skills for an explicit role or objective (sub-agent assembly).
    ///
    /// Unlike the per-turn consult this is description-tolerant: a role such
    /// as "security reviewer auditing code" should find `Security Hardening`
    /// through its description, and the caller asked for skills on purpose.
    /// The whole prompt is ranked as given. SOPs and workflows stay empty.
    pub fn rank_for_role(&self, brief: &TurnBrief, top_n: usize) -> TurnPrep {
        TurnPrep {
            skills: self.rank_skills(&brief.prompt, top_n, Scoring::TOLERANT),
            sops: Vec::new(),
            workflows: Vec::new(),
        }
    }

    /// Inspect the exact ordinary ranking with the default result cap.
    pub fn inspect(&self, brief: &TurnBrief) -> TurnPrepInspection {
        self.inspect_top_n(brief, DEFAULT_TOP_N)
    }

    /// Inspect the exact ordinary ranking with an explicit result cap.
    ///
    /// This is a projection of the same scored candidate lists used by
    /// [`prepare_top_n`](Self::prepare_top_n), not a second debug scorer. It
    /// reports only compact briefs, scores, and matched prompt terms.
    pub fn inspect_top_n(&self, brief: &TurnBrief, top_n: usize) -> TurnPrepInspection {
        let brief = &operator_brief(brief);
        let (selected_skills, skill_candidates) =
            self.rank_skills_explained(&brief.prompt, top_n, self.consult_scoring());
        let workflow_inspection = workflows_inspection_for_brief(brief, top_n);

        let prep = TurnPrep {
            skills: selected_skills
                .iter()
                .map(|selected| selected.brief.clone())
                .collect(),
            sops: Vec::new(),
            workflows: workflow_inspection
                .selected
                .iter()
                .map(|selected| selected.brief.clone())
                .collect(),
        };

        TurnPrepInspection {
            skills_indexed: self.len(),
            skill_candidates,
            workflows_indexed: workflow_inspection.indexed,
            workflow_candidates: workflow_inspection.candidates,
            selected_skills,
            selected_workflows: workflow_inspection.selected,
            prep,
        }
    }

    /// Rank every skill against the prompt and return the best `top_n`.
    ///
    /// OCEAN-283 ranking — a better deterministic prefilter than raw keyword
    /// overlap, still no model in the loop:
    ///
    /// * **Exact token-set match, not substring/count.** Prompt and metadata are
    ///   compared at alphanumeric term boundaries, so `rust` cannot match
    ///   `trust`; duplicate prompt words and repeated description words add no
    ///   score. A closed allowlist retains high-signal two-letter domain terms.
    /// * **Name weighted over description.** A prompt term hitting the skill's
    ///   *name* (the strongest signal of what it's for) scores more than one
    ///   hitting only the description. A complete retained multiword name in
    ///   prompt order receives one inspectable phrase bonus.
    /// * **Distinct-coverage bonus.** Matching several *different* prompt terms
    ///   beats matching one term, so a skill that's relevant on multiple axes
    ///   outranks an incidental single-word collision.
    /// * **Minimum-score floor.** A lone weak description-only hit falls below
    ///   [`MIN_RELEVANCE_SCORE`] and is dropped — default-on means every turn
    ///   consults, so we inject a brief only when it's *genuinely* relevant,
    ///   never noise.
    /// * **De-duplicated by identity.** The same `(name, source_path)` candidate
    ///   reachable through overlapping roots occupies one slot. Distinct files
    ///   are intentionally not collapsed solely because their names match.
    ///
    /// Skills below the floor are dropped — we never pad results to `top_n` with
    /// irrelevant skills. Ties break deterministically (score, then name, then
    /// path) so the same prompt always yields the same briefs.
    fn rank_skills(&self, prompt: &str, top_n: usize, scoring: Scoring<'_>) -> Vec<SkillBrief> {
        if top_n == 0 || self.skills.is_empty() {
            return Vec::new();
        }

        let prompt_terms = PromptTerms::from_text(prompt);
        if prompt_terms.is_empty() {
            return Vec::new();
        }

        // Preserve the automatic hook's bounded profile: tokenize the prompt
        // once, score and sort once, then stop de-duplicating as soon as `top_n`
        // is filled. Only inspection retains explanations and counts every candidate.
        let mut seen: std::collections::HashSet<(&str, &Path)> = std::collections::HashSet::new();
        self.scored_skills(&prompt_terms, scoring)
            .into_iter()
            .filter(|(_, skill)| seen.insert((skill.name.as_str(), skill.source_path.as_path())))
            .take(top_n)
            .map(|(_, skill)| skill.clone())
            .collect()
    }

    /// Inspect the authoritative scored skill order. Candidate count is measured
    /// after the ordinary de-duplication rule and before the result cap; matched
    /// term strings are allocated only for selected inspection entries.
    fn rank_skills_explained(
        &self,
        prompt: &str,
        top_n: usize,
        scoring: Scoring<'_>,
    ) -> (Vec<ExplainedSkillMatch>, usize) {
        if self.skills.is_empty() {
            return (Vec::new(), 0);
        }

        let prompt_terms = PromptTerms::from_text(prompt);
        if prompt_terms.is_empty() {
            return (Vec::new(), 0);
        }

        let mut seen: std::collections::HashSet<(&str, &Path)> = std::collections::HashSet::new();
        let mut selected = Vec::new();
        let mut candidate_count = 0usize;
        for (score, skill) in self.scored_skills(&prompt_terms, scoring) {
            if !seen.insert((skill.name.as_str(), skill.source_path.as_path())) {
                continue;
            }
            candidate_count += 1;
            if selected.len() < top_n {
                let evidence =
                    relevance_evidence(&prompt_terms, &skill.name, &skill.description, scoring);
                debug_assert_eq!(score, evidence.score);
                selected.push(ExplainedSkillMatch {
                    brief: skill.clone(),
                    score,
                    matched_prompt_terms: evidence.matched_prompt_terms,
                    exact_name_phrase: evidence.exact_name_phrase,
                });
            }
        }
        (selected, candidate_count)
    }

    /// Score and sort relevant skills once. Both ordinary preparation and
    /// inspection project this same order, floor, and tie-break path.
    fn scored_skills<'a>(
        &'a self,
        prompt_terms: &PromptTerms<'_>,
        scoring: Scoring<'_>,
    ) -> Vec<(u32, &'a SkillBrief)> {
        let mut scored: Vec<_> = self
            .skills
            .iter()
            .filter_map(|skill| {
                let score = relevance_score(prompt_terms, &skill.name, &skill.description, scoring);
                (score >= MIN_RELEVANCE_SCORE).then_some((score, skill))
            })
            .collect();
        scored.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| a.1.name.cmp(&b.1.name))
                .then_with(|| a.1.source_path.cmp(&b.1.source_path))
        });
        scored
    }
}

/// Process-wide TTL cache of loaded [`SkillIndex`]es, keyed by [`SkillRoots`].
///
/// Now that the daemon's prepare-hook is **default-on** (OCEAN-283), every turn
/// consults — so we must NOT re-walk `~/.spawner` / `~/.codex` (+ repo `./skills`)
/// from disk each time. [`cached_index_for`] loads an index at most once per
/// [`CACHE_TTL`] window per root-set; subsequent consults in that window reuse
/// the in-memory `Arc<SkillIndex>`, making the steady-state cost of a consult a
/// couple of string scans over an already-loaded `Vec<SkillBrief>`.
///
/// Std-only (`OnceLock<Mutex<…>>`) and **poison-tolerant** (a panic while another
/// thread held the lock must not wedge every future turn — the same discipline
/// as the rest of this repo's long-lived shared state, OCEAN-287): we recover the
/// guard from a poisoned lock rather than propagate the panic.
struct CacheEntry {
    index: std::sync::Arc<SkillIndex>,
    loaded_at: Instant,
}

fn index_cache() -> &'static Mutex<HashMap<SkillRoots, CacheEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<SkillRoots, CacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The cache TTL, overridable via `OCEAN_LONGHOUSE_SKILL_TTL_SECS`. A value of
/// `0` disables caching (every call re-walks disk) — useful for a test that
/// needs a guaranteed-fresh scan, or an operator who edits skills constantly.
fn cache_ttl() -> Duration {
    match std::env::var("OCEAN_LONGHOUSE_SKILL_TTL_SECS") {
        Ok(v) => match v.trim().parse::<u64>() {
            Ok(secs) => Duration::from_secs(secs),
            Err(_) => CACHE_TTL,
        },
        Err(_) => CACHE_TTL,
    }
}

/// Return a cached [`SkillIndex`] for `roots`, loading it from disk only if the
/// cache is cold or the cached copy is older than [`cache_ttl`]. This is the
/// entry point the daemon's default-on prepare-hook uses so a consult does not
/// re-walk the skill libraries every turn.
///
/// Fail-open like everything in this module: loading never errors (missing dirs
/// and malformed files are skipped), and a poisoned cache lock is recovered, so
/// a consult can always get *some* index back (an empty one at worst).
pub fn cached_index_for(roots: &SkillRoots) -> std::sync::Arc<SkillIndex> {
    // Compose fresh project snapshots outside the native/home TTL cache keys.
    if !roots.project.is_empty() {
        let mut native = roots.clone();
        native.project.clear();
        let mut index = (*cached_index_for(&native)).clone();
        index.add_project_skills(&roots.project);
        return std::sync::Arc::new(index);
    }
    let ttl = cache_ttl();

    // TTL == 0 → caching disabled: always load fresh, don't touch the map.
    if ttl.is_zero() {
        return std::sync::Arc::new(SkillIndex::load_from(roots));
    }

    let mut cache = index_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    if let Some(entry) = cache.get(roots) {
        if entry.loaded_at.elapsed() < ttl {
            return std::sync::Arc::clone(&entry.index);
        }
    }

    // Cold or stale → load once, store, hand back.
    let index = std::sync::Arc::new(SkillIndex::load_from(roots));
    cache.insert(
        roots.clone(),
        CacheEntry {
            index: std::sync::Arc::clone(&index),
            loaded_at: Instant::now(),
        },
    );
    index
}

/// Convenience: cached index for the documented default roots (no repo `./skills`).
pub fn cached_index() -> std::sync::Arc<SkillIndex> {
    cached_index_for(&SkillRoots::default())
}

/// Drop all cached indexes. Test-only seam so a test that plants a skill on disk
/// can force the next [`cached_index_for`] to re-scan rather than serve a stale
/// entry left by an earlier test in the same process.
#[doc(hidden)]
pub fn clear_index_cache() {
    index_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clear();
}

// ── Workflow index ────────────────────────────────────────────────────────────

/// Configurable root for the workflow index. The documented default is
/// `{cwd}/docs/orchestrator/workflows/`; the dir may be absent on disk — the
/// loader skips it silently (fail-open).
///
/// `Hash`/`Eq` so it can key the process-wide [`cached_workflows_for`] cache.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WorkflowRoots {
    /// The directory to scan for `*.md` workflow docs with YAML frontmatter.
    pub dir: Option<PathBuf>,
}

impl WorkflowRoots {
    /// Roots derived from a known cwd: `{cwd}/docs/orchestrator/workflows/`.
    pub fn for_cwd(cwd: impl AsRef<Path>) -> Self {
        Self {
            dir: Some(cwd.as_ref().join("docs/orchestrator/workflows")),
        }
    }
}

/// The loaded, cached workflow index. Built once via [`WorkflowIndex::load_from`],
/// then queried per-turn — the scan does NOT re-run on every prepare call.
#[derive(Debug, Clone, Default)]
pub struct WorkflowIndex {
    workflows: Vec<WorkflowBrief>,
}

impl WorkflowIndex {
    /// Load the index from explicit roots. Never errors: missing dirs and
    /// malformed files are skipped (the latter logged at `warn`/`debug`).
    pub fn load_from(roots: &WorkflowRoots) -> Self {
        let mut workflows = Vec::new();
        if let Some(dir) = &roots.dir {
            scan_workflow_dir(dir, &mut workflows);
        }
        tracing::debug!(count = workflows.len(), "longhouse workflow index loaded");
        Self { workflows }
    }

    /// The number of workflow briefs currently indexed.
    pub fn len(&self) -> usize {
        self.workflows.len()
    }

    /// True when no workflows are indexed.
    pub fn is_empty(&self) -> bool {
        self.workflows.is_empty()
    }

    /// Read-only view of the loaded briefs.
    pub fn workflows(&self) -> &[WorkflowBrief] {
        &self.workflows
    }

    /// Rank workflows against a prompt and return the top `top_n`. Uses the
    /// same term-set scoring as skills: name hits weighted higher than
    /// description hits, minimum-score floor, deterministic tie-break.
    pub fn rank(&self, prompt: &str, top_n: usize) -> Vec<WorkflowBrief> {
        if top_n == 0 || self.workflows.is_empty() {
            return Vec::new();
        }
        let prompt_terms = PromptTerms::from_text(prompt);
        if prompt_terms.is_empty() {
            return Vec::new();
        }

        let mut seen: std::collections::HashSet<(&str, &Path)> = std::collections::HashSet::new();
        self.scored_workflows(&prompt_terms, Scoring::NAMED)
            .into_iter()
            .filter(|(_, workflow)| {
                seen.insert((workflow.name.as_str(), workflow.source_path.as_path()))
            })
            .take(top_n)
            .map(|(_, workflow)| workflow.clone())
            .collect()
    }

    fn rank_explained(&self, prompt: &str, top_n: usize) -> (Vec<ExplainedWorkflowMatch>, usize) {
        if self.workflows.is_empty() {
            return (Vec::new(), 0);
        }
        let prompt_terms = PromptTerms::from_text(prompt);
        if prompt_terms.is_empty() {
            return (Vec::new(), 0);
        }

        let mut seen: std::collections::HashSet<(&str, &Path)> = std::collections::HashSet::new();
        let mut selected = Vec::new();
        let mut candidate_count = 0usize;
        for (score, workflow) in self.scored_workflows(&prompt_terms, Scoring::NAMED) {
            if !seen.insert((workflow.name.as_str(), workflow.source_path.as_path())) {
                continue;
            }
            candidate_count += 1;
            if selected.len() < top_n {
                let evidence = relevance_evidence(
                    &prompt_terms,
                    &workflow.name,
                    &workflow.description,
                    Scoring::NAMED,
                );
                debug_assert_eq!(score, evidence.score);
                selected.push(ExplainedWorkflowMatch {
                    brief: workflow.clone(),
                    score,
                    matched_prompt_terms: evidence.matched_prompt_terms,
                    exact_name_phrase: evidence.exact_name_phrase,
                });
            }
        }
        (selected, candidate_count)
    }

    fn scored_workflows<'a>(
        &'a self,
        prompt_terms: &PromptTerms<'_>,
        scoring: Scoring<'_>,
    ) -> Vec<(u32, &'a WorkflowBrief)> {
        let mut scored: Vec<_> = self
            .workflows
            .iter()
            .filter_map(|workflow| {
                let score =
                    relevance_score(prompt_terms, &workflow.name, &workflow.description, scoring);
                (score >= MIN_RELEVANCE_SCORE).then_some((score, workflow))
            })
            .collect();
        scored.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| a.1.name.cmp(&b.1.name))
                .then_with(|| a.1.source_path.cmp(&b.1.source_path))
        });
        scored
    }
}

/// Walk one dir for `*.md` workflow docs, parsing each file's YAML frontmatter.
///
/// Missing dir → no-op (fail-open). Unreadable/garbled file → skipped + logged.
fn scan_workflow_dir(dir: &Path, out: &mut Vec<WorkflowBrief>) {
    if !dir.is_dir() {
        tracing::debug!(
            dir = %dir.display(),
            "longhouse workflow dir absent, skipping"
        );
        return;
    }

    for entry in WalkDir::new(dir)
        .follow_links(false)
        .into_iter()
        .filter_map(|e| match e {
            Ok(e) => Some(e),
            Err(err) => {
                tracing::debug!(error = %err, "skipping unreadable workflow dir entry");
                None
            }
        })
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        let is_md = path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| ext.eq_ignore_ascii_case("md"))
            .unwrap_or(false);
        if !is_md {
            continue;
        }

        match parse_workflow_md(path) {
            Some(brief) => out.push(brief),
            None => {
                tracing::warn!(
                    path = %path.display(),
                    "skipping workflow doc: no usable name in frontmatter"
                );
            }
        }
    }
}

/// Parse a workflow `.md` file's YAML frontmatter for `name:` + `description:`.
///
/// Reuses the existing [`extract_frontmatter`] + [`frontmatter_fields`] helpers —
/// the same path as `parse_skill_md`, but without the `SKILL.md` filename gate
/// and with no heading fallback (a workflow doc without a frontmatter `name` is
/// simply skipped).
fn parse_workflow_md(path: &Path) -> Option<WorkflowBrief> {
    let text = std::fs::read_to_string(path).ok()?;
    let fm = extract_frontmatter(&text)?;
    let fields = frontmatter_fields(&fm)?;
    let name = fields.string("name").filter(|s| !s.is_empty())?;
    let description = fields.string("description").unwrap_or_default();
    Some(WorkflowBrief {
        name,
        description,
        source_path: path.to_path_buf(),
    })
}

struct WorkflowCacheEntry {
    index: std::sync::Arc<WorkflowIndex>,
    loaded_at: Instant,
}

fn workflow_cache() -> &'static Mutex<HashMap<WorkflowRoots, WorkflowCacheEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<WorkflowRoots, WorkflowCacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Return a cached [`WorkflowIndex`] for `roots`, loading from disk only when
/// the cache is cold or older than [`cache_ttl`]. Separate from the skill
/// cache (`index_cache`) so editing a workflow doc doesn't stale-invalidate
/// the skill index and vice versa. Same fail-open, poison-tolerant discipline.
pub fn cached_workflows_for(roots: &WorkflowRoots) -> std::sync::Arc<WorkflowIndex> {
    let ttl = cache_ttl();

    if ttl.is_zero() {
        return std::sync::Arc::new(WorkflowIndex::load_from(roots));
    }

    let mut cache = workflow_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    if let Some(entry) = cache.get(roots) {
        if entry.loaded_at.elapsed() < ttl {
            return std::sync::Arc::clone(&entry.index);
        }
    }

    let index = std::sync::Arc::new(WorkflowIndex::load_from(roots));
    cache.insert(
        roots.clone(),
        WorkflowCacheEntry {
            index: std::sync::Arc::clone(&index),
            loaded_at: Instant::now(),
        },
    );
    index
}

/// Drop all cached workflow indexes. Test-only seam (mirrors [`clear_index_cache`]).
#[doc(hidden)]
pub fn clear_workflow_cache() {
    workflow_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clear();
}

/// Derive and rank workflow briefs from the cwd encoded in a [`TurnBrief`].
/// Returns empty when the brief has no cwd or the workflow dir is absent.
/// This is the single call-site that [`SkillIndex::prepare`] and
/// [`SkillIndex::prepare_top_n`] use to populate `TurnPrep::workflows`.
fn workflows_for_brief(brief: &TurnBrief, top_n: usize) -> Vec<WorkflowBrief> {
    let cwd = match brief.cwd.as_deref().filter(|c| !c.trim().is_empty()) {
        Some(cwd) => cwd,
        None => return Vec::new(),
    };
    let roots = WorkflowRoots::for_cwd(cwd);
    cached_workflows_for(&roots).rank(&brief.prompt, top_n)
}

#[derive(Default)]
struct WorkflowInspection {
    indexed: usize,
    candidates: usize,
    selected: Vec<ExplainedWorkflowMatch>,
}

/// Load the same cwd-confined cached workflow index as ordinary preparation,
/// then derive the explicit inspection projection from its authoritative score.
fn workflows_inspection_for_brief(brief: &TurnBrief, top_n: usize) -> WorkflowInspection {
    let cwd = match brief.cwd.as_deref().filter(|c| !c.trim().is_empty()) {
        Some(c) => c,
        None => return WorkflowInspection::default(),
    };
    let roots = WorkflowRoots::for_cwd(cwd);
    let index = cached_workflows_for(&roots);
    let indexed = index.len();
    let (selected, candidates) = index.rank_explained(&brief.prompt, top_n);
    WorkflowInspection {
        indexed,
        candidates,
        selected,
    }
}

// ── Skill scoring ─────────────────────────────────────────────────────────────

/// Minimum relevance score for a skill to be surfaced. A single description-only
/// term hit scores `DESC_HIT` (1) + the 1-distinct-term coverage bonus (1) = 2;
/// we require strictly more than that so a lone incidental word match is dropped
/// — only a name hit, or coverage of ≥2 distinct prompt terms, clears the floor.
/// This is the "don't inject noise into every turn" guard for default-on.
/// It sits on top of the name gate in [`analyze_relevance`], which already
/// scores a candidate the prompt never names as 0.
const MIN_RELEVANCE_SCORE: u32 = 3;

/// A description term is *generic* when more than one in
/// [`GENERIC_TERM_SHARE`] of the indexed skills mention it AND at least
/// [`GENERIC_TERM_MIN_SKILLS`] do. The absolute floor keeps small libraries
/// (and test fixtures) from treating every shared word as generic.
const GENERIC_TERM_SHARE: usize = 10;
const GENERIC_TERM_MIN_SKILLS: usize = 8;

/// Terms that appear across so much of the library's metadata (`skill`,
/// `design`, `covers`, …) that a description hit on them carries no signal.
/// Computed once per index load. Name hits are never affected.
fn generic_description_terms(skills: &[SkillBrief]) -> std::collections::HashSet<String> {
    let mut document_frequency: HashMap<String, usize> = HashMap::new();
    for skill in skills {
        let mut seen = std::collections::HashSet::new();
        for term in metadata_terms(&skill.name).chain(metadata_terms(&skill.description)) {
            let term = term.to_ascii_lowercase();
            if seen.insert(term.clone()) {
                *document_frequency.entry(term).or_default() += 1;
            }
        }
    }
    let total = skills.len();
    document_frequency
        .into_iter()
        .filter(|(_, df)| *df >= GENERIC_TERM_MIN_SKILLS && df * GENERIC_TERM_SHARE > total)
        .map(|(term, _)| term)
        .collect()
}

/// Copy of `brief` whose prompt is only the operator's own words.
fn operator_brief(brief: &TurnBrief) -> TurnBrief {
    TurnBrief {
        prompt: operator_text(&brief.prompt),
        ..brief.clone()
    }
}

/// Spans other layers wrap around the operator's words, as (open, close).
/// An unclosed span runs to the end of the prompt.
const LAYERED_SPANS: &[(&str, &str)] = &[
    // Chat-rollover carryover a client (the factory console) prepends:
    // earlier messages, possibly including earlier consult text.
    ("<!--earlier-->", "<!--/earlier-->"),
    // Folder-agent instructions, should a client send them already composed.
    (
        "[folder-agent instructions]",
        "[end folder-agent instructions]",
    ),
];

/// A client marks a whole turn it composed itself (no operator words in it,
/// e.g. the factory console reporting a finished sub-thread) by starting the
/// prompt with this marker.
const UNSAID_MARKER: &str = "<!--unsaid";

/// Header of the block this consult itself renders.
const CONSULT_MARKER: &str = "Longhouse consult (advisory";

/// Layers that may follow a consult block; the block ends at the blank line
/// before the first of them, else at its first blank line.
const AFTER_CONSULT: &[&str] = &[
    "\n\n[folder-agent instructions]",
    "\n\nOperator guidance for this turn:",
    "\n\n<!--earlier-->",
];

/// The part of a turn prompt that is the operator's own text, the only text
/// the consult ranks. Earlier consult blocks, carried-over chat history and
/// folder-agent instructions are removed: ranking them let one turn's consult
/// (or a skill description quoted back as history) select the same skills on
/// every later turn, and matched every turn against the agent's standing
/// instructions instead of what was asked. A turn marked unsaid has no
/// operator text at all.
pub fn operator_text(prompt: &str) -> String {
    let mut text = prompt.to_string();
    while let Some(start) = text.find(CONSULT_MARKER) {
        let rest = &text[start..];
        let end = AFTER_CONSULT
            .iter()
            .filter_map(|layer| rest.find(layer))
            .min()
            .or_else(|| rest.find("\n\n"))
            .map_or(text.len(), |offset| start + offset);
        text.replace_range(start..end, "");
    }
    for (open, close) in LAYERED_SPANS {
        while let Some(start) = text.find(open) {
            let end = text[start..]
                .find(close)
                .map_or(text.len(), |offset| start + offset + close.len());
            text.replace_range(start..end, "");
        }
    }
    if text.trim_start().starts_with(UNSAID_MARKER) {
        return String::new();
    }
    text
}

/// Walk one root dir for skill files, parsing each into a [`SkillBrief`].
///
/// Missing dir → no-op. Unreadable/garbled file → skipped + logged, never fatal.
/// We look for `skill.yaml` (spawner) and `SKILL.md` (codex); a repo `./skills`
/// dir may hold either, so we accept both regardless of the declared source.
fn scan_dir(dir: &Path, source: SkillSource, out: &mut Vec<SkillBrief>) {
    if !dir.is_dir() {
        // Absent root is the normal case (a machine may have only one library).
        tracing::debug!(dir = %dir.display(), "longhouse skill root absent, skipping");
        return;
    }

    for entry in WalkDir::new(dir)
        .follow_links(false)
        .into_iter()
        .filter_map(|e| match e {
            Ok(e) => Some(e),
            Err(err) => {
                tracing::debug!(error = %err, "skipping unreadable skill dir entry");
                None
            }
        })
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        let file_name = match path.file_name().and_then(|n| n.to_str()) {
            Some(n) => n,
            None => continue,
        };

        let parsed = match file_name {
            "skill.yaml" | "skill.yml" => parse_skill_yaml(path),
            "SKILL.md" => parse_skill_md(path),
            _ => continue,
        };

        match parsed {
            Some(brief) => out.push(SkillBrief { source, ..brief }),
            None => {
                tracing::warn!(path = %path.display(), "skipping malformed skill file");
            }
        }
    }
}

/// Parse a spawner `skill.yaml`'s top-level `name` + `description` scalars.
///
/// Returns `None` if the file is unreadable, is not a YAML mapping, or has no
/// usable `name` (a skill with no name is unusable).
fn parse_skill_yaml(path: &Path) -> Option<SkillBrief> {
    let text = std::fs::read_to_string(path).ok()?;
    let fields = frontmatter_fields(&text)?;
    let name = fields.string("name").filter(|s| !s.is_empty())?;
    let description = fields.string("description").unwrap_or_default();
    Some(SkillBrief {
        name,
        description,
        source_path: path.to_path_buf(),
        // overwritten by scan_dir with the real source
        source: SkillSource::Spawner,
    })
}

/// Parse a codex `SKILL.md`'s YAML frontmatter `name` + `description`.
///
/// Frontmatter is the `---`-delimited block at the top of the file. Falls back
/// to the first markdown `# Heading` for the name if frontmatter lacks one.
fn parse_skill_md(path: &Path) -> Option<SkillBrief> {
    let text = std::fs::read_to_string(path).ok()?;
    let frontmatter = extract_frontmatter(&text);

    let frontmatter = frontmatter.as_deref().and_then(frontmatter_fields);
    // Frontmatter `name`, else the first markdown heading. A frontmatter block
    // that fails to parse as a mapping yields no fields, so the heading wins.
    let name = frontmatter
        .as_ref()
        .and_then(|f| f.string("name"))
        .filter(|s| !s.is_empty())
        .or_else(|| first_md_heading(&text))?;

    let description = frontmatter
        .as_ref()
        .and_then(|f| f.string("description"))
        .unwrap_or_default();

    Some(SkillBrief {
        name,
        description,
        source_path: path.to_path_buf(),
        // overwritten by scan_dir with the real source
        source: SkillSource::Codex,
    })
}

/// Pull the `---`…`---` YAML frontmatter block out of a markdown doc, if present.
fn extract_frontmatter(text: &str) -> Option<String> {
    let trimmed = text.trim_start_matches('\u{feff}');
    let mut lines = trimmed.lines();
    // First non-empty content must be the opening fence.
    if lines.next().map(str::trim) != Some("---") {
        return None;
    }
    let mut body = String::new();
    for line in lines {
        if line.trim() == "---" {
            return Some(body);
        }
        body.push_str(line);
        body.push('\n');
    }
    // No closing fence → not valid frontmatter.
    None
}

/// The top-level fields of a skill.yaml body or a `---`-delimited frontmatter
/// block. Only `name` and `description` are ever read, so the parsed mapping is
/// kept as generic YAML values and a scalar is pulled out on demand.
struct FrontmatterFields(serde_json::Value);

impl FrontmatterFields {
    /// Top-level `key` as a string: `None` when it is absent, null, or a list or
    /// nested mapping (not a usable brief field). Any other scalar — including a
    /// bare `yes` or `42` — yields its own text, and an empty string is returned
    /// as-is; callers decide whether an empty `name` is usable.
    fn string(&self, key: &str) -> Option<String> {
        match self.0.get(key)? {
            serde_json::Value::String(s) => Some(s.clone()),
            serde_json::Value::Null
            | serde_json::Value::Array(_)
            | serde_json::Value::Object(_) => None,
            other => Some(other.to_string()),
        }
    }
}

/// Parse a skill.yaml body or `---`-delimited frontmatter block into its
/// top-level [`FrontmatterFields`]. Returns `None` when the text is not a
/// mapping, so a garbled file is skipped rather than loaded with junk fields.
///
/// This is real YAML: block scalars (`>-`, `|`, `>+` …) load as their joined
/// text, quoted values are unescaped and inline `#` comments are dropped. A
/// non-string value under `name`/`description` is surfaced by
/// [`FrontmatterFields::string`] rather than failing the whole file.
///
/// An empty or whitespace-only block parses as null, hence not a mapping.
///
/// A spawner `skill.yaml` is a whole document, and real ones often carry a
/// syntax error deep in the body (an unquoted `:` inside a list item, a stray
/// tab in an embedded code sample) far below a perfectly good `name:` /
/// `description:` header. Only those two fields are ever read, so a document
/// that fails to parse is retried on the lines before the error's own line
/// ([`header_before_error`]). The header then loads with its real block-scalar
/// text, as the old line reader loaded its name; the broken body is simply
/// not indexed.
fn frontmatter_fields(block: &str) -> Option<FrontmatterFields> {
    match serde_yaml_ng::from_str::<serde_json::Value>(block) {
        Ok(value) => value.is_object().then_some(FrontmatterFields(value)),
        Err(err) => header_before_error(block, err.location()?.line()),
    }
}

/// Byte offset of the first character of 1-based `line`, or `block.len()` when
/// the document ends before it.
fn line_start(block: &str, line: usize) -> usize {
    match line {
        0 => 0,
        1 => 0,
        _ => block
            .match_indices('\n')
            .nth(line - 2)
            .map_or(block.len(), |(i, _)| i + 1),
    }
}

/// Re-parse the lines before the error's own line and shorter line prefixes
/// until one is a mapping, so a header that precedes a body-level YAML error
/// still loads. Fields on or after the error's line are lost; earlier ones
/// survive.
///
/// The cut is placed by the error's *line* number, never its index: libyaml
/// counts characters before the error, so on a document with multi-byte text
/// that number is not a byte offset into `block`, and slicing there drops
/// good header lines (or lands inside a character).
fn header_before_error(block: &str, error_line: usize) -> Option<FrontmatterFields> {
    let mut end = line_start(block, error_line);
    loop {
        if end == 0 {
            return None;
        }
        if let Ok(value) = serde_yaml_ng::from_str::<serde_json::Value>(&block[..end]) {
            if let Some(fields) = value.is_object().then_some(FrontmatterFields(value)) {
                return Some(fields);
            }
        }
        // Not a mapping: drop one more line next round. The prefix ends with
        // the newline before the line just cut, so step past it first.
        end = block[..end - 1]
            .rfind('\n')
            .map_or(0, |newline| newline + 1);
    }
}

/// First `# Heading` text in a markdown doc, used as a name fallback.
fn first_md_heading(text: &str) -> Option<String> {
    for line in text.lines() {
        let t = line.trim_start();
        if let Some(h) = t.strip_prefix("# ") {
            let h = h.trim();
            if !h.is_empty() {
                return Some(h.to_string());
            }
        }
    }
    None
}

/// Prompt terms retain both ordered occurrences (for exact-name phrase
/// detection) and a first-occurrence-ordered distinct set (for base scoring).
/// Candidate metadata is scanned by borrowed token boundaries, so the default-on
/// path does not allocate lowercase name/description copies per candidate.
#[derive(Debug)]
struct PromptTerms<'a> {
    distinct: Vec<String>,
    ordered: Vec<&'a str>,
}

impl<'a> PromptTerms<'a> {
    fn from_text(text: &'a str) -> Self {
        let mut seen = std::collections::BTreeSet::<String>::new();
        let mut distinct = Vec::new();
        let mut ordered = Vec::new();
        for word in text
            .split(|c: char| !c.is_alphanumeric())
            .filter(|word| !word.is_empty())
        {
            if !is_relevance_term(word) || is_stop_word_ascii_case(word) {
                continue;
            }
            // Ordered phrase evidence borrows the prompt slice; repetitive input
            // stores pointers, not one owned lowercase String per occurrence.
            ordered.push(word);
            if word.bytes().any(|byte| byte.is_ascii_uppercase()) {
                if seen.iter().any(|known| known.eq_ignore_ascii_case(word)) {
                    continue;
                }
                let lower = word.to_ascii_lowercase();
                seen.insert(lower.clone());
                distinct.push(lower);
            } else if !seen.contains(word) {
                let lower = word.to_string();
                seen.insert(lower.clone());
                distinct.push(lower);
            }
        }
        Self { distinct, ordered }
    }

    fn is_empty(&self) -> bool {
        self.distinct.is_empty()
    }
}

/// High-signal two-letter domain terms retained despite the ordinary three-byte
/// floor. The allowlist is deliberately closed: retaining every short token
/// would admit request boilerplate such as `to`, `in`, `me`, and `it`.
const SHORT_DOMAIN_TERMS: &[&str] = &["ad", "ai", "ci", "db", "os", "pr", "qa", "ui", "ux"];

fn is_relevance_term(word: &str) -> bool {
    word.len() >= 3
        || SHORT_DOMAIN_TERMS
            .iter()
            .any(|allowed| word.eq_ignore_ascii_case(allowed))
}

/// Common filler words that carry no skill-selection signal. This stays
/// conservative: topical words such as `review`, `build`, `deploy`, and
/// `workflow` remain eligible. The final six nouns close generic task/request
/// collisions without introducing a broad programming-language stop list.
const STOP_WORDS: &[&str] = &[
    "the",
    "and",
    "for",
    "you",
    "your",
    "with",
    "this",
    "that",
    "from",
    "into",
    "can",
    "will",
    "would",
    "should",
    "could",
    "have",
    "has",
    "are",
    "was",
    "were",
    "but",
    "not",
    "use",
    "using",
    "used",
    "via",
    "per",
    "out",
    "get",
    "got",
    "let",
    "lets",
    "make",
    "made",
    "want",
    "need",
    "help",
    "please",
    "now",
    "then",
    "than",
    "when",
    "what",
    "which",
    "how",
    "who",
    "why",
    "all",
    "any",
    "some",
    "here",
    "there",
    "about",
    "over",
    "under",
    "more",
    "thing",
    "things",
    "something",
    "stuff",
    "task",
    "request",
    // Chat filler: operators type to the agent the way they text a colleague.
    "like",
    "just",
    "really",
    "actually",
    "even",
    "well",
    "also",
    "lol",
    "lmao",
    "idk",
    "whats",
    "gonna",
    "dude",
    "yeah",
    "okay",
    "sure",
    "they",
    "them",
    "those",
    "these",
];

fn is_stop_word_ascii_case(word: &str) -> bool {
    STOP_WORDS
        .iter()
        .any(|stop| word.eq_ignore_ascii_case(stop))
}

fn metadata_terms(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric()).filter(|word| {
        !word.is_empty() && is_relevance_term(word) && !is_stop_word_ascii_case(word)
    })
}

fn metadata_contains_term(text: &str, term: &str) -> bool {
    text.split(|c: char| !c.is_alphanumeric())
        .any(|word| word.eq_ignore_ascii_case(term))
}

/// True only when a candidate's complete retained **multiword** name appears
/// contiguously and in order in the prompt. Punctuation and stop words are
/// normalized away on both sides. Single-word names keep their ordinary name
/// hit and do not receive an extra phrase bonus.
fn exact_name_phrase(prompt_terms: &PromptTerms<'_>, name: &str, name_term_count: usize) -> bool {
    if name_term_count < 2 || name_term_count > prompt_terms.ordered.len() {
        return false;
    }
    prompt_terms.ordered.windows(name_term_count).any(|window| {
        metadata_terms(name)
            .zip(window)
            .all(|(name_term, prompt_term)| name_term.eq_ignore_ascii_case(prompt_term))
    })
}

/// Relevance of compact metadata to the prompt (OCEAN-283/C2). Terms match only
/// at alphanumeric boundaries: `edit` cannot match `credit`, and `rust` cannot
/// match `trust`. Each distinct name hit contributes [`NAME_HIT`] plus one
/// coverage point; description-only hits contribute [`DESC_HIT`] plus coverage.
/// The complete retained multiword name adds [`EXACT_NAME_PHRASE_BONUS`].
#[derive(Debug)]
struct RelevanceAnalysis {
    score: u32,
    exact_name_phrase: bool,
}

#[derive(Debug)]
struct RelevanceEvidence {
    score: u32,
    matched_prompt_terms: Vec<String>,
    exact_name_phrase: bool,
}

/// The single relevance algorithm used by ordinary preparation and inspection
/// for both skills and workflows. The callback lets explicit inspection retain
/// matched terms while the automatic hook computes scores without allocating
/// per-candidate evidence.
///
/// **Eligibility (the name gate).** Skill descriptions are often several
/// paragraphs of prose, so nearly any everyday word ("text", "like", "well",
/// "good", "system") occurs in some of them. Description hits therefore only
/// *corroborate*; they never select a candidate on their own. A candidate is
/// eligible only when distinct prompt terms contain a strict majority of its
/// non-stopword name words of at least two characters, excluding parenthesized
/// aliases, and at least one name hit contributes to the score. One-word names
/// need their word, two-word names need both, and three-word names need two
/// ("text" alone does not pick `Text to Video`; "text … video" does). Description
/// hits cannot satisfy this gate; `generic` description terms do not score. An
/// ineligible candidate scores 0, so the floor drops it in one place for both
/// ordinary preparation and inspection.
fn analyze_relevance(
    prompt_terms: &PromptTerms<'_>,
    name: &str,
    description: &str,
    scoring: Scoring<'_>,
    mut matched_term: impl FnMut(&str),
) -> RelevanceAnalysis {
    let generic = scoring.generic;
    let mut weighted = 0u32;
    let mut distinct_hits = 0u32;
    let mut name_hits = 0u32;
    for term in &prompt_terms.distinct {
        if metadata_contains_term(name, term) {
            weighted += NAME_HIT;
            distinct_hits += 1;
            name_hits += 1;
            matched_term(term);
        } else if metadata_contains_term(description, term)
            && !generic.is_some_and(|generic| generic.contains(term.as_str()))
        {
            weighted += DESC_HIT;
            distinct_hits += 1;
            matched_term(term);
        }
    }
    // Phrase window scanning is reserved for candidates whose every retained
    // name term already matched. The all-terms check handles repeated name tokens
    // without allocating a per-candidate set.
    let name_term_count = metadata_terms(name).count();
    let every_name_term_matched = name_term_count >= 2
        && metadata_terms(name).all(|name_term| {
            prompt_terms
                .distinct
                .iter()
                .any(|term| name_term.eq_ignore_ascii_case(term))
        });
    let named = names_candidate(prompt_terms, name);
    let exact_name_phrase =
        every_name_term_matched && exact_name_phrase(prompt_terms, name, name_term_count);
    let phrase_bonus = if exact_name_phrase {
        EXACT_NAME_PHRASE_BONUS
    } else {
        0
    };
    let eligible = !scoring.require_name || (name_hits >= 1 && named);
    RelevanceAnalysis {
        score: if eligible {
            weighted + distinct_hits + phrase_bonus
        } else {
            0
        },
        exact_name_phrase,
    }
}

/// Whether the prompt *names* the candidate: it contains a strict majority of
/// the candidate's name words. A one-word name needs that word ("firebase"
/// names `Firebase`), a two-word name needs both ("text" alone does not name
/// `Text to Video`, "docker containers" names `Docker & Containers`), three
/// words need two. Stop words do not count; short words do (so "dev" alone
/// does not name `v0.dev`), and a parenthesised alias is optional
/// ("accessibility" names `Accessibility (a11y)`).
fn names_candidate(prompt_terms: &PromptTerms<'_>, name: &str) -> bool {
    let core = name_without_aliases(name);
    let mut words = 0usize;
    let mut matched = 0usize;
    for word in core
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.chars().count() >= 2 && !is_stop_word_ascii_case(word))
    {
        words += 1;
        if prompt_terms
            .distinct
            .iter()
            .any(|term| word.eq_ignore_ascii_case(term))
        {
            matched += 1;
        }
    }
    words > 0 && matched * 2 > words
}

/// `name` with every parenthesised segment removed.
fn name_without_aliases(name: &str) -> String {
    let mut depth = 0usize;
    name.chars()
        .filter(|c| match c {
            '(' => {
                depth += 1;
                false
            }
            ')' => {
                depth = depth.saturating_sub(1);
                false
            }
            _ => depth == 0,
        })
        .collect()
}

/// How strictly [`analyze_relevance`] selects.
#[derive(Debug, Clone, Copy)]
struct Scoring<'a> {
    /// Description terms too common in the library to count as hits.
    generic: Option<&'a std::collections::HashSet<String>>,
    /// Apply the name gate: only candidates the prompt names are eligible.
    require_name: bool,
}

impl Scoring<'_> {
    /// Description-tolerant ranking for an explicit role or objective
    /// ([`SkillIndex::rank_for_role`]): any two distinct hits can select.
    const TOLERANT: Scoring<'static> = Scoring {
        generic: None,
        require_name: false,
    };

    /// Name gate on, no library-wide generic terms (workflow indexes are small).
    const NAMED: Scoring<'static> = Scoring {
        generic: None,
        require_name: true,
    };

    /// The automatic consult: name gate on, generic description terms ignored.
    fn consult(generic: &std::collections::HashSet<String>) -> Scoring<'_> {
        Scoring {
            generic: Some(generic),
            require_name: true,
        }
    }
}

fn relevance_score(
    prompt_terms: &PromptTerms<'_>,
    name: &str,
    description: &str,
    scoring: Scoring<'_>,
) -> u32 {
    analyze_relevance(prompt_terms, name, description, scoring, |_| {}).score
}

fn relevance_evidence(
    prompt_terms: &PromptTerms<'_>,
    name: &str,
    description: &str,
    scoring: Scoring<'_>,
) -> RelevanceEvidence {
    let mut matched_prompt_terms = Vec::new();
    let analysis = analyze_relevance(prompt_terms, name, description, scoring, |term| {
        matched_prompt_terms.push(term.to_string());
    });
    RelevanceEvidence {
        score: analysis.score,
        matched_prompt_terms,
        exact_name_phrase: analysis.exact_name_phrase,
    }
}

/// Score for an exact prompt term found in a candidate's **name**.
const NAME_HIT: u32 = 2;
/// Score for an exact prompt term found only in a candidate's description.
const DESC_HIT: u32 = 1;
/// Bonus for the complete retained multiword candidate name in prompt order.
const EXACT_NAME_PHRASE_BONUS: u32 = 3;

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn write(dir: &Path, rel: &str, contents: &str) {
        let path = dir.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    fn snapshot(name: &str, description: &str, id: usize) -> ProjectSkill {
        ProjectSkill {
            source: SkillSource::ProjectCodex,
            source_path: PathBuf::from(format!("/project/{id}/SKILL.md")),
            markdown: Ok(format!(
                "---\nname: {name:?}\ndescription: {description:?}\n---"
            )),
        }
    }

    fn snapshot_roots(project: Vec<ProjectSkill>) -> SkillRoots {
        SkillRoots {
            ocean: None,
            spawner: None,
            codex: None,
            repo: None,
            project,
        }
    }

    fn composed_indexes(native: Vec<SkillBrief>, roots: &SkillRoots) -> [SkillIndex; 2] {
        let native = SkillIndex::from_briefs(native);
        let mut cold = native.clone();
        cold.add_project_skills(&roots.project);
        let mut native_roots = roots.clone();
        native_roots.project.clear();
        index_cache().lock().unwrap().insert(
            native_roots,
            CacheEntry {
                index: std::sync::Arc::new(native),
                loaded_at: Instant::now(),
            },
        );
        [cold, (*cached_index_for(roots)).clone()]
    }

    #[test]
    fn project_metadata_is_strict_bounded_and_diagnostics_are_safe() {
        let mut files = Vec::new();
        for metadata in [
            "name: 42\ndescription: valid",
            "name: true\ndescription: valid",
            "name: valid\ndescription: 42",
            "name: valid\ndescription: false",
            "name: []\ndescription: valid",
            "name: valid\ndescription: {}",
            "name: valid",
            "name: ''\ndescription: valid",
            "name: valid\ndescription: ' '",
            "name: valid\ndescription: valid\nbroken: [",
            "name: valid\nname: duplicate\ndescription: valid",
            "name: \"bad\\nname\"\ndescription: valid",
            "name: valid\ndescription: \"bad\\rdescription\"",
        ] {
            let mut file = snapshot("ignored", "ignored", files.len());
            file.markdown = Ok(format!("---\n{metadata}\n---\n# Secret fallback"));
            files.push(file);
        }
        for text in ["# Secret heading", "---\nname: valid\ndescription: valid"] {
            let mut file = snapshot("ignored", "ignored", files.len());
            file.markdown = Ok(text.into());
            files.push(file);
        }
        files.push(snapshot(&"é".repeat(65), "valid", files.len()));
        files.push(snapshot("valid", &"é".repeat(2049), files.len()));
        let mut unreadable = snapshot("ignored", "ignored", files.len());
        unreadable.markdown = Err("SECRET raw resolver error".into());
        files.push(unreadable);
        let index = SkillIndex::load_from(&snapshot_roots(files.clone()));
        assert!(index.is_empty());
        assert_eq!(index.diagnostics().len(), files.len());
        for (diagnostic, file) in index.diagnostics().iter().zip(files) {
            assert_eq!(diagnostic.source, file.source);
            assert_eq!(diagnostic.source_path, file.source_path);
            assert_eq!(
                diagnostic.diagnostic,
                "invalid SKILL.md metadata: expected bounded name and description strings"
            );
        }
        let index = SkillIndex::load_from(&snapshot_roots(vec![
            snapshot(&"é".repeat(64), &"é".repeat(2048), 0),
            snapshot("Whitespace", "line one\n\tline two", 1),
        ]));
        assert_eq!(index.len(), 2);
        assert!(index.diagnostics().is_empty());
    }

    #[test]
    fn project_identity_is_exact_and_native_and_repo_win() {
        let _guard = ttl_env_guard();
        let tmp = TempDir::new().unwrap();
        let native: Vec<_> = [
            ("Native", SkillSource::Ocean),
            ("Repo", SkillSource::Repo),
            ("Native", SkillSource::Codex),
            ("Repo", SkillSource::Spawner),
            ("HomeCodex", SkillSource::Codex),
            ("HomeSpawner", SkillSource::Spawner),
            ("HomeBoth", SkillSource::Codex),
            ("HomeBoth", SkillSource::Spawner),
        ]
        .into_iter()
        .map(|(name, source)| SkillBrief {
            source,
            source_path: PathBuf::from(format!("/home/{source:?}/{name}")),
            ..brief(name, "native description")
        })
        .collect();
        let mut files: Vec<_> =
            "Native Repo Duplicate Duplicate native Case case HomeCodex HomeSpawner HomeBoth"
                .split_whitespace()
                .enumerate()
                .map(|(i, name)| snapshot(name, "project description", i))
                .collect();
        files[3].source = SkillSource::ProjectClaude;
        files[6].source = SkillSource::ProjectOpenCode;
        let mut roots = snapshot_roots(files.clone());
        roots.ocean = Some(tmp.path().join("missing-native"));
        for index in composed_indexes(native.clone(), &roots) {
            assert_eq!(&index.skills()[..2], &native[..2]);
            let names: Vec<_> = index.skills().iter().map(|s| s.name.as_str()).collect();
            assert_eq!(names, ["Native", "Repo", "native", "Case", "case"]);
            let rejected = native[4..]
                .iter()
                .map(|s| (s.source, &s.source_path))
                .chain([2, 3, 7, 8, 9].map(|i| (files[i].source, &files[i].source_path)))
                .collect::<Vec<_>>();
            assert_eq!(index.diagnostics().len(), rejected.len());
            for (diagnostic, file) in index.diagnostics().iter().zip(rejected) {
                assert_eq!((diagnostic.source, &diagnostic.source_path), file);
                assert_eq!(
                    diagnostic.diagnostic,
                    "ambiguous foreign skill name; no definition exposed"
                );
            }
        }
        roots.project = vec![snapshot("Replacement", "fresh metadata", 10)];
        let replaced = cached_index_for(&roots);
        assert_eq!(&replaced.skills()[..native.len()], &native);
        assert!(replaced.diagnostics().is_empty());
        roots.project.clear();
        assert_eq!(cached_index_for(&roots).skills(), &native);
    }

    #[test]
    fn combined_snapshot_ranking_and_warm_native_cache_refresh() {
        let _guard = ttl_env_guard();
        let tmp = TempDir::new().unwrap();
        let native: Vec<_> = ["Alpha Tool", "Beta Tool", "Gamma Tool", "Delta Tool"]
            .iter()
            .map(|name| brief(name, "shared common guidance"))
            .collect();
        let project: Vec<_> = "Release Notes|Epsilon Tool|Zeta Tool|Eta Tool|Theta Tool"
            .split('|')
            .enumerate()
            .map(|(i, name)| snapshot(name, "shared common guidance", i))
            .collect();
        let mut roots = snapshot_roots(project);
        roots.ocean = Some(tmp.path().join("missing-native"));
        for index in composed_indexes(native, &roots) {
            assert_eq!(index.len(), 9);
            let inspection = index.inspect(&TurnBrief::from_prompt("release shared notes"));
            assert_eq!(inspection.selected_skills.len(), 1);
            let selected = &inspection.selected_skills[0];
            assert_eq!(selected.brief.name, "Release Notes");
            assert_eq!(selected.matched_prompt_terms, ["release", "notes"]);
            for prompt in ["shared common guidance", "release shared", "[folder-agent instructions]\nrelease notes\n[end folder-agent instructions]\nshared common guidance"] {
                assert!(index.prepare(&TurnBrief::from_prompt(prompt)).skills.is_empty());
            }
        }
        roots.project = vec![snapshot("Replacement", "fresh metadata", 9)];
        let replaced = cached_index_for(&roots);
        assert_eq!(replaced.len(), 5);
        assert!(replaced.skills().iter().any(|s| s.name == "Replacement"));
        assert!(!replaced.generic_terms.contains("shared"));
        roots.project.clear();
        let removed = cached_index_for(&roots);
        assert_eq!(removed.len(), 4);
        assert!(std::sync::Arc::ptr_eq(&removed, &cached_index_for(&roots)));
    }

    // ---- loader tests ----

    #[test]
    fn loads_spawner_yaml_and_codex_md() {
        let tmp = TempDir::new().unwrap();
        let spawner = tmp.path().join("spawner");
        let codex = tmp.path().join("codex");

        write(
            &spawner,
            "video/remotion/skill.yaml",
            "id: remotion\nname: Remotion Video\nversion: 1.0.0\ndescription: Build programmatic videos in React with Remotion\nowns:\n  - video-rendering\n",
        );
        write(
            &codex,
            "pdf/SKILL.md",
            "---\nname: \"pdf\"\ndescription: \"Use when reading, creating, or reviewing PDF files where layout matters.\"\n---\n\n# PDF Skill\n\nbody here\n",
        );

        let roots = SkillRoots {
            ocean: None,
            spawner: Some(spawner),
            codex: Some(codex),
            repo: None,
            project: Vec::new(),
        };
        let index = SkillIndex::load_from(&roots);
        assert_eq!(index.len(), 2, "both skills should parse");

        let remotion = index
            .skills()
            .iter()
            .find(|s| s.name == "Remotion Video")
            .expect("spawner skill parsed");
        assert_eq!(remotion.source, SkillSource::Spawner);
        assert!(remotion.description.contains("programmatic videos"));

        let pdf = index
            .skills()
            .iter()
            .find(|s| s.name == "pdf")
            .expect("codex skill parsed");
        assert_eq!(pdf.source, SkillSource::Codex);
        assert!(pdf.description.contains("PDF files"));
    }

    #[test]
    fn missing_dir_yields_empty_no_error() {
        let roots = SkillRoots {
            ocean: Some(PathBuf::from("/nonexistent/ocean/skills/xyz")),
            spawner: Some(PathBuf::from("/nonexistent/spawner/skills/xyz")),
            codex: Some(PathBuf::from("/nonexistent/codex/skills/xyz")),
            repo: Some(PathBuf::from("/nonexistent/repo/skills")),
            project: Vec::new(),
        };
        let index = SkillIndex::load_from(&roots);
        assert!(index.is_empty());
    }

    #[test]
    fn malformed_file_is_skipped_not_fatal() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("spawner");

        // Good skill.
        write(
            &root,
            "good/skill.yaml",
            "name: Good Skill\ndescription: a usable skill\n",
        );
        // Malformed: no `name` field at all → skipped.
        write(&root, "bad/skill.yaml", "id: bad\nversion: 1.0.0\n");
        // Garbage that is not even close to YAML → skipped, not a panic.
        write(&root, "junk/skill.yaml", "\x00\x01 not yaml at all :::");

        let roots = SkillRoots {
            ocean: None,
            spawner: Some(root),
            codex: None,
            repo: None,
            project: Vec::new(),
        };
        let index = SkillIndex::load_from(&roots);
        assert_eq!(index.len(), 1, "only the well-formed skill loads");
        assert_eq!(index.skills()[0].name, "Good Skill");
    }

    #[test]
    fn codex_falls_back_to_heading_when_frontmatter_lacks_name() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().join("codex");
        write(
            &root,
            "thing/SKILL.md",
            "---\ndescription: \"does a thing\"\n---\n\n# Thing Skill\n",
        );
        let roots = SkillRoots {
            ocean: None,
            spawner: None,
            codex: Some(root),
            repo: None,
            project: Vec::new(),
        };
        let index = SkillIndex::load_from(&roots);
        assert_eq!(index.len(), 1);
        assert_eq!(index.skills()[0].name, "Thing Skill");
    }

    #[test]
    fn repo_skills_dir_accepts_either_format() {
        let tmp = TempDir::new().unwrap();
        let cwd = tmp.path();
        write(
            cwd,
            "skills/a/skill.yaml",
            "name: Repo Yaml\ndescription: repo yaml skill\n",
        );
        write(
            cwd,
            "skills/b/SKILL.md",
            "---\nname: \"Repo Md\"\ndescription: \"repo md skill\"\n---\n",
        );
        let roots = SkillRoots::for_cwd(cwd);
        // Don't depend on the host's real ~/.spawner — only assert the repo ones.
        let index = SkillIndex::load_from(&SkillRoots {
            ocean: None,
            spawner: None,
            codex: None,
            repo: roots.repo,
            project: Vec::new(),
        });
        assert_eq!(index.len(), 2);
        assert!(index.skills().iter().all(|s| s.source == SkillSource::Repo));
    }

    #[test]
    fn ocean_root_accepts_either_format_and_scans_first() {
        let tmp = TempDir::new().unwrap();
        let ocean = tmp.path().join("ocean-skills");
        let spawner = tmp.path().join("spawner");
        write(
            &ocean,
            "deploys/skill.yaml",
            "name: Ocean Yaml\ndescription: ocean yaml pack\n",
        );
        write(
            &ocean,
            "captions/SKILL.md",
            "---\nname: \"Ocean Md\"\ndescription: \"ocean md pack\"\n---\n\n# Ocean Md\n",
        );
        write(
            &spawner,
            "video/skill.yaml",
            "name: Foreign\ndescription: foreign library skill\n",
        );
        let index = SkillIndex::load_from(&SkillRoots {
            ocean: Some(ocean),
            spawner: Some(spawner),
            codex: None,
            repo: None,
            project: Vec::new(),
        });
        assert_eq!(index.len(), 3);
        // Ocean's native library leads the index; the foreign library follows.
        assert!(
            index.skills()[..2]
                .iter()
                .all(|s| s.source == SkillSource::Ocean),
            "ocean packs must scan first, got {:?}",
            index.skills().iter().map(|s| s.source).collect::<Vec<_>>()
        );
        assert_eq!(index.skills()[2].source, SkillSource::Spawner);
    }

    #[test]
    fn ocean_root_from_env_override_wins_and_falls_back_to_home() {
        // Explicit non-empty override wins verbatim.
        assert_eq!(
            ocean_root_from(Some("/custom/packs".into())),
            Some(PathBuf::from("/custom/packs"))
        );
        // Empty override falls through to the home default (suffix-checked so
        // the assertion holds under any $HOME; None only if HOME is unset).
        for path in [ocean_root_from(Some("".into())), ocean_root_from(None)]
            .into_iter()
            .flatten()
        {
            assert!(
                path.ends_with(".config/ocean-rs/skills"),
                "home fallback must land on the documented dir, got {}",
                path.display()
            );
        }
    }

    /// A long "when to use" is normally written as a YAML block scalar. Every
    /// header kind the loader reads must surface the folded text, never the
    /// literal `>` / `|` indicator.
    #[test]
    fn block_scalar_descriptions_load_as_their_text() {
        let tmp = TempDir::new().unwrap();
        let spawner = tmp.path().join("spawner");
        let codex = tmp.path().join("codex");

        // Folded, strip chomping: continuation lines join with a space.
        write(
            &spawner,
            "video/remotion/skill.yaml",
            "name: Remotion Video\ndescription: >-\n  Build programmatic videos in React with Remotion.\n  Use it when a turn asks for a rendered video.\n",
        );
        // Literal, clip chomping: newlines are kept.
        write(
            &codex,
            "pdf/SKILL.md",
            "---\nname: \"pdf\"\ndescription: |\n  Use when reading or reviewing PDF files\n  where layout matters.\n---\n\n# PDF Skill\n",
        );
        // Folded, keep chomping, with a key after the block.
        write(
            &codex,
            "sheets/SKILL.md",
            "---\nname: sheets\ndescription: >+\n  Write spreadsheet formulas\nlicense: MIT\n---\n\n# Sheets\n",
        );

        let index = SkillIndex::load_from(&SkillRoots {
            ocean: None,
            spawner: Some(spawner),
            codex: Some(codex),
            repo: None,
            project: Vec::new(),
        });
        assert_eq!(index.len(), 3, "every block-scalar skill should parse");

        let by_name = |name: &str| {
            index
                .skills()
                .iter()
                .find(|s| s.name == name)
                .unwrap_or_else(|| panic!("{name} parsed"))
        };
        assert_eq!(
            by_name("Remotion Video").description,
            "Build programmatic videos in React with Remotion. Use it when a turn asks for a rendered video."
        );
        assert_eq!(
            by_name("pdf").description,
            "Use when reading or reviewing PDF files\nwhere layout matters.\n"
        );
        assert_eq!(
            by_name("sheets").description,
            "Write spreadsheet formulas\n"
        );
    }

    /// The bug's user-visible symptom: a prompt matching only the folded
    /// description must surface the skill, and the injected brief must carry
    /// the "when to use" text.
    #[test]
    fn folded_description_is_scored_and_injected() {
        let tmp = TempDir::new().unwrap();
        write(
            tmp.path(),
            "skills/zorp/SKILL.md",
            "---\nname: zorp\ndescription: >-\n  Build programmatic videos in React with Remotion\n  compositions when a turn asks for a rendered clip.\n---\n",
        );
        // A name with no overlap with the prompt: before the fix the
        // description was the literal `>-`, so nothing could match.
        // Don't depend on the host's real ~/.spawner — only the repo root.
        let index = SkillIndex::load_from(&SkillRoots {
            ocean: None,
            spawner: None,
            codex: None,
            repo: Some(tmp.path().join("skills")),
            project: Vec::new(),
        });
        // Description-only evidence selects through the role ranking (the
        // per-turn consult additionally requires the prompt to name the skill).
        let prep = index.rank_for_role(
            &TurnBrief::from_prompt("help me render a programmatic video with remotion"),
            DEFAULT_TOP_N,
        );
        assert_eq!(prep.skills.len(), 1, "folded description must be scored");
        assert_eq!(prep.skills[0].name, "zorp");
        assert!(prep.skills[0].description.contains("programmatic videos"));
        assert!(!prep.skills[0].description.contains('>'));
    }

    /// Quoting, comments and escapes that worked under the hand-rolled reader
    /// must keep working under the real parser.
    #[test]
    fn quoted_and_commented_scalars_still_parse() {
        let fields = |text: &str| frontmatter_fields(text).expect("mapping");
        assert_eq!(
            fields("name: pdf # the pdf skill\ndescription: Use PDFs # inline\n")
                .string("name")
                .as_deref(),
            Some("pdf")
        );
        assert_eq!(
            fields("name: 'it''s quoted'\n").string("name").as_deref(),
            Some("it's quoted")
        );
        assert_eq!(
            fields("name: \"a \\\"quoted\\\" \\u00e9\\nname\"\n")
                .string("name")
                .as_deref(),
            Some("a \"quoted\" é\nname")
        );
        assert_eq!(
            fields("name: pdf\ndescription:\n").string("description"),
            None,
            "an empty value is a null, not the string \"\""
        );
        assert_eq!(
            fields("name:\n  - a\n  - b\ndescription: x\n").string("name"),
            None,
            "a list is not a usable scalar"
        );
        assert_eq!(
            fields("name: 42\n").string("name").as_deref(),
            Some("42"),
            "a bare number keeps its text"
        );
        assert_eq!(
            fields("metadata:\n  name: nested\ndescription: top-level\n").string("name"),
            None,
            "only top-level keys are read"
        );
    }

    /// Garbage must still be skipped, never loaded with junk fields or panic.
    /// Nothing precedes the error here, so there is no header to recover.
    #[test]
    fn unparseable_headers_yield_no_fields() {
        for junk in [
            "\x00\x01 not yaml at all :::",
            "name: \"unterminated\n",
            "- just\n- a\n- list\n",
            "",
        ] {
            assert!(frontmatter_fields(junk).is_none(), "must reject {junk:?}");
        }
    }

    /// Real spawner libraries carry `skill.yaml` files whose *body* is not
    /// valid YAML (an unquoted `:` in a list item, a stray tab in an embedded
    /// code sample, an unterminated quote) far below a perfectly good `name:` /
    /// `description:` header. A whole-document parse would drop those skills
    /// from the index, which the old line reader never did — so the header
    /// before the error must still load, as its real block-scalar text.
    ///
    /// The cut is made at the error's own line, not the last line that
    /// happens to parse: a later `description:`-less key must never be
    /// satisfied by an earlier, incomplete block scalar.
    #[test]
    fn header_before_a_body_yaml_error_still_loads() {
        let broken_body = concat!(
            "id: cultural-remix\n",
            "name: Cultural Remix\n",
            "version: 1.0.0\n",
            "description: |\n",
            "  Expert in identifying and adapting to cultural moments.\n",
            "  Covers trend identification and format adaptation.\n",
            "owns:\n",
            "  - Trend identification\n",
            "patterns:\n",
            "  - name: Lifecycle\n",
            "  when_to_use: Evaluating any trend: yes, always\n",
        );
        let fields =
            frontmatter_fields(broken_body).expect("header before the body error should load");
        assert_eq!(fields.string("name").as_deref(), Some("Cultural Remix"));
        assert_eq!(
            fields.string("description").as_deref(),
            Some(
                "Expert in identifying and adapting to cultural moments.\n\
                 Covers trend identification and format adaptation.\n"
            )
        );

        // A tab where a block scalar wants an indentation space: libyaml
        // reports it on the block's first content line, so the cut lands on
        // `description: >` and the half-open scalar loads as empty — never as
        // the literal `>` or the garbled text below it.
        let fields = frontmatter_fields("name: pdf\ndescription: >\n\tUse PDFs\n")
            .expect("name survives a tab in its block scalar");
        assert_eq!(fields.string("name").as_deref(), Some("pdf"));
        assert_eq!(fields.string("description").as_deref(), Some(""));
        let unterminated =
            "name: Typography\ndescription: Type\nexamples:\n  - text: 'unterminated\n";
        let fields =
            frontmatter_fields(unterminated).expect("header before an unterminated quote loads");
        assert_eq!(fields.string("name").as_deref(), Some("Typography"));
        assert_eq!(fields.string("description").as_deref(), Some("Type"));
        // An unquoted `:` inside a list item, the most common real break.
        let stray_colon = "name: v0\nversion: 1.0\ndescription: Build UIs\nrules:\n  - a: b: c\n";
        let fields =
            frontmatter_fields(stray_colon).expect("flat header before the error should load");
        assert_eq!(fields.string("name").as_deref(), Some("v0"));
        assert_eq!(fields.string("description").as_deref(), Some("Build UIs"));

        // An error inside the header itself: earlier fields survive, the broken
        // one is absent rather than half-read. Cutting back past every line
        // yields nothing.
        let fields = frontmatter_fields("name: pdf\ndescription: \"unterminated\n")
            .expect("name survives a broken description");
        assert_eq!(fields.string("name").as_deref(), Some("pdf"));
        assert_eq!(fields.string("description"), None);
        assert!(frontmatter_fields("name: \"unterminated\n").is_none());

        // A multi-byte character right before the error index must not panic.
        assert_eq!(
            frontmatter_fields("name: éé\nrules:\n  - a: b: c\n")
                .and_then(|f| f.string("name"))
                .as_deref(),
            Some("éé")
        );
        // libyaml counts characters, not bytes, before the error: here the
        // index lands inside the name's own bytes, well before `rules:`. The
        // header must survive by the error's *line*, not by that index.
        let wide_name = "日本語スキル";
        let fields = frontmatter_fields(&format!(
            "name: {wide_name}\ndescription: good\nrules:\n  - a: b: c\n"
        ))
        .expect("header before a body error must survive a multi-byte name");
        assert_eq!(fields.string("name").as_deref(), Some(wide_name));
        assert_eq!(fields.string("description").as_deref(), Some("good"));

        // Through the loader: the same file is indexed, with its real text.
        // Only the spawner root is set, so the host's real libraries stay out.
        let tmp = TempDir::new().unwrap();
        write(
            tmp.path(),
            "creative/cultural-remix/skill.yaml",
            concat!(
                "name: Cultural Remix\n",
                "description: |\n",
                "  Expert in identifying and adapting to cultural moments.\n",
                "patterns:\n",
                "  - name: Lifecycle\n",
                "  when_to_use: Evaluating any trend: yes, always\n",
            ),
        );
        let index = SkillIndex::load_from(&SkillRoots {
            ocean: None,
            spawner: Some(tmp.path().to_path_buf()),
            codex: None,
            repo: None,
            project: Vec::new(),
        });
        assert_eq!(index.len(), 1, "a body error must not drop the skill");
        assert_eq!(
            index.skills()[0].description,
            "Expert in identifying and adapting to cultural moments.\n"
        );
    }

    // ---- prepare / relevance tests ----

    fn brief(name: &str, desc: &str) -> SkillBrief {
        SkillBrief {
            name: name.to_string(),
            description: desc.to_string(),
            source_path: PathBuf::from(format!("/skills/{name}")),
            source: SkillSource::Repo,
        }
    }

    fn sample_index() -> SkillIndex {
        SkillIndex::from_briefs(vec![
            brief(
                "Remotion Video",
                "Build programmatic videos in React with Remotion compositions",
            ),
            brief(
                "Supabase Postgres",
                "Write and optimize Postgres queries, schema, and RLS policies",
            ),
            brief(
                "Slack Messaging",
                "Send and search Slack messages across channels",
            ),
        ])
    }

    #[derive(Debug, Deserialize)]
    struct RelevanceFixture {
        case: String,
        prompt: String,
        top_n: usize,
        candidates: Vec<RelevanceFixtureCandidate>,
        candidate_count: usize,
        selected: Vec<RelevanceFixtureSelection>,
    }

    #[derive(Debug, Deserialize)]
    struct RelevanceFixtureCandidate {
        name: String,
        description: String,
    }

    #[derive(Debug, PartialEq, Eq, Deserialize)]
    struct RelevanceFixtureSelection {
        name: String,
        score: u32,
        matched_prompt_terms: Vec<String>,
        exact_name_phrase: bool,
    }

    #[test]
    fn relevance_v2_golden_corpus_is_stable_for_skills_and_workflows() {
        let fixtures: Vec<RelevanceFixture> =
            serde_json::from_str(include_str!("../tests/fixtures/relevance_v2.json"))
                .expect("valid relevance-v2 fixture corpus");

        for fixture in fixtures {
            let skill_briefs: Vec<_> = fixture
                .candidates
                .iter()
                .enumerate()
                .map(|(index, candidate)| SkillBrief {
                    name: candidate.name.clone(),
                    description: candidate.description.clone(),
                    source_path: PathBuf::from(format!("/synthetic/{index}.yaml")),
                    source: SkillSource::Repo,
                })
                .collect();
            let workflow_briefs: Vec<_> = fixture
                .candidates
                .iter()
                .enumerate()
                .map(|(index, candidate)| WorkflowBrief {
                    name: candidate.name.clone(),
                    description: candidate.description.clone(),
                    source_path: PathBuf::from(format!("/synthetic/{index}.md")),
                })
                .collect();
            let skills = SkillIndex::from_briefs(skill_briefs);
            let workflows = WorkflowIndex {
                workflows: workflow_briefs,
            };

            let (selected_skills, skill_candidates) = skills.rank_skills_explained(
                &fixture.prompt,
                fixture.top_n,
                skills.consult_scoring(),
            );
            let (selected_workflows, workflow_candidates) =
                workflows.rank_explained(&fixture.prompt, fixture.top_n);
            let skill_snapshot: Vec<_> = selected_skills
                .iter()
                .map(|selected| RelevanceFixtureSelection {
                    name: selected.brief.name.clone(),
                    score: selected.score,
                    matched_prompt_terms: selected.matched_prompt_terms.clone(),
                    exact_name_phrase: selected.exact_name_phrase,
                })
                .collect();
            let workflow_snapshot: Vec<_> = selected_workflows
                .iter()
                .map(|selected| RelevanceFixtureSelection {
                    name: selected.brief.name.clone(),
                    score: selected.score,
                    matched_prompt_terms: selected.matched_prompt_terms.clone(),
                    exact_name_phrase: selected.exact_name_phrase,
                })
                .collect();

            assert_eq!(
                skill_candidates, fixture.candidate_count,
                "skill candidate count: {}",
                fixture.case
            );
            assert_eq!(
                workflow_candidates, fixture.candidate_count,
                "workflow candidate count: {}",
                fixture.case
            );
            assert_eq!(skill_snapshot, fixture.selected, "skills: {}", fixture.case);
            assert_eq!(
                workflow_snapshot, fixture.selected,
                "workflows: {}",
                fixture.case
            );
            assert_eq!(
                skills.rank_skills(&fixture.prompt, fixture.top_n, skills.consult_scoring()),
                selected_skills
                    .iter()
                    .map(|selected| selected.brief.clone())
                    .collect::<Vec<_>>(),
                "ordinary/explained skill parity: {}",
                fixture.case
            );
            assert_eq!(
                workflows.rank(&fixture.prompt, fixture.top_n),
                selected_workflows
                    .iter()
                    .map(|selected| selected.brief.clone())
                    .collect::<Vec<_>>(),
                "ordinary/explained workflow parity: {}",
                fixture.case
            );
            assert_eq!(
                skills.rank_skills_explained(
                    &fixture.prompt,
                    fixture.top_n,
                    skills.consult_scoring()
                ),
                (selected_skills, skill_candidates),
                "repeated skill ranking is stable: {}",
                fixture.case
            );
            assert_eq!(
                workflows.rank_explained(&fixture.prompt, fixture.top_n),
                (selected_workflows, workflow_candidates),
                "repeated workflow ranking is stable: {}",
                fixture.case
            );
        }
    }

    #[test]
    fn repetitive_prompt_phrase_terms_borrow_input_storage() {
        let prompt = "rust ".repeat(100_000);
        let terms = PromptTerms::from_text(&prompt);
        assert_eq!(terms.distinct, ["rust"]);
        assert_eq!(terms.ordered.len(), 100_000);

        let start = prompt.as_ptr() as usize;
        let end = start + prompt.len();
        assert!(terms.ordered.iter().all(|term| {
            let ptr = term.as_ptr() as usize;
            ptr >= start && ptr + term.len() <= end
        }));
    }

    #[test]
    fn prepare_surfaces_the_matching_skill_first() {
        let index = sample_index();
        let prep = index.prepare(&TurnBrief::from_prompt(
            "help me render a programmatic video with remotion",
        ));
        assert!(!prep.skills.is_empty());
        assert_eq!(prep.skills[0].name, "Remotion Video");
        // SOPs always empty (no on-disk source). Workflows come from cwd;
        // this brief has no cwd so they're empty here too.
        assert!(prep.sops.is_empty());
        assert!(prep.workflows.is_empty());
    }

    #[test]
    fn description_keywords_rank_roles_but_never_select_a_consult() {
        let index = sample_index();
        let brief = TurnBrief::from_prompt("optimize a slow postgres query and fix the schema");
        // A role/objective ranking takes description evidence.
        let role = index.rank_for_role(&brief, DEFAULT_TOP_N);
        assert_eq!(role.skills[0].name, "Supabase Postgres");
        // The per-turn consult needs the prompt to name the skill: "postgres"
        // is one of two name words, so it is not named.
        assert!(index.prepare(&brief).skills.is_empty());
        let named = index.prepare(&TurnBrief::from_prompt(
            "optimize a slow supabase postgres query",
        ));
        assert_eq!(named.skills[0].name, "Supabase Postgres");
    }

    #[test]
    fn consult_name_majority_boundaries_have_skill_and_workflow_parity() {
        for (name, prompt, score) in [
            ("Firebase", "deploy production", 0),
            ("Firebase", "firebase", 3),
            ("界 Firebase", "firebase", 3),
            ("Docker & Containers", "docker deploy production", 0),
            ("Docker & Containers", "docker containers", 9),
            ("Text to Video", "text deploy production", 0),
            ("Text to Video", "text video", 9),
            ("Alpha Bravo Charlie", "alpha alpha deploy production", 0),
            ("Alpha Bravo Charlie", "alpha charlie", 6),
            (
                "Alpha Bravo Charlie Delta",
                "alpha charlie deploy production",
                0,
            ),
            ("Alpha Bravo Charlie Delta", "alpha charlie delta", 9),
            ("Accessibility (a11y)", "accessibility", 3),
            ("Accessibility (a11y)", "a11y deploy production", 0),
            ("v0.dev", "dev deploy production", 0),
            // Removing an alias can join words, but eligibility still needs an
            // actual scored name hit, not merely a hit on that joined string.
            ("Alpha(alias)bravo", "alphabravo deploy production", 0),
        ] {
            let description = "Deploy production services";
            let terms = PromptTerms::from_text(prompt);
            assert_eq!(
                relevance_score(&terms, name, description, Scoring::NAMED),
                score,
                "{name}: {prompt}"
            );
            let skills = SkillIndex::from_briefs(vec![brief(name, description)]);
            let workflows = WorkflowIndex {
                workflows: vec![WorkflowBrief {
                    name: name.to_string(),
                    description: description.to_string(),
                    source_path: PathBuf::from("/synthetic/workflow.md"),
                }],
            };
            let turn = TurnBrief::from_prompt(prompt);
            let inspection = skills.inspect_top_n(&turn, 1);
            assert_eq!(inspection.prep, skills.prepare_top_n(&turn, 1));
            assert_eq!(inspection.skill_candidates, usize::from(score > 0));
            let (explained, candidates) = workflows.rank_explained(prompt, 1);
            assert_eq!(candidates, inspection.skill_candidates);
            assert_eq!(workflows.rank(prompt, 1).len(), candidates);
            if score > 0 {
                assert_eq!(inspection.selected_skills[0].score, score);
                assert_eq!(explained[0].score, score);
            }
        }
    }

    #[test]
    fn description_only_role_ranking_returns_skills_without_workflows_or_sops() {
        let tmp = TempDir::new().unwrap();
        write(
            tmp.path(),
            "docs/orchestrator/workflows/deploy.md",
            "---\nname: deploy-production\ndescription: Deploy production services\n---\n",
        );
        let index =
            SkillIndex::from_briefs(vec![brief("Release Helper", "Deploy production services")]);
        let turn = TurnBrief {
            cwd: Some(tmp.path().to_string_lossy().into_owned()),
            ..TurnBrief::from_prompt("deploy production")
        };
        let prep = index.prepare_top_n(&turn, 1);
        assert!(prep.skills.is_empty());
        assert_eq!(prep.workflows.len(), 1);
        let role = index.rank_for_role(&turn, 1);
        assert_eq!(role.skills[0].name, "Release Helper");
        assert!(role.workflows.is_empty());
        assert!(role.sops.is_empty());
    }

    #[test]
    fn unrelated_prompt_returns_empty() {
        let index = sample_index();
        let prep = index.prepare(&TurnBrief::from_prompt(
            "what time is the dentist appointment tomorrow",
        ));
        assert!(
            prep.skills.is_empty(),
            "no skill should match an unrelated prompt, got {:?}",
            prep.skills
        );
    }

    #[test]
    fn empty_index_or_prompt_is_fail_open() {
        let empty = SkillIndex::default();
        assert!(empty
            .prepare(&TurnBrief::from_prompt("anything"))
            .is_empty());

        let index = sample_index();
        assert!(index.prepare(&TurnBrief::from_prompt("")).is_empty());
    }

    #[test]
    fn prepare_is_deterministic_and_caps_results() {
        let index = sample_index();
        // A prompt that hits all three on a shared-ish term plus specifics.
        let b = TurnBrief::from_prompt("postgres remotion slack video schema messaging");
        let a1 = index.prepare_top_n(&b, 2);
        let a2 = index.prepare_top_n(&b, 2);
        assert_eq!(a1.skills.len(), 2, "cap honored");
        assert_eq!(a1, a2, "deterministic across runs");
    }

    #[test]
    fn top_n_zero_returns_empty() {
        let index = sample_index();
        let prep = index.prepare_top_n(&TurnBrief::from_prompt("remotion video"), 0);
        assert!(prep.skills.is_empty());
    }

    #[test]
    fn turnprep_default_is_empty_fail_open() {
        assert!(TurnPrep::default().is_empty());
    }

    // ---- OCEAN-283: better deterministic ranking ----

    #[test]
    fn lone_description_word_hit_is_below_the_floor() {
        // A single description-only term match (weighted 1 + 1 coverage = 2) sits
        // below MIN_RELEVANCE_SCORE (3) and must NOT surface — default-on means we
        // only inject genuinely-relevant briefs, never a one-word incidental hit.
        let index = SkillIndex::from_briefs(vec![brief(
            "Database Migrations",
            "Author and run schema migrations against Postgres",
        )]);
        // "schema" hits the description once and nothing else → dropped.
        let prep = index.rank_for_role(
            &TurnBrief::from_prompt("rename a schema thing"),
            DEFAULT_TOP_N,
        );
        assert!(
            prep.skills.is_empty(),
            "a lone description-only hit must fall below the floor, got {:?}",
            prep.skills.iter().map(|s| &s.name).collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_single_name_hit_clears_the_floor() {
        // A name-term hit (weighted 2 + 1 coverage = 3) clears the floor: the name
        // is the strongest "what this skill is for" signal, so one is enough.
        let index = SkillIndex::from_briefs(vec![brief(
            "Postgres",
            "everything about the database engine",
        )]);
        let prep = index.prepare(&TurnBrief::from_prompt("connect to postgres"));
        assert_eq!(prep.skills.len(), 1, "a name hit should surface the skill");
        assert_eq!(prep.skills[0].name, "Postgres");
    }

    #[test]
    fn broader_distinct_coverage_outranks_a_single_repeated_word() {
        // One skill matches a single prompt term, repeated all over its blurb; the
        // other matches two *distinct* prompt terms. Distinct coverage must win —
        // the ranker rewards breadth, not repetition.
        let index = SkillIndex::from_briefs(vec![
            brief(
                "Repeater",
                "video video video video video video clips and more video",
            ),
            brief("Coverer", "render a programmatic video composition"),
        ]);
        let prep = index.rank_for_role(
            &TurnBrief::from_prompt("render a programmatic video"),
            DEFAULT_TOP_N,
        );
        assert_eq!(
            prep.skills[0].name,
            "Coverer",
            "two distinct matched terms beat one term repeated, got {:?}",
            prep.skills.iter().map(|s| &s.name).collect::<Vec<_>>()
        );
    }

    #[test]
    fn duplicate_skill_across_roots_is_deduped() {
        // The SAME skill (name + source_path) reachable twice must collapse to one
        // brief, never occupy two of the capped slots.
        let dup = brief("Remotion Video", "Build programmatic videos in React");
        let index = SkillIndex::from_briefs(vec![dup.clone(), dup.clone()]);
        let prep = index.prepare(&TurnBrief::from_prompt("remotion video in react"));
        assert_eq!(prep.skills.len(), 1, "duplicate skill must be deduped");
        assert_eq!(prep.skills[0].name, "Remotion Video");
    }

    #[test]
    fn stop_words_do_not_drive_spurious_matches() {
        // A generic, filler-heavy prompt that shares only stop-words ("help",
        // "with", "the", "please") with a skill description must not match.
        let index = SkillIndex::from_briefs(vec![brief(
            "Invoicing",
            "Use this to help you with the billing please",
        )]);
        let prep = index.prepare(&TurnBrief::from_prompt("please help me with the thing"));
        assert!(
            prep.skills.is_empty(),
            "stop-word-only overlap must not surface a skill, got {:?}",
            prep.skills.iter().map(|s| &s.name).collect::<Vec<_>>()
        );
    }

    // ---- OCEAN-283: process-wide TTL cache ----

    #[test]
    fn cached_index_serves_without_rewalking_disk() {
        // Warm the cache against an on-disk skill, then DELETE the skill dir. While
        // the cache is fresh, a second `cached_index_for` must still return the
        // skill — proving it served the cached copy and did NOT re-walk disk. Then
        // bust the cache (TTL=0) and confirm the re-walk now sees the deletion.
        let guard = ttl_env_guard();
        clear_index_cache();

        let tmp = TempDir::new().unwrap();
        let repo = tmp.path();
        write(
            repo,
            "skills/zorp/skill.yaml",
            "name: Zorptastic\ndescription: build a zorptastic widget\n",
        );
        let roots = SkillRoots {
            ocean: None,
            spawner: None,
            codex: None,
            repo: Some(repo.join("skills")),
            project: Vec::new(),
        };

        // Default TTL (60s) → cache is live across calls.
        std::env::remove_var("OCEAN_LONGHOUSE_SKILL_TTL_SECS");
        let first = cached_index_for(&roots);
        assert_eq!(first.len(), 1, "warm load sees the planted skill");

        // Remove the source from disk. A cache HIT must not notice.
        fs::remove_dir_all(repo.join("skills")).unwrap();
        let second = cached_index_for(&roots);
        assert_eq!(
            second.len(),
            1,
            "fresh cache must serve the skill WITHOUT re-walking disk (the dir is gone)"
        );
        assert!(
            std::sync::Arc::ptr_eq(&first, &second),
            "a cache hit returns the very same Arc, proving no reload happened"
        );

        // Now disable caching → the next call re-walks and sees the deletion.
        std::env::set_var("OCEAN_LONGHOUSE_SKILL_TTL_SECS", "0");
        let third = cached_index_for(&roots);
        assert_eq!(
            third.len(),
            0,
            "with caching off, the re-walk sees the gone dir"
        );

        clear_index_cache();
        drop(guard);
    }

    #[test]
    fn cached_index_uses_the_default_roots_cache_entry() {
        let guard = ttl_env_guard();
        clear_index_cache();
        std::env::set_var("OCEAN_LONGHOUSE_SKILL_TTL_SECS", "60");

        let a = cached_index();
        let b = cached_index_for(&SkillRoots::default());
        assert!(
            std::sync::Arc::ptr_eq(&a, &b),
            "cached_index must share the default-roots cache entry"
        );

        clear_index_cache();
        let c = cached_index();
        assert!(
            !std::sync::Arc::ptr_eq(&a, &c),
            "clearing the cache must force a fresh default-roots entry"
        );

        clear_index_cache();
        drop(guard);
    }

    #[test]
    fn ttl_zero_disables_cache_and_always_reloads() {
        let guard = ttl_env_guard();
        clear_index_cache();
        std::env::set_var("OCEAN_LONGHOUSE_SKILL_TTL_SECS", "0");

        let tmp = TempDir::new().unwrap();
        let repo = tmp.path();
        write(
            repo,
            "skills/a/skill.yaml",
            "name: Alpha\ndescription: alpha skill\n",
        );
        let roots = SkillRoots {
            ocean: None,
            spawner: None,
            codex: None,
            repo: Some(repo.join("skills")),
            project: Vec::new(),
        };

        let a = cached_index_for(&roots);
        let b = cached_index_for(&roots);
        assert_eq!(a.len(), 1);
        assert_eq!(b.len(), 1);
        // Distinct Arcs: TTL=0 means each call loads a fresh index (no caching).
        assert!(
            !std::sync::Arc::ptr_eq(&a, &b),
            "TTL=0 must not cache: each call is a fresh load"
        );

        drop(guard);
    }

    /// Serialize the `OCEAN_LONGHOUSE_SKILL_TTL_SECS` env mutation + the shared
    /// process-wide cache across the cache tests (both are global).
    fn ttl_env_guard() -> std::sync::MutexGuard<'static, ()> {
        static TTL_ENV_LOCK: Mutex<()> = Mutex::new(());
        let g = TTL_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        std::env::remove_var("OCEAN_LONGHOUSE_SKILL_TTL_SECS");
        g
    }

    /// Smoke test against the operator's real `~/.spawner` / `~/.codex` skill
    /// libraries. `#[ignore]`d so CI (which has no home skills) stays green; run
    /// locally with `cargo test -p ocean-longhouse -- --ignored real_skill`.
    #[test]
    #[ignore = "depends on the host machine's real skill libraries"]
    fn real_skill_libraries_parse() {
        let index = SkillIndex::load();
        // If the host has any libraries at all, they must parse to named briefs.
        for s in index.skills() {
            assert!(!s.name.is_empty(), "every brief has a name: {s:?}");
        }
        eprintln!("loaded {} real skills", index.len());
        let prep = index.prepare(&TurnBrief::from_prompt(
            "build a remotion video and post it to slack",
        ));
        eprintln!(
            "top matches: {:?}",
            prep.skills.iter().map(|s| &s.name).collect::<Vec<_>>()
        );
    }

    // ---- OCEAN-338: WorkflowIndex loader ----

    /// Plant a workflow .md with YAML frontmatter under a tempdir's
    /// `docs/orchestrator/workflows/` and confirm WorkflowIndex parses it.
    #[test]
    fn workflow_index_loads_md_frontmatter() {
        let tmp = TempDir::new().unwrap();
        write(
            tmp.path(),
            "docs/orchestrator/workflows/my-flow.md",
            "---\nname: my-test-workflow\ndescription: does something useful in tests\n---\n\n# Body\n",
        );
        let roots = WorkflowRoots::for_cwd(tmp.path());
        let index = WorkflowIndex::load_from(&roots);
        assert_eq!(index.len(), 1, "one workflow should parse");
        assert_eq!(index.workflows()[0].name, "my-test-workflow");
        assert!(index.workflows()[0]
            .description
            .contains("does something useful"));
    }

    /// Workflow frontmatter follows the same parser as skills, so its long
    /// descriptions — normally block scalars — load as text too.
    #[test]
    fn workflow_index_loads_folded_description() {
        let tmp = TempDir::new().unwrap();
        write(
            tmp.path(),
            "docs/orchestrator/workflows/release-cut.md",
            "---\nname: release-cut\ndescription: >-\n  Cut a release candidate from main\n  when the changelog is ready.\n---\n\n# Body\n",
        );
        let roots = WorkflowRoots::for_cwd(tmp.path());
        let index = WorkflowIndex::load_from(&roots);
        assert_eq!(index.len(), 1, "one workflow should parse");
        assert_eq!(
            index.workflows()[0].description,
            "Cut a release candidate from main when the changelog is ready."
        );
    }

    /// A missing workflow dir must yield an empty index, never an error.
    #[test]
    fn workflow_missing_dir_is_fail_open() {
        let roots = WorkflowRoots {
            dir: Some(PathBuf::from("/nonexistent/docs/orchestrator/workflows")),
        };
        let index = WorkflowIndex::load_from(&roots);
        assert!(
            index.is_empty(),
            "missing dir must yield empty, not an error"
        );
    }

    /// A workflow .md with no frontmatter (or a `name:` that's empty) is skipped.
    #[test]
    fn workflow_without_name_is_skipped() {
        let tmp = TempDir::new().unwrap();
        // No frontmatter at all.
        write(
            tmp.path(),
            "docs/orchestrator/workflows/no-front.md",
            "# Just a heading\nno frontmatter here\n",
        );
        // Has frontmatter but no `name:`.
        write(
            tmp.path(),
            "docs/orchestrator/workflows/no-name.md",
            "---\ndescription: has description but no name\n---\n",
        );
        let roots = WorkflowRoots::for_cwd(tmp.path());
        let index = WorkflowIndex::load_from(&roots);
        assert!(
            index.is_empty(),
            "workflow docs without a name must be skipped"
        );
    }

    /// `prepare()` with a cwd that contains a matching workflow doc populates
    /// `TurnPrep::workflows` with a brief for that workflow.
    #[test]
    fn prepare_populates_workflows_from_cwd() {
        let tmp = TempDir::new().unwrap();
        write(
            tmp.path(),
            "docs/orchestrator/workflows/factory-tick.md",
            "---\nname: ocean-os-factory-tick\ndescription: Ocean-native factory loop for keeping ocean-os moving\n---\n",
        );

        let skill_index = SkillIndex::default(); // no skills needed for this test
        let brief = TurnBrief {
            prompt: "run the ocean-os factory tick workflow".to_string(),
            cwd: Some(tmp.path().to_string_lossy().into_owned()),
            ..Default::default()
        };
        // Disable caching so the tempdir scan is always fresh.
        let guard = ttl_env_guard();
        clear_workflow_cache();
        std::env::set_var("OCEAN_LONGHOUSE_SKILL_TTL_SECS", "0");

        let prep = skill_index.prepare(&brief);

        assert!(
            prep.workflows
                .iter()
                .any(|wf| wf.name == "ocean-os-factory-tick"),
            "planted workflow must surface in prep.workflows, got {:?}",
            prep.workflows.iter().map(|w| &w.name).collect::<Vec<_>>()
        );
        assert!(prep.sops.is_empty(), "SOPs must remain empty");

        clear_workflow_cache();
        drop(guard);
    }

    /// `prepare()` with no cwd returns empty workflows (fail-open, not an error).
    #[test]
    fn prepare_no_cwd_returns_empty_workflows() {
        let index = sample_index();
        let prep = index.prepare(&TurnBrief::from_prompt("run the factory workflow"));
        assert!(
            prep.workflows.is_empty(),
            "no cwd → no workflow scan → empty workflows"
        );
    }

    #[test]
    fn inspection_has_exact_prepare_parity_and_deterministic_explanations() {
        let guard = ttl_env_guard();
        clear_workflow_cache();
        std::env::set_var("OCEAN_LONGHOUSE_SKILL_TTL_SECS", "0");

        let tmp = TempDir::new().unwrap();
        write(
            tmp.path(),
            "docs/orchestrator/workflows/zeta.md",
            "---\nname: zorpquok-zeta\ndescription: alpha workflow\n---\n",
        );
        write(
            tmp.path(),
            "docs/orchestrator/workflows/alpha.md",
            "---\nname: zorpquok-alpha\ndescription: zeta workflow\n---\n",
        );
        let index = SkillIndex::from_briefs(vec![
            brief("Zorpquok Zeta", "alpha skill"),
            brief("Zorpquok Alpha", "zeta skill"),
            brief("Unrelated", "does not match"),
        ]);
        let turn = TurnBrief {
            prompt: "zeta zorpquok alpha zeta".to_string(),
            cwd: Some(tmp.path().to_string_lossy().into_owned()),
            ..Default::default()
        };

        let inspection = index.inspect_top_n(&turn, 1);
        assert_eq!(inspection.prep, index.prepare_top_n(&turn, 1));
        assert_eq!(inspection.skills_indexed, 3);
        assert_eq!(inspection.skill_candidates, 2);
        assert_eq!(inspection.workflows_indexed, 2);
        assert_eq!(inspection.workflow_candidates, 2);
        assert_eq!(inspection.selected_skills.len(), 1);
        assert_eq!(inspection.selected_workflows.len(), 1);
        assert_eq!(inspection.selected_skills[0].brief.name, "Zorpquok Alpha");
        assert_eq!(
            inspection.selected_workflows[0].brief.name,
            "zorpquok-alpha"
        );
        assert_eq!(
            inspection.selected_skills[0].matched_prompt_terms,
            ["zeta", "zorpquok", "alpha"]
        );
        assert_eq!(inspection.selected_skills[0].score, 11);
        assert!(inspection.selected_skills[0].exact_name_phrase);
        assert!(inspection.selected_workflows[0].exact_name_phrase);
        assert_eq!(inspection, index.inspect_top_n(&turn, 1));
        assert_eq!(
            serde_json::to_value(&inspection.prep).unwrap(),
            serde_json::to_value(index.prepare_top_n(&turn, 1)).unwrap(),
            "inspection prep must remain serde-equivalent to ordinary prepare"
        );

        clear_workflow_cache();
        drop(guard);
    }

    #[test]
    fn inspection_zero_cap_reports_candidates_but_selects_empty_prep() {
        let index = sample_index();
        let turn = TurnBrief::from_prompt("postgres remotion slack video schema messaging");
        let inspection = index.inspect_top_n(&turn, 0);
        assert!(inspection.prep.is_empty());
        assert!(inspection.selected_skills.is_empty());
        assert!(inspection.skill_candidates > 0);
        assert_eq!(inspection.prep, index.prepare_top_n(&turn, 0));
    }

    #[test]
    fn inspection_phrase_evidence_deserializes_additively() {
        let legacy_skill = serde_json::json!({
            "brief": brief("PDF", "Document layout"),
            "score": 3,
            "matched_prompt_terms": ["pdf"]
        });
        let parsed: ExplainedSkillMatch = serde_json::from_value(legacy_skill).unwrap();
        assert!(!parsed.exact_name_phrase);

        let legacy_workflow = serde_json::json!({
            "brief": WorkflowBrief {
                name: "PR Review".to_string(),
                description: "Review a pull request".to_string(),
                source_path: PathBuf::from("/workflows/pr-review.md"),
            },
            "score": 6,
            "matched_prompt_terms": ["pr", "review"]
        });
        let parsed: ExplainedWorkflowMatch = serde_json::from_value(legacy_workflow).unwrap();
        assert!(!parsed.exact_name_phrase);
    }

    /// The workflow cache serves stale data on a cache hit and re-scans on TTL=0.
    #[test]
    fn workflow_cache_hit_avoids_disk_rescan() {
        let guard = ttl_env_guard();
        clear_workflow_cache();
        std::env::remove_var("OCEAN_LONGHOUSE_SKILL_TTL_SECS");

        let tmp = TempDir::new().unwrap();
        write(
            tmp.path(),
            "docs/orchestrator/workflows/wf.md",
            "---\nname: cache-test-flow\ndescription: workflow for cache test\n---\n",
        );
        let roots = WorkflowRoots::for_cwd(tmp.path());

        let first = cached_workflows_for(&roots);
        assert_eq!(first.len(), 1, "warm load sees the planted workflow");

        // Remove the source. A cache HIT must still serve it.
        fs::remove_dir_all(tmp.path().join("docs")).unwrap();
        let second = cached_workflows_for(&roots);
        assert_eq!(second.len(), 1, "cache hit must serve without re-scanning");
        assert!(
            std::sync::Arc::ptr_eq(&first, &second),
            "cache hit returns the same Arc"
        );

        // TTL=0 → re-scan sees the deletion.
        std::env::set_var("OCEAN_LONGHOUSE_SKILL_TTL_SECS", "0");
        let third = cached_workflows_for(&roots);
        assert_eq!(third.len(), 0, "TTL=0 re-scan sees the gone dir");

        clear_workflow_cache();
        drop(guard);
    }

    fn workflow_guard_brief(cwd: Option<&str>) -> TurnBrief {
        TurnBrief {
            session_id: "workflow-guard".to_string(),
            prompt: "review the pull request workflow".to_string(),
            cwd: cwd.map(str::to_string),
            client_type: None,
        }
    }

    fn assert_empty_inspection(inspection: &WorkflowInspection) {
        assert_eq!(inspection.indexed, 0);
        assert_eq!(inspection.candidates, 0);
        assert!(inspection.selected.is_empty());
    }

    #[test]
    fn workflows_for_brief_returns_empty_without_cwd() {
        let brief = workflow_guard_brief(None);
        assert!(workflows_for_brief(&brief, 5).is_empty());
        assert_empty_inspection(&workflows_inspection_for_brief(&brief, 5));
    }

    #[test]
    fn workflows_for_brief_returns_empty_for_blank_cwd() {
        let brief = workflow_guard_brief(Some("   "));
        assert!(workflows_for_brief(&brief, 5).is_empty());
        assert_empty_inspection(&workflows_inspection_for_brief(&brief, 5));
    }

    #[test]
    fn workflows_for_brief_returns_empty_when_workflow_dir_is_missing() {
        // A fresh tempdir per test gives a unique cache key, so no other test's
        // cached index can leak in.
        let tmp = TempDir::new().unwrap();
        let cwd = tmp.path().to_str().unwrap().to_string();
        let brief = workflow_guard_brief(Some(&cwd));
        assert!(!tmp.path().join("docs/orchestrator/workflows").exists());
        assert!(workflows_for_brief(&brief, 5).is_empty());
        assert_empty_inspection(&workflows_inspection_for_brief(&brief, 5));
    }

    // ---- per-turn consult selection: real Foreman turns (2026-12-10) ----
    //
    // The operator's chat with the factory console ("the Foreman") got a
    // consult on nearly every turn, and the picks were unrelated: Firebase three
    // turns running, Angular, Kubernetes, Color Theory. Two causes, both
    // reproduced below with multi-paragraph descriptions shaped like the real
    // library's: (1) the ranker read the whole prompt, including the chat
    // carryover the console prepends, which quoted earlier consult text as the
    // operator's words, so each consult re-selected itself; (2) one or two
    // everyday words ("text", "like", "well", "even", "good", "system",
    // "skill") hitting long descriptions cleared the floor.

    fn foreman_library() -> SkillIndex {
        SkillIndex::from_briefs(vec![
            brief(
                "Firebase",
                "Firebase gives you a complete backend in minutes: auth, database, storage,\nfunctions, hosting. Security rules are your last line of defense.\n\nThis skill covers Firestore and Cloud Functions. Plan your data model\nfor your query patterns, not your data relationships.",
            ),
            brief(
                "Autonomous Agents",
                "Autonomous agents decompose goals, plan actions, execute tools, and\nself-correct without constant human guidance.\n\nThis skill covers agent loops, goal decomposition and production reliability.\nBuild for reliability first, autonomy second. Treat AI outputs as proposals.",
            ),
            brief(
                "Ad Copywriting",
                "Writing copy that sells: headlines that stop thumbs and calls to action\nthat convert. Every word costs money; every character competes for attention.",
            ),
            brief(
                "Docker & Containers",
                "Package your app with its dependencies and run it on any machine.\n\nThis skill covers multi-stage builds, Compose for development and security\nhardening. A naive image can be ten times larger than it needs to be.",
            ),
            brief(
                "Testing Strategies",
                "Tests that catch real bugs: unit, integration and end-to-end, which test to\nwrite first, and how to keep a suite fast and free of false failures.",
            ),
            brief(
                "Color Theory",
                "The perceptual psychology insights from researchers like Bevil Conway.\n\nUsers notice when they can't read text, when buttons don't look clickable,\nor when the interface feels off without knowing why.",
            ),
            brief(
                "Computer Use Agents",
                "Build AI agents that interact with computers like humans do: viewing screens,\nmoving cursors, clicking buttons, and typing text.",
            ),
            brief(
                "Text to Video",
                "Patterns for AI video generation including image-to-video, video editing,\nand API integration with Runway, Kling and Luma.",
            ),
            brief(
                "Video Scriptwriting",
                "The craft of writing for the screen, from six-second ads to brand films.\n\nIn the age of AI video generation, scriptwriting becomes even more critical.\nPrecise, visual, well-structured scripts enable AI to generate magic.",
            ),
            brief(
                "Angular",
                "Angular gives you everything: routing, forms, HTTP, dependency injection.\n\nThis skill covers standalone components and signals. Angular's power is in\nits DI system and RxJS integration. Master those, and everything else follows.",
            ),
            brief(
                "Kubernetes & Container Orchestration",
                "Kubernetes is the operating system for the cloud.\n\nThis skill covers pods, deployments and services. Use managed clusters unless\nyou have a very good reason not to. Focus on writing good manifests.",
            ),
            brief(
                "Founder Operating System",
                "Effective founders develop systems for maker and manager schedules.\n\nThis skill synthesizes essays on founder productivity into an operating system.",
            ),
            brief(
                "AI Ad Creative",
                "This skill covers creating ad creatives at scale using AI tools, ensuring\nthat AI-created ads don't just look good: they convert.",
            ),
            brief(
                "Accessibility (a11y)",
                "Accessibility is a fundamental quality of good software.\n\nThis skill covers WCAG guidelines, ARIA patterns and keyboard navigation.",
            ),
        ])
    }

    fn consult_names(index: &SkillIndex, prompt: &str) -> Vec<String> {
        index
            .prepare(&TurnBrief::from_prompt(prompt))
            .skills
            .into_iter()
            .map(|skill| skill.name)
            .collect()
    }

    /// The rollover turn: the console's `<!--earlier-->` carryover quoted the
    /// previous consult (Autonomous Agents, Firebase, Ad Copywriting) as the
    /// operator's words, below which sits the one line he actually typed.
    const ROLLOVER_TURN: &str = "<!--earlier-->\nThis chat never ends; it moved to a fresh session. The last things said, oldest first:\n\nJohn: This skill covers agent loops (ReAct, Plan-Execute), goal decomposition,\nreflection patterns, and production reliability. Build for reliability first, autonomy second.\n- Firebase \u{2014} Firebase gives you a complete backend in minutes - auth, database, storage,\nfunctions, hosting. Security rules are your last line of defense.\n\nYou: Tests are the bottleneck: the test machines are full and pull requests wait hours for a Mac.\n\nJohn: Ad copy is different from content writing. Every word costs money.\n- Autonomous Agents \u{2014} Autonomous agents are AI systems that can independently decompose goals,\nplan actions, execute tools, and self-correct.\n\nYou: The two smaller fixes are done and working.\n<!--/earlier-->\n\nwe also have the label -- macbook 100.64.0.10 its always on i think";

    #[test]
    fn foreman_examples_reproduce_the_old_noise_without_the_consult_rules() {
        // The description-tolerant ranking over the whole prompt is exactly what
        // the consult used to do; it reproduces the reported picks.
        let index = foreman_library();
        let tolerant = |prompt: &str| -> Vec<String> {
            index
                .rank_for_role(&TurnBrief::from_prompt(prompt), 5)
                .skills
                .into_iter()
                .map(|skill| skill.name)
                .collect()
        };
        let rollover = tolerant(ROLLOVER_TURN);
        assert!(
            rollover.contains(&"Autonomous Agents".to_string()),
            "{rollover:?}"
        );
        assert!(rollover.contains(&"Firebase".to_string()), "{rollover:?}");
        let rules = tolerant(
            "can we make sure that what those are that get sent are actually good rules that fit the system and the skill sounds broken lol",
        );
        assert!(
            rules.contains(&"Kubernetes & Container Orchestration".to_string()),
            "{rules:?}"
        );
    }

    #[test]
    fn foreman_examples_get_nothing_or_only_what_they_name() {
        let index = foreman_library();
        let none: Vec<String> = Vec::new();
        // 1. Only the typed line is ranked; the quoted consult text is not.
        assert_eq!(consult_names(&index, ROLLOVER_TURN), none);
        // 2/3. Only the skill he literally names, none of the everyday-word noise
        // (Color Theory, Computer Use Agents, Text to Video, Video Scriptwriting).
        assert_eq!(
            consult_names(
                &index,
                "idk whats going on lol sending that text wall about like firebase"
            ),
            ["Firebase"]
        );
        assert_eq!(
            consult_names(
                &index,
                "dude well do we even use firebase? whatr the hell lol"
            ),
            ["Firebase"]
        );
        // 4. Nothing relevant: no consult.
        assert_eq!(consult_names(&index, "holy token waste lol"), none);
        // 5. "system", "skill", "good", "those" name nothing.
        assert_eq!(
            consult_names(
                &index,
                "can we make sure that what those are that get sent are actually good rules that fit the system and the skill sounds broken lol",
            ),
            none
        );
    }

    #[test]
    fn foreman_library_still_answers_turns_that_name_a_skill() {
        let index = foreman_library();
        assert_eq!(
            consult_names(&index, "set up docker containers for the api"),
            ["Docker & Containers"]
        );
        // A parenthesised alias is optional.
        assert_eq!(
            consult_names(&index, "fix the accessibility of the signup form"),
            ["Accessibility (a11y)"]
        );
        // One of two name words is not naming it.
        assert_eq!(
            consult_names(&index, "the text is too small"),
            Vec::<String>::new()
        );
        assert_eq!(
            consult_names(&index, "turn this text into a video"),
            ["Text to Video"]
        );
    }

    #[test]
    fn consult_never_returns_more_than_three_skills() {
        let index = foreman_library();
        let names = consult_names(
            &index,
            "firebase angular kubernetes docker containers accessibility color theory",
        );
        assert_eq!(names.len(), DEFAULT_TOP_N);
        assert_eq!(DEFAULT_TOP_N, 3);
    }

    #[test]
    fn operator_text_drops_layers_around_the_typed_words() {
        let composed = "[?] Longhouse consult (advisory \u{2014} relevant skills):\n- Firebase \u{2014} backend\n\nKey insight: denormalize.\n- Angular \u{2014} framework\n\n[folder-agent instructions]\n# Foreman\nuse firebase angular kubernetes\n[end folder-agent instructions]\n\n<!--earlier-->\nJohn: kubernetes\n<!--/earlier-->\n\nstop the harbor job";
        let words: Vec<_> = operator_text(composed)
            .split_whitespace()
            .map(str::to_string)
            .collect();
        assert_eq!(words, ["[?]", "stop", "the", "harbor", "job"]);
        // A new-format consult block ends at its first blank line.
        assert_eq!(
            operator_text("Longhouse consult (advisory):\n- Firebase \u{2014} backend\n\nland it")
                .trim(),
            "land it"
        );
        // Unclosed layers run to the end rather than leaking into ranking.
        assert_eq!(
            operator_text("ship it\n<!--earlier-->\nfirebase").trim(),
            "ship it"
        );
        // Plain text passes through untouched.
        assert_eq!(
            operator_text("deploy the docker image"),
            "deploy the docker image"
        );
    }

    #[test]
    fn unsaid_turns_have_no_operator_text() {
        let index = foreman_library();
        let report = "<!--unsaid-->\nThe sub-thread \"Move docker containers\" is over (completed). Its last words:\n\nDocker containers moved; firebase untouched.";
        assert_eq!(operator_text(report), "");
        assert!(index.prepare(&TurnBrief::from_prompt(report)).is_empty());
    }

    #[test]
    fn library_wide_words_do_not_corroborate() {
        // "skill" is in every description; as a description hit it adds nothing.
        let mut briefs: Vec<_> = (0..10)
            .map(|i| brief(&format!("Filler {i}"), "This skill covers filler"))
            .collect();
        briefs.push(brief("Release Notes", "This skill writes release notes"));
        let index = SkillIndex::from_briefs(briefs);
        assert!(index.generic_terms.contains("skill"));
        let explained = index.inspect(&TurnBrief::from_prompt("release skill notes"));
        assert_eq!(explained.selected_skills.len(), 1);
        assert_eq!(
            explained.selected_skills[0].matched_prompt_terms,
            ["release", "notes"]
        );
    }

    #[test]
    fn extract_frontmatter_returns_body_between_fences() {
        assert_eq!(
            extract_frontmatter("---\nname: a\ndescription: b\n---\n# Body\n"),
            Some("name: a\ndescription: b\n".to_string())
        );
    }

    #[test]
    fn extract_frontmatter_tolerates_bom_and_trailing_space_fences() {
        assert_eq!(
            extract_frontmatter("\u{feff}---\nname: a\n---\nbody"),
            Some("name: a\n".to_string())
        );
        assert_eq!(
            extract_frontmatter("---  \nname: a\n---\t \nbody"),
            Some("name: a\n".to_string())
        );
    }

    #[test]
    fn extract_frontmatter_empty_block_is_some_empty() {
        assert_eq!(extract_frontmatter("---\n---"), Some(String::new()));
    }

    #[test]
    fn extract_frontmatter_requires_opening_fence_on_first_line() {
        assert_eq!(extract_frontmatter("# Title\n---\na: b\n---\n"), None);
        assert_eq!(extract_frontmatter("\n---\na: b\n---\n"), None);
    }

    #[test]
    fn extract_frontmatter_without_closing_fence_is_none() {
        assert_eq!(extract_frontmatter("---\nname: a\nbody\n"), None);
    }

    #[test]
    fn line_start_zero_and_one_are_the_document_start() {
        let block = "first\nsecond\nthird";
        assert_eq!(line_start(block, 0), 0);
        assert_eq!(line_start(block, 1), 0);
    }

    #[test]
    fn line_start_is_the_byte_after_the_preceding_newline() {
        let block = "first\nsecond\nthird";
        assert_eq!(line_start(block, 2), "first\n".len());
        assert_eq!(line_start(block, 3), "first\nsecond\n".len());
    }

    #[test]
    fn line_start_past_the_end_is_block_len() {
        let block = "first\nsecond\nthird";
        assert_eq!(line_start(block, 4), block.len());
        assert_eq!(line_start(block, 99), block.len());
    }

    #[test]
    fn first_md_heading_returns_first_trimmed_h1() {
        assert_eq!(
            first_md_heading("intro\n   #   Release Notes  \n# Later\n"),
            Some("Release Notes".to_string())
        );
    }

    #[test]
    fn first_md_heading_skips_subheadings_and_empty_h1() {
        assert_eq!(
            first_md_heading("## sub\n# \n#\n# Real\n"),
            Some("Real".to_string())
        );
    }

    #[test]
    fn first_md_heading_is_none_without_a_heading() {
        assert_eq!(first_md_heading("## sub\ntext\n# \n"), None);
        assert_eq!(first_md_heading(""), None);
    }

    /// `n` skills with distinct names, the first `shared` of which mention `term`.
    fn skills_sharing(term: &str, shared: usize, n: usize) -> Vec<SkillBrief> {
        (0..n)
            .map(|i| {
                let description = if i < shared {
                    format!("uniq{i} {term}")
                } else {
                    format!("uniq{i}")
                };
                brief(&format!("skill{i}"), &description)
            })
            .collect()
    }

    #[test]
    fn metadata_terms_splits_on_non_alphanumerics_and_drops_empty_pieces() {
        let terms: Vec<&str> = metadata_terms("foo--bar, baz_qux  ..quux9").collect();
        assert_eq!(terms, vec!["foo", "bar", "baz", "qux", "quux9"]);
        assert_eq!(metadata_terms("").count(), 0);
        assert_eq!(metadata_terms("-- ,, ").count(), 0);
    }

    #[test]
    fn metadata_terms_drops_stop_words_case_insensitively() {
        assert!(STOP_WORDS.contains(&"the"));
        let terms: Vec<&str> = metadata_terms("The THE tHe widget").collect();
        assert_eq!(terms, vec!["widget"]);
        assert!(is_stop_word_ascii_case("ThE"));
        assert!(!is_stop_word_ascii_case("widget"));
    }

    #[test]
    fn metadata_contains_term_matches_whole_words_case_insensitively() {
        assert!(metadata_contains_term("Deploy the Widget now", "widget"));
        assert!(metadata_contains_term("deploy-widget.now", "WIDGET"));
        assert!(!metadata_contains_term("widgets and gadgets", "widget"));
        assert!(!metadata_contains_term("subwidget", "widget"));
        assert!(!metadata_contains_term("", "widget"));
    }

    #[test]
    fn generic_description_terms_returns_term_shared_by_enough_skills() {
        let skills = skills_sharing("zebra", GENERIC_TERM_MIN_SKILLS, 20);
        let generic = generic_description_terms(&skills);
        assert!(generic.contains("zebra"));
        assert!(!generic.contains("uniq0"));
    }

    #[test]
    fn generic_description_terms_requires_min_skills_and_share() {
        // One below the absolute floor is not generic even at a high share.
        let below_floor = skills_sharing("zebra", GENERIC_TERM_MIN_SKILLS - 1, 10);
        assert!(generic_description_terms(&below_floor).is_empty());

        // At the floor but exactly GENERIC_TERM_SHARE-th of the library: not
        // strictly more than one in GENERIC_TERM_SHARE.
        let at_share = skills_sharing(
            "zebra",
            GENERIC_TERM_MIN_SKILLS,
            GENERIC_TERM_MIN_SKILLS * GENERIC_TERM_SHARE,
        );
        assert!(generic_description_terms(&at_share).is_empty());
    }

    #[test]
    fn generic_description_terms_counts_a_term_once_per_skill_and_lowercases() {
        // Repetition inside one skill must not inflate its document frequency.
        let repeated: Vec<SkillBrief> = (0..GENERIC_TERM_MIN_SKILLS - 1)
            .map(|i| brief(&format!("skill{i}"), "zebra zebra ZEBRA zebra"))
            .collect();
        assert!(generic_description_terms(&repeated).is_empty());

        // Mixed case across skills collapses to one lowercase term.
        let mixed: Vec<SkillBrief> = (0..GENERIC_TERM_MIN_SKILLS)
            .map(|i| {
                let word = if i % 2 == 0 { "Zebra" } else { "ZEBRA" };
                brief(&format!("skill{i}"), word)
            })
            .collect();
        let generic = generic_description_terms(&mixed);
        assert!(generic.contains("zebra"));
        assert!(!generic.contains("Zebra"));
        assert!(!generic.contains("ZEBRA"));
    }

    #[test]
    fn generic_description_terms_counts_name_terms_too() {
        let skills: Vec<SkillBrief> = (0..GENERIC_TERM_MIN_SKILLS)
            .map(|i| brief(&format!("zebra uniq{i}"), ""))
            .collect();
        assert!(generic_description_terms(&skills).contains("zebra"));
    }

    #[test]
    fn generic_description_terms_is_empty_for_empty_or_distinct_skills() {
        assert!(generic_description_terms(&[]).is_empty());
        let distinct: Vec<SkillBrief> = (0..12)
            .map(|i| brief(&format!("name{i}"), &format!("desc{i}")))
            .collect();
        assert!(generic_description_terms(&distinct).is_empty());
    }

    #[test]
    fn parse_workflow_md_reads_name_description_and_path() {
        let tmp = TempDir::new().unwrap();
        write(
            tmp.path(),
            "flow.md",
            "---\nname: ship-it\ndescription: Ship the thing\n---\n# Body\n",
        );
        let path = tmp.path().join("flow.md");
        let brief = parse_workflow_md(&path).expect("workflow parses");
        assert_eq!(brief.name, "ship-it");
        assert_eq!(brief.description, "Ship the thing");
        assert_eq!(brief.source_path, path);
    }

    #[test]
    fn parse_workflow_md_defaults_description_to_empty() {
        let tmp = TempDir::new().unwrap();
        write(tmp.path(), "flow.md", "---\nname: ship-it\n---\nbody\n");
        let brief = parse_workflow_md(&tmp.path().join("flow.md")).unwrap();
        assert_eq!(brief.name, "ship-it");
        assert_eq!(brief.description, "");
    }

    #[test]
    fn parse_workflow_md_is_none_for_unusable_files() {
        let tmp = TempDir::new().unwrap();
        assert!(parse_workflow_md(&tmp.path().join("missing.md")).is_none());

        write(tmp.path(), "plain.md", "# Heading\nname: nope\n");
        assert!(parse_workflow_md(&tmp.path().join("plain.md")).is_none());

        write(
            tmp.path(),
            "empty.md",
            "---\nname: \"\"\ndescription: d\n---\n",
        );
        assert!(parse_workflow_md(&tmp.path().join("empty.md")).is_none());

        write(tmp.path(), "noname.md", "---\ndescription: d\n---\n");
        assert!(parse_workflow_md(&tmp.path().join("noname.md")).is_none());
    }

    #[test]
    fn parse_skill_yaml_reads_name_description_and_path() {
        let tmp = TempDir::new().unwrap();
        write(
            tmp.path(),
            "skill.yaml",
            "name: deploy-thing\ndescription: Deploys the thing\n",
        );
        let path = tmp.path().join("skill.yaml");
        let brief = parse_skill_yaml(&path).expect("yaml parses");
        assert_eq!(brief.name, "deploy-thing");
        assert_eq!(brief.description, "Deploys the thing");
        assert_eq!(brief.source_path, path);
    }

    #[test]
    fn parse_skill_yaml_defaults_description_to_empty() {
        let tmp = TempDir::new().unwrap();
        write(tmp.path(), "skill.yaml", "name: deploy-thing\n");
        let brief = parse_skill_yaml(&tmp.path().join("skill.yaml")).unwrap();
        assert_eq!(brief.name, "deploy-thing");
        assert_eq!(brief.description, "");
    }

    #[test]
    fn parse_skill_yaml_is_none_for_unusable_files() {
        let tmp = TempDir::new().unwrap();
        assert!(parse_skill_yaml(&tmp.path().join("missing.yaml")).is_none());

        write(
            tmp.path(),
            "empty-name.yaml",
            "name: \"\"\ndescription: d\n",
        );
        assert!(parse_skill_yaml(&tmp.path().join("empty-name.yaml")).is_none());

        write(tmp.path(), "noname.yaml", "description: d\n");
        assert!(parse_skill_yaml(&tmp.path().join("noname.yaml")).is_none());

        write(tmp.path(), "list.yaml", "- a\n- b\n");
        assert!(parse_skill_yaml(&tmp.path().join("list.yaml")).is_none());
    }

    #[test]
    fn parse_skill_md_prefers_frontmatter_name_over_heading() {
        let tmp = TempDir::new().unwrap();
        write(
            tmp.path(),
            "SKILL.md",
            "---\nname: fm-name\ndescription: Does things\n---\n# Heading Name\n",
        );
        let brief = parse_skill_md(&tmp.path().join("SKILL.md")).unwrap();
        assert_eq!(brief.name, "fm-name");
        assert_eq!(brief.description, "Does things");
        assert_eq!(brief.source_path, tmp.path().join("SKILL.md"));
    }

    #[test]
    fn parse_skill_md_falls_back_to_heading_without_frontmatter() {
        let tmp = TempDir::new().unwrap();
        write(tmp.path(), "SKILL.md", "intro\n\n# Heading Name\n\nbody\n");
        let brief = parse_skill_md(&tmp.path().join("SKILL.md")).unwrap();
        assert_eq!(brief.name, "Heading Name");
        assert_eq!(brief.description, "");
    }

    #[test]
    fn parse_skill_md_empty_frontmatter_name_uses_heading() {
        let tmp = TempDir::new().unwrap();
        write(
            tmp.path(),
            "SKILL.md",
            "---\nname: \"\"\ndescription: Has desc\n---\n# Heading Name\n",
        );
        let brief = parse_skill_md(&tmp.path().join("SKILL.md")).unwrap();
        assert_eq!(brief.name, "Heading Name");
        assert_eq!(brief.description, "Has desc");
    }

    #[test]
    fn parse_skill_md_empty_name_without_heading_is_none() {
        let tmp = TempDir::new().unwrap();
        write(tmp.path(), "SKILL.md", "---\nname: \"\"\n---\nno heading\n");
        assert!(parse_skill_md(&tmp.path().join("SKILL.md")).is_none());
    }

    #[test]
    fn parse_skill_md_missing_description_defaults_to_empty() {
        let tmp = TempDir::new().unwrap();
        write(tmp.path(), "SKILL.md", "---\nname: only-name\n---\n");
        let brief = parse_skill_md(&tmp.path().join("SKILL.md")).unwrap();
        assert_eq!(brief.name, "only-name");
        assert_eq!(brief.description, "");
    }

    #[test]
    fn parse_skill_md_missing_file_is_none() {
        let tmp = TempDir::new().unwrap();
        assert!(parse_skill_md(&tmp.path().join("SKILL.md")).is_none());
    }

    #[test]
    fn header_before_error_keeps_fields_above_broken_yaml() {
        let block = "name: good\ndescription: fine\nbroken: [unclosed\nother: x\n";
        assert!(serde_yaml_ng::from_str::<serde_json::Value>(block).is_err());
        let fields = header_before_error(block, 3).unwrap();
        assert_eq!(fields.string("name").as_deref(), Some("good"));
        assert_eq!(fields.string("description").as_deref(), Some("fine"));
        assert_eq!(fields.string("broken"), None);
        assert_eq!(fields.string("other"), None);
    }

    #[test]
    fn header_before_error_is_none_when_nothing_above_the_error_parses() {
        assert!(header_before_error("broken: [unclosed\n", 1).is_none());
        assert!(header_before_error("", 5).is_none());
    }

    #[test]
    fn parse_skill_md_recovers_header_from_broken_frontmatter() {
        let tmp = TempDir::new().unwrap();
        write(
            tmp.path(),
            "SKILL.md",
            "---\nname: partial\ndescription: kept\nbroken: [unclosed\n---\n# Heading\n",
        );
        let brief = parse_skill_md(&tmp.path().join("SKILL.md")).unwrap();
        assert_eq!(brief.name, "partial");
        assert_eq!(brief.description, "kept");
    }

    #[test]
    fn is_relevance_term_keeps_short_domain_terms_case_insensitively() {
        for word in SHORT_DOMAIN_TERMS {
            assert!(is_relevance_term(word), "{word}");
            assert!(is_relevance_term(&word.to_ascii_uppercase()), "{word}");
        }
        assert!(is_relevance_term("Ui"));
    }

    #[test]
    fn is_relevance_term_drops_short_filler_and_keeps_three_char_words() {
        for word in ["to", "in", "me", "it", "a", ""] {
            assert!(!is_relevance_term(word), "{word}");
        }
        assert!(is_relevance_term("the"));
        assert!(is_relevance_term("api"));
    }

    #[test]
    fn name_without_aliases_drops_parenthesised_text() {
        assert_eq!(
            name_without_aliases("Deploy (ship, release) Door"),
            "Deploy  Door"
        );
        assert_eq!(name_without_aliases("Plain Name"), "Plain Name");
        assert_eq!(name_without_aliases("(only alias)"), "");
        assert_eq!(name_without_aliases("A (x) B (y)"), "A  B ");
    }

    #[test]
    fn name_without_aliases_handles_nested_and_unbalanced_parens() {
        // Nested aliases are removed through the matching outer paren.
        assert_eq!(
            name_without_aliases("Deploy (ship (fast), release) Door"),
            "Deploy  Door"
        );
        // An unclosed paren swallows the rest of the name.
        assert_eq!(name_without_aliases("Deploy (ship Door"), "Deploy ");
        // A stray close paren is dropped without underflow.
        assert_eq!(name_without_aliases("Deploy) Door"), "Deploy Door");
        assert_eq!(name_without_aliases(")))((("), "");
        assert_eq!(name_without_aliases(""), "");
    }

    #[test]
    fn names_candidate_requires_more_than_half_of_name_words() {
        let name = "Alpha Beta Gamma Delta";
        let hit = |prompt: &str, name: &str| {
            let terms = PromptTerms::from_text(prompt);
            names_candidate(&terms, name)
        };
        // 3 of 4 is a strict majority.
        assert!(hit("alpha beta gamma", name));
        // Case-insensitive on both sides.
        assert!(hit("ALPHA Beta gAmMa", "alpha BETA Gamma delta"));
        // Exactly half (2 of 4) does not name the candidate.
        assert!(!hit("alpha beta", name));
        // Two-word names need both words; one-word names need the word.
        assert!(!hit("alpha", "Alpha Beta"));
        assert!(hit("alpha beta", "Alpha Beta"));
        assert!(hit("alpha", "Alpha"));
        assert!(!hit("beta", "Alpha"));
        // No overlap at all.
        assert!(!hit("unrelated words", name));
    }

    #[test]
    fn names_candidate_ignores_aliases_stop_words_and_one_char_words() {
        let hit = |prompt: &str, name: &str| {
            let terms = PromptTerms::from_text(prompt);
            names_candidate(&terms, name)
        };
        // Alias text is optional and does not count toward the majority.
        assert!(hit("deploy door", "Deploy (ship, release) Door"));
        assert!(!hit("ship release", "Deploy (ship, release) Door"));
        // Stop words in the name are not counted: "the" is ignored, so
        // "firebase" alone names "The Firebase".
        assert!(hit("firebase", "The Firebase"));
        // Names made only of stop words or 1-char words never match.
        assert!(!hit("the and for with", "The And For"));
        assert!(!hit("a b c x y", "A B"));
        assert!(!hit("x y", "X Y (alias)"));
        assert!(!hit("anything", ""));
        assert!(!hit("alias", "(alias)"));
    }

    #[test]
    fn relevance_evidence_scores_zero_without_shared_terms() {
        let terms = PromptTerms::from_text("restructure the ledger accounts");
        let evidence = relevance_evidence(
            &terms,
            "Remotion Video",
            "Render programmatic video",
            Scoring::TOLERANT,
        );
        assert_eq!(evidence.score, 0);
        assert!(evidence.matched_prompt_terms.is_empty());
        assert!(!evidence.exact_name_phrase);
    }

    #[test]
    fn relevance_evidence_scores_name_hits_above_description_only_hits() {
        // The same prompt term ("postgres") hits the candidate's name in one
        // case and only its description in the other: NAME_HIT plus coverage
        // beats DESC_HIT plus coverage.
        let terms = PromptTerms::from_text("optimize a slow postgres query");
        let name_hit = relevance_evidence(
            &terms,
            "Supabase Postgres",
            "Managed database",
            Scoring::TOLERANT,
        );
        let desc_hit = relevance_evidence(
            &terms,
            "Managed Database",
            "A postgres service",
            Scoring::TOLERANT,
        );
        assert_eq!(name_hit.score, NAME_HIT + 1);
        assert_eq!(desc_hit.score, DESC_HIT + 1);
        assert!(name_hit.score > desc_hit.score);
        assert_eq!(name_hit.matched_prompt_terms, ["postgres"]);
        assert_eq!(desc_hit.matched_prompt_terms, ["postgres"]);
        // A single-word name hit is not an exact multiword name phrase.
        assert!(!name_hit.exact_name_phrase);
    }

    #[test]
    fn relevance_evidence_flags_and_rewards_the_exact_name_phrase() {
        // Both retained name terms ("text", "video") hit the name; appearing
        // contiguously in prompt order adds the phrase bonus on top.
        let ordered = PromptTerms::from_text("convert text to video please");
        let phrase = relevance_evidence(
            &ordered,
            "Text to Video",
            "Generate moving imagery",
            Scoring::TOLERANT,
        );
        assert!(phrase.exact_name_phrase);
        assert_eq!(phrase.matched_prompt_terms, ["text", "video"]);
        assert_eq!(phrase.score, 2 * NAME_HIT + 2 + EXACT_NAME_PHRASE_BONUS);

        // The same terms out of order keep both name hits and the coverage
        // points but lose the flag and the bonus.
        let scrambled_prompt = PromptTerms::from_text("render video then text overlay");
        let scrambled = relevance_evidence(
            &scrambled_prompt,
            "Text to Video",
            "Generate moving imagery",
            Scoring::TOLERANT,
        );
        assert!(!scrambled.exact_name_phrase);
        assert_eq!(scrambled.matched_prompt_terms, ["video", "text"]);
        assert_eq!(scrambled.score, 2 * NAME_HIT + 2);
        assert_eq!(
            phrase.score - scrambled.score,
            EXACT_NAME_PHRASE_BONUS,
            "the ordered phrase adds exactly the bonus"
        );
    }
}
