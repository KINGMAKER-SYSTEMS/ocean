//! What one request to a model leaves behind: who asked, how long it took, what it
//! used and cost. Numbers and names only, never the text of a request or a key.

use serde::{Deserialize, Serialize};

/// One request to a model, which can have been sent several times.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelRequest {
    /// When it began, in Unix milliseconds.
    pub at_ms: i64,
    pub asker: Asker,
    pub login: Login,
    /// The wire it took, such as `anthropic-messages`.
    pub api: String,
    pub model: String,
    /// `None` when nobody said what it used, as after a cancelled reply. That is
    /// not zero.
    pub tokens: Option<Tokens>,
    /// Until the first text, thought or tool call.
    pub first_token_ms: Option<u64>,
    pub total_ms: u64,
    /// How often it was sent. Zero when it failed before that.
    pub tries: u32,
    /// `None` when no price is known, which does not mean free.
    pub cost: Option<Cost>,
    /// `None` for a complete reply.
    pub failure: Option<RequestFailure>,
    /// The provider's own name for it.
    pub request_id: Option<String>,
    /// What the answer said about the limits of the login, if it said anything.
    pub limits: Option<LimitReading>,
}

/// The limit headers of one answer: their names and their numbers.
#[derive(Debug, Clone, PartialEq)]
pub struct LimitReading {
    /// When the answer came, in Unix milliseconds.
    pub at_ms: i64,
    /// A reset is a Unix time in seconds, however the provider writes it.
    pub numbers: Vec<(String, f64)>,
}

/// Who sends a request, and what for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asker {
    pub purpose: Purpose,
    pub session: Option<String>,
    pub turn: Option<String>,
    /// The model round of the turn, from 1.
    pub round: Option<u32>,
    pub client: Option<String>,
    /// A person waits for the answer, and the daemon has proof of it: `client` alone
    /// is only what the sender calls itself. It is not saved.
    pub for_person: bool,
}

impl Asker {
    pub fn new(purpose: Purpose) -> Self {
        Self {
            purpose,
            session: None,
            turn: None,
            round: None,
            client: None,
            for_person: false,
        }
    }

    /// `client_type` without what comes after a slash, which names one room.
    pub fn sent_by(self, client_type: Option<&str>) -> Self {
        let name = client_type.and_then(|name| name.trim().split('/').next());
        Self {
            client: name.filter(|name| !name.is_empty()).map(str::to_owned),
            ..self
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// A round of a turn.
    Turn,
    /// The title of a chat.
    Title,
    /// The summary of a chat or a room.
    Summary,
    Advisor,
    /// A worker of a Longhouse council.
    Council,
    /// A request that another Ocean sends through this one's login.
    Relay,
}

impl Purpose {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Turn => "turn",
            Self::Title => "title",
            Self::Summary => "summary",
            Self::Advisor => "advisor",
            Self::Council => "council",
            Self::Relay => "relay",
        }
    }
}

/// The login that a request goes out with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Login {
    /// Ocean's name of the route, such as `claude-code`.
    pub provider: String,
    /// The hash by which `provider-health.json` knows the login. `None` when it
    /// needs none, or when it belongs to a program.
    pub key: Option<String>,
    pub label: Option<String>,
    pub pays: Option<Pays>,
}

/// What pays for a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pays {
    /// A subscription. Its cost is what the same work costs at list price.
    Plan,
    /// An account that is billed by token.
    Key,
    /// Nobody: the model runs on the operator's own machines.
    Local,
}

impl Pays {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Key => "key",
            Self::Local => "local",
        }
    }
}

/// The tokens of a request. No token is in two of the first four counts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tokens {
    /// Prompt tokens that no cache had a part in.
    pub fresh: u64,
    /// Prompt tokens read from the cache.
    pub cached: u64,
    /// Prompt tokens written to the cache.
    pub written: u64,
    pub output: u64,
    /// The part of `output` that was thinking.
    pub reasoning: u64,
}

impl Tokens {
    pub fn prompt(&self) -> u64 {
        self.fresh + self.cached + self.written
    }
}

/// What a request costs at list price.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cost {
    /// In billionths of a US dollar, so that sums stay exact.
    pub nano_usd: i64,
    /// The day on which Ocean's price was read, as `2026-12-25`.
    pub price_read_on: String,
}

/// Why a request got no complete reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestFailure {
    /// A fixed word, never the provider's text.
    pub class: &'static str,
    pub status: Option<u16>,
    /// The provider's own code, such as `usage_limit_reached`.
    pub code: Option<String>,
    /// When the limit lifts, in Unix milliseconds, if the provider said so.
    pub resets_at_ms: Option<i64>,
}
