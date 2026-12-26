//! One memory of which login can answer with which model now.
//!
//! Real requests teach it, nothing asks. A refusal rests the login, or only one
//! of its models, until the reset that the provider stated. Without one the rest
//! starts at a minute and doubles while the refusals go on. A success ends it.
//!
//! The file knows a login only by a hash: of its account when the token names it,
//! as a Codex token does, and otherwise of its credential. So a new credential
//! starts clean, and [`HealthStore::renewed`] carries a rest over to the token that
//! replaces an expired one.

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    auth_file::lock_auth_file, codex_claim, mesh_wire_model, provider_accounts, resolve_credential,
    resolve_model_selection, CredentialKind, ModelRoute, ModelSelection, ProviderConfig,
    ProviderEnv, ProviderId, ReadyModel, SecretString,
};

const FILE_NAME: &str = "provider-health.json";
/// The file's shape. One of another version is replaced.
const VERSION: u32 = 1;
/// The first rest without a stated reset, in seconds. A rate limit that outlived
/// the request retry rests at least this long.
const FIRST_REST: i64 = 60;
/// The longest rest without a stated reset. Short enough that a wrong guess
/// costs one refused request, not a lost day.
const LONGEST_UNSTATED_REST: i64 = 30 * 60;
/// Upper bound on a stated reset, one day more than a weekly plan needs. Also how
/// long a login or model that nothing uses is remembered.
const LONGEST_REST: i64 = 8 * 24 * 60 * 60;
/// How exact the time of the last success is, so that a busy login does not
/// write the file for every reply.
const SUCCESS_STEP: i64 = 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnreadyReason {
    NoCredential,
    Unauthenticated,
    NoBalance,
    NoSubscription,
    QuotaExhausted,
    /// A rate limit that survived the whole retry loop; cools briefly.
    RateLimited,
    CliUnavailable,
    LoginHubUnavailable,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnreadyDetails {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unready_reason: Option<UnreadyReason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready_again_at: Option<i64>,
}

impl From<UnreadyReason> for UnreadyDetails {
    fn from(reason: UnreadyReason) -> Self {
        Self {
            unready_reason: Some(reason),
            ready_again_at: None,
        }
    }
}

impl From<&Refusal> for UnreadyDetails {
    fn from(refusal: &Refusal) -> Self {
        Self {
            unready_reason: Some(refusal.reason),
            ready_again_at: Some(refusal.ready_again_at),
        }
    }
}

/// What a provider said when it refused a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RefusalObservation {
    pub reason: UnreadyReason,
    /// The reset that the provider stated, in Unix seconds.
    pub ready_again_at: Option<i64>,
}

/// The last word of a provider on a login or on one of its models.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusal {
    pub reason: UnreadyReason,
    /// When the rest began for this reason, in Unix seconds.
    pub since: i64,
    /// End of the rest in Unix seconds.
    pub ready_again_at: i64,
    /// Refusals in a row. One that arrives during the rest is not another one:
    /// that request was already under way, or it asked too early.
    pub failures: u32,
}

impl Refusal {
    fn after(last: Option<Self>, seen: RefusalObservation, now: i64) -> Self {
        let resting = last.filter(|last| now < last.ready_again_at);
        let failures = match (resting, last) {
            (Some(resting), _) => resting.failures,
            (None, last) => last.map_or(0, |last| last.failures).saturating_add(1),
        };
        let until = match seen.ready_again_at {
            Some(at) if seen.reason == UnreadyReason::RateLimited => at.max(now + FIRST_REST),
            Some(at) => at,
            None => {
                let doubled = FIRST_REST << (failures - 1).min(10);
                now + doubled.min(LONGEST_UNSTATED_REST)
            }
        };
        let next = Self {
            reason: seen.reason,
            since: resting
                .filter(|resting| resting.reason == seen.reason)
                .map_or(now, |resting| resting.since),
            ready_again_at: until.min(now + LONGEST_REST),
            failures,
        };
        match resting {
            // Only a stated reset of the same limit shortens a rest. A short rate
            // limit must not end the wait for a weekly one.
            Some(resting)
                if resting.ready_again_at > next.ready_again_at
                    && (seen.ready_again_at.is_none() || resting.reason != seen.reason) =>
            {
                resting
            }
            _ => next,
        }
    }
}

/// One login of one provider.
#[derive(Clone, PartialEq, Eq)]
pub struct LoginKey {
    /// What limits and successes belong to. The same as `token` when the token does
    /// not say whose it is.
    account: String,
    /// What a rejection belongs to: the next token of the account may be fine.
    token: String,
}

impl LoginKey {
    pub fn new(provider: &ProviderId, credential: &SecretString) -> Self {
        let token = credential.expose();
        let key = |known_by: &str| format!("{}:{}", provider.as_str(), fingerprint(known_by));
        let claim = |name| codex_claim(token, name);
        let account = claim("chatgpt_account_id").zip(claim("chatgpt_user_id"));
        Self {
            account: account.map_or_else(|| key(token), |(id, user)| key(&format!("{id}/{user}"))),
            token: key(token),
        }
    }

    /// The login that a native CLI keeps to itself. Ocean knows it only by its provider.
    pub fn of_native_cli(provider: &ProviderId) -> Self {
        let key = format!("{}:own-login", provider.as_str());
        Self {
            account: key.clone(),
            token: key,
        }
    }

    /// The name of the account in the file: a hash, or that a CLI has its own.
    pub fn as_str(&self) -> &str {
        &self.account
    }
}

