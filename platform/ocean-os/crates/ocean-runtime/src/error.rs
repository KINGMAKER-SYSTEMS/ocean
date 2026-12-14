use thiserror::Error;

#[derive(Debug, Error)]
pub enum AgentError {
    #[error("provider error: {0}")]
    Provider(#[from] ocean_protocol::Error),

    #[error("tool '{tool}' failed: {message}")]
    Tool { tool: String, message: String },

    #[error("agent cancelled")]
    Cancelled,

    #[error("agent reached max turns ({0})")]
    MaxTurns(u32),

    #[error("provider round exceeded its {secs}s total ceiling")]
    Timeout { secs: u32 },

    #[error("delegated native CLI turn exceeded its {secs}s ceiling; raise [provider_round_timeout_secs] or OCEAN_PROVIDER_ROUND_TIMEOUT_SECS (OCEAN_TURN_TIMEOUT_SECS alias)")]
    NativeTimeout { secs: u32 },

    #[error("provider round idle stall after {secs}s without data")]
    IdleTimeout { secs: u64 },

    #[error("{0}")]
    Other(String),
}

impl AgentError {
    /// The HTTP status behind a provider failure, when there is one.
    pub fn http_status(&self) -> Option<u16> {
        match self {
            Self::Provider(error) => error.http_status(),
            _ => None,
        }
    }
}

pub type Result<T> = std::result::Result<T, AgentError>;
