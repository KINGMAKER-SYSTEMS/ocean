//! When a turn that no route can serve now may be asked again.
//!
//! Only a limit ends by itself. A rejected login, an empty balance or a model
//! outside the plan needs a person, so nobody waits for those.

use serde::{Deserialize, Serialize};

use crate::{
    is_local_selection, resolve_provider_config, select_alias, stand_ins, HealthStore, HealthTable,
    ModelSelection, ProviderConfig, ProviderEnv, UnreadyReason,
};

/// A route that a turn could use if its limit were over.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestingRoute {
    pub provider: String,
    pub model: String,
    /// End of the rest in Unix seconds.
    pub until: i64,
}

impl RestingRoute {
    /// A route that may answer again at any moment.
    pub fn out_of_reach(selection: &ModelSelection) -> Self {
        Self {
            provider: selection.provider.as_str().to_owned(),
            model: selection.model.clone(),
            until: crate::unix_epoch_secs(),
        }
    }

    fn of(env: &ProviderEnv, health: &HealthTable, config: &ProviderConfig) -> Option<Self> {
        let details = health.for_config(env, config)?;
        let limit = matches!(
            details.unready_reason?,
            UnreadyReason::QuotaExhausted | UnreadyReason::RateLimited
        );
        Some(Self {
            provider: config.selection.provider.as_str().to_owned(),
            model: config.selection.model.clone(),
            until: details.ready_again_at.filter(|_| limit)?,
        })
    }
}

/// The routes that can serve a turn as soon as their limit is over, the first one
/// back first: those that it `tried`, and the stand-ins that
/// [`crate::turn_fallback_candidates`] left out only because they rest.
pub fn resting_routes(
    env: &ProviderEnv,
    tried: &[ProviderConfig],
    chat_route: Option<&str>,
    named: bool,
    permits: impl Fn(&ModelSelection) -> bool,
) -> Vec<RestingRoute> {
    let health = HealthStore::for_env(env).table();
    let rests = |route: &ProviderConfig| RestingRoute::of(env, &health, route);
    let hosted = tried
        .first()
        .is_some_and(|asked| !is_local_selection(&asked.selection));
    let others = if hosted {
        stand_ins(env, &health, tried, chat_route, named, permits, |route| {
            rests(route).is_some()
        })
    } else {
        Vec::new()
    };
    let mut resting: Vec<_> = tried.iter().chain(&others).filter_map(rests).collect();
    resting.sort_by_key(|route| route.until);
    resting
}

/// Whether the limit of `route` still holds. It is over early when something else
/// got an answer there, or when the person signed in with another account.
pub fn route_rests(env: &ProviderEnv, route: &RestingRoute) -> bool {
    let alias = format!("{}/{}", route.provider, route.model);
    let Ok(config) = resolve_provider_config(&select_alias(env, &alias)) else {
        // It cannot answer either, so its time is as good as any.
        return true;
    };
    // A login that ended meanwhile is renewed when the turn goes on.
    let ended = config.credential.is_none() && !config.selection.provider.is_native_cli();
    let health = HealthStore::for_env(env).table();
    ended || RestingRoute::of(env, &health, &config).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{unix_epoch_secs, LoginKey, RefusalObservation};

    fn env(dir: &tempfile::TempDir, vars: &[(&str, &str)]) -> ProviderEnv {
        let dir = dir.path().to_str().unwrap();
        ProviderEnv {
            vars: vars
                .iter()
                .chain(&[("OCEAN_CONFIG_DIR", dir)])
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
            ..ProviderEnv::default()
        }
    }

    fn route(env: &ProviderEnv, alias: &str) -> ProviderConfig {
        resolve_provider_config(&select_alias(env, alias)).unwrap()
    }

    fn refuse(env: &ProviderEnv, alias: &str, reason: UnreadyReason, until: i64) -> LoginKey {
        let route = route(env, alias);
        let secret = &route.credential.as_ref().unwrap().secret;
        let login = LoginKey::new(&route.selection.provider, secret);
        let seen = RefusalObservation {
            reason,
            ready_again_at: Some(until),
        };
        let now = unix_epoch_secs();
        HealthStore::for_env(env)
            .refused(&login, None, seen, now)
            .unwrap();
        login
    }

    const GLM: &str = "glm/glm-5.4";
    const KEYS: [(&str, &str); 4] = [
        ("OCEAN_GLM_API_KEY", "glm-key"),
        ("OCEAN_MINIMAX_API_KEY", "minimax-key"),
        ("XAI_API_KEY", "xai-key"),
        ("OCEAN_PROVIDER_FALLBACK", "minimax/MiniMax-M4,xai/grok-4.7"),
    ];

    #[test]
    fn the_route_that_is_back_first_comes_first_and_only_limits_count() {
        let dir = tempfile::tempdir().unwrap();
        let env = env(&dir, &KEYS);
        let now = unix_epoch_secs();
        refuse(&env, GLM, UnreadyReason::QuotaExhausted, now + 7200);
        refuse(
            &env,
            "minimax/MiniMax-M4",
            UnreadyReason::NoBalance,
            now + 60,
        );
        refuse(
            &env,
            "xai/grok-4.7",
            UnreadyReason::QuotaExhausted,
            now + 3600,
        );
        let tried = [route(&env, GLM)];

        let resting = resting_routes(&env, &tried, None, false, |_| true);
        let shown: Vec<_> = resting.iter().map(|it| (&*it.provider, it.until)).collect();
        assert_eq!(shown, [("xai", now + 3600), ("glm", now + 7200)]);

        // A turn that allows no other route waits for its own.
        let resting = resting_routes(&env, &tried, None, false, |_| false);
        assert_eq!(resting.len(), 1);
        assert_eq!(resting[0].provider, "glm");
    }

    #[test]
    fn a_rest_is_over_early_after_an_answer_or_with_another_login() {
        let dir = tempfile::tempdir().unwrap();
        let env = env(&dir, &KEYS);
        let now = unix_epoch_secs();
        let login = refuse(&env, GLM, UnreadyReason::QuotaExhausted, now + 7200);
        let resting = resting_routes(&env, &[route(&env, GLM)], None, false, |_| false);
        assert!(route_rests(&env, &resting[0]));

        let mut other = env.clone();
        let key = "OCEAN_GLM_API_KEY";
        other.vars.insert(key.into(), "another-key".into());
        assert!(!route_rests(&other, &resting[0]));
        // A login that ended does not end the limit.
        other.vars.remove(key);
        assert!(route_rests(&other, &resting[0]));

        let health = HealthStore::for_env(&env);
        health.succeeded(&login, "glm-5.4", now).unwrap();
        assert!(!route_rests(&env, &resting[0]));
    }
}
