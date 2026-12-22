//! Edge cases of the graduated-recall warn path (`Revoker::warn`) on titles
//! that are unknown, released, or revoked. Uses only the public escrow API.

use ocean_agent_sdk::AgentRole;
use ocean_longhouse::escrow::{
    RevokeAuthorization, RevokeError, Revoker, SqliteTitleRegistry, TitleStatus,
};
use uuid::Uuid;

#[test]
fn warn_on_unknown_title_is_unknown_title_error() {
    let mut reg = SqliteTitleRegistry::open_in_memory().unwrap();
    let revoker = Revoker::new();
    let key = revoker.key();
    let missing = Uuid::new_v4();

    assert_eq!(
        revoker.warn(&mut reg, Some(key.secret()), missing, "spoof"),
        Err(RevokeError::UnknownTitle(missing))
    );
}

#[test]
fn warn_on_released_title_is_ok_zero_and_strikes_unchanged() {
    let mut reg = SqliteTitleRegistry::open_in_memory().unwrap();
    let revoker = Revoker::new();
    let key = revoker.key();
    let (title, _secret) = reg
        .grant(Uuid::new_v4(), Uuid::new_v4(), AgentRole::Firekeeper, 0)
        .unwrap();

    // One strike while live, so the post-release count is 1 rather than 0.
    assert_eq!(
        revoker.warn(&mut reg, Some(key.secret()), title.title_id, "degraded"),
        Ok(1)
    );
    reg.release(title.title_id, 1).unwrap();

    assert_eq!(
        revoker.warn(&mut reg, Some(key.secret()), title.title_id, "degraded"),
        Ok(0)
    );
    let after = reg.lookup(title.title_id).unwrap().unwrap();
    assert_eq!(after.status, TitleStatus::Released);
    assert_eq!(after.strikes, 1);
}

#[test]
fn warn_on_revoked_title_is_ok_zero_and_strikes_unchanged() {
    let mut reg = SqliteTitleRegistry::open_in_memory().unwrap();
    let revoker = Revoker::new();
    let key = revoker.key();
    let (title, _secret) = reg
        .grant(Uuid::new_v4(), Uuid::new_v4(), AgentRole::Firekeeper, 0)
        .unwrap();

    assert_eq!(
        revoker.warn(&mut reg, Some(key.secret()), title.title_id, "degraded"),
        Ok(1)
    );
    revoker
        .revoke(
            &mut reg,
            Some(key.secret()),
            title.title_id,
            RevokeAuthorization::PolicyBreach {
                detail: "test".into(),
            },
            1,
        )
        .unwrap();

    assert_eq!(
        revoker.warn(&mut reg, Some(key.secret()), title.title_id, "degraded"),
        Ok(0)
    );
    let after = reg.lookup(title.title_id).unwrap().unwrap();
    assert_eq!(after.status, TitleStatus::Revoked);
    assert_eq!(after.strikes, 1);
}

#[test]
fn warn_with_wrong_key_on_unknown_title_is_unauthorized() {
    let mut reg = SqliteTitleRegistry::open_in_memory().unwrap();
    let revoker = Revoker::new();
    let missing = Uuid::new_v4();

    // Auth is checked before existence, so an unknown id leaks nothing.
    assert_eq!(
        revoker.warn(&mut reg, Some("not-the-key"), missing, "spoof"),
        Err(RevokeError::Unauthorized)
    );
}
