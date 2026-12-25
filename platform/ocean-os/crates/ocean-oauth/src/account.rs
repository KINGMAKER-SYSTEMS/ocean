//! Whose login it is. A backup login of an account that is signed in already would
//! share its limits and never help.

use anyhow::{bail, Result};
use ocean_providers::{CredentialSource, ProviderEnv, ProviderId};
use serde_json::Value;

use crate::providers::codex_member;
use crate::OAuthProvider;

/// One account, as far as its login tells.
struct Account {
    id: String,
    /// Limits belong to one person in a ChatGPT workspace, and to one organization of
    /// a Claude account, so two logins can share `id` and still help each other out.
    member: Option<String>,
}

impl Account {
    fn new(id: Option<&str>, member: Option<String>) -> Option<Self> {
        let id = id?.trim();
        let id = (!id.is_empty()).then(|| id.to_owned())?;
        Some(Self { id, member })
    }

    fn of(provider: OAuthProvider, block: &Value) -> Option<Self> {
        let text = |key: &str| block.get(key).and_then(Value::as_str);
        match provider {
            OAuthProvider::Claude => {
                Self::new(text("accountId"), text("organizationId").map(str::to_owned))
            }
            OAuthProvider::Codex => {
                Self::new(text("accountId"), text("access").and_then(codex_member))
            }
            OAuthProvider::ChatGptPlan => Self::new(text("subject"), None),
        }
    }

    /// Whether this new login is of the same account as `saved`. One that does not name
    /// its member counts as the same. A saved Claude login of an earlier Ocean does not
    /// name its organization, which must not keep another one out.
    fn is(&self, saved: &Self) -> bool {
        self.id == saved.id && (self.member.is_none() || self.member == saved.member)
    }
}

