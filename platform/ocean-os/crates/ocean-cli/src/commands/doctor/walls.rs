//! `ocean doctor walls`: what the walls around the factory's commands saw. It reads the
//! file that the daemon writes.

use std::process::ExitCode;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use ocean_agent::walls::WallRecord;
use ocean_agent::{Settings, Walls};
use ocean_store::places::{self, Places};

use crate::ago;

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
    let Some(since) = record.since else {
        if is_on {
            text += "Nothing is recorded yet. Restart the daemon, which reads ocean.toml then.\n";
        }
        return text;
    };
    if record.deeds.is_empty() {
        return text + "Nothing would have been blocked. " + &began(since);
    }
    text = text + "A wall would have blocked this. " + &began(since) + "\n";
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

fn began(since: DateTime<Utc>) -> String {
    format!("The first look was {}.\n", ago(since))
}

#[cfg(test)]
mod tests {
    use chrono::TimeDelta;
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
            since: Some(Utc::now() - TimeDelta::days(3)),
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
        assert!(
            first.starts_with("A wall would have blocked this"),
            "{first}"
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
        let quiet = WallRecord {
            since: Some(Utc::now()),
            ..empty
        };
        assert!(text(&quiet, true).starts_with("Nothing would have been blocked"));
    }
}
