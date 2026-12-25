//! Whose login a Codex access token is. The token says so itself, and says the same
//! after every renewal, also one by the Codex CLI.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};

/// One of the ChatGPT claims in a Codex access token. The token is not verified: it
/// comes from the operator's own login file.
pub fn codex_claim(access_token: &str, name: &str) -> Option<String> {
    let mut parts = access_token.split('.');
    let (_, payload, _, None) = (parts.next()?, parts.next()?, parts.next()?, parts.next()) else {
        return None;
    };
    // Some issuers pad the parts.
    let bytes = URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
    let claims: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let value = claims.get("https://api.openai.com/auth")?.get(name)?;
    let value = value.as_str().filter(|value| !value.is_empty())?;
    Some(value.to_owned())
}
