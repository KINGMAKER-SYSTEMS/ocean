//! Child entry point for docs/multiplayer-two-daemon.py. Never in a production binary.

#[test]
#[ignore = "started only by the isolated two-daemon acceptance script"]
fn child() {
    assert_eq!(std::env::var("OCEAN_TEST_TWO_DAEMON").as_deref(), Ok("1"));
    super::main().expect("candidate daemon failed");
}
