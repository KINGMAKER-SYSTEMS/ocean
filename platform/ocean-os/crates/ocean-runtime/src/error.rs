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

    /// The provider round ran past its total ceiling
    /// ([`crate::AgentConfig::turn_timeout_secs`]) while still producing data.
    #[error("agent turn exceeded {secs}s timeout (provider round total ceiling)")]
    Timeout { secs: u32 },

    /// The provider sent nothing for [`crate::AgentConfig::round_idle_timeout_secs`]
    /// seconds: the stream stalled.
    #[error("provider stream stalled: no data for {secs}s")]
    Stalled { secs: u32 },

    /// The provider stream ended or broke before the reply finished (connection
    /// reset, undecodable body, end of stream without a terminal event).
    #[error("provider stream dropped mid-reply: {detail}")]
    StreamDropped { detail: String },

    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, AgentError>;
