//! Which skills and workflows fit a prompt.
//!
//! A deterministic match between the words of a prompt and the name and the
//! description of each skill: exact words, a name counts more than a description,
//! several different words count more than one, and a floor keeps a single common
//! word from selecting anything. [`SkillIndex::for_turn`] and the routes rank only
//! what the operator said ([`operator_text`]) and select only skills which that
//! *names*. No model is asked, nothing is read from the disk for a skill
//! ([`crate::Library`] did that), and nothing here can fail a turn.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use walkdir::WalkDir;

/// How many skill briefs `prepare` returns at most. `docs/LONGHOUSE.md`
/// §"Skill Librarian" calls for "3–7 compact skill briefs". The automatic
/// consult is prepended to EVERY turn, so it takes the low end: three briefs
/// at most, and none at all when nothing clears the relevance bar.
pub const DEFAULT_TOP_N: usize = 3;

/// What is ranked: a prompt, and where it came from.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnBrief {
    /// The daemon session this turn belongs to. The choice does not use it.
    #[serde(default)]
    pub session_id: String,
    /// The user/agent prompt for the upcoming turn — the text we rank against.
    pub prompt: String,
    /// Working directory of the turn, if known: where its workflows are.
    #[serde(default)]
    pub cwd: Option<String>,
    /// Which client sent it (e.g. `"tui"`). A prompt from `"factory"` is a job
    /// with standing rules around it, so only its marked task is ranked.
    #[serde(default)]
    pub client_type: Option<String>,
}

impl TurnBrief {
    /// What somebody asked for, without what programs wrote around it. Of a job it is
    /// the marked task, and nothing without marks.
    pub fn asked(&self) -> String {
        match self.client_type.as_deref() {
            Some(JOBS_CLIENT) => marked_task(&self.prompt).unwrap_or_default().to_owned(),
            _ => operator_text(&self.prompt),
        }
    }

    /// Convenience constructor for the common "just a prompt" case.
    pub fn from_prompt(prompt: impl Into<String>) -> Self {
        Self {
            prompt: prompt.into(),
            ..Default::default()
        }
    }
}

/// Which kind of folder a skill is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillSource {
    /// `skills` in the config folder: Ocean's own library.
    Ocean,
    /// `~/.agents/skills`
    Agents,
    /// `~/.claude/skills`
    Claude,
    /// `~/.codex/skills`
    Codex,
    /// `~/.spawner/skills`
    Spawner,
    /// `skills` in a project
    Repo,
    /// `.agents/skills` in a project
    ProjectCodex,
    /// `.opencode/skills` in a project
    #[serde(alias = "project_opencode")]
    ProjectOpenCode,
    /// `.claude/skills` in a project
    ProjectClaude,
}

/// What the list keeps of a skill. Its text is read when somebody opens it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillBrief {
    /// Human-facing skill name (spawner `name`, codex frontmatter `name`).
    pub name: String,
    /// One-line "when to use" / description (spawner `description`, codex
    /// frontmatter `description`). May be empty if the file omitted it.
    pub description: String,
    /// Absolute path to the source file the brief was parsed from.
    pub source_path: PathBuf,
    /// Which folder of skills this came from.
    pub source: SkillSource,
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
    pub workflows: Vec<WorkflowBrief>,
}

impl TurnPrep {
    /// True when there is nothing to inject (the fail-open / no-op case).
    pub fn is_empty(&self) -> bool {
        self.skills.is_empty() && self.workflows.is_empty()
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

/// A file or folder of skills that Ocean could not use, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillDiagnostic {
    pub source_path: PathBuf,
    pub source: SkillSource,
    pub diagnostic: String,
}

/// The skills that one chat can use.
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
    pub fn from_briefs(skills: Vec<SkillBrief>) -> Self {
        Self::new(skills, Vec::new())
    }