/// Refuse `login` as the backup `key` when its account is signed in already, in the
/// auth file `root` or, for Codex, through a login file of the Codex CLI. The main
/// login may be any account.
pub(crate) fn check_backup(
    env: &ProviderEnv,
    provider: OAuthProvider,
    root: &Value,
    key: &str,
    login: &Value,
) -> Result<()> {
    let main = provider.auth_json_key();
    let (true, Some(account)) = (key != main, Account::of(provider, login)) else {
        return Ok(());
    };
    let in_the_file = root.as_object().into_iter().flatten();
    let in_the_file = in_the_file.filter_map(|(name, block)| {
        let label = match name.strip_prefix(main)? {
            "" => ocean_providers::PRIMARY_ACCOUNT,
            backup => backup.strip_prefix('#')?,
        };
        // Signing out of the ChatGPT plan leaves a block without tokens.
        let signed_in = ["access", "refresh"]
            .iter()
            .any(|token| block[token].as_str().is_some_and(|it| !it.is_empty()));
        let other = Account::of(provider, block).filter(|_| signed_in && name != key)?;
        Some((label.to_owned(), other))
    });
    let borrowed = match provider {
        OAuthProvider::Codex => ocean_providers::provider_accounts(env, &ProviderId::OpenAiCodex),
        _ => Vec::new(),
    };
    let borrowed = borrowed.into_iter().filter_map(|it| {
        let from_cli = matches!(
            it.credential.source,
            CredentialSource::CodexCliAuthFile { .. }
        );
        let member = codex_member(it.credential.secret.expose());
        let other = Account::new(it.account_id.as_deref(), member).filter(|_| from_cli)?;
        Some((it.label, other))
    });
    match in_the_file.chain(borrowed).find(|(_, it)| account.is(it)) {
        Some((label, _)) => bail!(
            "this account is already signed in as `{label}`; a backup must be another account"
        ),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use serde_json::json;

    /// A Codex login of `user` in the workspace `account`.
    fn codex(account: &str, user: &str) -> Value {
        let claims = json!({"https://api.openai.com/auth": {
            "chatgpt_account_id": account, "chatgpt_user_id": user,
        }});
        let claims = URL_SAFE_NO_PAD.encode(claims.to_string());
        json!({"type": "oauth", "access": format!("e30.{claims}.sig"), "accountId": account})
    }

    fn check(provider: OAuthProvider, root: Value, key: &str, login: &Value) -> Result<()> {
        check_backup(&ProviderEnv::default(), provider, &root, key, login)
    }

    #[test]
    fn a_backup_must_be_another_account() {
        let root = json!({
            "openai-codex": codex("team", "ann"),
            "openai-codex#2": codex("private", "ann"),
            "openai-codex-other": codex("free", "ann"),
        });
        let check =
            |key: &str, login: Value| check(OAuthProvider::Codex, root.clone(), key, &login);
        for (key, login, label) in [
            ("openai-codex#3", codex("team", "ann"), "`main`"),
            ("openai-codex#3", codex("private", "ann"), "`2`"),
            // A login that does not say whose it is.
            ("openai-codex#3", json!({"accountId": "team"}), "`main`"),
        ] {
            let error = check(key, login).unwrap_err().to_string();
            assert!(error.contains(label), "{error}");
        }
        // Another person in the same workspace has limits of their own.
        check("openai-codex#3", codex("team", "bob")).unwrap();
        check("openai-codex#3", codex("free", "ann")).unwrap();
        // The same login signs in again, and the main one may become any account.
        check("openai-codex#2", codex("private", "ann")).unwrap();
        check("openai-codex", codex("private", "ann")).unwrap();
    }

    #[test]
    fn claude_and_chatgpt_logins_are_told_apart_by_their_own_fields() {
        let claude = |account: &str, organization: &str| json!({"access": "a", "accountId": account, "organizationId": organization});
        let root = json!({
            "claude-code": claude("ann", "private"),
            "openai-chatgpt": {"access": "a", "subject": "ann"},
            "openai-chatgpt#signed-out": {"subject": "bob"},
        });
        let check =
            |provider, key: &str, login: Value| check(provider, root.clone(), key, &login).is_ok();
        assert!(!check(
            OAuthProvider::Claude,
            "claude-code#2",
            claude("ann", "private")
        ));
        assert!(!check(
            OAuthProvider::Claude,
            "claude-code#2",
            json!({"accountId": "ann"})
        ));
        assert!(check(
            OAuthProvider::Claude,
            "claude-code#2",
            claude("ann", "team")
        ));
        assert!(check(
            OAuthProvider::Claude,
            "claude-code#2",
            json!({"access": "unnamed"})
        ));
        // An earlier Ocean saved no organization.
        let old = json!({"claude-code": {"access": "a", "accountId": "ann"}});
        let backup = claude("ann", "team");
        check_backup(
            &ProviderEnv::default(),
            OAuthProvider::Claude,
            &old,
            "claude-code#2",
            &backup,
        )
        .unwrap();
        let subject = |subject: &str| json!({ "subject": subject });
        assert!(!check(
            OAuthProvider::ChatGptPlan,
            "openai-chatgpt#2",
            subject("ann")
        ));
        assert!(check(
            OAuthProvider::ChatGptPlan,
            "openai-chatgpt#2",
            subject("bob")
        ));
    }

    #[test]
    fn the_login_of_the_codex_cli_counts_while_it_is_in_use() {
        let dir = std::env::temp_dir().join(format!("ocean-oauth-cli-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cli = dir.join("codex-cli.json");
        let login = codex("team", "ann");
        let tokens = json!({"tokens": {"access_token": login["access"], "account_id": "team"}});
        std::fs::write(&cli, tokens.to_string()).unwrap();
        let env = ProviderEnv {
            codex_auth_file: Some(cli),
            ..ProviderEnv::default()
        };
        let codex_login = OAuthProvider::Codex;
        let backup = "openai-codex#2";
        assert!(check_backup(&env, codex_login, &json!({}), backup, &login).is_err());
        let bob = codex("team", "bob");
        check_backup(&env, codex_login, &json!({}), backup, &bob).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }
}
