//! Reads `usage.db` while the daemon writes to it.

use std::path::Path;

use anyhow::Result;
use ocean_core::usage::{LimitReading, Tokens};
use ocean_core::usage_answers::{UsageBy, UsageGroup, UsageReport, UsageSums};
use rusqlite::{Connection, OpenFlags, Row, ToSql};

use super::{oldest_row_ms, DAY_MS, USAGE_SCHEMA_VERSION};
use crate::{refuse_newer, BUSY_TIMEOUT};

/// How many groups a report names.
const MOST_GROUPS: usize = 1_000;

/// The columns that a report can be sorted by, in the order of [`group`].
const NAMES: [&str; 6] = ["provider", "model", "login", "pays", "client", "session"];

/// The rows, each with what it counts under the names that `days` has.
const ROWS: &str = concat!(
    "(SELECT provider, model, login, pays, client, session, ",
    counts!(),
    " FROM requests WHERE at_ms >= :since)"
);
const ROWS_OF_A_CHAT: &str = concat!(
    "(SELECT provider, model, login, pays, client, session, ",
    counts!(),
    " FROM requests WHERE at_ms >= :since AND session = :session)"
);
const DAYS: &str = "days WHERE day >= date(:since / 1000, 'unixepoch')";

/// The limit numbers of one login. All numbers of a [`LimitReading`] came with the
/// same answer.
#[derive(Debug, PartialEq)]
pub struct LoginReadings {
    pub provider: String,
    pub login: Option<String>,
    pub readings: Vec<LimitReading>,
}

pub struct UsageReader(Connection);

impl UsageReader {
    /// Opens `path`, which must exist. A file of a newer Ocean is refused.
    pub fn open(path: &Path) -> Result<Self> {
        refuse_newer(path, USAGE_SCHEMA_VERSION)?;
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path, flags)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        Ok(Self(conn))
    }

    /// What the requests since `since_ms` add up to, all of them or those of one chat.
    ///
    /// Only the rows know their chat and their time of day. For a time from which rows
    /// are gone, the sums of whole days answer instead, unless chats are asked for.
    pub fn report(
        &self,
        by: UsageBy,
        since_ms: i64,
        session: Option<&str>,
        now_ms: i64,
    ) -> Result<UsageReport> {
        let (since_ms, oldest) = (since_ms.max(0), oldest_row_ms(now_ms));
        let (source, since_ms) = if session.is_some() {
            (ROWS_OF_A_CHAT, since_ms.max(oldest))
        } else if by == UsageBy::Session {
            (ROWS, since_ms.max(oldest))
        } else if since_ms >= oldest {
            (ROWS, since_ms)
        } else {
            (DAYS, since_ms.div_euclid(DAY_MS) * DAY_MS)
        };
        let sorted_by: &[&str] = match by {
            UsageBy::Model => &["provider", "model"],
            UsageBy::Login => &["provider", "login", "pays"],
            UsageBy::Client => &["client"],
            UsageBy::Session => &["session"],
        };
        let names = NAMES.map(|name| match sorted_by.contains(&name) {
            true => format!("nullif({name}, '')"),
            false => "NULL".to_owned(),
        });
        let query = format!(
            "SELECT {}, sum(requests), sum(failed), sum(unknown_tokens), sum(unknown_cost),
                sum(fresh), sum(cached), sum(written), sum(output), sum(reasoning),
                sum(total_ms), sum(nano_usd)
             FROM {source} GROUP BY 1, 2, 3, 4, 5, 6 ORDER BY 17 DESC, 7 DESC",
            names.join(", ")
        );
        let mut values: Vec<(&str, &dyn ToSql)> = vec![(":since", &since_ms)];
        if let Some(session) = &session {
            values.push((":session", session));
        }
        let mut query = self.0.prepare(&query)?;
        let groups = query.query_map(&values[..], group)?;
        let mut groups = groups.collect::<rusqlite::Result<Vec<_>>>()?;
        let mut total = UsageSums::default();
        for group in &groups {
            total += &group.sums;
        }
        let left_out = groups.len().saturating_sub(MOST_GROUPS);
        groups.truncate(MOST_GROUPS);
        Ok(UsageReport {
            by,
            since_ms,
            total,
            groups,
            left_out,
        })
    }

    /// The last number of each limit header, for each login that had any.
    pub fn limits(&self) -> Result<Vec<LoginReadings>> {
        let mut query = self.0.prepare(
            "SELECT provider, nullif(login, ''), name, value, at_ms FROM limits
             ORDER BY provider, login, at_ms, name",
        )?;
        let mut rows = query.query([])?;
        let mut logins: Vec<LoginReadings> = vec![];
        while let Some(row) = rows.next()? {
            let (provider, login) = (row.get(0)?, row.get(1)?);
            let (number, at_ms) = ((row.get(2)?, row.get(3)?), row.get(4)?);
            let same = |last: &&mut LoginReadings| last.provider == provider && last.login == login;
            let readings = match logins.last_mut().filter(same) {
                Some(last) => &mut last.readings,
                None => {
                    logins.push(LoginReadings {
                        provider,
                        login,
                        readings: vec![],
                    });
                    &mut logins.last_mut().expect("just added").readings
                }
            };
            match readings.last_mut().filter(|last| last.at_ms == at_ms) {
                Some(last) => last.numbers.push(number),
                None => readings.push(LimitReading {
                    at_ms,
                    numbers: vec![number],
                }),
            }
        }
        Ok(logins)
    }
}

