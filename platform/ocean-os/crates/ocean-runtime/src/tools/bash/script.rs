//! Splits shell source into its commands, as bash does, without running it.
//!
//! This knows only the plain part of the language. For everything else the answer is
//! `None`: variables and other expansions, groups, functions, comments, assignments
//! of input, background commands, and redirects that could reach a file. So a
//! caller can trust an answer, and must not guess when there is none.

use std::iter::Peekable;
use std::str::Chars;

/// One word of a command, without its quotes.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Word {
    pub(super) text: String,
    /// Where the first `*`, `?`, `[` or `{` outside quotes is. From there on, bash
    /// can put other text, and it can make several words of this one.
    pub(super) pattern: Option<usize>,
    quoted: bool,
}

impl Word {
    /// A word that no shell looks at.
    pub(super) fn literal(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            ..Self::default()
        }
    }

    /// The word, if bash leaves it as it is.
    pub(super) fn fixed(&self) -> Option<&str> {
        self.pattern.is_none().then_some(&*self.text)
    }
}

/// The commands of `script`, each with its words. Redirects are left out: only those
/// to `/dev/null` and between the two output streams are accepted.
pub(super) fn commands(script: &str) -> Option<Vec<Vec<Word>>> {
    let mut commands = Vec::new();
    let mut command = Vec::new();
    let mut word: Option<Word> = None;
    let mut rest = script.chars().peekable();
    while let Some(c) = rest.next() {
        match c {
            ' ' | '\t' => command.extend(word.take()),
            '\n' | ';' | '|' | '&' => {
                command.extend(word.take());
                if c == '|' {
                    rest.next_if_eq(&'|');
                } else if c == '&' {
                    match rest.next()? {
                        '&' => {}
                        // `&>` is for both streams.
                        '>' => {
                            only_to_nowhere(&mut rest)?;
                            continue;
                        }
                        _ => return None,
                    }
                }
                commands.push(std::mem::take(&mut command));
            }
            '>' => {
                // A number right before it is the stream and not a word.
                let is_stream = |word: Word| !word.quoted && matches!(&*word.text, "1" | "2");
                if !word.take().is_none_or(is_stream) {
                    return None;
                }
                only_to_nowhere(&mut rest)?;
            }
            '\'' => {
                let word = quoted(&mut word);
                loop {
                    match rest.next()? {
                        '\'' => break,
                        c => word.text.push(c),
                    }
                }
            }
            '"' => in_double_quotes(&mut rest, quoted(&mut word))?,
            '\\' => match rest.next()? {
                '\n' => return None,
                c => quoted(&mut word).text.push(c),
            },
            '*' | '?' | '[' | '{' => {
                let word = word.get_or_insert_default();
                word.pattern.get_or_insert(word.text.len());
                word.text.push(c);
            }
            '$' | '`' | '(' | ')' | '<' => return None,
            // A comment can have quotes that are none.
            '#' if word.is_none() => return None,
            // Bash on macOS splits some characters that are not ASCII in the middle.
            c if c.is_ascii_control() || !c.is_ascii() => return None,
            c => word.get_or_insert_default().text.push(c),
        }
    }
    command.extend(word);
    commands.push(command);
    commands.retain(|command| !command.is_empty());
    Some(commands)
}

fn quoted(word: &mut Option<Word>) -> &mut Word {
    let word = word.get_or_insert_default();
    word.quoted = true;
    word
}

fn in_double_quotes(rest: &mut Peekable<Chars<'_>>, word: &mut Word) -> Option<()> {
    loop {
        match rest.next()? {
            '"' => return Some(()),
            '`' => return None,
            // Only a dollar that cannot start an expansion, as at the end of a regex.
            '$' if !matches!(rest.peek()?, '"' | ' ' | '|' | ')') => return None,
            '\\' => match rest.next()? {
                '\n' => return None,
                c @ ('$' | '`' | '"' | '\\') => word.text.push(c),
                c => word.text.extend(['\\', c]),
            },
            c => word.text.push(c),
        }
    }
}

/// Reads a redirect after its first `>`. `None` if it could write to a file.
fn only_to_nowhere(rest: &mut Peekable<Chars<'_>>) -> Option<()> {
    rest.next_if_eq(&'>');
    let to_stream = rest.next_if_eq(&'&').is_some();
    while rest.next_if(|c| matches!(c, ' ' | '\t')).is_some() {}
    let mut target = String::new();
    while let Some(c) = rest.next_if(|c| !" \t\n;|&<>()".contains(*c)) {
        target.push(c);
    }
    let is_nowhere = match to_stream {
        true => matches!(&*target, "1" | "2"),
        false => target == "/dev/null",
    };
    is_nowhere.then_some(())
}
