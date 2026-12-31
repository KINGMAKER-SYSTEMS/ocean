//! Failover between one operator's own logins for the same provider.
//!
//! [`ocean_providers::provider_accounts`] lists logins in priority order. A
//! request refused before streaming with a rate limit, a spent quota or balance,
//! a model outside the login's plan, or a credential rejection moves to the next
//! login with the same model and context. The switch is safe at any round of a
//! turn because the refused request produced no output.
//!
//! Which login rests, for how long and why is the health table's to say
//! ([`ocean_providers::HealthStore`]). It learns from every request on its own, so
//! the pool only reads it. When no ready login takes the request, the pool asks
//! the resting one that is back first, and a failed request reports the refusal
//! of the login that is back first: a turn that can wait then waits for the right
//! one. A login that the provider rejected is not asked while it rests.
//!
//! A plan's login has a token that ends, so it goes through here even when it is
//! the only one: before each request a token that ends soon is renewed, and one that
//! the provider refuses is renewed once and the request sent again.
//!
//! By default each turn starts in priority order. With `OCEAN_ACCOUNT_SPREAD=1`,
//! a turn instead reserves the next ready login in a daemon-wide per-provider
//! rotation and keeps that starting login across rounds. Each switch emits an
//! [`AgentEvent::AccountSwitched`] event and a log entry.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use ocean_protocol::types::AuthMethod;
use ocean_protocol::{AssistantMessageEventStream, Context, FailureClass, Model, StreamOptions};
use ocean_providers::{
    CredentialKind, CredentialSource, HealthStore, LoginKey, ProviderAccount, ProviderEnv,
    ProviderId, Refusal, UnreadyReason,
};
use ocean_runtime::types::AgentEvent;
use tokio::sync::mpsc::WeakUnboundedSender;

use crate::oauth_refresh;

/// Request header carrying the ChatGPT account id for Codex logins.
const CHATGPT_ACCOUNT_HEADER: &str = "chatgpt-account-id";

/// Per provider, the login that starts the next turn with `OCEAN_ACCOUNT_SPREAD`.
type Rotation = Mutex<BTreeMap<&'static str, usize>>;
static ROTATION: Rotation = Mutex::new(BTreeMap::new());

/// One login as the pool needs it. Deliberately not `Debug`: holds a secret.
struct PoolAccount {
    label: String,
    secret: String,
    login: LoginKey,
    auth: AuthMethod,
    account_id: Option<String>,
    /// Whether the token ends and Ocean can renew it.
    renewable: bool,
}

impl PoolAccount {
    fn new(provider: &ProviderId, account: ProviderAccount) -> Arc<Self> {
        let credential = &account.credential;
        let from_a_file = matches!(
            credential.source,
            CredentialSource::OceanAuthFile { .. } | CredentialSource::ClaudeCodeCliAuthFile { .. }
        );
        Arc::new(Self {
            login: LoginKey::new(provider, &credential.secret),
            secret: credential.secret.expose().to_owned(),
            auth: AuthMethod::of(Some(credential)),
            renewable: from_a_file && credential.kind == CredentialKind::OAuthBearer,
            label: account.label,
            account_id: account.account_id,
        })
    }
}

/// Provider wrapper for one turn: every request walks the logins from the
/// turn's fixed start, skipping the resting ones.
pub(crate) struct AccountPoolProvider {
    env: ProviderEnv,
    provider: ProviderId,
    /// The logins of the turn stay the same. A renewal replaces the token of one.
    accounts: Mutex<Vec<Arc<PoolAccount>>>,
    health: HealthStore,
    events: Option<WeakUnboundedSender<AgentEvent>>,
    session_id: Option<String>,
    /// Announce a skipped preferred login once per turn.
    announced_skip: AtomicBool,
    start_index: usize,
    now: fn() -> i64,
}

fn unix_secs() -> i64 {
    ocean_protocol::now_ms() / 1_000
}

