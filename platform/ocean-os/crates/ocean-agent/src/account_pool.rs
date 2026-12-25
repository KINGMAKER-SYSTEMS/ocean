//! Failover between one operator's own logins for the same provider.
//!
//! [`ocean_providers::provider_accounts`] lists logins in priority order. A
//! request refused before streaming with a rate limit, a spent quota or balance,
//! a model outside the login's plan, or a credential rejection moves to the next
//! login with the same model and context. The switch is safe at any round of a
//! turn because the refused request produced no output.
//!
//! A rate-limited login cools down until the provider's reset, and for a short
//! default at least. When no ready login takes the request, the pool asks the
//! resting one that is back first, and a failed request reports the refusal of
//! the login that is back first: a turn that can wait then waits for the right
//! one. A rejected credential stays out of rotation for the daemon's lifetime.
//! Replacing it makes the login eligible again. A login whose plan lacks the
//! model does not rest: the turn only stops asking it for that model.
//!
//! By default each turn starts in priority order. With `OCEAN_ACCOUNT_SPREAD=1`,
//! a turn instead reserves the next ready login in a daemon-wide per-provider
//! rotation and keeps that starting login across rounds. Each switch emits an
//! [`AgentEvent::AccountSwitched`] event and a log entry.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use ocean_protocol::error::AccountLimit;
use ocean_protocol::types::AuthMethod;
use ocean_protocol::{AssistantMessageEventStream, Context, FailureClass, Model, StreamOptions};
use ocean_providers::ProviderAccount;
use ocean_runtime::types::AgentEvent;
use sha2::{Digest, Sha256};
use tokio::sync::mpsc::WeakUnboundedSender;

/// Shortest cooldown for a burst rate limit (a limit that is not a spent plan).
/// It has already outlasted the request retry.
const BURST_COOLDOWN: Duration = Duration::from_secs(60);
/// Cooldown for a spent plan whose reset the provider did not state. Short
/// enough that a wrong guess costs one refused request, not a lost day.
const SPENT_DEFAULT_COOLDOWN: Duration = Duration::from_secs(30 * 60);
/// Upper bound on any stated reset, so a bad value cannot bench a login.
const MAX_COOLDOWN: Duration = Duration::from_secs(8 * 24 * 60 * 60);
/// Request header carrying the ChatGPT account id for Codex logins.
const CHATGPT_ACCOUNT_HEADER: &str = "chatgpt-account-id";

/// Daemon-wide memory of cooling and rejected logins. Rejections follow the
/// credential, so replacing a token under the same label restores eligibility.
#[derive(Default)]
pub(crate) struct AccountCooldowns {
    resting: Mutex<HashMap<(String, String), Rest>>,
    next_start: Mutex<HashMap<String, usize>>,
    rejected: Mutex<HashSet<(String, [u8; 32])>>,
}

/// Why and how long a login is left alone.
struct Rest {
    until: Instant,
    since_ms: i64,
    until_ms: i64,
    plan_spent: bool,
}

/// The daemon-wide account state shared by every turn.
pub(crate) fn shared_cooldowns() -> std::sync::Arc<AccountCooldowns> {
    static SHARED: std::sync::OnceLock<std::sync::Arc<AccountCooldowns>> =
        std::sync::OnceLock::new();
    SHARED.get_or_init(Default::default).clone()
}

/// Logins resting after a limit right now, daemon-wide, soonest back first.
pub fn cooling_accounts() -> Vec<CoolingAccount> {
    shared_cooldowns().cooling(Instant::now())
}

/// Whether the provider rejected this exact credential during a pooled turn.
pub fn account_is_rejected(provider: &str, account: &ProviderAccount) -> bool {
    shared_cooldowns().is_rejected(
        provider,
        Sha256::digest(account.credential.secret.expose()).into(),
    )
}

/// Non-secret view of one cooling login, for status surfaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoolingAccount {
    pub provider: String,
    pub account: String,
    pub resets_in_secs: u64,
    pub since_ms: i64,
    pub until_ms: i64,
    /// The plan is used up. Otherwise it was only asked too often.
    pub plan_spent: bool,
}

impl AccountCooldowns {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<(String, String), Rest>> {
        self.resting
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn is_rejected(&self, provider: &str, fingerprint: [u8; 32]) -> bool {
        self.rejected
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains(&(provider.to_owned(), fingerprint))
    }

    fn note_rejected(&self, provider: &str, fingerprint: [u8; 32]) {
        self.rejected
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert((provider.to_owned(), fingerprint));
    }

    fn cooling_for(&self, provider: &str, account: &str, now: Instant) -> Option<Duration> {
        self.lock()
            .get(&(provider.to_string(), account.to_string()))
            .and_then(|rest| rest.until.checked_duration_since(now))
            .filter(|left| !left.is_zero())
    }

    /// Record a refusal and return how long the login now rests. A login that
    /// rests already can be asked again; while its plan stays used up, that
    /// changes only the end of its rest and not the start.
    fn note_limited(
        &self,
        provider: &str,
        account: &str,
        limit: AccountLimit,
        now: Instant,
    ) -> Duration {
        let stated = limit.resets_in_secs.map(Duration::from_secs);
        let wait = if limit.quota_exhausted {
            stated.unwrap_or(SPENT_DEFAULT_COOLDOWN)
        } else {
            stated.unwrap_or_default().max(BURST_COOLDOWN)
        }
        .min(MAX_COOLDOWN);
        let plan_spent = limit.quota_exhausted;
        let now_ms = ocean_protocol::now_ms();
        let login = (provider.to_string(), account.to_string());
        let mut resting = self.lock();
        let since_ms = resting
            .get(&login)
            .filter(|rest| plan_spent && rest.plan_spent && rest.until > now)
            .map_or(now_ms, |rest| rest.since_ms);
        let rest = Rest {
            until: now + wait,
            since_ms,
            until_ms: now_ms + wait.as_millis() as i64,
            plan_spent,
        };
        resting.insert(login, rest);
        wait
    }

