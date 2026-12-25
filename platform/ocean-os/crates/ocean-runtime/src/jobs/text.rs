//! What a model reads about a job.

use std::time::Duration;

use super::{End, Folder, How, Stream};
use crate::tools::bash::{SHOWN_BYTES, SHOWN_HEAD_BYTES, SHOWN_TAIL_BYTES};
use crate::tools::delete_guard::refused_to;

/// How much of a command names it.
const NAME_CHARS: usize = 200;

/// What a job has printed so far: a short stream whole, and both ends of a long one.
pub fn printed(folder: &Folder) -> String {
    let mut text = stream(folder, Stream::Out);
    let errors = stream(folder, Stream::Err);
    if !errors.is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str("[stderr]\n");
        text.push_str(&errors);
    }
    text
}

fn stream(folder: &Folder, stream: Stream) -> String {
    let total = folder.printed(stream);
    let head = folder.read(stream, 0, SHOWN_BYTES);
    if head.bytes.contains(&0) {
        return format!("[{total} bytes that are no text]\n");
    }
    let whole = head.bytes.len() as u64 == total;
    let text = String::from_utf8_lossy(&head.bytes);
    if whole {
        return text.into_owned();
    }
    let head = start(&text, SHOWN_HEAD_BYTES);
    let head = head.rfind('\n').map_or(head, |end| &head[..=end]);
    let from = total
        .saturating_sub(SHOWN_TAIL_BYTES as u64)
        .max(head.len() as u64);
    let tail = folder.read(stream, from, SHOWN_TAIL_BYTES);
    let tail = String::from_utf8_lossy(&tail.bytes);
    let tail = tail.trim_start_matches(char::REPLACEMENT_CHARACTER);
    // Begin with a whole line, unless that would hide most of this part.
    let line = tail.find('\n').filter(|at| *at < SHOWN_TAIL_BYTES / 2);
    let tail = &tail[line.map_or(0, |at| at + 1)..];
    let hidden = total.saturating_sub((head.len() + tail.len()) as u64);
    let line_break = if head.is_empty() || head.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    format!("{head}{line_break}[... {hidden} bytes not shown ...]\n{tail}")
}

/// The first `bytes` of a text, or one or two less if they end inside a character.
pub fn start(text: &str, bytes: usize) -> &str {
    let mut end = bytes.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The command in one short line.
pub fn name(command: &str) -> String {
    let line = command.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(NAME_CHARS) {
        Some((cut, _)) => format!("`{}…`", &line[..cut]),
        None => format!("`{line}`"),
    }
}

/// Where all that a job prints is.
pub fn log(folder: &Folder) -> String {
    let path = folder.path().display();
    format!("full output: {path}/out and {path}/err")
}

pub fn duration(time: Duration) -> String {
    match time.as_secs() {
        secs @ ..60 => format!("{secs} s"),
        secs @ ..3600 => format!("{} min {} s", secs / 60, secs % 60),
        secs => format!("{} h {} min", secs / 3600, secs / 60 % 60),
    }
}

/// How a job ended, in a few words. `None` when its runner is gone and said nothing.
pub fn ending(end: Option<&End>) -> String {
    let Some(End { how, shell, .. }) = end else {
        return "is lost: the program that watched it is gone. Nobody knows how far it got, \
                and parts of it may still run"
            .into();
    };
    let exit = shell
        .as_ref()
        .map(|exit| format!("exit {}{}", exit.code, exit.note));
    match (how, exit) {
        (How::Ended, Some(exit)) => format!("ended: {exit}"),
        (How::Ended, None) => "ended".into(),
        (How::Stopped, _) => "was stopped".into(),
        (How::TimedOut, _) => "was killed, because its time was up".into(),
        (How::NotStarted(why), _) => format!("did not start: {why}"),
    }
}

/// The result of a job for the chat that it belongs to.
pub fn result(
    number: i64,
    command: &str,
    folder: &Folder,
    end: Option<&End>,
    took: Duration,
) -> String {
    let (name, ending) = (name(command), ending(end));
    let (took, log) = (duration(took), log(folder));
    let mut printed = printed(folder);
    if !printed.is_empty() && !printed.ends_with('\n') {
        printed.push('\n');
    }
    // After the output, because a note to the chat keeps the end of a long result.
    for refusal in refused_to(folder) {
        printed.push_str(&refusal);
        printed.push('\n');
    }
    format!("Job {number}, {name}, {ending} (after {took}).\n{printed}[{log}]")
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::jobs::folder::Writer;

    #[test]
    fn a_long_stream_shows_both_ends_and_what_is_missing() {
        let temp = tempfile::tempdir().unwrap();
        let folder = Folder::at(temp.path().join("1"));
        folder.create().unwrap();
        assert_eq!(printed(&folder), "");
        Writer::new(&folder, Stream::Err).write(b"careful");
        let mut out = Writer::new(&folder, Stream::Out);
        out.write(b"short");
        assert_eq!(printed(&folder), "short\n[stderr]\ncareful");

        for number in 0..3_000 {
            out.write(format!("line {number}\n").as_bytes());
        }
        let text = printed(&folder);
        let (head, rest) = text.split_once("[... ").unwrap();
        let (missing, tail) = rest.split_once(" bytes not shown ...]\n").unwrap();
        let tail = tail.strip_suffix("[stderr]\ncareful").unwrap();
        assert!(head.starts_with("shortline 0\nline 1\n") && head.ends_with('\n'));
        assert!(
            tail.starts_with("line ") && tail.ends_with("line 2999\n"),
            "{tail}"
        );
        let missing: usize = missing.parse().unwrap();
        assert_eq!((head.len() + missing + tail.len()) as u64, out.printed);
        assert!(text.len() < SHOWN_BYTES + 100);

        // One line without an end, cut inside of a character.
        let folder = Folder::at(temp.path().join("2"));
        folder.create().unwrap();
        Writer::new(&folder, Stream::Out).write("€".repeat(5_000).as_bytes());
        let text = printed(&folder);
        assert!(text.starts_with('€') && text.ends_with('€'));
        assert!(!text.contains(char::REPLACEMENT_CHARACTER), "{text}");
        let folder = Folder::at(temp.path().join("3"));
        folder.create().unwrap();
        Writer::new(&folder, Stream::Out).write(b"PK\0");
        assert_eq!(printed(&folder), "[3 bytes that are no text]\n");
    }

    #[test]
    fn a_job_is_named_in_one_short_line() {
        assert_eq!(name("cd a &&\n  make"), "`cd a && make`");
        assert_eq!(name(&"é".repeat(300)), format!("`{}…`", "é".repeat(200)));
        let times = [59, 61, 3 * 3600 + 120].map(|secs| duration(Duration::from_secs(secs)));
        assert_eq!(times, ["59 s", "1 min 1 s", "3 h 2 min"]);
    }
}