impl AccountPoolProvider {
    /// The logins for one turn, or `None` as from [`Self::new`].
    pub(crate) fn for_turn(
        env: ProviderEnv,
        provider: &ProviderId,
        model: &str,
        accounts: Vec<ProviderAccount>,
        health: HealthStore,
        events: Option<WeakUnboundedSender<AgentEvent>>,
        session_id: Option<String>,
    ) -> Option<Self> {
        let mut pool = Self::new(env, provider, accounts, health)?;
        (pool.events, pool.session_id) = (events, session_id);
        if std::env::var("OCEAN_ACCOUNT_SPREAD").as_deref() == Ok("1") {
            return Some(pool.start_at_next(&ROTATION, model));
        }
        Some(pool)
    }

    /// The logins in priority order. `None` for a single login that has nothing to
    /// renew, such as an API key: it keeps the unwrapped route.
    pub(crate) fn new(
        env: ProviderEnv,
        provider: &ProviderId,
        accounts: Vec<ProviderAccount>,
        health: HealthStore,
    ) -> Option<Self> {
        if accounts.is_empty() || (accounts.len() < 2 && !oauth_refresh::renews(provider)) {
            return None;
        }
        let accounts = accounts.into_iter();
        let accounts = accounts.map(|account| PoolAccount::new(provider, account));
        Some(Self {
            env,
            provider: provider.clone(),
            accounts: Mutex::new(accounts.collect()),
            health,
            events: None,
            session_id: None,
            announced_skip: AtomicBool::new(false),
            start_index: 0,
            now: unix_secs,
        })
    }

    /// Start this turn at the next login that can answer with `model`.
    fn start_at_next(mut self, rotation: &Rotation, model: &str) -> Self {
        let health = self.health.at((self.now)());
        let accounts = self.accounts();
        let mut starts = rotation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let next = starts.entry(self.provider.as_str()).or_default();
        let count = accounts.len();
        self.start_index = (0..count)
            .map(|offset| (*next + offset) % count)
            .find(|&index| health.resting(&accounts[index].login, model).is_none())
            .unwrap_or(0);
        *next = (self.start_index + 1) % count;
        self
    }

    /// Keeps only the first login that can answer with `model`, for a request that
    /// must not move on to another one. `None` when all of them rest.
    pub(crate) fn first_ready(mut self, model: &str) -> Option<Self> {
        let health = self.health.at((self.now)());
        let mut accounts = self.accounts();
        accounts.retain(|account| health.resting(&account.login, model).is_none());
        accounts.truncate(1);
        self.start_index = 0;
        let ready = !accounts.is_empty();
        self.accounts = Mutex::new(accounts);
        ready.then_some(self)
    }

    /// The logins of the turn with the tokens they have now.
    fn accounts(&self) -> Vec<Arc<PoolAccount>> {
        let accounts = self.accounts.lock();
        accounts.unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn account(&self, label: &str) -> Option<Arc<PoolAccount>> {
        let mut accounts = self.accounts().into_iter();
        accounts.find(|account| account.label == label)
    }

    /// Take over the tokens that the login files hold now.
    async fn reload(&self) {
        let (env, provider) = (self.env.clone(), self.provider.clone());
        let listed = tokio::task::spawn_blocking(move || {
            let accounts = ocean_providers::provider_accounts(&env, &provider);
            let accounts = accounts.into_iter();
            let accounts = accounts.map(|account| PoolAccount::new(&provider, account));
            accounts.collect::<Vec<_>>()
        });
        let listed = listed.await.unwrap_or_default();
        let accounts = self.accounts.lock();
        for account in accounts.unwrap_or_else(PoisonError::into_inner).iter_mut() {
            if let Some(now) = listed.iter().find(|it| it.label == account.label) {
                *account = now.clone();
            }
        }
    }

    #[cfg(test)]
    fn with_clock(mut self, now: fn() -> i64) -> Self {
        self.now = now;
        self
    }

    fn emit(&self, event: AgentEvent) {
        if let Some(sender) = self.events.as_ref().and_then(WeakUnboundedSender::upgrade) {
            let _ = sender.send(event);
        }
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
            provider = self.provider.as_str(),
            from_account = from,
            to_account = to,
            reason,
            class = class.map(FailureClass::as_str),
            resets_in_secs,
            "continuing on the next provider account"
        );
        self.emit(AgentEvent::AccountSwitched {
            session_id: self.session_id.clone(),
            provider: self.provider.as_str().to_owned(),
            from: from.to_string(),
            to: to.to_string(),
            reason: reason.to_string(),
            resets_in_secs,
        });
    }