    fn clear(&self, provider: &str, account: &str) {
        self.lock()
            .remove(&(provider.to_string(), account.to_string()));
    }

    /// `options` with the first login that neither rests nor was rejected, for a
    /// request that nothing here learns from. `None` when there is no such login.
    pub(crate) fn options_for_ready(
        &self,
        provider: &str,
        accounts: Vec<ProviderAccount>,
        options: &StreamOptions,
    ) -> Option<StreamOptions> {
        let mut accounts = accounts.into_iter().map(PoolAccount::from);
        let ready = accounts.find(|account| self.is_ready(provider, account, Instant::now()))?;
        Some(ready.options(options))
    }

    fn is_ready(&self, provider: &str, account: &PoolAccount, now: Instant) -> bool {
        !self.is_rejected(provider, account.fingerprint)
            && self.cooling_for(provider, &account.label, now).is_none()
    }

    fn reserve_start(&self, provider: &str, accounts: &[PoolAccount], now: Instant) -> usize {
        let mut next_starts = self
            .next_start
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let cursor = next_starts.get(provider).copied().unwrap_or(0) % accounts.len();
        let selected = (0..accounts.len())
            .map(|offset| (cursor + offset) % accounts.len())
            .find(|&index| self.is_ready(provider, &accounts[index], now))
            .unwrap_or(0);
        next_starts.insert(provider.to_string(), (selected + 1) % accounts.len());
        selected
    }

    /// Logins still cooling at `now`, soonest back first.
    pub(crate) fn cooling(&self, now: Instant) -> Vec<CoolingAccount> {
        let mut out: Vec<CoolingAccount> = self
            .lock()
            .iter()
            .filter_map(|((provider, account), rest)| {
                let left = rest.until.checked_duration_since(now)?;
                (!left.is_zero()).then(|| CoolingAccount {
                    provider: provider.clone(),
                    account: account.clone(),
                    resets_in_secs: left.as_secs().max(1),
                    since_ms: rest.since_ms,
                    until_ms: rest.until_ms,
                    plan_spent: rest.plan_spent,
                })
            })
            .collect();
        out.sort_by_key(|row| row.resets_in_secs);
        out
    }
}

/// One login as the pool needs it. Deliberately not `Debug`: holds a secret.
struct PoolAccount {
    label: String,
    secret: String,
    fingerprint: [u8; 32],
    auth: AuthMethod,
    account_id: Option<String>,
}

impl From<ProviderAccount> for PoolAccount {
    fn from(account: ProviderAccount) -> Self {
        Self {
            label: account.label,
            secret: account.credential.secret.expose().to_owned(),
            fingerprint: Sha256::digest(account.credential.secret.expose()).into(),
            auth: AuthMethod::of(Some(&account.credential)),
            account_id: account.account_id,
        }
    }
}

impl PoolAccount {
    /// `base` with this login in it.
    fn options(&self, base: &StreamOptions) -> StreamOptions {
        let mut options = base.clone();
        options.api_key = Some(self.secret.clone());
        options.auth = self.auth;
        options.headers.remove(CHATGPT_ACCOUNT_HEADER);
        if let Some(id) = &self.account_id {
            options
                .headers
                .insert(CHATGPT_ACCOUNT_HEADER.into(), id.clone());
        }
        options
    }
}

/// Provider wrapper for one turn: every request walks the logins from the
/// turn's fixed start, skipping cooling and rejected credentials.
pub(crate) struct AccountPoolProvider {
    provider: String,
    accounts: Vec<PoolAccount>,
    cooldowns: std::sync::Arc<AccountCooldowns>,
    events: Option<WeakUnboundedSender<AgentEvent>>,
    session_id: Option<String>,
    /// Logins whose plan lacks a model, as label and model id, for this turn.
    without_model: Mutex<HashSet<(String, String)>>,
    /// Announce a skipped preferred login once per turn.
    announced_skip: AtomicBool,
    start_index: usize,
    now: fn() -> Instant,
}

impl AccountPoolProvider {
    /// `None` unless there is more than one login: a single login keeps the
    /// unwrapped route byte for byte.
    pub(crate) fn for_turn(
        provider: &str,
        accounts: Vec<ProviderAccount>,
        cooldowns: std::sync::Arc<AccountCooldowns>,
        events: Option<WeakUnboundedSender<AgentEvent>>,
        session_id: Option<String>,
    ) -> Option<Self> {
        Self::for_turn_with_spread(
            provider,
            accounts,
            cooldowns,
            events,
            session_id,
            std::env::var("OCEAN_ACCOUNT_SPREAD").as_deref() == Ok("1"),
        )
    }

    fn for_turn_with_spread(
        provider: &str,
        accounts: Vec<ProviderAccount>,
        cooldowns: std::sync::Arc<AccountCooldowns>,
        events: Option<WeakUnboundedSender<AgentEvent>>,
        session_id: Option<String>,
        spread: bool,
    ) -> Option<Self> {
        if accounts.len() < 2 {
            return None;
        }
        let accounts: Vec<PoolAccount> = accounts.into_iter().map(PoolAccount::from).collect();
        let start_index = if spread {
            cooldowns.reserve_start(provider, &accounts, Instant::now())
        } else {
            0
        };
        Some(Self {
            provider: provider.to_string(),
            accounts,
            cooldowns,
            events,
            session_id,
            without_model: Mutex::default(),
            announced_skip: AtomicBool::new(false),
            start_index,
            now: Instant::now,
        })
    }

