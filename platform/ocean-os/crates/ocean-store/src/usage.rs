//! `usage.db`: a row for each request to a model, what the requests of each day add
//! up to, and the last numbers that the providers gave for the limits of a login.
//!
//! It is a file of its own, so that no turn waits for it and nothing in `rooms.db`
//! does. The rows go after [`KEEP_ROWS_DAYS`], the sums stay.

use std::path::Path;

use anyhow::Result;
use ocean_core::usage::ModelRequest;
use rusqlite::{named_params, Connection};

use crate::{enforce_owner_only_db_mode, refuse_newer, BUSY_TIMEOUT};

pub use read::{LoginReadings, UsageReader};

/// The number of `usage.db`. Raise it only when an older Ocean cannot use the
/// file: that Ocean then leaves it alone.
pub const USAGE_SCHEMA_VERSION: i64 = 1;

pub const KEEP_ROWS_DAYS: i64 = 90;
const DAY_MS: i64 = 24 * 60 * 60 * 1_000;

/// A count that is NULL is not known, which is never the same as zero. In `days`
/// a name that is not known is empty, because NULL is no key.
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS requests (
    id INTEGER PRIMARY KEY,
    at_ms INTEGER NOT NULL,
    purpose TEXT NOT NULL,
    session TEXT,
    turn TEXT,
    round INTEGER,
    client TEXT,
    provider TEXT NOT NULL,
    login_key TEXT,
    login TEXT,
    pays TEXT,
    api TEXT NOT NULL,
    model TEXT NOT NULL,
    fresh INTEGER,
    cached INTEGER,
    written INTEGER,
    output INTEGER,
    reasoning INTEGER,
    first_token_ms INTEGER,
    total_ms INTEGER NOT NULL,
    tries INTEGER NOT NULL,
    nano_usd INTEGER,
    price_read_on TEXT,
    failure TEXT,
    status INTEGER,
    code TEXT,
    resets_at_ms INTEGER,
    request_id TEXT
);
CREATE INDEX IF NOT EXISTS requests_at ON requests (at_ms);
CREATE INDEX IF NOT EXISTS requests_session ON requests (session, at_ms);
CREATE TABLE IF NOT EXISTS days (
    day TEXT NOT NULL,
    provider TEXT NOT NULL,
    model TEXT NOT NULL,
    login TEXT NOT NULL,
    pays TEXT NOT NULL,
    client TEXT NOT NULL,
    purpose TEXT NOT NULL,
    requests INTEGER NOT NULL,
    failed INTEGER NOT NULL,
    unknown_tokens INTEGER NOT NULL,
    unknown_cost INTEGER NOT NULL,
    fresh INTEGER NOT NULL,
    cached INTEGER NOT NULL,
    written INTEGER NOT NULL,
    output INTEGER NOT NULL,
    reasoning INTEGER NOT NULL,
    total_ms INTEGER NOT NULL,
    nano_usd INTEGER NOT NULL,
    PRIMARY KEY (day, provider, model, login, pays, client, purpose)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS limits (
    provider TEXT NOT NULL,
    login TEXT NOT NULL,
    login_key TEXT NOT NULL,
    name TEXT NOT NULL,
    value REAL NOT NULL,
    at_ms INTEGER NOT NULL,
    PRIMARY KEY (provider, login, name)
) WITHOUT ROWID;
";

/// What one row of `requests` adds to a sum, in the order of `days`.
macro_rules! counts {
    () => {
        "1 AS requests, failure IS NOT NULL AS failed, fresh IS NULL AS unknown_tokens,
        nano_usd IS NULL AS unknown_cost, ifnull(fresh, 0) AS fresh,
        ifnull(cached, 0) AS cached, ifnull(written, 0) AS written,
        ifnull(output, 0) AS output, ifnull(reasoning, 0) AS reasoning, total_ms,
        ifnull(nano_usd, 0) AS nano_usd"
    };
}

// After the macro, which it uses.
mod read;

const ADD_ROW: &str = "
INSERT INTO requests (
    at_ms, purpose, session, turn, round, client, provider, login_key, login, pays,
    api, model, fresh, cached, written, output, reasoning, first_token_ms, total_ms,
    tries, nano_usd, price_read_on, failure, status, code, resets_at_ms, request_id
) VALUES (
    :at_ms, :purpose, :session, :turn, :round, :client, :provider, :login_key, :login,
    :pays, :api, :model, :fresh, :cached, :written, :output, :reasoning,
    :first_token_ms, :total_ms, :tries, :nano_usd, :price_read_on, :failure, :status,
    :code, :resets_at_ms, :request_id
)";

/// Adds the row that [`ADD_ROW`] has just saved to the sums of its day, in UTC.
const ADD_TO_DAY: &str = concat!(
    "
INSERT INTO days
SELECT
    date(at_ms / 1000, 'unixepoch'), provider, model, ifnull(login, ''),
    ifnull(pays, ''), ifnull(client, ''), purpose, ",
    counts!(),
    "
FROM requests WHERE id = last_insert_rowid()
ON CONFLICT DO UPDATE SET
    requests = requests + 1,
    failed = failed + excluded.failed,
    unknown_tokens = unknown_tokens + excluded.unknown_tokens,
    unknown_cost = unknown_cost + excluded.unknown_cost,
    fresh = fresh + excluded.fresh,
    cached = cached + excluded.cached,
    written = written + excluded.written,
    output = output + excluded.output,
    reasoning = reasoning + excluded.reasoning,
    total_ms = total_ms + excluded.total_ms,
    nano_usd = nano_usd + excluded.nano_usd"
);

/// Another login can take over a label. Its first answer ends what was known of the
/// one before.
const FORGET_LOGIN_BEFORE: &str = "
DELETE FROM limits WHERE provider = :provider AND login = ifnull(:login, '')
    AND login_key <> ifnull(:login_key, '') AND at_ms <= :at_ms";

/// Requests end in another order than their answers came, also those of the login
/// that had the label before.
const SET_LIMIT: &str = "
INSERT INTO limits
SELECT :provider, ifnull(:login, ''), ifnull(:login_key, ''), :name, :value, :at_ms
WHERE NOT EXISTS (
    SELECT 1 FROM limits WHERE provider = :provider AND login = ifnull(:login, '')
        AND login_key <> ifnull(:login_key, '')
)
ON CONFLICT DO UPDATE SET value = excluded.value, at_ms = excluded.at_ms
WHERE excluded.at_ms >= at_ms";

/// The rows from this moment on are all kept.
fn oldest_row_ms(now_ms: i64) -> i64 {
    (now_ms.div_euclid(DAY_MS) - KEEP_ROWS_DAYS) * DAY_MS
}

pub struct UsageDatabase {
    conn: Connection,
    /// The day, counted from 1970, on which old rows were last removed.
    cleaned_on: Option<i64>,
}

impl UsageDatabase {
    /// Opens `path`, or makes it. A file of a newer Ocean is refused unchanged.
    pub fn open(path: &Path) -> Result<Self> {
        refuse_newer(path, USAGE_SCHEMA_VERSION)?;
        enforce_owner_only_db_mode(path)?;
        let conn = Connection::open(path)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        conn.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(()))?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.execute_batch(SCHEMA)?;
        conn.pragma_update(None, "user_version", USAGE_SCHEMA_VERSION)?;
        enforce_owner_only_db_mode(path)?;
        Ok(Self {
            conn,
            cleaned_on: None,
        })
    }

    /// Saves all of `requests` or none. The first call of a day removes the rows
    /// that are too old.
    pub fn save(&mut self, requests: &[ModelRequest], now_ms: i64) -> Result<()> {
        let today = now_ms.div_euclid(DAY_MS);
        let work = self.conn.transaction()?;
        {
            let mut add_row = work.prepare_cached(ADD_ROW)?;
            let mut add_to_day = work.prepare_cached(ADD_TO_DAY)?;
            let mut forget_login_before = work.prepare_cached(FORGET_LOGIN_BEFORE)?;
            let mut set_limit = work.prepare_cached(SET_LIMIT)?;
            for request in requests {
                let ModelRequest {
                    asker,
                    login,
                    tokens,
                    cost,
                    failure,
                    ..
                } = request;
                add_row.execute(named_params! {
                    ":at_ms": request.at_ms,
                    ":purpose": asker.purpose.as_str(),
                    ":session": asker.session,
                    ":turn": asker.turn,
                    ":round": asker.round,
                    ":client": asker.client,
                    ":provider": login.provider,
                    ":login_key": login.key,
                    ":login": login.label,
                    ":pays": login.pays.map(|pays| pays.as_str()),
                    ":api": request.api,
                    ":model": request.model,
                    ":fresh": tokens.map(|it| it.fresh as i64),
                    ":cached": tokens.map(|it| it.cached as i64),
                    ":written": tokens.map(|it| it.written as i64),
                    ":output": tokens.map(|it| it.output as i64),
                    ":reasoning": tokens.map(|it| it.reasoning as i64),
                    ":first_token_ms": request.first_token_ms.map(|ms| ms as i64),
                    ":total_ms": request.total_ms as i64,
                    ":tries": request.tries,
                    ":nano_usd": cost.as_ref().map(|it| it.nano_usd),
                    ":price_read_on": cost.as_ref().map(|it| &it.price_read_on),
                    ":failure": failure.as_ref().map(|it| it.class),
                    ":status": failure.as_ref().and_then(|it| it.status),
                    ":code": failure.as_ref().and_then(|it| it.code.as_ref()),
                    ":resets_at_ms": failure.as_ref().and_then(|it| it.resets_at_ms),
                    ":request_id": request.request_id,
                })?;
                add_to_day.execute([])?;
                if let Some(limits) = &request.limits {
                    forget_login_before.execute(named_params! {
                        ":provider": login.provider,
                        ":login": login.label,
                        ":login_key": login.key,
                        ":at_ms": limits.at_ms,
                    })?;
                    for (name, value) in &limits.numbers {
                        set_limit.execute(named_params! {
                            ":provider": login.provider,
                            ":login": login.label,
                            ":login_key": login.key,
                            ":name": name,
                            ":value": value,
                            ":at_ms": limits.at_ms,
                        })?;
                    }
                }
            }
            if self.cleaned_on != Some(today) {
                let oldest = [oldest_row_ms(now_ms)];
                work.execute("DELETE FROM requests WHERE at_ms < ?1", oldest)?;
                work.execute("DELETE FROM limits WHERE at_ms < ?1", oldest)?;
            }
        }
        work.commit()?;
        self.cleaned_on = Some(today);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocean_core::usage::{Asker, Cost, Login, Pays, Purpose, RequestFailure, Tokens};
    use rusqlite::types::Value;

    /// 2026-12-25 12:00 UTC.
    pub(super) const NOON: i64 = 1_798_200_000_000;

    pub(super) fn answered(at_ms: i64) -> ModelRequest {
        ModelRequest {
            at_ms,
            asker: Asker {
                session: Some("chat".into()),
                turn: Some("turn".into()),
                round: Some(2),
                ..Asker::new(Purpose::Turn).sent_by(Some("ocean-tui"))
            },
            login: Login {
                provider: "claude-code".into(),
                key: Some("claude-code:hash".into()),
                label: Some("main".into()),
                pays: Some(Pays::Plan),
            },
            api: "anthropic-messages".into(),
            model: "claude-opus-5-6".into(),
            tokens: Some(Tokens {
                fresh: 10,
                cached: 1_000,
                written: 100,
                output: 50,
                reasoning: 0,
            }),
            first_token_ms: Some(300),
            total_ms: 900,
            tries: 1,
            cost: Some(Cost {
                nano_usd: 1_740_000,
                price_read_on: "2026-12-25".into(),
            }),
            failure: None,
            request_id: Some("req_1".into()),
            limits: None,
        }
    }

    pub(super) fn refused(at_ms: i64) -> ModelRequest {
        ModelRequest {
            tokens: None,
            first_token_ms: None,
            tries: 3,
            cost: None,
            failure: Some(RequestFailure {
                class: "quota spent",
                status: Some(429),
                code: Some("usage_limit_reached".into()),
                resets_at_ms: Some(at_ms + 1_000),
            }),
            ..answered(at_ms)
        }
    }

    /// The columns of the only row of `query`.
    fn row(database: &UsageDatabase, query: &str) -> Vec<Value> {
        let mut query = database.conn.prepare(query).unwrap();
        let columns = query.column_count();
        let read = |row: &rusqlite::Row| (0..columns).map(|column| row.get(column)).collect();
        let mut rows: Vec<Vec<Value>> = query
            .query_map([], read)
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        rows.remove(0)
    }

    fn numbers(database: &UsageDatabase, query: &str) -> Vec<i64> {
        let number = |value: Value| match value {
            Value::Integer(number) => number,
            other => panic!("{other:?} in {query}"),
        };
        row(database, query).into_iter().map(number).collect()
    }

    #[test]
    fn a_request_is_one_row_and_what_is_not_known_stays_empty() {
        let folder = tempfile::tempdir().unwrap();
        let mut database = UsageDatabase::open(&folder.path().join("usage.db")).unwrap();
        database
            .save(&[answered(NOON), refused(NOON)], NOON)
            .unwrap();
        let text = |text: &str| Value::Text(text.into());
        assert_eq!(
            row(
                &database,
                "SELECT purpose, session, turn, round, client, provider, login_key, login,
                    pays, model, fresh, cached, written, output, first_token_ms, total_ms,
                    tries, nano_usd, price_read_on, failure, request_id
                 FROM requests WHERE failure IS NULL"
            ),
            [
                text("turn"),
                text("chat"),
                text("turn"),
                Value::Integer(2),
                text("ocean-tui"),
                text("claude-code"),
                text("claude-code:hash"),
                text("main"),
                text("plan"),
                text("claude-opus-5-6"),
                Value::Integer(10),
                Value::Integer(1_000),
                Value::Integer(100),
                Value::Integer(50),
                Value::Integer(300),
                Value::Integer(900),
                Value::Integer(1),
                Value::Integer(1_740_000),
                text("2026-12-25"),
                Value::Null,
                text("req_1"),
            ]
        );
        assert_eq!(
            row(
                &database,
                "SELECT fresh, output, nano_usd, failure, status, code, resets_at_ms, tries
                 FROM requests WHERE failure IS NOT NULL"
            ),
            [
                Value::Null,
                Value::Null,
                Value::Null,
                text("quota spent"),
                Value::Integer(429),
                text("usage_limit_reached"),
                Value::Integer(NOON + 1_000),
                Value::Integer(3),
            ]
        );
    }

    #[test]
    fn a_day_is_the_sum_of_its_rows_and_outlives_them() {
        const SUMS: &str = "sum(fresh), sum(cached), sum(written), sum(output),
            sum(total_ms), sum(nano_usd)";
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("usage.db");
        let mut database = UsageDatabase::open(&path).unwrap();
        let without_login = ModelRequest {
            login: Login {
                provider: "ollama".into(),
                key: None,
                label: None,
                pays: None,
            },
            ..answered(NOON)
        };
        let batch = [
            answered(NOON),
            answered(NOON + 1),
            refused(NOON),
            without_login.clone(),
            without_login,
        ];
        database.save(&batch, NOON).unwrap();
        let rows = numbers(&database, &format!("SELECT {SUMS} FROM requests"));
        assert_eq!(rows, [40, 4_000, 400, 200, 4_500, 6_960_000]);
        assert_eq!(
            numbers(&database, &format!("SELECT {SUMS} FROM days")),
            rows
        );
        assert_eq!(
            numbers(
                &database,
                "SELECT requests, failed, unknown_tokens, unknown_cost FROM days
                 WHERE provider = 'claude-code' AND day = '2026-12-25'"
            ),
            [3, 1, 1, 1]
        );
        assert_eq!(
            numbers(
                &database,
                "SELECT requests FROM days WHERE provider = 'ollama' AND login = ''"
            ),
            [2]
        );

        // The rows are kept for 90 whole days, also by a daemon that never stops.
        let last_day = NOON + KEEP_ROWS_DAYS * DAY_MS;
        database.save(&[], last_day).unwrap();
        let count = "SELECT count(*) FROM requests";
        assert_eq!(numbers(&database, count), [5]);
        database.save(&[], last_day + DAY_MS).unwrap();
        assert_eq!(numbers(&database, count), [0]);
        assert_eq!(
            numbers(&database, &format!("SELECT {SUMS} FROM days")),
            rows
        );
    }

    #[test]
    fn a_file_is_opened_again_and_one_of_a_newer_ocean_is_left_alone() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("usage.db");
        for expected in [1, 2] {
            let mut database = UsageDatabase::open(&path).unwrap();
            database.save(&[answered(NOON)], NOON).unwrap();
            assert_eq!(numbers(&database, "SELECT requests FROM days"), [expected]);
        }
        let newer = USAGE_SCHEMA_VERSION + 1;
        let conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "user_version", newer).unwrap();
        let refusal = UsageDatabase::open(&path).err().unwrap().to_string();
        assert!(refusal.contains("newer Ocean"), "{refusal}");
        assert_eq!(crate::database_version(&path).unwrap(), newer);
    }

    #[cfg(unix)]
    #[test]
    fn only_the_owner_can_read_it() {
        use std::os::unix::fs::PermissionsExt;
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("usage.db");
        let mut database = UsageDatabase::open(&path).unwrap();
        database.save(&[answered(NOON)], NOON).unwrap();
        for name in ["usage.db", "usage.db-wal", "usage.db-shm"] {
            let mode = std::fs::metadata(folder.path().join(name)).unwrap();
            assert_eq!(mode.permissions().mode() & 0o777, 0o600, "{name}");
        }
    }
}
