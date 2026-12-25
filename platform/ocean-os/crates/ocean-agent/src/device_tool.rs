//! The device action tool of an ordinary chat.
//!
//! `device_action` is a reserved name: [`crate::apply_admitted_room_tools`] takes
//! it from every ordinary source. The daemon alone gives it back, to a room turn
//! with [`crate::AdmittedRoomTurnTools`] and to a chat of the owner with this
//! handle, which is added only after that step.

use ocean_runtime::SharedTool;

use crate::{capability_authorizes_tool, PromptControl, PromptMemory, DEVICE_ACTION_TOOL};

/// The one tool that may carry the reserved name into a chat.
#[derive(Clone)]
pub struct DeviceToolHandle(SharedTool);

impl DeviceToolHandle {
    /// `None` for a tool of any other name.
    pub fn new(tool: SharedTool) -> Option<Self> {
        (tool.name() == DEVICE_ACTION_TOOL).then_some(Self(tool))
    }
}

impl PromptControl {
    /// Offer the owner's machines to this turn. A room turn never gets them this
    /// way, and an agent with a list of its own only if the list names the tool.
    pub fn with_device_tool(mut self, tool: Option<DeviceToolHandle>) -> Self {
        self.device_tool = tool;
        self
    }

    /// The device tool, if nothing about this turn rules it out.
    pub(crate) fn admitted_device_tool(&self) -> Option<SharedTool> {
        let listed = self
            .tool_allowlist
            .as_ref()
            .is_none_or(|names| names.iter().any(|name| name == DEVICE_ACTION_TOOL));
        let authorized = self
            .authorized_capabilities
            .as_ref()
            .is_none_or(|limit| capability_authorizes_tool(limit, DEVICE_ACTION_TOOL));
        let chat = matches!(self.memory, PromptMemory::Operator) && self.room_turn_tools.is_none();
        let admitted = chat && listed && authorized && !self.tools_disabled;
        let handle = self.device_tool.as_ref().filter(|_| admitted)?;
        Some(handle.0.clone())
    }
}