    #[cfg(test)]
    fn with_clock(mut self, now: fn() -> Instant) -> Self {
        self.now = now;
        self
    }

    fn emit(&self, event: AgentEvent) {
        if let Some(sender) = self.events.as_ref().and_then(WeakUnboundedSender::upgrade) {
            let _ = sender.send(event);
        }
    }

    fn without_model(&self) -> std::sync::MutexGuard<'_, HashSet<(String, String)>> {
        self.without_model
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// `class` is what the refused request ran into, when one was sent.
    fn switched(
        &self,
        from: &str,
        to: &str,
        reason: &str,
        class: Option<FailureClass>,
        resets_in: Option<Duration>,
    ) {
        let resets_in_secs = resets_in.map(|d| d.as_secs().max(1));
        tracing::warn!(
            provider = %self.provider,
            from_account = from,
            to_account = to,
            reason,
            class = class.map(FailureClass::as_str),
            resets_in_secs,
            "continuing on the next provider account"
        );
        self.emit(AgentEvent::AccountSwitched {
            session_id: self.session_id.clone(),
            provider: self.provider.clone(),
            from: from.to_string(),
            to: to.to_string(),
            reason: reason.to_string(),
            resets_in_secs,
        });
    }

    async fn open(
        &self,
        model: &Model,
        context: &Context,
        options: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        #[cfg(test)]
        if let Some(stub) = test_stub::current() {
            return stub(model, options);
        }
        ocean_protocol::stream_simple(model, context, options).await
    }
}

fn limit_reason(limit: &AccountLimit) -> &'static str {
    if limit.quota_exhausted {
        "usage limit reached"
    } else {
        "rate limited"
    }
}

const REJECTED_REASON: &str = "login rejected";
const MODEL_REASON: &str = "model unavailable";

fn credential_rejected(error: &ocean_protocol::Error) -> bool {
    error.failure().class == FailureClass::LoginRejected
}

fn rejected_error() -> ocean_protocol::Error {
    ocean_protocol::Error::ProviderError {
        status: 401,
        body: REJECTED_REASON.into(),
    }
}

#[async_trait]
impl ocean_protocol::Provider for AccountPoolProvider {
    async fn stream(
        &self,
        model: &Model,
        context: &Context,
        options: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        let now = (self.now)();
        let rejected = |account: &PoolAccount| {
            self.cooldowns
                .is_rejected(&self.provider, account.fingerprint)
        };
        let lacks_model = |account: &PoolAccount| {
            self.without_model()
                .contains(&(account.label.clone(), model.id.clone()))
        };
        let resting = |account: &PoolAccount| {
            self.cooldowns
                .cooling_for(&self.provider, &account.label, now)
        };
        let mut order: Vec<&PoolAccount> = (0..self.accounts.len())
            .map(|offset| &self.accounts[(self.start_index + offset) % self.accounts.len()])
            .filter(|account| !rejected(account) && !lacks_model(account))
            .filter(|account| resting(account).is_none())
            .collect();
        let ready = order.len();
        // The resting login that is back first comes last, so that a rate limit
        // can reach cross-provider failover, or a turn that waits for this login.
        // A login whose plan lacks the model is asked only when there is no other.
        let spare = self
            .accounts
            .iter()
            .filter(|account| !rejected(account))
            .filter(|account| !order.iter().any(|ready| std::ptr::eq(*ready, *account)))
            .min_by_key(|account| (lacks_model(account), resting(account)))
            .filter(|account| ready == 0 || !lacks_model(account));
        order.extend(spare);
        if order.is_empty() {
            return Err(rejected_error());
        }

        let preferred = &self.accounts[self.start_index];
        // A login that lacks the model was announced when it refused.
        if !std::ptr::eq(order[0], preferred)
            && !lacks_model(preferred)
            && !self.announced_skip.swap(true, Ordering::Relaxed)
        {
            let (reason, resets_in) = if rejected(preferred) {
                (REJECTED_REASON, None)
            } else {
                ("still resting after its limit", resting(preferred))
            };
            self.switched(&preferred.label, &order[0].label, reason, None, resets_in);
        }

        // The refusal of the login that is back first, and how long it rests.
        let mut refusal = None;
        for (index, account) in order.iter().enumerate() {
            if rejected(account) {
                refusal.get_or_insert_with(|| (Duration::MAX, rejected_error()));
                continue;
            }
            let mut options = account.options(options);
            // It most likely refuses again, and another provider may be free.
            if ready > 0 && index == ready {
                options.send_once();
            }
            let attempt = self.open(model, context, &options).await;
            let (rest, error) = match attempt {
                Ok(stream) => {
                    self.cooldowns.clear(&self.provider, &account.label);
                    return Ok(stream);
                }
                Err(error) if credential_rejected(&error) => {
                    self.cooldowns
                        .note_rejected(&self.provider, account.fingerprint);
                    let class = FailureClass::LoginRejected;
                    if let Some(next) = order.iter().skip(index + 1).find(|next| !rejected(next)) {
                        self.switched(
                            &account.label,
                            &next.label,
                            REJECTED_REASON,
                            Some(class),
                            None,
                        );
                    } else {
                        tracing::warn!(
                            provider = %self.provider,
                            account = %account.label,
                            class = class.as_str(),
                            "provider rejected login"
                        );
                    }
                    (Duration::MAX, rejected_error())
                }
                Err(error) => {
                    let class = error.failure().class;
                    let (reason, rest, stated) = if let Some(limit) = error.account_limit() {
                        let rest = self.cooldowns.note_limited(
                            &self.provider,
                            &account.label,
                            limit,
                            (self.now)(),
                        );
                        let stated = limit
                            .resets_in_secs
                            .map(|_| rest)
                            .or(limit.quota_exhausted.then_some(rest));
                        (limit_reason(&limit), rest, stated)
                    } else if class == FailureClass::ModelUnavailable {
                        self.without_model()
                            .insert((account.label.clone(), model.id.clone()));
                        (MODEL_REASON, Duration::MAX, None)
                    } else {
                        return Err(error);
                    };
                    if let Some(next) = order.get(index + 1) {
                        self.switched(&account.label, &next.label, reason, Some(class), stated);
                    } else {
                        tracing::warn!(
                            provider = %self.provider,
                            account = %account.label,
                            reason,
                            class = class.as_str(),
                            "no other account for this provider can take the request"
                        );
                    }
                    (rest, error)
                }
            };
            if refusal.as_ref().is_none_or(|(first, _)| rest <= *first) {
                refusal = Some((rest, error));
            }
        }
        Err(refusal.expect("the order holds at least one account").1)
    }

