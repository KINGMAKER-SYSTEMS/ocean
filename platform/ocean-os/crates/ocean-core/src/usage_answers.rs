//! What `GET /v1/usage` and `GET /v1/limits` answer. `None` is not known, which is
//! never the same as zero.

use serde::{Deserialize, Serialize};

use crate::usage::Tokens;

/// What the requests are sorted by.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UsageBy {
    #[default]
    Model,
    Login,
    Client,
    Session,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageReport {
    pub by: UsageBy,
    /// Where the sums really begin, in Unix milliseconds. That is before the time
    /// asked for when only the sums of whole days are left, and after it when the
    /// rows of that time are gone.
    pub since_ms: i64,
    pub total: UsageSums,
    /// The most expensive ones first.
    pub groups: Vec<UsageGroup>,
    /// How many groups are only in `total`, because there are too many.
    pub left_out: usize,
}

/// The names that the report is sorted by, and what their requests add up to.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageGroup {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<String>,
    /// `plan`, `key` or `local`, as in [`crate::usage::Pays`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pays: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(flatten)]
    pub sums: UsageSums,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageSums {
    pub requests: u64,
    pub failed: u64,
    /// Of those requests whose use is known.
    pub tokens: Option<Tokens>,
    /// How many requests are missing in `tokens`.
    pub unknown_tokens: u64,
    /// Billionths of a US dollar at list price, of those requests whose price is
    /// known. A plan does not bill it.
    pub nano_usd: Option<i64>,
    /// How many requests are missing in `nano_usd`.
    pub unknown_cost: u64,
    pub total_ms: u64,
}

impl std::ops::AddAssign<&Self> for UsageSums {
    fn add_assign(&mut self, other: &Self) {
        self.requests += other.requests;
        self.failed += other.failed;
        self.unknown_tokens += other.unknown_tokens;
        self.unknown_cost += other.unknown_cost;
        self.total_ms += other.total_ms;
        if let Some(tokens) = other.tokens {
            let sum = self.tokens.get_or_insert_default();
            sum.fresh += tokens.fresh;
            sum.cached += tokens.cached;
            sum.written += tokens.written;
            sum.output += tokens.output;
            sum.reasoning += tokens.reasoning;
        }
        if let Some(cost) = other.nano_usd {
            *self.nano_usd.get_or_insert_default() += cost;
        }
    }
}

/// What is known of one login's limits.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LoginLimits {
    pub provider: String,
    /// Ocean's label, as in `GET /v1/usage?by=login`. `None` for the login of a
    /// program such as Grok's.
    pub login: Option<String>,
    /// Those that are still open. Empty only with a problem.
    pub windows: Vec<LimitWindow>,
    /// Why there is no reading.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// A limit that starts anew at its reset.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LimitWindow {
    /// Such as `5h`, `7d` or `requests`.
    pub name: String,
    /// It can pass 100 a little.
    pub used_percent: f64,
    pub resets_at_ms: Option<i64>,
    /// How long the window is, when that is known.
    pub seconds: Option<u64>,
    /// When the provider said so.
    pub read_at_ms: i64,
}