fn fingerprint(secret: &str) -> String {
    format!("{:x}", Sha256::digest(secret.as_bytes()))
}

#[derive(Default, Deserialize, Serialize)]
struct LoginHealth {
    /// A refusal of the login as a whole.
    refusal: Option<Refusal>,
    models: BTreeMap<String, ModelHealth>,
}

#[derive(Default, Deserialize, Serialize)]
struct ModelHealth {
    /// A refusal of this model only.
    refusal: Option<Refusal>,
    /// The last answer to a turn, in Unix seconds, exact to [`SUCCESS_STEP`].
    last_success: Option<i64>,
}

impl LoginHealth {
    fn refusals(&self) -> impl Iterator<Item = &Refusal> {
        let models = self
            .models
            .values()
            .filter_map(|model| model.refusal.as_ref());
        self.refusal.iter().chain(models)
    }
}

type Logins = BTreeMap<String, LoginHealth>;

#[derive(Deserialize, Serialize)]
struct HealthFile {
    version: u32,
    logins: Logins,
}

/// What an unreadable or foreign file knew is lost. The next requests teach it
/// again, while a file that nobody can replace would end the memory for good.
fn parse(bytes: &[u8]) -> Logins {
    serde_json::from_slice::<HealthFile>(bytes)
        .ok()
        .filter(|file| file.version == VERSION)
        .map(|file| file.logins)
        .unwrap_or_default()
}

/// The file. It is the only memory: every process and every turn reads it anew.
#[derive(Clone)]
pub struct HealthStore {
    path: PathBuf,
}

impl HealthStore {
    pub fn in_config_dir(config_dir: &Path) -> Self {
        Self {
            path: config_dir.join(FILE_NAME),
        }
    }

    pub fn for_env(env: &ProviderEnv) -> Self {
        let dir = crate::config_dir_from(
            env.get("OCEAN_CONFIG_DIR").map(std::ffi::OsStr::new),
            env.get("XDG_CONFIG_HOME").map(std::ffi::OsStr::new),
            env.get("HOME").map(std::ffi::OsStr::new),
            env.get("USERPROFILE").map(std::ffi::OsStr::new),
        );
        Self::in_config_dir(&dir.unwrap_or_else(|| PathBuf::from(".ocean-rs")))
    }

    /// A provider refused `model`, or the whole login when `model` is absent.
    /// Returns what now holds for it.
    pub fn refused(
        &self,
        login: &LoginKey,
        model: Option<&str>,
        seen: RefusalObservation,
        now: i64,
    ) -> anyhow::Result<Refusal> {
        self.update(now, |logins| {
            let key = if seen.reason == UnreadyReason::Unauthenticated {
                &login.token
            } else {
                accept_token(logins, login);
                &login.account
            };
            let health = logins.entry(key.clone()).or_default();
            let slot = match model {
                Some(model) => &mut health.models.entry(model.to_owned()).or_default().refusal,
                None => &mut health.refusal,
            };
            *slot.insert(Refusal::after(*slot, seen, now))
        })
    }

    /// `model` answered a turn on this login, so neither of them rests.
    pub fn succeeded(&self, login: &LoginKey, model: &str, now: i64) -> anyhow::Result<()> {
        if self.at(now).knows_success(login, model) {
            return Ok(());
        }
        self.update(now, |logins| {
            accept_token(logins, login);
            let health = logins.entry(login.account.clone()).or_default();
            health.refusal = None;
            health.models.insert(
                model.to_owned(),
                ModelHealth {
                    refusal: None,
                    last_success: Some(now),
                },
            );
        })
    }

    /// `model` answered a title, a summary or another helper on this login. It ends
    /// a rest like any answer, but it does not say that a turn can run there.
    pub fn helper_succeeded(&self, login: &LoginKey, model: &str, now: i64) -> anyhow::Result<()> {
        if self.at(now).refusals(login, model).next().is_none() {
            return Ok(());
        }
        self.update(now, |logins| {
            accept_token(logins, login);
            let Some(health) = logins.get_mut(&login.account) else {
                return;
            };
            health.refusal = None;
            if let Some(of_model) = health.models.get_mut(model) {
                of_model.refusal = None;
            }
        })
    }

    /// The token of a login was renewed. Its limits stay, a rejection of the old
    /// token does not.
    pub fn renewed(&self, old: &str, new: &str, now: i64) -> anyhow::Result<()> {
        let suffix = format!(":{}", fingerprint(old));
        if !self.at(now).logins.keys().any(|key| key.ends_with(&suffix)) {
            return Ok(());
        }
        self.update(now, |logins| {
            let providers: Vec<String> = logins
                .keys()
                .filter_map(|key| Some(key.strip_suffix(&suffix)?.to_owned()))
                .collect();
            for provider in providers {
                let mut health = logins
                    .remove(&format!("{provider}{suffix}"))
                    .unwrap_or_default();
                health.refusal = health
                    .refusal
                    .filter(|refusal| refusal.reason != UnreadyReason::Unauthenticated);
                logins.insert(format!("{provider}:{}", fingerprint(new)), health);
            }
        })
    }