    fn uses_http_transport(&self) -> bool {
        true
    }
}

#[cfg(test)]
pub(crate) mod test_stub {
    //! Replaces the network call in tests with a function of the request.
    use super::*;

    pub(crate) type Stub =
        fn(&Model, &StreamOptions) -> ocean_protocol::Result<AssistantMessageEventStream>;

    thread_local! {
        static STUB: std::cell::Cell<Option<Stub>> = const { std::cell::Cell::new(None) };
    }

    pub(crate) fn set(stub: Option<Stub>) {
        STUB.with(|cell| cell.set(stub));
    }

    pub(super) fn current() -> Option<Stub> {
        STUB.with(std::cell::Cell::get)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocean_protocol::Provider as _;
    use ocean_providers::{CredentialKind, CredentialSource, ResolvedCredential, SecretString};
    use std::sync::Arc;

    fn account(label: &str, token: &str) -> ProviderAccount {
        ProviderAccount {
            label: label.into(),
            credential: ResolvedCredential {
                secret: SecretString::new(token).unwrap(),
                source: CredentialSource::NotRequired,
                kind: CredentialKind::OAuthBearer,
            },
            account_id: Some(format!("acct-{label}")),
        }
    }

    fn model() -> Model {
        Model {
            base_url: "http://127.0.0.1:9".into(),
            ..Model::codex("gpt-test", 1000, 100)
        }
    }

    fn ok_stream() -> ocean_protocol::Result<AssistantMessageEventStream> {
        Ok(Box::pin(futures::stream::empty()))
    }

    fn spent() -> ocean_protocol::Error {
        ocean_protocol::Error::ProviderError {
            status: 429,
            body: r#"{"error":{"type":"usage_limit_reached","resets_in_seconds":7200}}"#.into(),
        }
    }

    thread_local! {
        static SEEN: std::cell::RefCell<Vec<(String, Option<String>)>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    fn record(options: &StreamOptions) {
        SEEN.with(|seen| {
            seen.borrow_mut().push((
                options.api_key.clone().unwrap(),
                options.headers.get(CHATGPT_ACCOUNT_HEADER).cloned(),
            ))
        });
    }

    fn take_seen() -> Vec<(String, Option<String>)> {
        SEEN.with(|seen| std::mem::take(&mut *seen.borrow_mut()))
    }

    fn main_spent(
        _: &Model,
        options: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        record(options);
        if options.api_key.as_deref() == Some("main-token") {
            Err(spent())
        } else {
            ok_stream()
        }
    }

    fn all_spent(
        _: &Model,
        options: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        record(options);
        Err(spent())
    }

    fn server_error(
        _: &Model,
        options: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        record(options);
        Err(ocean_protocol::Error::ProviderError {
            status: 503,
            body: String::new(),
        })
    }

    fn always_ok(
        _: &Model,
        options: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        record(options);
        ok_stream()
    }

    fn pool(
        cooldowns: Arc<AccountCooldowns>,
    ) -> (
        AccountPoolProvider,
        tokio::sync::mpsc::UnboundedReceiver<AgentEvent>,
        tokio::sync::mpsc::UnboundedSender<AgentEvent>,
    ) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let pool = AccountPoolProvider::for_turn(
            "openai-codex",
            vec![account("main", "main-token"), account("2", "two-token")],
            cooldowns,
            Some(tx.downgrade()),
            Some("s1".into()),
        )
        .unwrap();
        (pool, rx, tx)
    }

    fn three_account_pool(cooldowns: Arc<AccountCooldowns>, spread: bool) -> AccountPoolProvider {
        AccountPoolProvider::for_turn_with_spread(
            "openai-codex",
            vec![
                account("main", "main-token"),
                account("2", "two-token"),
                account("3", "three-token"),
            ],
            cooldowns,
            None,
            None,
            spread,
        )
        .unwrap()
    }

    fn switches(
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<AgentEvent>,
    ) -> Vec<(String, String, String, Option<u64>)> {
        let mut out = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if let AgentEvent::AccountSwitched {
                from,
                to,
                reason,
                resets_in_secs,
                ..
            } = event
            {
                out.push((from, to, reason, resets_in_secs));
            }
        }
        out
    }

