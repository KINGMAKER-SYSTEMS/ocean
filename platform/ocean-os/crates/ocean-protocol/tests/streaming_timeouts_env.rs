//! This integration test runs in its own process so it can change both timeout
//! environment variables sequentially without racing other tests.

use std::{env, time::Duration};

use ocean_protocol::http::StreamingTimeouts;

#[test]
fn streaming_timeouts_from_env_use_valid_overrides_and_fall_back_to_defaults() {
    const CONNECT: &str = "OCEAN_PROVIDER_CONNECT_SECS";
    const STALL: &str = "OCEAN_PROVIDER_STALL_SECS";
    let defaults = StreamingTimeouts::default();

    env::remove_var(CONNECT);
    env::remove_var(STALL);
    assert_eq!(StreamingTimeouts::from_env(), defaults);

    env::set_var(CONNECT, "7");
    env::set_var(STALL, "90");
    assert_eq!(
        StreamingTimeouts::from_env(),
        StreamingTimeouts {
            connect: Duration::from_secs(7),
            stall: Duration::from_secs(90),
        }
    );

    for invalid in ["0", "", "abc"] {
        env::set_var(CONNECT, invalid);
        env::set_var(STALL, invalid);
        assert_eq!(
            StreamingTimeouts::from_env(),
            defaults,
            "expected defaults for {invalid:?}"
        );
    }

    env::set_var(CONNECT, " 12 ");
    env::set_var(STALL, " 12 ");
    assert_eq!(
        StreamingTimeouts::from_env(),
        StreamingTimeouts {
            connect: Duration::from_secs(12),
            stall: Duration::from_secs(12),
        }
    );

    env::remove_var(CONNECT);
    env::remove_var(STALL);
}
