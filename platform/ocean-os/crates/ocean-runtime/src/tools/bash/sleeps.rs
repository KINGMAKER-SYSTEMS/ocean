//! Commands that begin with a sleep.

use std::time::Duration;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Sleep {
    pub(super) time: Duration,
    /// Whether the command does nothing else.
    pub(super) is_all: bool,
}

impl Sleep {
    /// The sleep at the start of a command. `None` too when it is not clear that the rest
    /// waits for it.
    pub(super) fn of(command: &str) -> Option<Self> {
        const BLANK: [char; 2] = [' ', '\t'];
        let word = command.trim().strip_prefix("sleep")?;
        let time = word.trim_start_matches(BLANK);
        if time.len() == word.len() {
            return None;
        }
        let end = time.find(|c: char| !c.is_ascii_digit() && c != '.');
        let (number, rest) = time.split_at(end.unwrap_or(time.len()));
        let units = [('s', 1.0), ('m', 60.0), ('h', 3_600.0), ('d', 86_400.0)];
        let unit = units.iter().find(|(unit, _)| rest.starts_with(*unit));
        let (seconds, rest) = unit.map_or((1.0, rest), |(_, seconds)| (*seconds, &rest[1..]));
        let rest = rest.trim_start_matches(BLANK);
        let ends = ["&&", ";", "\n"].iter().any(|end| rest.starts_with(end));
        if !rest.is_empty() && !ends {
            return None;
        }
        let time = number.parse::<f64>().ok()? * seconds;
        Some(Self {
            time: Duration::try_from_secs_f64(time).ok()?,
            is_all: rest.trim_start_matches(';').trim().is_empty(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_command_that_begins_with_a_sleep_is_known() {
        for (command, seconds, is_all) in [
            ("sleep 300", 300, true),
            ("  sleep\t5m ;\n", 300, true),
            ("sleep 0.5h", 1_800, true),
            ("sleep 300; tail log", 300, false),
            ("sleep 300 && curl localhost", 300, false),
            ("sleep 2d\ncat a", 172_800, false),
        ] {
            let time = Duration::from_secs(seconds);
            assert_eq!(
                Sleep::of(command),
                Some(Sleep { time, is_all }),
                "{command}"
            );
        }
        for command in [
            "sleep",
            "sleepy 300",
            "sleep 300 &",
            "sleep 300 & wait",
            "sleep 300 || echo no",
            "sleep 300 | cat",
            "sleep 300 10",
            "sleep $n",
            "sleep 1.2.3",
            "sleep 300x",
            "sleep 300 > out",
            "echo a; sleep 300",
            "sleep 99999999999999999999999",
        ] {
            assert_eq!(Sleep::of(command), None, "{command}");
        }
    }
}
