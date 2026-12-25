use ocean_protocol::ThinkingLevel;

/// Where an admitted turn comes from and what it runs with. It is kept in the
/// [`ocean_core::DurableSessionTurn`], whose fields say what each one is, so that a
/// turn that goes on with this one runs in the same way.
#[derive(Debug, Clone, Default)]
pub struct TurnProvenance {
    pub origin: Option<String>,
    pub agent: Option<String>,
    pub agent_strict: bool,
    pub exact_model: Option<String>,
    pub model: Option<String>,
    pub thinking_level: Option<ThinkingLevel>,
    pub device: Option<String>,
}