    /// Take over what `provider-refusals.json` of an earlier Ocean still holds,
    /// and delete it.
    pub fn adopt_refusals(&self, now: i64) -> anyhow::Result<()> {
        #[derive(Deserialize)]
        struct Old {
            provider_wide: Option<OldRefusal>,
            models: BTreeMap<String, OldRefusal>,
        }
        #[derive(Deserialize)]
        struct OldRefusal {
            reason: UnreadyReason,
            ready_again_at: i64,
        }

        let path = self.path.with_file_name("provider-refusals.json");
        let old = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<BTreeMap<String, Old>>(&bytes),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        if let Ok(old) = old {
            let adopt = |slot: &mut Option<Refusal>, old: OldRefusal| {
                if old.ready_again_at > now {
                    slot.get_or_insert(Refusal {
                        reason: old.reason,
                        since: now,
                        ready_again_at: old.ready_again_at,
                        failures: 1,
                    });
                }
            };
            self.update(now, |logins| {
                for (key, old) in old {
                    let health = logins.entry(key).or_default();
                    if let Some(refusal) = old.provider_wide {
                        adopt(&mut health.refusal, refusal);
                    }
                    for (model, refusal) in old.models {
                        adopt(
                            &mut health.models.entry(model).or_default().refusal,
                            refusal,
                        );
                    }
                }
            })?;
        }
        Ok(fs::remove_file(&path)?)
    }

    /// Change the newest state of the file and replace it whole.
    fn update<T>(&self, now: i64, change: impl FnOnce(&mut Logins) -> T) -> anyhow::Result<T> {
        let guard = lock_auth_file(&self.path)?;
        let mut logins = match guard.read() {
            Ok(bytes) => parse(&bytes),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Logins::default(),
            Err(error) => return Err(error.into()),
        };
        let changed = change(&mut logins);
        forget_unused(&mut logins, now);
        guard.publish(&serde_json::to_vec(&HealthFile {
            version: VERSION,
            logins,
        })?)?;
        Ok(changed)
    }

    /// What the file says at this moment, for one decision or one response.
    pub fn table(&self) -> HealthTable {
        self.at(crate::unix_epoch_secs())
    }

    /// [`Self::table`] at another time, in Unix seconds.
    pub fn at(&self, now: i64) -> HealthTable {
        let logins = fs::read(&self.path).map_or_else(|_| Logins::default(), |file| parse(&file));
        HealthTable { logins, now }
    }
}

/// The provider took the token of `login`, so what was known only about the token is
/// over.
fn accept_token(logins: &mut Logins, login: &LoginKey) {
    if login.token != login.account {
        logins.remove(&login.token);
    }
}

/// Drop what was neither refused nor used for [`LONGEST_REST`]: replaced tokens
/// and models that nobody asks any more.
fn forget_unused(logins: &mut Logins, now: i64) {
    let since = now - LONGEST_REST;
    let recent = |refusal: &Refusal| refusal.ready_again_at > since;
    logins.retain(|_, health| {
        health.refusal = health.refusal.filter(recent);
        health.models.retain(|_, model| {
            model.refusal = model.refusal.filter(recent);
            model.refusal.is_some() || model.last_success.is_some_and(|at| at > since)
        });
        health.refusal.is_some() || !health.models.is_empty()
    });
}

/// The state of all logins at one time.
pub struct HealthTable {
    logins: Logins,
    now: i64,
}

impl HealthTable {
    /// The refusal that keeps `login` from answering with `model` now. One of the
    /// whole login goes first.
    pub fn resting(&self, login: &LoginKey, model: &str) -> Option<&Refusal> {
        self.refusals(login, model)
            .find(|refusal| self.now < refusal.ready_again_at)
    }

    /// What is known against `login` with `model`, the login as a whole first.
    fn refusals(&self, login: &LoginKey, model: &str) -> impl Iterator<Item = &Refusal> {
        let known = self.known(login);
        let of_login = known.map(|health| health?.refusal.as_ref());
        let of_model = known.map(|health| health?.models.get(model)?.refusal.as_ref());
        of_login.into_iter().chain(of_model).flatten()
    }

    /// The entries of the token of `login` and of its account.
    fn known(&self, login: &LoginKey) -> [Option<&LoginHealth>; 2] {
        [&login.token, &login.account].map(|key| self.logins.get(key))
    }

    /// The last refusal of the login as a whole, also when its rest is over. A
    /// success since then has removed it.
    pub fn login_refusal(&self, login: &LoginKey) -> Option<&Refusal> {
        let known = self.known(login).into_iter().flatten();
        known.filter_map(|health| health.refusal.as_ref()).next()
    }

    /// Whether anything rests now. Without it there is no need to read the logins.
    pub fn any_rests(&self) -> bool {
        let mut refusals = self.logins.values().flat_map(LoginHealth::refusals);
        refusals.any(|refusal| self.now < refusal.ready_again_at)
    }

    /// How long a refusal still rests. Zero when it is over.
    pub fn left(&self, refusal: &Refusal) -> Duration {
        Duration::from_secs(refusal.ready_again_at.saturating_sub(self.now).max(0) as u64)
    }

    /// The routes that answered a turn, the last one first, as `provider/model`.
    pub(crate) fn proven_routes(&self) -> Vec<String> {
        let mut routes: Vec<_> = self
            .logins
            .iter()
            .filter_map(|(login, health)| Some((login.rsplit_once(':')?.0, health)))
            .flat_map(|(provider, health)| {
                let models = health.models.iter();
                models.filter_map(move |(model, it)| {
                    Some((it.last_success?, format!("{provider}/{model}")))
                })
            })
            .collect();
        routes.sort_unstable_by(|a, b| b.cmp(a));
        routes.into_iter().map(|(_, route)| route).collect()
    }