    #[tokio::test]
    async fn spent_main_hands_the_same_request_to_the_backup() {
        take_seen();
        test_stub::set(Some(main_spent));
        let cooldowns = Arc::new(AccountCooldowns::default());
        let (pool, mut rx, _tx) = pool(cooldowns.clone());
        let options = StreamOptions {
            api_key: Some("main-token".into()),
            headers: [(CHATGPT_ACCOUNT_HEADER.into(), "acct-main".into())].into(),
            ..Default::default()
        };
        assert!(pool
            .stream(&model(), &Context::default(), &options)
            .await
            .is_ok());
        assert_eq!(
            take_seen(),
            [
                ("main-token".into(), Some("acct-main".into())),
                ("two-token".into(), Some("acct-2".into())),
            ]
        );
        assert_eq!(
            switches(&mut rx),
            [(
                "main".into(),
                "2".into(),
                "usage limit reached".into(),
                Some(7200)
            )]
        );

        // The next round goes straight to the backup and says why, once.
        assert!(pool
            .stream(&model(), &Context::default(), &options)
            .await
            .is_ok());
        assert!(pool
            .stream(&model(), &Context::default(), &options)
            .await
            .is_ok());
        assert_eq!(
            take_seen().iter().map(|s| s.0.as_str()).collect::<Vec<_>>(),
            ["two-token", "two-token"]
        );
        let rest = switches(&mut rx);
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0].2, "still resting after its limit");

        let cooling = cooldowns.cooling(Instant::now());
        assert_eq!(cooling.len(), 1);
        assert_eq!(cooling[0].account, "main");
        test_stub::set(None);
    }

    /// An empty balance is a limit of one login: the next one takes the
    /// request, and the refused login rests as long as a spent plan.
    #[tokio::test]
    async fn an_empty_balance_moves_to_the_next_login() {
        fn main_empty(
            _: &Model,
            options: &StreamOptions,
        ) -> ocean_protocol::Result<AssistantMessageEventStream> {
            record(options);
            if options.api_key.as_deref() == Some("main-token") {
                Err(ocean_protocol::Error::ProviderError {
                    status: 402,
                    body: "payment required".into(),
                })
            } else {
                ok_stream()
            }
        }

        take_seen();
        test_stub::set(Some(main_empty));
        let (pool, mut rx, _tx) = pool(Arc::new(AccountCooldowns::default()));
        assert!(pool
            .stream(&model(), &Context::default(), &StreamOptions::default())
            .await
            .is_ok());
        assert_eq!(take_seen().len(), 2);
        assert_eq!(
            switches(&mut rx),
            [(
                "main".into(),
                "2".into(),
                "usage limit reached".into(),
                Some(SPENT_DEFAULT_COOLDOWN.as_secs())
            )]
        );
        test_stub::set(None);
    }

    fn model_not_included() -> ocean_protocol::Error {
        ocean_protocol::Error::ProviderError {
            status: 429,
            body: r#"{"error":{"type":"usage_not_included"}}"#.into(),
        }
    }

    /// A model outside one login's plan is not a limit of that login: the next
    /// one takes the model for the rest of the turn, and the first one still
    /// serves its other models.
    #[tokio::test]
    async fn a_model_outside_the_plan_moves_to_the_next_login() {
        fn main_lacks_model(
            model: &Model,
            options: &StreamOptions,
        ) -> ocean_protocol::Result<AssistantMessageEventStream> {
            record(options);
            if options.api_key.as_deref() == Some("main-token") && model.id == "gpt-test" {
                Err(model_not_included())
            } else {
                ok_stream()
            }
        }

        take_seen();
        test_stub::set(Some(main_lacks_model));
        let cooldowns = Arc::new(AccountCooldowns::default());
        let (pool, mut rx, _tx) = pool(cooldowns.clone());
        let other = Model {
            id: "gpt-other".into(),
            ..model()
        };
        for model in [&model(), &model(), &other] {
            assert!(pool
                .stream(model, &Context::default(), &StreamOptions::default())
                .await
                .is_ok());
        }
        assert_eq!(
            take_seen().iter().map(|s| s.0.as_str()).collect::<Vec<_>>(),
            ["main-token", "two-token", "two-token", "main-token"]
        );
        assert_eq!(
            switches(&mut rx),
            [("main".into(), "2".into(), "model unavailable".into(), None)]
        );
        assert!(cooldowns.cooling(Instant::now()).is_empty());
        test_stub::set(None);
    }

    /// When no login can serve the model, the refusal reaches cross-provider
    /// failover. A login that only rests is asked again before one whose plan
    /// lacks the model.
    #[tokio::test]
    async fn a_model_no_login_can_serve_returns_the_refusal() {
        fn all_lack_model(
            _: &Model,
            options: &StreamOptions,
        ) -> ocean_protocol::Result<AssistantMessageEventStream> {
            record(options);
            Err(model_not_included())
        }

        fn backup_is_spent(
            _: &Model,
            options: &StreamOptions,
        ) -> ocean_protocol::Result<AssistantMessageEventStream> {
            record(options);
            if options.api_key.as_deref() == Some("main-token") {
                Err(model_not_included())
            } else {
                Err(spent())
            }
        }

        for (stub, asked_again) in [
            (all_lack_model as test_stub::Stub, "main-token"),
            (backup_is_spent, "two-token"),
        ] {
            take_seen();
            test_stub::set(Some(stub));
            let (pool, _rx, _tx) = pool(Arc::new(AccountCooldowns::default()));
            for expected in [vec!["main-token", "two-token"], vec![asked_again]] {
                let error = pool
                    .stream(&model(), &Context::default(), &StreamOptions::default())
                    .await
                    .err()
                    .expect("every login refuses");
                assert!(error.is_retryable_availability());
                assert_eq!(
                    take_seen().iter().map(|s| s.0.as_str()).collect::<Vec<_>>(),
                    expected
                );
            }
        }
        test_stub::set(None);
    }

    /// A turn that can wait asks again after the time in the refusal. With every
    /// login limited, both the refusal and the next request have to belong to the
    /// login that is back first.
    #[tokio::test]
    async fn a_resting_pool_speaks_for_the_login_that_is_back_first() {
        fn limited(secs: u64) -> ocean_protocol::Error {
            ocean_protocol::Error::RetryExhausted {
                attempts: 1,
                retry_after: Some(Duration::from_secs(secs)),
                source: Box::new(ocean_protocol::Error::ProviderError {
                    status: 429,
                    body: "slow down".into(),
                }),
            }
        }

        fn backup_is_back_first(
            _: &Model,
            options: &StreamOptions,
        ) -> ocean_protocol::Result<AssistantMessageEventStream> {
            record(options);
            let main = options.api_key.as_deref() == Some("main-token");
            Err(limited(if main { 14_400 } else { 100 }))
        }

        fn main_is_back_first(
            _: &Model,
            options: &StreamOptions,
        ) -> ocean_protocol::Result<AssistantMessageEventStream> {
            record(options);
            if options.api_key.as_deref() == Some("main-token") {
                Err(limited(100))
            } else {
                Err(spent())
            }
        }

        for (stub, first) in [
            (backup_is_back_first as test_stub::Stub, "two-token"),
            (main_is_back_first, "main-token"),
        ] {
            take_seen();
            test_stub::set(Some(stub));
            let (pool, _rx, _tx) = pool(Arc::new(AccountCooldowns::default()));
            for asked in [vec!["main-token", "two-token"], vec![first]] {
                let error = pool
                    .stream(&model(), &Context::default(), &StreamOptions::default())
                    .await
                    .err()
                    .expect("every login refuses");
                assert_eq!(error.failure().resets_in, Some(Duration::from_secs(100)));
                assert_eq!(
                    take_seen().iter().map(|s| s.0.as_str()).collect::<Vec<_>>(),
                    asked
                );
            }
        }
        test_stub::set(None);
    }

    /// A login that already rests when the last ready one refuses can be back much
    /// sooner than that one.
    #[tokio::test]
    async fn a_resting_login_is_asked_after_the_ready_ones() {
        thread_local! {
            static ATTEMPTS: std::cell::RefCell<Vec<Option<u32>>> = const { std::cell::RefCell::new(Vec::new()) };
        }

        fn backup_is_spent(
            _: &Model,
            options: &StreamOptions,
        ) -> ocean_protocol::Result<AssistantMessageEventStream> {
            record(options);
            let attempts = options.retry_config.as_ref().map(|c| c.max_attempts);
            ATTEMPTS.with(|seen| seen.borrow_mut().push(attempts));
            if options.api_key.as_deref() == Some("main-token") {
                ok_stream()
            } else {
                Err(spent())
            }
        }

        fn both_refuse(
            _: &Model,
            options: &StreamOptions,
        ) -> ocean_protocol::Result<AssistantMessageEventStream> {
            record(options);
            if options.api_key.as_deref() == Some("main-token") {
                Err(ocean_protocol::Error::ProviderError {
                    status: 429,
                    body: "slow down".into(),
                })
            } else {
                Err(spent())
            }
        }

        let main_rests = || {
            let cooldowns = Arc::new(AccountCooldowns::default());
            let burst = AccountLimit {
                quota_exhausted: false,
                resets_in_secs: None,
            };
            cooldowns.note_limited("openai-codex", "main", burst, Instant::now());
            cooldowns
        };
        let asked = || {
            let seen = take_seen();
            seen.into_iter().map(|(token, _)| token).collect::<Vec<_>>()
        };

        take_seen();
        test_stub::set(Some(backup_is_spent));
        let (pool, mut rx, _tx) = pool(main_rests());
        assert!(pool
            .stream(&model(), &Context::default(), &StreamOptions::default())
            .await
            .is_ok());
        assert_eq!(asked(), ["two-token", "main-token"]);
        assert_eq!(ATTEMPTS.take(), [None, Some(1)]);
        assert_eq!(
            switches(&mut rx).last().unwrap(),
            &(
                "2".into(),
                "main".into(),
                "usage limit reached".into(),
                Some(7200)
            )
        );

        test_stub::set(Some(both_refuse));
        let (pool, _rx, _tx) = self::pool(main_rests());
        let error = pool
            .stream(&model(), &Context::default(), &StreamOptions::default())
            .await
            .err()
            .expect("both logins refuse");
        assert_eq!(asked(), ["two-token", "main-token"]);
        assert_eq!(error.failure().class, FailureClass::RateLimited);

        // Asking a login without the model cannot help while another is ready.
        let (pool, _rx, _tx) = self::pool(Arc::new(AccountCooldowns::default()));
        pool.without_model()
            .insert(("main".into(), "gpt-test".into()));
        let error = pool
            .stream(&model(), &Context::default(), &StreamOptions::default())
            .await
            .err()
            .expect("the backup is spent");
        assert_eq!(asked(), ["two-token"]);
        assert_eq!(error.failure().class, FailureClass::QuotaSpent);
        test_stub::set(None);
    }

    fn later() -> Instant {
        Instant::now() + Duration::from_secs(7201)
    }

    #[tokio::test]
    async fn main_takes_work_back_after_its_reset() {
        take_seen();
        let cooldowns = Arc::new(AccountCooldowns::default());
        test_stub::set(Some(main_spent));
        let (pool, _rx, _tx) = pool(cooldowns.clone());
        assert!(pool
            .stream(&model(), &Context::default(), &StreamOptions::default())
            .await
            .is_ok());
        take_seen();

        test_stub::set(Some(always_ok));
        let (pool, mut rx, _tx) = self::pool(cooldowns.clone());
        let pool = pool.with_clock(later);
        assert!(pool
            .stream(&model(), &Context::default(), &StreamOptions::default())
            .await
            .is_ok());
        assert_eq!(take_seen()[0].0, "main-token");
        assert!(switches(&mut rx).is_empty());
        test_stub::set(None);
    }

    #[tokio::test]
    async fn every_login_spent_returns_the_refusal_for_cross_provider_failover() {
        take_seen();
        test_stub::set(Some(all_spent));
        let cooldowns = Arc::new(AccountCooldowns::default());
        let (pool, _rx, _tx) = pool(cooldowns.clone());
        let error = match pool
            .stream(&model(), &Context::default(), &StreamOptions::default())
            .await
        {
            Err(error) => error,
            Ok(_) => panic!("every login was refused"),
        };
        assert!(error.account_limit().is_some());
        assert!(error.is_retryable_availability());
        assert_eq!(take_seen().len(), 2);

        // While both rest, a request still tries main once instead of nothing.
        let _ = pool
            .stream(&model(), &Context::default(), &StreamOptions::default())
            .await;
        assert_eq!(
            take_seen().iter().map(|s| s.0.as_str()).collect::<Vec<_>>(),
            ["main-token"]
        );
        test_stub::set(None);
    }

    #[tokio::test]
    async fn rejected_credentials_are_skipped_until_replaced() {
        fn invalidated(
            _: &Model,
            options: &StreamOptions,
        ) -> ocean_protocol::Result<AssistantMessageEventStream> {
            record(options);
            Err(ocean_protocol::Error::ProviderError {
                status: 403,
                body: "OAuth token has been invalidated".into(),
            })
        }

        take_seen();
        test_stub::set(Some(invalidated));
        let cooldowns = Arc::new(AccountCooldowns::default());
        let (provider, _, _) = pool(cooldowns.clone());
        let model = model();
        let context = Context::default();
        let options = StreamOptions::default();
        assert!(provider.stream(&model, &context, &options).await.is_err());
        assert_eq!(take_seen().len(), 2);
        assert!(provider.stream(&model, &context, &options).await.is_err());
        assert!(take_seen().is_empty());

        let replacement = AccountPoolProvider::for_turn_with_spread(
            "openai-codex",
            vec![account("main", "new-token"), account("2", "two-token")],
            cooldowns,
            None,
            None,
            true,
        )
        .unwrap();
        test_stub::set(Some(always_ok));
        assert!(replacement.stream(&model, &context, &options).await.is_ok());
        assert_eq!(
            take_seen(),
            [("new-token".into(), Some("acct-main".into()))]
        );
        test_stub::set(None);
    }

    #[tokio::test]
    async fn a_non_limit_error_never_switches_accounts() {
        take_seen();
        test_stub::set(Some(server_error));
        let (pool, mut rx, _tx) = pool(Arc::new(AccountCooldowns::default()));
        assert!(pool
            .stream(&model(), &Context::default(), &StreamOptions::default())
            .await
            .is_err());
        assert_eq!(take_seen().len(), 1);
        assert!(switches(&mut rx).is_empty());
        test_stub::set(None);
    }

    #[tokio::test]
    async fn spread_rotates_turn_starts_and_keeps_each_start_across_rounds() {
        take_seen();
        test_stub::set(Some(always_ok));
        let cooldowns = Arc::new(AccountCooldowns::default());

        for expected in ["main-token", "two-token", "three-token", "main-token"] {
            let pool = three_account_pool(cooldowns.clone(), true);
            for _ in 0..2 {
                let _ = pool
                    .stream(&model(), &Context::default(), &StreamOptions::default())
                    .await
                    .unwrap();
            }
            assert_eq!(
                take_seen()
                    .iter()
                    .map(|seen| seen.0.as_str())
                    .collect::<Vec<_>>(),
                [expected, expected]
            );
        }
        test_stub::set(None);
    }

    #[tokio::test]
    async fn spread_skips_a_resting_login() {
        take_seen();
        test_stub::set(Some(always_ok));
        let cooldowns = Arc::new(AccountCooldowns::default());
        cooldowns.note_limited(
            "openai-codex",
            "2",
            AccountLimit {
                quota_exhausted: true,
                resets_in_secs: Some(60),
            },
            Instant::now(),
        );

        for expected in ["main-token", "three-token", "main-token"] {
            let _ = three_account_pool(cooldowns.clone(), true)
                .stream(&model(), &Context::default(), &StreamOptions::default())
                .await
                .unwrap();
            assert_eq!(take_seen()[0].0, expected);
        }
        test_stub::set(None);
    }

    #[tokio::test]
    async fn spread_off_always_starts_with_main() {
        take_seen();
        test_stub::set(Some(always_ok));
        let cooldowns = Arc::new(AccountCooldowns::default());
        for _ in 0..4 {
            let _ = three_account_pool(cooldowns.clone(), false)
                .stream(&model(), &Context::default(), &StreamOptions::default())
                .await
                .unwrap();
        }
        assert_eq!(
            take_seen()
                .iter()
                .map(|seen| seen.0.as_str())
                .collect::<Vec<_>>(),
            ["main-token"; 4]
        );
        test_stub::set(None);
    }

    #[tokio::test]
    async fn spread_refusal_moves_on_and_cools_the_refused_login() {
        take_seen();
        test_stub::set(Some(main_spent));
        let cooldowns = Arc::new(AccountCooldowns::default());
        let _ = three_account_pool(cooldowns.clone(), true)
            .stream(&model(), &Context::default(), &StreamOptions::default())
            .await
            .unwrap();
        assert_eq!(
            take_seen()
                .iter()
                .map(|seen| seen.0.as_str())
                .collect::<Vec<_>>(),
            ["main-token", "two-token"]
        );
        assert!(cooldowns
            .cooling_for("openai-codex", "main", Instant::now())
            .is_some());
        test_stub::set(None);
    }

    #[test]
    fn cooling_lists_active_logins_by_reset_and_expires_them() {
        let cooldowns = AccountCooldowns::default();
        let now = Instant::now();
        for (account, resets_in_secs) in [("later", 3), ("sooner", 1)] {
            cooldowns.note_limited(
                "test-provider",
                account,
                AccountLimit {
                    quota_exhausted: true,
                    resets_in_secs: Some(resets_in_secs),
                },
                now,
            );
        }

        let cooling = cooldowns.cooling(now);
        assert_eq!(
            cooling
                .iter()
                .map(|row| (row.account.as_str(), row.resets_in_secs))
                .collect::<Vec<_>>(),
            [("sooner", 1), ("later", 3)]
        );
        assert_eq!(
            cooldowns.cooling(now + Duration::from_millis(2_500))[0].resets_in_secs,
            1
        );
        assert!(cooldowns.cooling(now + Duration::from_secs(3)).is_empty());
    }

    /// A burst limit reaches the pool after the request retry gave up on it, so
    /// a short stated wait does not cut the rest short.
    #[test]
    fn a_burst_limit_rests_for_a_minute_at_least() {
        let cooldowns = AccountCooldowns::default();
        for (stated, rest) in [(None, 60), (Some(5), 60), (Some(14_400), 14_400)] {
            let limit = AccountLimit {
                quota_exhausted: false,
                resets_in_secs: stated,
            };
            let rested = cooldowns.note_limited("test-provider", "main", limit, Instant::now());
            assert_eq!(rested, Duration::from_secs(rest), "{stated:?}");
        }
    }

    /// What a person has seen is known by the start of the rest.
    #[test]
    fn a_used_up_plan_keeps_its_start_when_it_is_asked_again() {
        let cooldowns = AccountCooldowns::default();
        let start = Instant::now();
        let refused = |quota_exhausted, after| {
            // The next start is another millisecond.
            std::thread::sleep(Duration::from_millis(5));
            let limit = AccountLimit {
                quota_exhausted,
                resets_in_secs: Some(60),
            };
            let now = start + Duration::from_secs(after);
            cooldowns.note_limited("test-provider", "main", limit, now);
            cooldowns.cooling(now).remove(0)
        };
        let first = refused(true, 0);
        let again = refused(true, 30);
        assert_eq!(again.since_ms, first.since_ms);
        assert!(again.until_ms > first.until_ms);
        assert_eq!(again.resets_in_secs, 60);

        let back_and_used_up_again = refused(true, 120);
        assert!(back_and_used_up_again.since_ms > first.since_ms);
        let asked_too_often = refused(false, 121);
        let used_up = refused(true, 122);
        assert!(used_up.since_ms > asked_too_often.since_ms);
    }

    #[test]
    fn a_request_of_its_own_gets_the_first_ready_login() {
        let cooldowns = AccountCooldowns::default();
        let logins = || vec![account("main", "main-token"), account("2", "two-token")];
        let ready = || {
            let base = StreamOptions::default();
            let options = cooldowns.options_for_ready("test-provider", logins(), &base)?;
            Some((
                options.api_key?,
                options.headers[CHATGPT_ACCOUNT_HEADER].clone(),
            ))
        };
        let login = |token: &str, id: &str| Some((token.to_owned(), id.to_owned()));
        assert_eq!(ready(), login("main-token", "acct-main"));
        let limit = AccountLimit {
            quota_exhausted: false,
            resets_in_secs: None,
        };
        cooldowns.note_limited("test-provider", "main", limit, Instant::now());
        assert_eq!(ready(), login("two-token", "acct-2"));
        cooldowns.note_rejected("test-provider", Sha256::digest("two-token").into());
        assert_eq!(ready(), None);
    }

    #[test]
    fn cooling_accounts_reads_daemon_wide_cooldowns() {
        let provider = format!(
            "test-cooling-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        );
        shared_cooldowns().note_limited(
            &provider,
            "shared-login",
            AccountLimit {
                quota_exhausted: false,
                resets_in_secs: Some(60),
            },
            Instant::now(),
        );

        let matching = cooling_accounts()
            .into_iter()
            .filter(|row| row.provider == provider)
            .collect::<Vec<_>>();
        assert_eq!(matching.len(), 1);
        assert_eq!(matching[0].account, "shared-login");
        assert!(!matching[0].plan_spent, "it was only asked too often");
        assert_eq!(matching[0].until_ms - matching[0].since_ms, 60_000);
    }

    #[test]
    fn one_login_keeps_the_plain_route() {
        assert!(AccountPoolProvider::for_turn(
            "openai-codex",
            vec![account("main", "main-token")],
            Arc::new(AccountCooldowns::default()),
            None,
            None,
        )
        .is_none());
    }
}
