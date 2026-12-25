//! A login of this Ocean, lent to another one for a single request.

use std::path::Path;

use ocean_protocol::types::AuthMethod;
use ocean_protocol::{AssistantMessageEventStream, Context, Model, Provider as _, StreamOptions};
use ocean_providers::{HealthStore, ProviderEnv, ProviderId};

use crate::{account_pool::AccountPoolProvider, oauth_refresh, readiness_observer};

/// Send one request with the logins that this Ocean has for `provider`, as a turn of
/// its own would: a token that ends is renewed, and a refused login hands over to the
/// next one. `None` when there is no login.
pub async fn lend(
    env: ProviderEnv,
    config_dir: &Path,
    provider: ProviderId,
    model: &Model,
    context: &Context,
    mut options: StreamOptions,
) -> Option<ocean_protocol::Result<AssistantMessageEventStream>> {
    // One whose token has ended is not listed.
    oauth_refresh::ensure_login_fresh(&env, &provider).await;
    let (listed_env, listed_provider) = (env.clone(), provider.clone());
    let accounts = tokio::task::spawn_blocking(move || {
        ocean_providers::provider_accounts(&listed_env, &listed_provider)
    });
    let accounts = accounts.await.unwrap_or_default();
    let first = accounts.first()?;
    let credential = Some(&first.credential);
    options.api_key = Some(first.credential.secret.expose().to_owned());
    options.auth = AuthMethod::of(credential);
    if let Some(meter) = &mut options.meter {
        // A pool with more than one says itself which login it takes.
        meter.login = ocean_providers::login(&provider, &model.base_url, credential, &first.label);
    }
    options.readiness_provider = Some(provider.as_str().into());
    // An answer to another machine does not show that a turn can run here.
    options.readiness_observer = Some(readiness_observer(config_dir, provider.clone(), false));
    let health = HealthStore::in_config_dir(config_dir);
    // Each round of a borrowed turn is a request of its own. In priority order they all
    // find the prompt cache of one login.
    let pool = AccountPoolProvider::new(env, &provider, accounts, health);
    Some(match pool {
        Some(pool) => pool.stream(model, context, &options).await,
        None => ocean_protocol::stream_simple(model, context, &options).await,
    })
}
