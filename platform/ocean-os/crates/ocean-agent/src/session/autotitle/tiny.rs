//! The `[roles] tiny` model that a title is tried on first.
use crate::AgentRuntime;

impl AgentRuntime {
    /// The model `[roles] tiny` names, as config load resolved it (role
    /// references and a `:level` suffix are gone), or `None` when it is absent or blank.
    pub(super) fn tiny_title_model(&self) -> Option<String> {
        let model = self.settings().config.role_model("tiny")?.trim();
        (!model.is_empty()).then(|| model.to_owned())
    }
}