    /// Whether `config` answered a turn before with one of the logins that it has
    /// now. A route without a login leaves no trace here.
    ///
    /// The token of a plan changes every few hours, and when another program renews
    /// it, as the Claude CLI does, nothing links the new one to the old. So any login
    /// of a plan speaks for the others of its provider. A key, also that of a login hub,
    /// only speaks for itself: it can be the bill of somebody else.
    pub(crate) fn proven(&self, env: &ProviderEnv, config: &ProviderConfig) -> bool {
        let Some(credential) = &config.credential else {
            return false;
        };
        let model = wire_model(&config.selection);
        let answered = |health: &LoginHealth| {
            let of_model = health.models.get(model);
            of_model.is_some_and(|it| it.last_success.is_some())
        };
        if credential.kind == CredentialKind::OAuthBearer && config.hub.is_none() {
            let of_provider = format!("{}:", config.selection.provider.as_str());
            let mut logins = self.logins.iter();
            return logins.any(|(key, it)| key.starts_with(&of_provider) && answered(it));
        }
        let mut logins = self.logins_of(env, config).into_iter().flatten();
        logins.any(|login| self.known(&login).into_iter().flatten().any(answered))
    }

    fn knows_success(&self, login: &LoginKey, model: &str) -> bool {
        let last = self.logins.get(&login.account);
        let last = last.and_then(|health| health.models.get(model)?.last_success);
        last.is_some_and(|at| (at..at + SUCCESS_STEP).contains(&self.now))
            && self.refusals(login, model).next().is_none()
    }

    /// Why none of `logins` can serve the selection now, told by the one that is
    /// back first. A rejected login may never come back, so it speaks last.
    fn unready(&self, logins: &[LoginKey], selection: &ModelSelection) -> Option<UnreadyDetails> {
        let model = wire_model(selection);
        logins
            .iter()
            .map(|login| self.resting(login, model))
            .collect::<Option<Vec<_>>>()?
            .into_iter()
            .min_by_key(|it| {
                (
                    it.reason == UnreadyReason::Unauthenticated,
                    it.ready_again_at,
                )
            })
            .map(UnreadyDetails::from)
    }

    pub(crate) fn for_config(
        &self,
        env: &ProviderEnv,
        config: &ProviderConfig,
    ) -> Option<UnreadyDetails> {
        self.unready(&self.logins_of(env, config)?, &config.selection)
    }

    /// Every login that a turn on `config` can use. `None` when it needs none.
    fn logins_of(&self, env: &ProviderEnv, config: &ProviderConfig) -> Option<Vec<LoginKey>> {
        let provider = &config.selection.provider;
        if provider.is_native_cli() {
            return Some(vec![LoginKey::of_native_cli(provider)]);
        }
        let first = LoginKey::new(provider, &config.credential.as_ref()?.secret);
        // The hub's own logins stand behind its key, never the local ones.
        Some(match config.hub {
            Some(_) => vec![first],
            None => with_backups(env, provider, first),
        })
    }

    /// Overlay what is remembered on rows that are ready by configuration.
    pub fn apply_catalog(
        &self,
        env: &ProviderEnv,
        models: &mut [ReadyModel],
        routes: &mut [ModelRoute],
    ) {
        if !self.any_rests() {
            return;
        }
        let mut probe = env.clone();
        probe.vars.remove("OCEAN_PROVIDER");
        let mut accounts = BTreeMap::new();
        let mut apply = |spec: String, ready: &mut bool, details: &mut UnreadyDetails| {
            if !*ready {
                return;
            }
            probe.vars.insert("OCEAN_MODEL".into(), spec);
            let Ok(selection) = resolve_model_selection(&probe) else {
                return;
            };
            let provider = &selection.provider;
            let logins = accounts.entry(provider.as_str()).or_insert_with(|| {
                if provider.is_native_cli() {
                    return Some(vec![LoginKey::of_native_cli(provider)]);
                }
                let credential = resolve_credential(env, provider).ok()??;
                let first = LoginKey::new(provider, &credential.secret);
                Some(with_backups(env, provider, first))
            });
            if let Some(refusal) = logins
                .as_ref()
                .and_then(|logins| self.unready(logins, &selection))
            {
                *ready = false;
                *details = refusal;
            }
        };
        for model in models {
            let id = &model.model.id;
            let spec = if id.starts_with(&format!("{}/", model.model.provider)) {
                id.clone()
            } else {
                format!("{}/{id}", model.model.provider)
            };
            apply(spec, &mut model.ready, &mut model.unready);
        }
        for route in routes {
            apply(route.id.clone(), &mut route.ready, &mut route.unready);
        }
    }
}

/// Requests are remembered by the id that was sent.
fn wire_model(selection: &ModelSelection) -> &str {
    match selection.provider {
        ProviderId::Mesh => mesh_wire_model(&selection.model),
        _ => &selection.model,
    }
}

/// Every login a turn on `provider` can move to, `first` included.
fn with_backups(env: &ProviderEnv, provider: &ProviderId, first: LoginKey) -> Vec<LoginKey> {
    let mut logins = vec![first];
    for account in provider_accounts(env, provider) {
        let login = LoginKey::new(provider, &account.credential.secret);
        if !logins.contains(&login) {
            logins.push(login);
        }
    }
    logins
}

#[cfg(test)]
mod tests {
    use super::{UnreadyReason::*, *};
    use crate::{resolve_provider_config, CredentialKind, CredentialSource, ResolvedCredential};

    const NOW: i64 = 1_000_000;
    const MODEL: &str = "model-a";
    const OTHER_MODEL: &str = "model-b";

    struct Fixture {
        dir: tempfile::TempDir,
        store: HealthStore,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let store = HealthStore::in_config_dir(dir.path());
            Self { dir, store }
        }

