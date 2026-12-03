use serde::Serialize;

const MAX_URL_BYTES: usize = 2048;

/// A public HTTP(S) source link for tool results. Citation links retain
/// document fragments but omit URL userinfo and query parameters, which may
/// contain credentials or signed access grants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SourceCitation {
    url: String,
}

impl SourceCitation {
    pub fn from_url(raw: &str) -> Option<Self> {
        if raw.len() > MAX_URL_BYTES || raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return None;
        }
        let mut url = reqwest::Url::parse(raw).ok()?;
        if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
            return None;
        }
        url.set_username("").ok()?;
        url.set_password(None).ok()?;
        if has_fragment_credentials(&url) {
            url.set_fragment(None);
        }
        url.set_query(None);
        (url.as_str().len() <= MAX_URL_BYTES).then(|| Self { url: url.into() })
    }

    pub fn url(&self) -> &str {
        &self.url
    }
}

fn has_fragment_credentials(url: &reqwest::Url) -> bool {
    let Some(fragment) = url.fragment() else {
        return false;
    };
    // OAuth and hash-routing callbacks can put credentials in the fragment.
    // The browser's text-fragment directive is independent of that anchor.
    let anchor = fragment.split(":~:").next().unwrap_or_default();
    let params = anchor.rsplit_once('?').map_or(anchor, |(_, params)| params);
    if !params.contains('=') && !params.to_ascii_lowercase().contains("%3d") {
        return false;
    }
    let mut decoder = url.clone();
    decoder.set_query(Some(params));
    decoder.query_pairs().any(|(key, value)| {
        let name = key.split_once('=').map(|(name, _)| name);
        (name.is_some() || !value.is_empty())
            && matches!(
                name.unwrap_or(&key).to_ascii_lowercase().as_str(),
                "access_token"
                    | "refresh_token"
                    | "id_token"
                    | "token"
                    | "code"
                    | "api_key"
                    | "apikey"
                    | "password"
                    | "client_secret"
                    | "signature"
                    | "authorization"
                    | "credential"
            )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_document_fragments_and_removes_url_credentials() {
        for (incoming, expected) in [
            (
                "https://user:sample@example.invalid/file?signature=sample#L10-L20",
                "https://example.invalid/file#L10-L20",
            ),
            (
                "https://example.invalid/docs#intro:~:text=Source",
                "https://example.invalid/docs#intro:~:text=Source",
            ),
            (
                "https://example.invalid/docs#source=overview",
                "https://example.invalid/docs#source=overview",
            ),
            (
                "https://example.invalid/docs#access_token%3Dsample",
                "https://example.invalid/docs",
            ),
        ] {
            assert_eq!(SourceCitation::from_url(incoming).unwrap().url(), expected);
        }
    }

    #[test]
    fn rejects_non_web_relative_and_oversized_links() {
        for invalid in [
            "file:///private/path",
            "/docs#intro",
            "javascript:sample",
            "https://example.invalid/x\ny",
        ] {
            assert!(SourceCitation::from_url(invalid).is_none());
        }
        let long = format!("https://example.invalid/{}", "a".repeat(MAX_URL_BYTES));
        assert!(SourceCitation::from_url(&long).is_none());
    }
}
