//! `ocean doctor walls`: what the walls around the factory's commands saw. It reads the
//! file that the daemon writes.

use std::process::ExitCode;

use anyhow::{Context, Result};
use ocean_agent::walls::WallRecord;
use ocean_agent::{Settings, Walls};
use ocean_store::places::{self, Places};

use crate::{ago, span};

pub(super) fn show(json: bool) -> Result<ExitCode> {
    let places = super::places()?;
    let file = places::walls(&places.state, &places.config)?.join("record.json");
    let record = WallRecord::load(&file).with_context(|| format!("reading {}", file.display()))?;
    if json {
        println!("{}", serde_json::to_string_pretty(&record)?);
    } else {
        print!("{}", text(&record, is_on(&places)));
    }
    Ok(ExitCode::SUCCESS)
}

fn is_on(places: &Places) -> bool {
    let settings = Settings::at_next_start(&places.config, &places.state);
    settings.config.walls.factory == Walls::Record
}

fn text(record: &WallRecord, is_on: bool) -> String {
    let mut text = String::new();
    if !is_on {
        text += "Nothing is recorded: `factory` in [walls] of ocean.toml is off.\n";
    } else if let Some(problem) = &record.problem {
        text += &format!("Nothing is recorded: {problem}.\n");
    }
    let (Some(since), Some(until)) = (record.since, record.until) else {
        if text.is_empty() {
            text += "Nothing is recorded yet. Restart the daemon, which reads ocean.toml then, \
                     and look again after a minute.\n";
        }
        return text;
    };
    let time = format!(
        "Walls were recorded for {} in all, first {} and last {}.\n",
        span(record.seconds as i64 / 60),
        ago(since),
        ago(until)
    );
    if record.deeds.is_empty() {
        if record.problem.is_none() {
            text += "Nothing would have been blocked. ";
        }
        return text + &time;
    }
    text = text + "A wall would have blocked this. " + &time + "\n";
    let mut deeds: Vec<_> = record.deeds.iter().collect();
    deeds.sort_by_key(|(_, times)| std::cmp::Reverse(*times));
    for (deed, times) in deeds {
        let line = format!(
            "{times:>9}  {:<7}  {:<16}  {}",
            deed.what, deed.program, deed.whom
        );
        text = text + line.trim_end() + "\n";
    }
    if record.others > 0 {
        text += &format!("{:>9}  of other kinds\n", record.others);
    }
    text
}

#[cfg(test)]
mod tests {
    use chrono::{TimeDelta, Utc};
    use ocean_agent::walls::Deed;

    use super::*;

    #[test]
    fn the_most_frequent_comes_first() {
        let deed = |what: &str, program: &str, whom: &str| Deed {
            what: what.into(),
            program: program.into(),
            whom: whom.into(),
        };
        let mut record = WallRecord {
            since: Some(Utc::now() - TimeDelta::days(7)),
            until: Some(Utc::now()),
            seconds: 3 * 3600,
            deeds: [
                (deed("read", "node", "~"), 2),
                (deed("write", "cargo", "~/.cargo/bin"), 1200),
                (deed("signal", "bash", ""), 7),
            ]
            .into(),
            others: 4,
            ..WallRecord::default()
        };
        let shown = text(&record, true);
        let (first, table) = shown.split_once("\n\n").unwrap();
        assert_eq!(
            first,
            "A wall would have blocked this. \
             Walls were recorded for 3 hours in all, first 7 days ago and last just now."
        );
        assert_eq!(
            table,
            "     1200  write    cargo             ~/.cargo/bin\n\
             \x20       7  signal   bash\n\
             \x20       2  read     node              ~\n\
             \x20       4  of other kinds\n"
        );
        assert!(text(&record, false).starts_with("Nothing is recorded: `factory`"));
        record.problem = Some("no log".into());
        assert!(text(&record, true).starts_with("Nothing is recorded: no log.\n"));
    }

    #[test]
    fn an_empty_record_says_why() {
        let empty = WallRecord::default();
        assert!(text(&empty, true).contains("Restart the daemon"));
        assert!(!text(&empty, false).contains("Restart the daemon"));
        let never = WallRecord {
            problem: Some("no log".into()),
            ..empty.clone()
        };
        assert_eq!(text(&never, true), "Nothing is recorded: no log.\n");
        let mut quiet = WallRecord {
            since: Some(Utc::now()),
            until: Some(Utc::now()),
            ..empty
        };
        assert!(text(&quiet, true).starts_with("Nothing would have been blocked. Walls were"));
        quiet.problem = never.problem;
        let shown = text(&quiet, true);
        assert!(
            shown.starts_with("Nothing is recorded: no log.\nWalls were"),
            "{shown}"
        );
    }
}