    fn options_for(&self, base: &StreamOptions, account: &PoolAccount) -> StreamOptions {
        let mut options = base.clone();
        options.api_key = Some(account.secret.clone());
        options.auth = account.auth;
        if let Some(meter) = &mut options.meter {
            meter.login.key = Some(account.login.as_str().to_owned());
            meter.login.label = Some(account.label.clone());
        }
        options.headers.remove(CHATGPT_ACCOUNT_HEADER);
        if let Some(id) = &account.account_id {
            options
                .headers
                .insert(CHATGPT_ACCOUNT_HEADER.into(), id.clone());
        }
        options
    }

    async fn open(
        &self,
        model: &Model,
        context: &Context,
        options: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        #[cfg(test)]
        if let Some(stub) = test_stub::current() {
            let reply = stub(model, options);
            return ocean_protocol::observe(model, options, reply).await;
        }
        ocean_protocol::stream_simple(model, context, options).await
    }

    /// Send the request with `account`. When the provider refuses its token, renew
    /// that and send the request once more.
    async fn ask(
        &self,
        account: &PoolAccount,
        model: &Model,
        context: &Context,
        options: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        let refused = match self.open(model, context, options).await {
            Err(error) if error.failure().class == FailureClass::LoginRejected => error,
            reply => return reply,
        };
        oauth_refresh::renew_refused(&self.env, &self.provider, &account.secret).await;
        self.reload().await;
        match self.account(&account.label) {
            Some(now) if now.secret != account.secret => {
                let options = self.options_for(options, &now);
                self.open(model, context, &options).await
            }
            _ => Err(refused),
        }
    }
}

const REJECTED_REASON: &str = "login rejected";
const MODEL_REASON: &str = "model unavailable";

/// What to tell when a refusal like this one moves the request to the next
/// login. `None` for a failure that has nothing to do with the login.
fn switch_reason(class: FailureClass) -> Option<&'static str> {
    match class {
        FailureClass::RateLimited => Some("rate limited"),
        FailureClass::QuotaSpent | FailureClass::NoBalance => Some("usage limit reached"),
        FailureClass::LoginRejected => Some(REJECTED_REASON),
        FailureClass::ModelUnavailable => Some(MODEL_REASON),
        _ => None,
    }
}

fn rejected_error() -> ocean_protocol::Error {
    ocean_protocol::Error::ProviderError {
        status: 401,
        body: REJECTED_REASON.into(),
    }
}

fn lacks_model(refusal: &Refusal) -> bool {
    refusal.reason == UnreadyReason::NoSubscription
}