fn group(row: &Row) -> rusqlite::Result<UsageGroup> {
    let (requests, unknown_tokens, unknown_cost) = (row.get(6)?, row.get(8)?, row.get(9)?);
    let tokens = Tokens {
        fresh: row.get(10)?,
        cached: row.get(11)?,
        written: row.get(12)?,
        output: row.get(13)?,
        reasoning: row.get(14)?,
    };
    let nano_usd = row.get(16)?;
    Ok(UsageGroup {
        provider: row.get(0)?,
        model: row.get(1)?,
        login: row.get(2)?,
        pays: row.get(3)?,
        client: row.get(4)?,
        session: row.get(5)?,
        sums: UsageSums {
            requests,
            failed: row.get(7)?,
            tokens: (unknown_tokens < requests).then_some(tokens),
            unknown_tokens,
            nano_usd: (unknown_cost < requests).then_some(nano_usd),
            unknown_cost,
            total_ms: row.get(15)?,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::super::tests::{answered, refused, NOON};
    use super::*;
    use crate::usage::{UsageDatabase, KEEP_ROWS_DAYS};
    use ocean_core::usage::ModelRequest;

    /// A request of the chat `session` with `label`, at `cost`.
    fn request(session: &str, label: &str, cost: i64, at_ms: i64) -> ModelRequest {
        let mut request = answered(at_ms);
        request.asker.session = Some(session.into());
        request.login.label = Some(label.into());
        request.cost.as_mut().unwrap().nano_usd = cost;
        request
    }

    fn saved(requests: &[ModelRequest]) -> (tempfile::TempDir, UsageDatabase, UsageReader) {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("usage.db");
        let mut database = UsageDatabase::open(&path).unwrap();
        database.save(requests, NOON).unwrap();
        let reader = UsageReader::open(&path).unwrap();
        (folder, database, reader)
    }

    #[test]
    fn a_report_is_the_sum_of_the_rows() {
        let mut other_model = request("b", "work", 7, NOON);
        other_model.model = "claude-haiku-5-5".into();
        other_model.asker.client = None;
        let rows = [
            request("a", "main", 100, NOON),
            request("a", "work", 20, NOON + 1),
            other_model,
            refused(NOON + 2),
            request("a", "main", 1_000, NOON - 1),
        ];
        let (_folder, _database, reader) = saved(&rows);
        let count = |by, session| reader.report(by, NOON, session, NOON).unwrap();
        let sums = |report: &UsageReport| {
            let sums = report.groups.iter().map(|group| {
                let names = [
                    &group.model,
                    &group.login,
                    &group.pays,
                    &group.client,
                    &group.session,
                ];
                let names = names.into_iter().flatten().cloned().collect::<Vec<_>>();
                (names.join(" "), group.sums.requests, group.sums.nano_usd)
            });
            sums.collect::<Vec<_>>()
        };
        let expect = |rows: &[(&str, u64, Option<i64>)]| {
            let rows = rows.iter().map(|row| (row.0.to_owned(), row.1, row.2));
            rows.collect::<Vec<_>>()
        };

        let report = count(UsageBy::Model, None);
        let models = [
            ("claude-opus-5-6", 3, Some(120)),
            ("claude-haiku-5-5", 1, Some(7)),
        ];
        assert_eq!(sums(&report), expect(&models));
        assert_eq!(report.groups[0].provider.as_deref(), Some("claude-code"));
        let one = answered(NOON).tokens.unwrap();
        let expected = UsageSums {
            requests: 4,
            failed: 1,
            tokens: Some(Tokens {
                fresh: 3 * one.fresh,
                cached: 3 * one.cached,
                written: 3 * one.written,
                output: 3 * one.output,
                reasoning: 0,
            }),
            unknown_tokens: 1,
            nano_usd: Some(127),
            unknown_cost: 1,
            total_ms: 4 * 900,
        };
        assert_eq!(report.total, expected);
        assert_eq!((report.since_ms, report.left_out), (NOON, 0));

        let logins = [("main plan", 2, Some(100)), ("work plan", 2, Some(27))];
        assert_eq!(sums(&count(UsageBy::Login, None)), expect(&logins));
        let clients = [("ocean-tui", 3, Some(120)), ("", 1, Some(7))];
        assert_eq!(sums(&count(UsageBy::Client, None)), expect(&clients));
        // What nobody knows is not zero.
        let chats = [("a", 2, Some(120)), ("b", 1, Some(7)), ("chat", 1, None)];
        let report = count(UsageBy::Session, None);
        assert_eq!(sums(&report), expect(&chats));
        assert_eq!(report.groups[2].sums.tokens, None);

        let logins = [("main plan", 1, Some(100)), ("work plan", 1, Some(20))];
        let report = count(UsageBy::Login, Some("a"));
        assert_eq!(sums(&report), expect(&logins));
        assert_eq!(report.total.nano_usd, Some(120));
        let nobody = count(UsageBy::Login, Some("nobody"));
        assert_eq!((nobody.total, nobody.groups), Default::default());
    }

    /// Both ways to count are asked for the same requests.
    #[test]
    fn days_answer_for_a_time_whose_rows_are_gone() {
        let mut nameless = request("a", "main", 3, NOON);
        nameless.login.label = None;
        let rows = [
            nameless,
            request("a", "main", 5, NOON),
            refused(NOON),
            request("a", "main", 100, NOON - DAY_MS),
        ];
        let (_folder, mut database, reader) = saved(&rows);
        let later = NOON + KEEP_ROWS_DAYS * DAY_MS;
        let morning = NOON.div_euclid(DAY_MS) * DAY_MS;
        for by in [UsageBy::Model, UsageBy::Login, UsageBy::Client] {
            let from_rows = reader.report(by, morning, None, NOON).unwrap();
            assert_eq!(from_rows.total.nano_usd, Some(8));
            let from_days = reader.report(by, NOON, None, later + DAY_MS).unwrap();
            assert_eq!(from_days, from_rows, "the day begins at midnight");
        }
        database.save(&[], later + DAY_MS).unwrap();
        let all = reader.report(UsageBy::Model, i64::MIN, None, later + DAY_MS);
        let all = all.unwrap();
        assert_eq!((all.since_ms, all.total.nano_usd), (0, Some(108)));

        // A chat is only in the rows, and the answer says where they begin.
        let chats = reader.report(UsageBy::Session, 0, None, later + DAY_MS);
        let chats = chats.unwrap();
        assert_eq!(
            (chats.since_ms, chats.total.requests),
            (morning + DAY_MS, 0)
        );
    }

    #[test]
    fn a_report_names_the_most_expensive_groups_and_counts_all() {
        let chats = MOST_GROUPS as i64 + 2;
        let rows = (1..=chats).map(|cost| request(&format!("chat {cost}"), "main", cost, NOON));
        let (_folder, _database, reader) = saved(&rows.collect::<Vec<_>>());
        let report = reader.report(UsageBy::Session, 0, None, NOON).unwrap();
        assert_eq!((report.groups.len(), report.left_out), (MOST_GROUPS, 2));
        assert_eq!(report.groups[0].sums.nano_usd, Some(chats));
        assert_eq!(report.total.nano_usd, Some(chats * (chats + 1) / 2));
    }

    #[test]
    fn the_newest_number_of_each_limit_stays() {
        let reading = |later, numbers: &[(&str, f64)]| LimitReading {
            at_ms: NOON + later,
            numbers: numbers.iter().map(|it| (it.0.to_owned(), it.1)).collect(),
        };
        let with = |label: Option<&str>, limits| {
            let mut request = answered(NOON);
            request.login.label = label.map(str::to_owned);
            request.limits = Some(limits);
            request
        };
        let (_folder, mut database, reader) = saved(&[
            with(Some("main"), reading(20, &[("5h", 0.5), ("7d", 0.25)])),
            // Its answer came earlier, and it ended later.
            with(Some("main"), reading(10, &[("5h", 0.25), ("old", 1.0)])),
            with(Some("work"), reading(20, &[("5h", 0.75)])),
            with(None, reading(5, &[("5h", 1.0)])),
            answered(NOON),
        ]);
        let login = |login: Option<&str>, readings: &[LimitReading]| LoginReadings {
            provider: "claude-code".into(),
            login: login.map(str::to_owned),
            readings: readings.to_vec(),
        };
        assert_eq!(
            reader.limits().unwrap(),
            [
                login(None, &[reading(5, &[("5h", 1.0)])]),
                login(
                    Some("main"),
                    &[
                        reading(10, &[("old", 1.0)]),
                        reading(20, &[("5h", 0.5), ("7d", 0.25)])
                    ]
                ),
                login(Some("work"), &[reading(20, &[("5h", 0.75)])]),
            ]
        );
        database
            .save(&[], NOON + (KEEP_ROWS_DAYS + 1) * DAY_MS)
            .unwrap();
        assert_eq!(reader.limits().unwrap(), []);
    }

    /// Someone signs in with another account under the same label.
    #[test]
    fn the_first_answer_of_another_login_ends_the_limits_of_the_one_before() {
        let with = |key: &str, later, names: &[&str]| {
            let mut request = answered(NOON);
            request.login.key = Some(key.into());
            request.limits = Some(LimitReading {
                at_ms: NOON + later,
                numbers: names.iter().map(|name| ((*name).into(), 0.5)).collect(),
            });
            request
        };
        let names = |reader: &UsageReader| {
            let logins = reader.limits().unwrap();
            let readings = logins.into_iter().flat_map(|login| login.readings);
            let numbers = readings.flat_map(|reading| reading.numbers);
            numbers.map(|(name, _)| name).collect::<Vec<_>>()
        };
        let before = [
            with("old", 10, &["7d", "7d_opus"]),
            with("old", 20, &["7d"]),
        ];
        let (_folder, mut database, reader) = saved(&before);
        assert_eq!(names(&reader), ["7d_opus", "7d"]);
        database.save(&[with("new", 30, &["5h"])], NOON).unwrap();
        assert_eq!(names(&reader), ["5h"]);
        // Its answer came before the change, and it ends only now.
        database.save(&[with("old", 25, &["7d"])], NOON).unwrap();
        assert_eq!(names(&reader), ["5h"]);
    }

    #[test]
    fn a_missing_file_is_not_made_and_one_of_a_newer_ocean_is_refused() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("usage.db");
        assert!(UsageReader::open(&path).is_err());
        assert!(!path.exists());
        let conn = Connection::open(&path).unwrap();
        let newer = USAGE_SCHEMA_VERSION + 1;
        conn.pragma_update(None, "user_version", newer).unwrap();
        let refusal = UsageReader::open(&path).err().unwrap().to_string();
        assert!(refusal.contains("newer Ocean"), "{refusal}");
    }
}
