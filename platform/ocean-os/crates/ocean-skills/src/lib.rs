//! `ocean-skills`: which skills and workflows there are on this computer, which of
//! them fit what somebody asks for, and reading one by its address.
//!
//! A skill is a folder with a `SKILL.md` (or `skill.yaml`) that says how to do
//! something. It is text: opening one gives no rights. Whether a project's own
//! skills count is for the caller to decide, by the roots it asks for.

pub mod files;
mod hints;
mod library;
mod prepare;

pub use hints::hints;
pub use library::{home_roots, project_roots, Library, SkillRoot};
pub use prepare::{
    is_filler, ExplainedSkillMatch, ExplainedWorkflowMatch, SkillBrief, SkillDiagnostic,
    SkillIndex, SkillSource, TurnBrief, TurnPrep, TurnPrepInspection, WorkflowBrief, WorkflowIndex,
    WorkflowRoots, DEFAULT_TOP_N,
};