#[async_trait]
impl ocean_protocol::Provider for AccountPoolProvider {
    async fn stream(
        &self,
        model: &Model,
        context: &Context,
        options: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        if self.accounts().iter().any(|account| account.renewable) {
            oauth_refresh::ensure_login_fresh(&self.env, &self.provider).await;
            self.reload().await;
        }
        let accounts = self.accounts();
        if let [only] = &accounts[..] {
            let options = self.options_for(options, only);
            return self.ask(only, model, context, &options).await;
        }
        let health = self.health.at((self.now)());
        let resting = |account: &PoolAccount| health.resting(&account.login, &model.id);
        let mut order: Vec<&PoolAccount> = (0..accounts.len())
            .map(|offset| &*accounts[(self.start_index + offset) % accounts.len()])
            .filter(|account| resting(account).is_none())
            .collect();
        let ready = order.len();
        // The resting login that is back first comes last, so that a rate limit
        // can reach cross-provider failover, or a turn that waits for this login.
        // A login whose plan lacks the model is asked only when there is no other.
        let spare = accounts
            .iter()
            .filter_map(|account| Some((&**account, resting(account)?)))
            .filter(|(_, refusal)| refusal.reason != UnreadyReason::Unauthenticated)
            .min_by_key(|(_, refusal)| (lacks_model(refusal), refusal.ready_again_at))
            .filter(|(_, refusal)| ready == 0 || !lacks_model(refusal));
        order.extend(spare.map(|(account, _)| account));
        if order.is_empty() {
            return Err(rejected_error());
        }

        let preferred = &*accounts[self.start_index];
        if let Some(refusal) = resting(preferred).filter(|_| !std::ptr::eq(order[0], preferred)) {
            if !self.announced_skip.swap(true, Ordering::Relaxed) {
                let (reason, resets_in) = match refusal.reason {
                    UnreadyReason::Unauthenticated => (REJECTED_REASON, None),
                    UnreadyReason::NoSubscription => (MODEL_REASON, None),
                    _ => ("still resting after its limit", Some(health.left(refusal))),
                };
                self.switched(&preferred.label, &order[0].label, reason, None, resets_in);
            }
        }

        // The refusal of the login that is back first, and how long it rests.
        let mut first: Option<(Duration, ocean_protocol::Error)> = None;
        for (index, account) in order.iter().enumerate() {
            let mut options = self.options_for(options, account);
            // It most likely refuses again, and another provider may be free.
            if ready > 0 && index == ready {
                options.send_once();
                options.skips_line = true;
            }
            let error = match self.ask(account, model, context, &options).await {
                Ok(stream) => return Ok(stream),
                Err(error) => error,
            };
            let failure = error.failure();
            let Some(reason) = switch_reason(failure.class) else {
                return Err(error);
            };
            let (rest, error) = match failure.class {
                FailureClass::LoginRejected => (None, rejected_error()),
                FailureClass::ModelUnavailable => {
                    self.announced_skip.store(true, Ordering::Relaxed);
                    (None, error)
                }
                _ => {
                    let health = self.health.at((self.now)());
                    let now = self.account(&account.label);
                    let refusal = now
                        .as_ref()
                        .and_then(|now| health.resting(&now.login, &model.id));
                    let rest = refusal.map(|refusal| health.left(refusal));
                    (rest.or(failure.resets_in), error)
                }
            };
            if let Some(next) = order.get(index + 1) {
                let class = Some(failure.class);
                self.switched(&account.label, &next.label, reason, class, rest);
            } else {
                tracing::warn!(
                    provider = self.provider.as_str(),
                    account = %account.label,
                    reason,
                    class = failure.class.as_str(),
                    "no other account for this provider can take the request"
                );
            }
            let rest = rest.unwrap_or(Duration::MAX);
            if first.as_ref().is_none_or(|(soonest, _)| rest <= *soonest) {
                first = Some((rest, error));
            }
        }
        Err(first.expect("the order holds at least one account").1)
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
    use ocean_providers::{
        CredentialKind, CredentialSource, RefusalObservation, ResolvedCredential, SecretString,
    };

    /// One health file, taught by the requests as in a daemon.
    struct Memory(tempfile::TempDir);

    impl Memory {
        fn new() -> Self {
            Self(tempfile::tempdir().unwrap())
        }

        fn health(&self) -> HealthStore {
            HealthStore::in_config_dir(self.0.path())
        }

        fn options(&self) -> StreamOptions {
            StreamOptions {
                readiness_provider: Some("openai-codex".into()),
                readiness_observer: Some(crate::readiness_observer(
                    self.0.path(),
                    ProviderId::OpenAiCodex,
                    true,
                )),
                ..Default::default()
            }
        }

        fn limit(&self, token: &str, resets_in: i64) {
            let now = unix_secs();
            let seen = RefusalObservation {
                reason: UnreadyReason::QuotaExhausted,
                ready_again_at: Some(now + resets_in),
            };
            self.health()
                .refused(&login(token), None, seen, now)
                .unwrap();
        }

        /// Why each of the two logins of [`pool`] rests.
        fn resting(&self) -> [Option<UnreadyReason>; 2] {
            let table = self.health().table();
            ["main-token", "two-token"].map(|token| {
                let refusal = table.resting(&login(token), "gpt-test");
                refusal.map(|refusal| refusal.reason)
            })
        }
    }

    fn login(token: &str) -> LoginKey {
        LoginKey::new(&ProviderId::OpenAiCodex, &SecretString::new(token).unwrap())
    }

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

    /// The limit of a minute, as it is after the request retry.
    fn limited(stated: Option<u64>) -> ocean_protocol::Error {
        ocean_protocol::Error::RetryExhausted {
            attempts: 1,
            retry_after: stated.map(Duration::from_secs),
            source: Box::new(ocean_protocol::Error::ProviderError {
                status: 429,
                body: "slow down".into(),
            }),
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
        memory: &Memory,
    ) -> (
        AccountPoolProvider,
        tokio::sync::mpsc::UnboundedReceiver<AgentEvent>,
        tokio::sync::mpsc::UnboundedSender<AgentEvent>,
    ) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let pool = AccountPoolProvider::for_turn(
            ProviderEnv::default(),
            &ProviderId::OpenAiCodex,
            "gpt-test",
            vec![account("main", "main-token"), account("2", "two-token")],
            memory.health(),
            Some(tx.downgrade()),
            Some("s1".into()),
        )
        .unwrap();
        (pool, rx, tx)
    }

    fn three_account_pool(memory: &Memory) -> AccountPoolProvider {
        AccountPoolProvider::for_turn(
            ProviderEnv::default(),
            &ProviderId::OpenAiCodex,
            "gpt-test",
            vec![
                account("main", "main-token"),
                account("2", "two-token"),
                account("3", "three-token"),
            ],
            memory.health(),
            None,
            None,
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
        let memory = Memory::new();
        let (pool, mut rx, _tx) = pool(&memory);
        let options = StreamOptions {
            api_key: Some("main-token".into()),
            headers: [(CHATGPT_ACCOUNT_HEADER.into(), "acct-main".into())].into(),
            ..memory.options()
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
        let [(from, to, reason, Some(rest))] = &switches(&mut rx)[..] else {
            panic!("one switch with a reset");
        };
        assert_eq!(
            (&**from, &**to, &**reason),
            ("main", "2", "usage limit reached")
        );
        assert!((7_190..=7_200).contains(rest));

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

        assert_eq!(
            memory.resting(),
            [Some(UnreadyReason::QuotaExhausted), None]
        );
        test_stub::set(None);
    }

    /// An empty balance is a limit of one login: the next one takes the
    /// request, and the refused login rests for a minute first.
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
        let memory = Memory::new();
        let (pool, mut rx, _tx) = pool(&memory);
        assert!(pool
            .stream(&model(), &Context::default(), &memory.options())
            .await
            .is_ok());
        assert_eq!(take_seen().len(), 2);
        assert!(matches!(
            &switches(&mut rx)[..],
            [(from, to, _, Some(55..=60))] if from == "main" && to == "2"
        ));
        test_stub::set(None);
    }

    /// How Anthropic refuses a key: always a 400 `invalid_request_error`.
    fn anthropic_400(message: &str) -> ocean_protocol::Error {
        let error = serde_json::json!({"type": "invalid_request_error", "message": message});
        ocean_protocol::Error::ProviderError {
            status: 400,
            body: serde_json::json!({"type": "error", "error": error}).to_string(),
        }
    }

    fn no_credit() -> ocean_protocol::Error {
        anthropic_400("Your credit balance is too low to access the Anthropic API. Please go to Plans & Billing to upgrade or purchase credits.")
    }

    /// Two API keys of two Anthropic organizations, as in one auth file.
    fn anthropic_keys(memory: &Memory) -> (AccountPoolProvider, StreamOptions) {
        let key = |label: &str, token: &str| {
            let mut key = account(label, token);
            key.credential.kind = CredentialKind::ApiKey;
            key.account_id = None;
            key
        };
        let pool = AccountPoolProvider::for_turn(
            ProviderEnv::default(),
            &ProviderId::Anthropic,
            "gpt-test",
            vec![key("main", "main-token"), key("2", "two-token")],
            memory.health(),
            None,
            None,
        );
        let options = StreamOptions {
            readiness_provider: Some("anthropic".into()),
            readiness_observer: Some(crate::readiness_observer(
                memory.0.path(),
                ProviderId::Anthropic,
                true,
            )),
            ..Default::default()
        };
        (pool.unwrap(), options)
    }

    fn asked() -> Vec<String> {
        take_seen().into_iter().map(|(token, _)| token).collect()
    }

    /// The second organization serves the same request, later turns go straight
    /// to it, and the first one is asked again after its rest, so credit bought
    /// in the meantime counts without anyone doing anything.
    #[tokio::test]
    async fn an_anthropic_key_without_credit_hands_the_request_to_the_other_key() {
        fn main_empty(
            _: &Model,
            options: &StreamOptions,
        ) -> ocean_protocol::Result<AssistantMessageEventStream> {
            record(options);
            match options.api_key.as_deref() {
                Some("main-token") => Err(no_credit()),
                _ => ok_stream(),
            }
        }

        fn main_past_its_limit(
            _: &Model,
            options: &StreamOptions,
        ) -> ocean_protocol::Result<AssistantMessageEventStream> {
            record(options);
            match options.api_key.as_deref() {
                Some("main-token") => Err(anthropic_400("You have reached your specified API usage limits. You will regain access on 2027-01-01 at 00:00 UTC.")),
                _ => ok_stream(),
            }
        }

        for (stub, reason) in [
            (main_empty as test_stub::Stub, UnreadyReason::NoBalance),
            (main_past_its_limit, UnreadyReason::QuotaExhausted),
        ] {
            take_seen();
            test_stub::set(Some(stub));
            let memory = Memory::new();
            let context = Context::default();
            let (pool, options) = anthropic_keys(&memory);
            assert!(pool.stream(&model(), &context, &options).await.is_ok());
            assert_eq!(asked(), ["main-token", "two-token"]);

            let main = LoginKey::new(
                &ProviderId::Anthropic,
                &SecretString::new("main-token").unwrap(),
            );
            let table = memory.health().table();
            // The whole key rests, not only this model.
            let refusal = table.login_refusal(&main).expect("the empty key rests");
            assert_eq!(refusal.reason, reason);
            assert!((55..=60).contains(&table.left(refusal).as_secs()));

            let (pool, options) = anthropic_keys(&memory);
            assert!(pool.stream(&model(), &context, &options).await.is_ok());
            assert_eq!(asked(), ["two-token"]);

            test_stub::set(Some(always_ok));
            let (pool, options) = anthropic_keys(&memory);
            let pool = pool.with_clock(|| unix_secs() + 61);
            assert!(pool.stream(&model(), &context, &options).await.is_ok());
            assert_eq!(asked(), ["main-token"]);
        }
        test_stub::set(None);
    }

    #[tokio::test]
    async fn two_anthropic_keys_without_credit_say_so() {
        fn both_empty(
            _: &Model,
            options: &StreamOptions,
        ) -> ocean_protocol::Result<AssistantMessageEventStream> {
            record(options);
            Err(no_credit())
        }

        take_seen();
        test_stub::set(Some(both_empty));
        let memory = Memory::new();
        let (pool, options) = anthropic_keys(&memory);
        let error = pool
            .stream(&model(), &Context::default(), &options)
            .await
            .err()
            .expect("both keys are empty");
        assert_eq!(asked(), ["main-token", "two-token"]);
        assert_eq!(error.failure().class, FailureClass::NoBalance);
        assert!(error.to_string().contains("credit balance is too low"));
        test_stub::set(None);
    }

    #[tokio::test]
    async fn an_anthropic_bad_request_stays_with_its_key() {
        fn malformed(
            _: &Model,
            options: &StreamOptions,
        ) -> ocean_protocol::Result<AssistantMessageEventStream> {
            record(options);
            Err(anthropic_400(
                "messages.0.content: Your credit balance is too low to access the Anthropic API",
            ))
        }

        take_seen();
        test_stub::set(Some(malformed));
        let memory = Memory::new();
        let (pool, options) = anthropic_keys(&memory);
        let error = pool
            .stream(&model(), &Context::default(), &options)
            .await
            .err()
            .expect("the request is malformed");
        assert_eq!(asked(), ["main-token"]);
        assert_eq!(error.failure().class, FailureClass::BadRequest);
        assert!(!memory.health().table().any_rests());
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
        let memory = Memory::new();
        let (pool, mut rx, _tx) = pool(&memory);
        let other = Model {
            id: "gpt-other".into(),
            ..model()
        };
        for model in [&model(), &model(), &other] {
            assert!(pool
                .stream(model, &Context::default(), &memory.options())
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
        // Only the model rests, not the login.
        let table = memory.health().table();
        assert!(table.login_refusal(&login("main-token")).is_none());
        assert_eq!(
            memory.resting(),
            [Some(UnreadyReason::NoSubscription), None]
        );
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
            let memory = Memory::new();
            let (pool, _rx, _tx) = pool(&memory);
            for expected in [vec!["main-token", "two-token"], vec![asked_again]] {
                let error = pool
                    .stream(&model(), &Context::default(), &memory.options())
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
        fn backup_is_back_first(
            _: &Model,
            options: &StreamOptions,
        ) -> ocean_protocol::Result<AssistantMessageEventStream> {
            record(options);
            let main = options.api_key.as_deref() == Some("main-token");
            Err(limited(Some(if main { 14_400 } else { 100 })))
        }

        fn main_is_back_first(
            _: &Model,
            options: &StreamOptions,
        ) -> ocean_protocol::Result<AssistantMessageEventStream> {
            record(options);
            if options.api_key.as_deref() == Some("main-token") {
                Err(limited(Some(100)))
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
            let memory = Memory::new();
            let (pool, _rx, _tx) = pool(&memory);
            for asked in [vec!["main-token", "two-token"], vec![first]] {
                let error = pool
                    .stream(&model(), &Context::default(), &memory.options())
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
            static ASKED: std::cell::RefCell<Vec<(Option<u32>, bool)>> = const { std::cell::RefCell::new(Vec::new()) };
        }

        fn backup_is_spent(
            _: &Model,
            options: &StreamOptions,
        ) -> ocean_protocol::Result<AssistantMessageEventStream> {
            record(options);
            let attempts = options.retry_config.as_ref().map(|c| c.max_attempts);
            ASKED.with(|seen| seen.borrow_mut().push((attempts, options.skips_line)));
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
                Err(limited(None))
            } else {
                Err(spent())
            }
        }

        let main_rests = || {
            let memory = Memory::new();
            memory.limit("main-token", 60);
            memory
        };
        let asked = || {
            let seen = take_seen();
            seen.into_iter().map(|(token, _)| token).collect::<Vec<_>>()
        };

        take_seen();
        test_stub::set(Some(backup_is_spent));
        let memory = main_rests();
        let (pool, mut rx, _tx) = pool(&memory);
        assert!(pool
            .stream(&model(), &Context::default(), &memory.options())
            .await
            .is_ok());
        assert_eq!(asked(), ["two-token", "main-token"]);
        assert_eq!(ASKED.take(), [(None, false), (Some(1), true)]);
        assert!(matches!(
            switches(&mut rx).last().unwrap(),
            (from, to, _, Some(7_190..=7_200)) if from == "2" && to == "main"
        ));

        test_stub::set(Some(both_refuse));
        let memory = main_rests();
        let (pool, _rx, _tx) = self::pool(&memory);
        let error = pool
            .stream(&model(), &Context::default(), &memory.options())
            .await
            .err()
            .expect("both logins refuse");
        assert_eq!(asked(), ["two-token", "main-token"]);
        assert_eq!(error.failure().class, FailureClass::RateLimited);

        // Asking a login without the model cannot help while another is ready.
        let memory = Memory::new();
        let no_model = RefusalObservation {
            reason: UnreadyReason::NoSubscription,
            ready_again_at: None,
        };
        memory
            .health()
            .refused(
                &login("main-token"),
                Some("gpt-test"),
                no_model,
                unix_secs(),
            )
            .unwrap();
        let (pool, _rx, _tx) = self::pool(&memory);
        let error = pool
            .stream(&model(), &Context::default(), &memory.options())
            .await
            .err()
            .expect("the backup is spent");
        assert_eq!(asked(), ["two-token"]);
        assert_eq!(error.failure().class, FailureClass::QuotaSpent);
        test_stub::set(None);
    }

    fn later() -> i64 {
        unix_secs() + 7_201
    }

    #[tokio::test]
    async fn main_takes_work_back_after_its_reset() {
        take_seen();
        let memory = Memory::new();
        test_stub::set(Some(main_spent));
        let (pool, _rx, _tx) = pool(&memory);
        assert!(pool
            .stream(&model(), &Context::default(), &memory.options())
            .await
            .is_ok());
        take_seen();

        test_stub::set(Some(always_ok));
        let (pool, mut rx, _tx) = self::pool(&memory);
        let pool = pool.with_clock(later);
        assert!(pool
            .stream(&model(), &Context::default(), &memory.options())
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
        let memory = Memory::new();
        let (pool, _rx, _tx) = pool(&memory);
        let error = match pool
            .stream(&model(), &Context::default(), &memory.options())
            .await
        {
            Err(error) => error,
            Ok(_) => panic!("every login was refused"),
        };
        assert_eq!(error.failure().class, FailureClass::QuotaSpent);
        assert!(error.is_retryable_availability());
        assert_eq!(take_seen().len(), 2);

        // While both rest, a request still tries main once instead of nothing.
        let _ = pool
            .stream(&model(), &Context::default(), &memory.options())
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
        let memory = Memory::new();
        let (provider, _, _) = pool(&memory);
        let model = model();
        let context = Context::default();
        let options = memory.options();
        assert!(provider.stream(&model, &context, &options).await.is_err());
        assert_eq!(take_seen().len(), 2);
        assert!(provider.stream(&model, &context, &options).await.is_err());
        assert!(take_seen().is_empty());

        let replacement = AccountPoolProvider::for_turn(
            ProviderEnv::default(),
            &ProviderId::OpenAiCodex,
            "gpt-test",
            vec![account("main", "new-token"), account("2", "two-token")],
            memory.health(),
            None,
            None,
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
        let memory = Memory::new();
        let (pool, mut rx, _tx) = pool(&memory);
        assert!(pool
            .stream(&model(), &Context::default(), &memory.options())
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
        let memory = Memory::new();

        let rotation = Rotation::default();
        for expected in ["main-token", "two-token", "three-token", "main-token"] {
            let pool = three_account_pool(&memory).start_at_next(&rotation, "gpt-test");
            for _ in 0..2 {
                let _ = pool
                    .stream(&model(), &Context::default(), &memory.options())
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
        let memory = Memory::new();
        memory.limit("two-token", 60);
        let rotation = Rotation::default();

        for expected in ["main-token", "three-token", "main-token"] {
            let _ = three_account_pool(&memory)
                .start_at_next(&rotation, "gpt-test")
                .stream(&model(), &Context::default(), &memory.options())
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
        let memory = Memory::new();
        for _ in 0..4 {
            let _ = three_account_pool(&memory)
                .stream(&model(), &Context::default(), &memory.options())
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
        let memory = Memory::new();
        let _ = three_account_pool(&memory)
            .start_at_next(&Rotation::default(), "gpt-test")
            .stream(&model(), &Context::default(), &memory.options())
            .await
            .unwrap();
        assert_eq!(
            take_seen()
                .iter()
                .map(|seen| seen.0.as_str())
                .collect::<Vec<_>>(),
            ["main-token", "two-token"]
        );
        assert_eq!(
            memory.resting(),
            [Some(UnreadyReason::QuotaExhausted), None]
        );
        test_stub::set(None);
    }

    /// A plan that comes back in days is one more reason to restart the daemon
    /// in between, for an update.
    #[tokio::test]
    async fn a_new_daemon_still_knows_which_login_is_spent() {
        take_seen();
        test_stub::set(Some(always_ok));
        let memory = Memory::new();
        memory.limit("main-token", 6 * 24 * 60 * 60);
        let (pool, _rx, _tx) = pool(&memory);
        assert!(pool
            .stream(&model(), &Context::default(), &memory.options())
            .await
            .is_ok());
        assert_eq!(take_seen()[0].0, "two-token");
        test_stub::set(None);
    }

    #[test]
    fn a_request_of_its_own_gets_the_first_ready_login() {
        let memory = Memory::new();
        let ready = || {
            let (pool, _rx, _tx) = pool(&memory);
            let ready = pool.first_ready("gpt-test")?;
            let accounts = ready.accounts();
            assert_eq!(accounts.len(), 1);
            Some(accounts[0].secret.clone())
        };
        assert_eq!(ready().as_deref(), Some("main-token"));
        memory.limit("main-token", 9_000);
        assert_eq!(ready().as_deref(), Some("two-token"));
        memory.limit("two-token", 9_000);
        assert_eq!(ready(), None);
    }

    #[test]
    fn one_api_key_keeps_the_plain_route() {
        let wraps = |provider| {
            AccountPoolProvider::for_turn(
                ProviderEnv::default(),
                &provider,
                "gpt-test",
                vec![account("main", "main-token")],
                Memory::new().health(),
                None,
                None,
            )
            .is_some()
        };
        assert!(!wraps(ProviderId::Glm));
        assert!(wraps(ProviderId::OpenAiCodex), "its token can be renewed");
    }
}