        fn refuse(
            &self,
            login: &LoginKey,
            model: Option<&str>,
            reason: UnreadyReason,
            reset: Option<i64>,
            now: i64,
        ) -> Refusal {
            let seen = RefusalObservation {
                reason,
                ready_again_at: reset,
            };
            self.store.refused(login, model, seen, now).unwrap()
        }

        fn reason(&self, login: &LoginKey, model: &str, now: i64) -> Option<UnreadyReason> {
            let table = self.store.at(now);
            table.resting(login, model).map(|refusal| refusal.reason)
        }

        fn file(&self) -> serde_json::Value {
            serde_json::from_slice(&fs::read(&self.store.path).unwrap()).unwrap()
        }

        fn env(&self, vars: &[(&str, &str)]) -> ProviderEnv {
            let dir = self.dir.path().to_str().unwrap();
            ProviderEnv {
                vars: vars
                    .iter()
                    .chain([&("OCEAN_CONFIG_DIR", dir)])
                    .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                    .collect(),
                ..ProviderEnv::default()
            }
        }
    }

    fn secret(value: &str) -> SecretString {
        SecretString::new(value).unwrap()
    }

    fn login(credential: &str) -> LoginKey {
        LoginKey::new(&ProviderId::OpenAi, &secret(credential))
    }

    fn config(provider: ProviderId, model: &str, credential: &str) -> ProviderConfig {
        ProviderConfig {
            selection: ModelSelection {
                provider,
                model: model.to_owned(),
                base_url: String::new(),
                context_window: 0,
                max_output_tokens: 0,
            },
            credential: Some(ResolvedCredential {
                secret: secret(credential),
                source: CredentialSource::NotRequired,
                kind: CredentialKind::ApiKey,
            }),
            hub: None,
            account_id: None,
        }
    }

    /// The weekly plan of a provider comes back days later, and the daemon may
    /// start again many times before that.
    #[test]
    fn a_reset_six_days_away_survives_a_restart() {
        let fixture = Fixture::new();
        let reset = NOW + 6 * 24 * 60 * 60;
        fixture.refuse(&login("a"), None, QuotaExhausted, Some(reset), NOW);

        let reopened = HealthStore::in_config_dir(fixture.dir.path());
        for (now, resting) in [(NOW, true), (reset - 1, true), (reset, false)] {
            let table = reopened.at(now);
            assert_eq!(table.resting(&login("a"), MODEL).is_some(), resting);
        }
    }

    #[test]
    fn a_stated_reset_is_kept_up_to_eight_days() {
        let fixture = Fixture::new();
        let most = NOW + 8 * 24 * 60 * 60;
        for (stated, kept) in [(NOW + 5, NOW + 5), (most, most), (i64::MAX, most)] {
            let refusal = fixture.refuse(&login("a"), None, QuotaExhausted, Some(stated), NOW);
            assert_eq!(refusal.ready_again_at, kept);
        }
    }

    #[test]
    fn an_unstated_rest_doubles_from_a_minute_to_half_an_hour() {
        let fixture = Fixture::new();
        let mut now = NOW;
        let mut rest = |expected_failures| {
            let refusal = fixture.refuse(&login("a"), Some(MODEL), NoSubscription, None, now);
            assert_eq!(refusal.failures, expected_failures);
            let rest = refusal.ready_again_at - now;
            now = refusal.ready_again_at;
            rest / 60
        };
        let rests: Vec<_> = (1..=7).map(&mut rest).collect();
        assert_eq!(rests, [1, 2, 4, 8, 16, 30, 30]);
        fixture.store.succeeded(&login("a"), MODEL, now).unwrap();
        let refusal = fixture.refuse(&login("a"), Some(MODEL), NoSubscription, None, now);
        assert_eq!(refusal.ready_again_at - now, 60, "a success starts over");
    }

    /// Ten turns that run at once are refused at once. That is one failure.
    #[test]
    fn a_refusal_during_the_rest_does_not_double_it() {
        let fixture = Fixture::new();
        for now in [NOW, NOW, NOW + 30] {
            let refusal = fixture.refuse(&login("a"), None, RateLimited, None, now);
            assert_eq!((refusal.failures, refusal.ready_again_at), (1, now + 60));
        }
    }

    /// The caller has retried by the time a rate limit gets here, so a stated
    /// wait of seconds was not enough.
    #[test]
    fn a_rate_limit_rests_for_a_minute_at_least() {
        let fixture = Fixture::new();
        for (stated, rest) in [(5, 60), (14_400, 14_400)] {
            let refusal = fixture.refuse(&login("a"), None, RateLimited, Some(NOW + stated), NOW);
            assert_eq!(refusal.ready_again_at, NOW + rest);
        }
    }

    #[test]
    fn only_a_stated_reset_of_the_same_limit_shortens_a_rest() {
        let fixture = Fixture::new();
        let week = NOW + 600_000;
        fixture.refuse(&login("a"), None, QuotaExhausted, Some(week), NOW);
        for (reason, stated) in [(RateLimited, Some(NOW + 90)), (QuotaExhausted, None)] {
            let refusal = fixture.refuse(&login("a"), None, reason, stated, NOW);
            assert_eq!(
                (refusal.reason, refusal.ready_again_at),
                (QuotaExhausted, week)
            );
        }
        let earlier = fixture.refuse(&login("a"), None, QuotaExhausted, Some(NOW + 90), NOW);
        assert_eq!(earlier.ready_again_at, NOW + 90);
    }

    /// What a person has seen is known by the start of the rest.
    #[test]
    fn a_used_up_plan_keeps_its_start_when_it_is_asked_again() {
        let fixture = Fixture::new();
        let since = |reason, now| {
            let refusal = fixture.refuse(&login("a"), None, reason, Some(now + 60), now);
            refusal.since - NOW
        };
        assert_eq!(since(QuotaExhausted, NOW), 0);
        assert_eq!(since(QuotaExhausted, NOW + 30), 0);
        assert_eq!(
            since(QuotaExhausted, NOW + 200),
            200,
            "back, and used up again"
        );
        assert_eq!(since(RateLimited, NOW + 300), 300);
        assert_eq!(since(QuotaExhausted, NOW + 301), 301);
    }

    #[test]
    fn another_credential_or_provider_never_inherits_a_refusal() {
        let fixture = Fixture::new();
        fixture.refuse(&login("a"), None, Unauthenticated, None, NOW);
        assert_eq!(
            fixture.reason(&login("a"), MODEL, NOW),
            Some(Unauthenticated)
        );
        for other in [login("b"), LoginKey::new(&ProviderId::Glm, &secret("a"))] {
            assert_eq!(fixture.reason(&other, MODEL, NOW), None);
        }
    }

    #[test]
    fn a_success_clears_the_login_and_that_model_only() {
        let fixture = Fixture::new();
        let login = login("a");
        fixture.refuse(&login, Some(MODEL), NoSubscription, None, NOW);
        assert_eq!(fixture.reason(&login, OTHER_MODEL, NOW), None);
        fixture.refuse(&login, Some(OTHER_MODEL), NoSubscription, None, NOW);
        fixture.refuse(&login, None, NoBalance, None, NOW);
        assert_eq!(fixture.reason(&login, MODEL, NOW), Some(NoBalance));

        fixture.store.succeeded(&login, MODEL, NOW).unwrap();
        assert_eq!(fixture.reason(&login, MODEL, NOW), None);
        assert_eq!(
            fixture.reason(&login, OTHER_MODEL, NOW),
            Some(NoSubscription)
        );
    }

    /// Every reply of every turn reports a success.
    #[test]
    fn a_busy_login_writes_its_success_once_a_minute() {
        let fixture = Fixture::new();
        let last = |fixture: &Fixture| {
            let file = fixture.file();
            let (_, health) = file["logins"].as_object().unwrap().iter().next().unwrap();
            health["models"][MODEL]["last_success"].as_i64()
        };
        for (now, written) in [(NOW, NOW), (NOW + 59, NOW), (NOW + 60, NOW + 60)] {
            fixture.store.succeeded(&login("a"), MODEL, now).unwrap();
            assert_eq!(last(&fixture), Some(written));
        }
    }

    /// Claude tokens live for hours, its weekly limit for days.
    #[test]
    fn a_renewed_token_keeps_the_limits_and_drops_the_rejection() {
        let fixture = Fixture::new();
        let week = NOW + 600_000;
        fixture.refuse(&login("old"), None, QuotaExhausted, Some(week), NOW);
        fixture.store.renewed("old", "new", NOW).unwrap();
        assert_eq!(
            fixture.reason(&login("new"), MODEL, NOW),
            Some(QuotaExhausted)
        );
        assert_eq!(fixture.reason(&login("old"), MODEL, NOW), None);

        fixture.refuse(&login("dead"), None, Unauthenticated, None, NOW);
        fixture.store.renewed("dead", "alive", NOW).unwrap();
        assert_eq!(fixture.reason(&login("alive"), MODEL, NOW), None);
    }

    /// A Codex token of the person `user`.
    fn codex(user: &str, serial: u32) -> LoginKey {
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
        let claims = serde_json::json!({
            "https://api.openai.com/auth": {
                "chatgpt_account_id": "workspace", "chatgpt_user_id": user,
            },
            "serial": serial,
        });
        let token = format!("e30.{}.sig", URL_SAFE_NO_PAD.encode(claims.to_string()));
        LoginKey::new(&ProviderId::OpenAiCodex, &secret(&token))
    }

    /// The Codex CLI renews its own login and tells nobody.
    #[test]
    fn a_token_that_names_its_account_keeps_the_limits_whoever_renews_it() {
        let fixture = Fixture::new();
        let (old, new) = (codex("ann", 1), codex("ann", 2));
        let week = Some(NOW + 600_000);
        fixture.store.succeeded(&old, OTHER_MODEL, NOW).unwrap();
        fixture.refuse(&old, None, QuotaExhausted, week, NOW);
        assert_eq!(fixture.reason(&new, MODEL, NOW), Some(QuotaExhausted));
        assert_eq!(fixture.reason(&codex("bob", 1), MODEL, NOW), None);

        // A rejection is about the token, and is over when the provider takes it.
        fixture.store.succeeded(&new, MODEL, NOW).unwrap();
        fixture.refuse(&old, None, Unauthenticated, None, NOW);
        assert_eq!(fixture.reason(&old, MODEL, NOW), Some(Unauthenticated));
        assert_eq!(fixture.reason(&new, MODEL, NOW), None);
        fixture.refuse(&old, None, RateLimited, None, NOW + 1);
        assert_eq!(fixture.reason(&old, MODEL, NOW + 1), Some(RateLimited));
        fixture.store.succeeded(&old, MODEL, NOW + 2).unwrap();
        assert_eq!(fixture.reason(&old, MODEL, NOW + 2), None);
        assert_eq!(fixture.file()["logins"].as_object().unwrap().len(), 1);
    }

    /// The last word on a dead login stays readable when its rest is over.
    #[test]
    fn a_rejection_is_known_until_a_success() {
        let fixture = Fixture::new();
        let login = login("a");
        let refusal = fixture.refuse(&login, None, Unauthenticated, None, NOW);
        let table = fixture.store.at(refusal.ready_again_at);
        assert!(table.resting(&login, MODEL).is_none());
        assert_eq!(table.login_refusal(&login), Some(&refusal));
        assert_eq!(table.left(&refusal), Duration::ZERO);

        fixture.store.succeeded(&login, MODEL, NOW).unwrap();
        assert_eq!(fixture.store.at(NOW).login_refusal(&login), None);
    }

    #[test]
    fn the_file_holds_a_version_and_hashes_only() {
        let fixture = Fixture::new();
        fixture.refuse(&login("abc"), Some(MODEL), QuotaExhausted, None, NOW);
        assert_eq!(
            fixture.file(),
            serde_json::json!({
                "version": 1,
                "logins": {
                    "openai:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad": {
                        "refusal": null,
                        "models": {
                            MODEL: {
                                "refusal": {
                                    "reason": "quota_exhausted",
                                    "since": NOW,
                                    "ready_again_at": NOW + 60,
                                    "failures": 1
                                },
                                "last_success": null
                            }
                        }
                    }
                }
            })
        );
    }

    #[test]
    fn an_old_refusal_file_is_read_once_and_goes_away() {
        let fixture = Fixture::new();
        let old = fixture.dir.path().join("provider-refusals.json");
        let write = |reset: i64| {
            let refusals = serde_json::json!({
                login("a").token: {
                    "provider_wide": null,
                    "models": {
                        MODEL: {
                            "model": MODEL,
                            "reason": "quota_exhausted",
                            "ready_again_at": reset
                        },
                        OTHER_MODEL: {
                            "model": OTHER_MODEL,
                            "reason": "no_balance",
                            "ready_again_at": NOW
                        }
                    }
                }
            });
            fs::write(&old, refusals.to_string()).unwrap();
        };

        fixture.store.adopt_refusals(NOW).unwrap();
        assert!(!fixture.store.path.exists(), "nothing to take over");
        write(NOW + 100);
        fixture.store.adopt_refusals(NOW).unwrap();
        assert!(!old.exists());
        assert_eq!(
            fixture.reason(&login("a"), MODEL, NOW),
            Some(QuotaExhausted)
        );
        assert_eq!(fixture.reason(&login("a"), OTHER_MODEL, NOW), None);

        // What was learned since is newer than what an old file still says.
        fixture.refuse(&login("a"), Some(MODEL), NoSubscription, Some(NOW + 9), NOW);
        write(NOW + 200);
        fixture.store.adopt_refusals(NOW).unwrap();
        assert_eq!(fixture.reason(&login("a"), MODEL, NOW + 150), None);

        fs::write(&old, "{").unwrap();
        fixture.store.adopt_refusals(NOW).unwrap();
        assert!(!old.exists());
    }

    #[test]
    fn a_damaged_or_foreign_file_is_replaced() {
        let fixture = Fixture::new();
        for bytes in ["{", r#"{"version":2,"logins":{}}"#] {
            fs::write(&fixture.store.path, bytes).unwrap();
            assert_eq!(fixture.reason(&login("a"), MODEL, NOW), None);
            fixture.refuse(&login("a"), None, NoBalance, None, NOW);
            assert_eq!(fixture.reason(&login("a"), MODEL, NOW), Some(NoBalance));
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_be_read_is_left_alone() {
        use std::os::unix::fs::PermissionsExt;

        let fixture = Fixture::new();
        fixture.refuse(&login("a"), None, QuotaExhausted, None, NOW);
        let path = &fixture.store.path;
        let mode = |mode| fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        mode(0o000);
        // Privileged processes can still read it.
        if fs::File::open(path).is_err() {
            assert!(fixture.store.succeeded(&login("a"), MODEL, NOW).is_err());
        }
        mode(0o600);
        assert_eq!(
            fixture.reason(&login("a"), MODEL, NOW),
            Some(QuotaExhausted)
        );
    }

    #[test]
    fn concurrent_refusals_keep_every_update() {
        let fixture = Fixture::new();
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            for model in [MODEL, OTHER_MODEL] {
                let (fixture, start) = (&fixture, &start);
                scope.spawn(move || {
                    start.wait();
                    fixture.refuse(&login("a"), Some(model), QuotaExhausted, None, NOW);
                });
            }
        });
        for model in [MODEL, OTHER_MODEL] {
            assert_eq!(
                fixture.reason(&login("a"), model, NOW),
                Some(QuotaExhausted)
            );
        }
    }

    #[test]
    fn what_nothing_used_for_eight_days_is_forgotten() {
        let fixture = Fixture::new();
        fixture.refuse(&login("old"), None, NoBalance, None, NOW);
        fixture.store.succeeded(&login("used"), MODEL, NOW).unwrap();
        let later = NOW + LONGEST_REST;
        fixture
            .store
            .succeeded(&login("used"), OTHER_MODEL, later)
            .unwrap();
        // The refusal counts from the end of its rest, so it is a minute younger.
        assert_eq!(fixture.file()["logins"].as_object().unwrap().len(), 2);

        fixture
            .store
            .succeeded(&login("used"), OTHER_MODEL, later + 60)
            .unwrap();
        let file = fixture.file();
        assert_eq!(file["logins"].as_object().unwrap().len(), 1);
        let models = &file["logins"][login("used").token]["models"];
        assert_eq!(models.as_object().unwrap().len(), 1);
    }

    #[test]
    fn the_config_directory_of_the_environment_selects_the_file() {
        let fixture = Fixture::new();
        let home = tempfile::tempdir().unwrap();
        let at_home = home.path().to_str().unwrap();
        let env = fixture.env(&[("HOME", at_home)]);
        assert_eq!(HealthStore::for_env(&env).path, fixture.store.path);
        let env = ProviderEnv {
            vars: [("HOME".to_owned(), at_home.to_owned())].into(),
            ..ProviderEnv::default()
        };
        assert_eq!(
            HealthStore::for_env(&env).path,
            home.path().join(".config/ocean-rs/provider-health.json")
        );
    }

    #[test]
    fn a_configuration_shows_the_refusal_of_its_own_login_and_model() {
        let fixture = Fixture::new();
        let env = fixture.env(&[]);
        // Kimi Coding is remembered by the selected id, not by a retired one.
        let model = "k3.1-pro-highspeed";
        let kimi = LoginKey::new(&ProviderId::KimiCoding, &secret("a"));
        fixture.refuse(&kimi, Some(model), QuotaExhausted, Some(NOW + 100), NOW);
        let shown = |model: &str, credential: &str| {
            let config = config(ProviderId::KimiCoding, model, credential);
            fixture.store.at(NOW).for_config(&env, &config)
        };
        assert_eq!(
            shown(model, "a"),
            Some(UnreadyDetails {
                unready_reason: Some(QuotaExhausted),
                ready_again_at: Some(NOW + 100),
            })
        );
        assert_eq!(shown(model, "b"), None);
        assert_eq!(shown("k3.1-pro", "a"), None);
    }

    /// A native CLI has no credential here, and its limits are remembered all the same.
    #[test]
    fn a_native_cli_rests_like_any_login_and_stands_in_for_nobody() {
        let fixture = Fixture::new();
        let env = fixture.env(&[("OCEAN_MODEL", "antigravity/auto")]);
        let config = resolve_provider_config(&env).unwrap();
        assert!(config.credential.is_none());
        let shown = |now| {
            let details = fixture.store.at(now).for_config(&env, &config);
            details.and_then(|details| details.unready_reason)
        };
        assert_eq!(shown(NOW), None);

        let login = LoginKey::of_native_cli(&config.selection.provider);
        let model = wire_model(&config.selection);
        fixture.refuse(&login, Some(model), QuotaExhausted, Some(NOW + 100), NOW);
        assert_eq!(shown(NOW), Some(QuotaExhausted));
        assert_eq!(shown(NOW + 100), None);
        let now = crate::unix_epoch_secs();
        fixture.refuse(&login, Some(model), QuotaExhausted, Some(now + 100), now);
        // As the list of models shows it.
        let mut listed = [ModelRoute {
            id: "antigravity/auto".into(),
            model_id: "auto".into(),
            provider: "antigravity".into(),
            label: "Auto".into(),
            ready: true,
            effort_levels: Vec::new(),
            aliases: Vec::new(),
            unready: UnreadyDetails::default(),
        }];
        let table = fixture.store.at(now);
        table.apply_catalog(&env, &mut [], &mut listed);
        assert!(!listed[0].ready);
        assert_eq!(listed[0].unready.ready_again_at, Some(now + 100));
        let route = crate::RestingRoute {
            provider: "antigravity".into(),
            model: "auto".into(),
            until: now + 100,
        };
        assert!(crate::route_rests(&env, &route));

        let store = &fixture.store;
        store.helper_succeeded(&login, model, now).unwrap();
        assert_eq!(shown(now), None);
        assert!(!crate::route_rests(&env, &route));
        assert!(store.at(now).proven_routes().is_empty());
    }

    /// The account pool moves the request to the next login, so a provider is out
    /// only when every login is.
    #[test]
    fn a_provider_stays_ready_while_one_login_can_answer() {
        let fixture = Fixture::new();
        let auth_file = fixture.dir.path().join("auth.json");
        fs::write(&auth_file, r#"{"glm#2":{"api_key":"backup"}}"#).unwrap();
        let mut env = fixture.env(&[
            ("OCEAN_MODEL", "glm/glm-5.4"),
            ("OCEAN_GLM_API_KEY", "main"),
        ]);
        env.auth_file = Some(auth_file);
        let config = resolve_provider_config(&env).unwrap();
        let key = |credential| LoginKey::new(&ProviderId::Glm, &secret(credential));
        let now = crate::unix_epoch_secs();
        let shown = || {
            let mut routes = crate::model_routes_with_readiness(&env).into_iter();
            let route = routes.find(|route| route.id == "glm/glm-5.4").unwrap();
            let status = config.readiness_with_health(&env, &fixture.store.table());
            assert_eq!((status.ok, status.unready), (route.ready, route.unready));
            route.unready
        };

        fixture.refuse(&key("main"), None, QuotaExhausted, Some(now + 9_000), now);
        assert_eq!(shown(), UnreadyDetails::default());
        fixture.refuse(&key("backup"), None, RateLimited, Some(now + 100), now);
        assert_eq!(
            shown(),
            UnreadyDetails {
                unready_reason: Some(RateLimited),
                ready_again_at: Some(now + 100),
            }
        );
        // A rejected login may never come back.
        fixture.refuse(&key("backup"), None, Unauthenticated, Some(now + 100), now);
        assert_eq!(shown().unready_reason, Some(QuotaExhausted));
    }
}
