use std::{collections::BTreeMap, time::Duration};

use ocean_providers::{
    parse_login_hub_url, resolve_provider_config, turn_fallback_candidates, valid_login_hub_key,
    ProviderConfig, ProviderEnv, ProviderId, UnreadyReason, ENV_PROVIDER_FALLBACK,
    LOGIN_HUB_KEY_ENV, LOGIN_HUB_URL_ENV, OPERATOR_KEY_FILE,
};

fn env(url: &str) -> ProviderEnv {
    ProviderEnv {
        vars: BTreeMap::from([
            ("OCEAN_MODEL".into(), "deepseek-flash".into()),
            (LOGIN_HUB_URL_ENV.into(), url.into()),
            (LOGIN_HUB_KEY_ENV.into(), "operator-test-key".into()),
        ]),
        ..Default::default()
    }
}

#[test]
fn hub_url_must_be_a_daemon_base() {
    assert_eq!(parse_login_hub_url(" "), Ok(None));
    assert_eq!(
        parse_login_hub_url(" https://hub.test:4780/ocean/ "),
        Ok(Some("https://hub.test:4780/ocean".into()))
    );
    for invalid in [
        "hub.test",
        "ftp://hub.test",
        "http://",
        "http:///hub.test",
        "http://user:password@hub.test",
        "http://hub.test?query",
        "http://hub.test#fragment",
        "http://hub.test:99999",
        "http://hub.test/a\\b",
        "http://hub .test",
        "https://hub.test/x y",
    ] {
        let error = parse_login_hub_url(invalid).unwrap_err();
        assert!(!error.contains(invalid), "error echoed the input URL");
    }
}

#[test]
fn hub_key_may_be_blank_or_contain_only_visible_ascii() {
    for valid in ["", "  ", "abc-123_XYZ"] {
        assert!(valid_login_hub_key(valid), "{valid:?}");
    }
    for invalid in ["ab cd", "ab\tcd", "ab\ncd", "clé", "ab\x01cd"] {
        assert!(!valid_login_hub_key(invalid), "{invalid:?}");
    }
}

#[test]
fn hub_routes_without_local_credential_and_local_key_takes_precedence() {
    let mut env = env("http://hub.test");
    let config = resolve_provider_config(&env).unwrap();
    assert_eq!(config.hub.unwrap().base_url, "http://hub.test");
    assert_eq!(config.selection.provider, ProviderId::DeepSeek);
    assert_eq!(
        config.credential.unwrap().secret.expose(),
        "operator-test-key"
    );

    env.vars
        .insert("DEEPSEEK_API_KEY".into(), "local-test-key".into());
    let config = resolve_provider_config(&env).unwrap();
    assert!(config.hub.is_none());
    assert!(config.readiness().ok);
    assert_eq!(config.credential.unwrap().secret.expose(), "local-test-key");
}

#[cfg(any(unix, windows))]
#[test]
fn hub_uses_operator_key_file_when_env_key_is_absent() {
    let dir = tempfile::tempdir().unwrap();
    use std::io::Write;
    let path = dir.path().join(OPERATOR_KEY_FILE);
    #[cfg(unix)]
    let mut file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .unwrap()
    };
    #[cfg(windows)]
    let mut file = ocean_observatory::auth::windows_file::create(&path).unwrap();
    file.write_all(b"shared-key\n").unwrap();
    drop(file);
    let mut env = env("http://hub.test");
    env.vars.remove(LOGIN_HUB_KEY_ENV);
    env.vars
        .insert("OCEAN_CONFIG_DIR".into(), dir.path().display().to_string());
    let credential = resolve_provider_config(&env).unwrap().credential.unwrap();
    assert_eq!(credential.secret.expose(), "shared-key");
}

#[test]
fn hub_excludes_native_cli_and_codex() {
    let mut env = env("http://hub.test");
    for model in ["grok", "cursor", "antigravity/auto", "gpt-6-astra"] {
        env.vars.insert("OCEAN_MODEL".into(), model.into());
        let config = resolve_provider_config(&env).unwrap();
        assert!(config.hub.is_none(), "{model}");
        assert!(config.credential.is_none(), "{model}");
    }
}

/// The routes after `failed`, when the turn permits all of them or none.
fn fallbacks(env: &ProviderEnv, failed: &ProviderConfig, permitted: bool) -> Vec<ProviderConfig> {
    turn_fallback_candidates(env, std::slice::from_ref(failed), None, false, |_| {
        permitted
    })
}

#[test]
fn hub_unreachable_is_unready_and_uses_available_local_fallback() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let mut env = env(&origin);
    env.vars
        .insert(ENV_PROVIDER_FALLBACK.into(), "gemini-2.0-flash".into());
    let config = resolve_provider_config(&env).unwrap();
    let readiness = config.readiness();
    assert!(!readiness.ok);
    assert_eq!(
        readiness.unready.unready_reason,
        Some(UnreadyReason::LoginHubUnavailable)
    );
    assert!(readiness.error.unwrap().to_string().contains(&origin));
    assert!(fallbacks(&env, &config, true).is_empty());

    env.vars
        .insert("XAI_API_KEY".into(), "local-xai-key".into());
    let fallback = fallbacks(&env, &config, true);
    assert_eq!(fallback.len(), 1);
    assert_eq!(fallback[0].selection.provider, ProviderId::Xai);
    assert!(fallback[0].hub.is_none());
    assert!(fallbacks(&env, &config, false).is_empty());
}

#[test]
fn hub_health_uses_get_and_caches_success_for_fallbacks() {
    use std::io::{BufRead, BufReader, Write};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}/ocean", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        conn.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut reader = BufReader::new(&mut conn);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert_eq!(line, "GET /ocean/health HTTP/1.1\r\n");
        loop {
            line.clear();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            assert!(!line.to_ascii_lowercase().starts_with("authorization:"));
        }
        conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
            .unwrap();
    });
    let mut env = env(&origin);
    env.vars
        .insert(ENV_PROVIDER_FALLBACK.into(), "gemini-2.0-flash".into());
    let config = resolve_provider_config(&env).unwrap();
    assert!(config.readiness().ok);
    server.join().unwrap();
    let fallback = fallbacks(&env, &config, true);
    assert_eq!(fallback.len(), 1);
    assert_eq!(fallback[0].hub.as_ref().unwrap().base_url, origin);
    assert!(fallback[0].readiness().ok);
}
