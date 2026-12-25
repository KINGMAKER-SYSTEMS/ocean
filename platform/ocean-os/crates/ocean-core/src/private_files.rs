//! Which files hold credentials, by their names.

use std::ffi::OsStr;
use std::path::Path;

/// `name` for a comparison that ignores case.
pub fn fold_case(name: &OsStr) -> String {
    // Upper then lower also folds characters such as `ſ` that a
    // case-insensitive filesystem treats as ASCII letters.
    name.to_string_lossy().to_uppercase().to_lowercase()
}

/// True when the file name of `path` is one that conventionally holds
/// credentials, so Ocean must neither serve, list nor copy it. Matching is
/// case-insensitive.
pub fn is_private_path(path: &Path) -> bool {
    let Some(name) = path.file_name() else {
        return false;
    };
    let name = fold_case(name);
    match name.as_str() {
        ".env.example" | ".env.sample" | ".env.template" => false,
        ".env" | ".netrc" | ".npmrc" | ".pypirc" | ".git-credentials" | "auth.json"
        | "mcp-logins.json" => true,
        _ => {
            name.starts_with(".env.")
                || [".pem", ".key", ".p12", ".pfx"]
                    .iter()
                    .any(|suffix| name.ends_with(suffix))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_credential_file_is_known_by_its_name() {
        for name in [
            ".env",
            "a/.ENV.local",
            "auth.json",
            "keys/site.pem",
            ".npmrc",
        ] {
            assert!(is_private_path(Path::new(name)), "{name}");
        }
        for name in [".env.example", "env.rs", "a.pem/b.rs", "auth.json.rs", "/"] {
            assert!(!is_private_path(Path::new(name)), "{name}");
        }
    }
}