    /// Of skills with the same address, the first counts. A skill that no address
    /// can name does not.
    pub fn new(mut skills: Vec<SkillBrief>, diagnostics: Vec<SkillDiagnostic>) -> Self {
        let mut slugs = std::collections::HashSet::new();
        skills.retain(|skill| {
            let slug = skill.slug();
            !slug.is_empty() && slugs.insert(slug)
        });
        let generic_terms = generic_description_terms(&skills);
        Self {
            skills,
            diagnostics,
            generic_terms,
        }
    }

    pub fn diagnostics(&self) -> &[SkillDiagnostic] {
        &self.diagnostics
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

    /// The [`DEFAULT_TOP_N`] skills, and the workflows of the brief's `cwd`, that
    /// fit its prompt best. Empty when nothing fits.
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
        TurnPrep {
            skills: self.named_by(brief, top_n),
            workflows: workflows_for_brief(&operator_brief(brief), top_n),
        }
    }

    /// The skills that somebody's prompt names.
    pub(crate) fn named_by(&self, brief: &TurnBrief, top_n: usize) -> Vec<SkillBrief> {
        let brief = operator_brief(brief);
        self.rank_skills(&brief.prompt, top_n, self.consult_scoring())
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
    /// The whole prompt is ranked as given. Workflows stay empty.
    pub fn rank_for_role(&self, brief: &TurnBrief, top_n: usize) -> TurnPrep {
        TurnPrep {
            skills: self.rank_skills(&brief.prompt, top_n, Scoring::TOLERANT),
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

        self.scored_skills(&prompt_terms, scoring)
            .into_iter()
            .take(top_n)
            .map(|(_, skill)| skill.clone())
            .collect()
    }

    /// Inspect the authoritative scored skill order. Candidates are counted before
    /// the result cap; matched term strings are allocated only for selected
    /// inspection entries.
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

        let mut selected = Vec::new();
        let mut candidate_count = 0usize;
        for (score, skill) in self.scored_skills(&prompt_terms, scoring) {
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

// ── Workflow index ────────────────────────────────────────────────────────────

/// Where the workflows are. The folder may be absent.
#[derive(Debug, Clone, PartialEq, Eq)]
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

/// The workflows of one folder. The routes that show them read the folder when
/// they are asked; a turn never does.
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
/// Unlike [`parse_manifest`] it has no heading fallback (a workflow doc without a frontmatter `name` is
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

/// Derive and rank workflow briefs from the cwd encoded in a [`TurnBrief`].
/// Returns empty when the brief has no cwd or the workflow dir is absent.
/// This is the single call-site that [`SkillIndex::prepare`] and
/// [`SkillIndex::prepare_top_n`] use to populate `TurnPrep::workflows`.
fn workflows_for_brief(brief: &TurnBrief, top_n: usize) -> Vec<WorkflowBrief> {
    let cwd = match brief.cwd.as_deref().filter(|c| !c.trim().is_empty()) {
        Some(cwd) => cwd,
        None => return Vec::new(),
    };
    let index = WorkflowIndex::load_from(&WorkflowRoots::for_cwd(cwd));
    index.rank(&brief.prompt, top_n)
}

#[derive(Default)]
struct WorkflowInspection {
    indexed: usize,
    candidates: usize,
    selected: Vec<ExplainedWorkflowMatch>,
}

/// Load the same cwd-confined workflow index as ordinary preparation,
/// then derive the explicit inspection projection from its authoritative score.
fn workflows_inspection_for_brief(brief: &TurnBrief, top_n: usize) -> WorkflowInspection {
    let cwd = match brief.cwd.as_deref().filter(|c| !c.trim().is_empty()) {
        Some(c) => c,
        None => return WorkflowInspection::default(),
    };
    let index = WorkflowIndex::load_from(&WorkflowRoots::for_cwd(cwd));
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

/// Copy of `brief` whose prompt is only what somebody asked for.
fn operator_brief(brief: &TurnBrief) -> TurnBrief {
    TurnBrief {
        prompt: brief.asked(),
        ..brief.clone()
    }
}

/// The client that sends jobs. Its prompt is mostly standing rules, the same in
/// each job, with the task between two marks.
const JOBS_CLIENT: &str = "factory";
const TASK_MARKS: (&str, &str) = ("<!--task-->", "<!--/task-->");

fn marked_task(prompt: &str) -> Option<&str> {
    let (_, rest) = prompt.split_once(TASK_MARKS.0)?;
    Some(rest.split_once(TASK_MARKS.1)?.0)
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
pub(crate) const CONSULT_MARKER: &str = "Longhouse consult (advisory";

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

/// The name and the description that a skill's file gives. Some files say `skill:`
/// for `name:`, and Markdown without either has the name in its first heading.
pub(crate) fn parse_manifest(text: &str, markdown: bool) -> Option<(String, String)> {
    let header = match markdown {
        true => extract_frontmatter(text),
        false => Some(text.to_owned()),
    };
    let fields = header.as_deref().and_then(frontmatter_fields);
    let field = |key| {
        let value = fields.as_ref()?.string(key);
        value.filter(|value| !value.is_empty())
    };
    let name = field("name").or_else(|| field("skill"));
    let heading = || markdown.then(|| first_md_heading(text)).flatten();
    let description = field("description").unwrap_or_default();
    Some((name.or_else(heading)?, description))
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

/// Whether a word says nothing about what somebody asks for. One with a digit in it
/// always does.
pub fn is_filler(word: &str) -> bool {
    let has_digit = word.contains(|char: char| char.is_ascii_digit());
    !has_digit && (!is_relevance_term(word) || is_stop_word_ascii_case(word))
}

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

    // ---- loader tests ----

    /// A long "when to use" is normally written as a YAML block scalar. Every kind
    /// must surface its text, never the literal `>` / `|` indicator.
    #[test]
    fn a_manifest_gives_a_name_and_a_description() {
        for (markdown, text, name, description) in [
            (
                false,
                "name: Remotion Video\ndescription: >-\n  Build videos in React.\n  Use it for a clip.\n",
                "Remotion Video",
                "Build videos in React. Use it for a clip.",
            ),
            (
                true,
                "---\nname: \"pdf\"\ndescription: |\n  Use for PDF files\n  with a layout.\n---\n\n# PDF Skill\n",
                "pdf",
                "Use for PDF files\nwith a layout.\n",
            ),
            (
                true,
                "---\nname: sheets\ndescription: >+\n  Write formulas\nlicense: MIT\n---\n",
                "sheets",
                "Write formulas\n",
            ),
            // Another word for the name, which is worth less than the name itself.
            (true, "---\nskill: ship\ndescription: Go\n---\n# Heading\n", "ship", "Go"),
            (false, "skill: old\nname: new\n", "new", ""),
            // The first heading, where the header gives no usable name.
            (true, "intro\n\n# Heading Name\n\nbody\n", "Heading Name", ""),
            (true, "---\nname: \"\"\ndescription: Kept\n---\n# Heading\n", "Heading", "Kept"),
            (true, "---\nname: [a]\n---\n# Heading\n", "Heading", ""),
            // A header with an error further down.
            (true, "---\nname: partial\ndescription: kept\nbroken: [unclosed\n---\n# H\n", "partial", "kept"),
        ] {
            let expected = Some((name.to_owned(), description.to_owned()));
            assert_eq!(parse_manifest(text, markdown), expected, "{text}");
        }
        for (markdown, text) in [
            (true, "---\nname: \"\"\n---\nno heading\n"),
            (true, ""),
            (false, "description: d\n"),
            (false, "# Heading\n"),
            (false, "- a\n- b\n"),
            (false, "\x00\x01 not yaml at all :::"),
        ] {
            assert_eq!(parse_manifest(text, markdown), None, "{text}");
        }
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
    fn description_only_role_ranking_returns_skills_without_workflows() {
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
        let prep = skill_index.prepare(&brief);

        assert!(
            prep.workflows
                .iter()
                .any(|wf| wf.name == "ocean-os-factory-tick"),
            "planted workflow must surface in prep.workflows, got {:?}",
            prep.workflows.iter().map(|w| &w.name).collect::<Vec<_>>()
        );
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
