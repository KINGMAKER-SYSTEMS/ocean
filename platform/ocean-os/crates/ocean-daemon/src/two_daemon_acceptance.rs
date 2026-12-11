//! Child entry point for docs/multiplayer-two-daemon.py. Never in a production binary.

#[test]
#[ignore = "started only by the isolated two-daemon acceptance script"]
fn child() {
    assert_eq!(std::env::var("OCEAN_TEST_TWO_DAEMON").as_deref(), Ok("1"));
    super::main().expect("candidate daemon failed");
}

#[tokio::test]
async fn fixture_listener_only_accepts_nonzero_loopback() {
    let _guard = super::tests::process_env_guard_async().await;
    let _restore = super::tests::TestEnvRestore::capture(&["OCEAN_TEST_TWO_DAEMON"]);
    std::env::set_var("OCEAN_TEST_TWO_DAEMON", "1");
    for address in ["127.0.0.1:1", "[::1]:1"] {
        assert!(super::room_listener_sources(address.parse().unwrap())
            .await
            .is_ok());
    }
    for address in ["127.0.0.1:0", "[::1]:0", "0.0.0.0:4781", "100.64.1.2:4781"] {
        assert!(super::room_listener_sources(address.parse().unwrap())
            .await
            .is_err());
    }
}
