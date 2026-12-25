//! Which file a command prints.

use std::path::{Path, PathBuf};

use super::script::Word;

/// The file that these commands print, if they print one and do nothing else.
pub(super) fn file(commands: &[Vec<Word>], cwd: &Path) -> Option<PathBuf> {
    let mut folder = cwd.to_owned();
    let mut found = None;
    for words in commands {
        let mut words = words.iter().map(Word::fixed);
        let program = words.next()??;
        let args = words.collect::<Option<Vec<&str>>>()?;
        if program == "cd" && found.is_none() {
            let [to] = args[..] else { return None };
            folder.push(to);
            continue;
        }
        for file in files(program, &args)? {
            if found.replace(folder.join(file)).is_some() {
                return None;
            }
        }
    }
    found
}

/// The files that a program prints. `None` for any other program.
fn files<'a>(program: &str, args: &[&'a str]) -> Option<Vec<&'a str>> {
    // These take their value from the next word.
    let has_value: fn(&str) -> bool = match program {
        "cat" => |_| false,
        "head" | "tail" => |option| ["-n", "-c", "--lines", "--bytes"].contains(&option),
        "nl" => |option| option.len() == 2 && option.ends_with(|c| "bdfhilnsvw".contains(c)),
        "sed" => is_script_option,
        _ => return None,
    };
    let writes = |option: &&str| option.starts_with("-i") || option.starts_with("--in-place");
    if program == "sed" && args.iter().any(writes) {
        return None;
    }
    // Without such an option, the first operand is the script.
    let mut has_script = program != "sed" || args.iter().any(|arg| is_script_option(arg));
    let mut files = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg.starts_with('-') {
            if has_value(arg) {
                args.next();
            }
        } else if has_script {
            files.push(*arg);
        } else {
            has_script = true;
        }
    }
    Some(files)
}

/// Whether this is an option of `sed` before a script, such as `-e` or `-ne`.
fn is_script_option(arg: &str) -> bool {
    arg == "--expression" || (arg.starts_with('-') && !arg.starts_with("--") && arg.ends_with('e'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::bash::printed_file;
    use serde_json::json;

    fn printed(command: &str) -> Option<String> {
        let path = printed_file(&json!({ "command": command }), Path::new("/work"))?;
        Some(path.to_str().unwrap().to_owned())
    }

    #[test]
    fn a_print_of_one_file_names_it() {
        for command in [
            "cat a.rs",
            "cat -n a.rs",
            "cat a.rs | head -n 900",
            "cat a.rs 2>/dev/null",
            "head -900 a.rs",
            "head -n 900 a.rs",
            "tail -n +20 a.rs",
            "tail -c 90000 a.rs | cat",
            "nl -ba a.rs",
            "nl -b a a.rs | sed -n '1,900p'",
            "sed -n '1,900p' a.rs",
            "sed -n '1,$p' a.rs",
            "sed -n -e 1,900p a.rs",
            "sed -ne 1,900p a.rs",
        ] {
            assert_eq!(printed(command).as_deref(), Some("/work/a.rs"), "{command}");
        }
        assert_eq!(printed("cat /b/a.rs").as_deref(), Some("/b/a.rs"));
        let moved = printed("cd src && cat a.rs");
        assert_eq!(moved.as_deref(), Some("/work/src/a.rs"));
        let argv = printed_file(&json!({"argv": ["cat", "a.rs"]}), Path::new("/work"));
        assert_eq!(argv.unwrap(), Path::new("/work/a.rs"));
    }

    #[test]
    fn anything_else_names_no_file() {
        for command in [
            "",
            "cat",
            "cat a.rs b.rs",
            "cat a.rs; cat b.rs",
            "cat *.rs",
            "cat $FILE",
            "cat a.rs | grep fn",
            "cat a.rs | wc -l",
            "cargo test",
            "sed -i 's/a/b/' a.rs",
            "sed -n '1,900p'",
            "rg fn a.rs",
            "cd a b && cat a.rs",
        ] {
            assert_eq!(printed(command), None, "{command}");
        }
    }
}
