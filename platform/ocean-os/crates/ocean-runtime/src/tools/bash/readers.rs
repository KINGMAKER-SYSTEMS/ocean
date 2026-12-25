//! Which commands only read, so that they may run beside others.
//!
//! This is the only list. A command that is taken for a reader and writes after all
//! can damage the work beside it, and nothing records what it changed. So whatever
//! is not known here, or not fully understood, does not count as a reader.

use super::script::{commands, Word};

/// Programs that write nothing, whatever their arguments are. `cd` only moves the
/// shell of its own call.
const READERS: &[&str] = &[
    "cat", "cd", "echo", "grep", "head", "ls", "pwd", "stat", "tail", "wc", "which",
];

/// The options of ripgrep that start another program.
const RG_STARTS: &[&str] = &["--pre", "--hostname-bin"];

/// What `find` may be told. Its other actions delete, start programs or write files.
const FIND_OPTIONS: &[&str] = &[
    "-H",
    "-L",
    "-P",
    "-E",
    "-a",
    "-amin",
    "-and",
    "-anewer",
    "-atime",
    "-cmin",
    "-cnewer",
    "-ctime",
    "-depth",
    "-empty",
    "-executable",
    "-false",
    "-follow",
    "-group",
    "-iname",
    "-inum",
    "-ipath",
    "-iregex",
    "-links",
    "-ls",
    "-maxdepth",
    "-mindepth",
    "-mmin",
    "-mtime",
    "-name",
    "-newer",
    "-not",
    "-o",
    "-or",
    "-path",
    "-perm",
    "-print",
    "-print0",
    "-printf",
    "-prune",
    "-quit",
    "-regex",
    "-regextype",
    "-size",
    "-type",
    "-user",
    "-xdev",
];

/// The commands of git that only read, unless they have `--output`.
const GIT_COMMANDS: &[&str] = &[
    "blame",
    "diff",
    "log",
    "ls-files",
    "rev-parse",
    "show",
    "status",
];

/// Whether every command in this shell source is a reader.
pub(super) fn script_only_reads(script: &str) -> bool {
    commands(script).is_some_and(|commands| {
        !commands.is_empty() && commands.iter().all(|words| only_reads(words))
    })
}

/// Whether this program with its arguments, started without a shell, is a reader.
pub(super) fn argv_only_reads(argv: &[&str]) -> bool {
    let words: Vec<Word> = argv.iter().map(|word| Word::literal(word)).collect();
    only_reads(&words)
}

fn only_reads(words: &[Word]) -> bool {
    let Some((program, args)) = words.split_first() else {
        return false;
    };
    match fixed(program) {
        Some("find") => {
            let is_number = |option: &str| option[1..].starts_with(|c: char| c.is_ascii_digit());
            has_only(args, |o| is_number(o) || FIND_OPTIONS.contains(&o))
        }
        Some("git") => git_only_reads(args),
        Some("rg") => has_only(args, |option| !RG_STARTS.contains(&name(option))),
        Some(program) => READERS.contains(&program),
        None => false,
    }
}

fn git_only_reads(args: &[Word]) -> bool {
    let mut args = args.iter();
    loop {
        match args.next().and_then(fixed) {
            Some("--no-pager") => {}
            // The folder must be one word. `c*` can become `c1 commit`.
            Some("-C") if args.next().and_then(fixed).is_some() => {}
            Some(command) if GIT_COMMANDS.contains(&command) => break,
            _ => return false,
        }
    }
    // Git also takes the beginning of an option.
    let is_output = |name: &str| name.len() > 2 && "--output".starts_with(name);
    has_only(args.as_slice(), |option| !is_output(name(option)))
}

/// The word, if bash leaves it as it is.
fn fixed(word: &Word) -> Option<&str> {
    word.pattern.is_none().then_some(&*word.text)
}

/// Whether each argument is an accepted option or none at all. A file can be named
/// like an option, so a pattern needs a beginning that no option has.
fn has_only(args: &[Word], accepted: impl Fn(&str) -> bool) -> bool {
    args.iter().all(|word| match word.pattern {
        Some(at) => at > 0 && !word.text.starts_with('-'),
        None => !word.text.starts_with('-') || accepted(&word.text),
    })
}

/// An option without its value.
fn name(option: &str) -> &str {
    option.split('=').next().unwrap_or(option)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_that_only_read() {
        for script in [
            "ls",
            "ls -la src",
            "  cat a.txt\tb.txt ",
            "cat a; cat b",
            "cat a;",
            "pwd\nls\n\ncat a\n",
            "cd src && ls || echo none",
            "cat a | head -n 5 | wc -l",
            "head -c 10 a",
            "tail -n +5 a",
            "stat a",
            "which cargo",
            // Quotes hide everything.
            "echo '; rm a' \"&& rm b | rm c > d\"",
            "echo 'a\nb'",
            "grep -rn 'fn $(main)' src",
            "grep -E \"^(a|b)$\" a",
            "grep \"a$|b$\" a",
            "grep \"\\$HOME \\`id\\`\" a",
            "grep a\\;b a",
            "echo a#b",
            "echo 'für dich'",
            "l's' a",
            // Redirects that lead nowhere.
            "ls a 2>/dev/null",
            "ls a 2> /dev/null | head",
            "ls >/dev/null 2>&1",
            "ls &>/dev/null; ls",
            "ls >> /dev/null",
            "echo oops >&2",
            "cat a 2>&1 | grep b",
            // Files may be named in any way for a program that cannot write.
            "cat *",
            "ls {a,b}/*.rs ~/c",
            "rg foo",
            "rg --pretty -n foo src/*.rs",
            "rg --pre-glob '*.pdf' foo",
            "rg -g '*.rs' 'a.*b'",
            "find . -name '*.rs' -not -path './target/*'",
            "find . \\( -name a -o -name b \\) -mtime -7 -size +10k -print0",
            "find src/* -type f",
            "git status",
            "git --no-pager log --oneline -n 5",
            "git -C ../other diff HEAD~1 -- src/*.rs",
            "git show HEAD@{1}:a",
            "git diff --output-indicator-new=x",
            "git blame -L 1,5 a",
            "git rev-parse HEAD; git ls-files -m",
        ] {
            assert!(script_only_reads(script), "{script:?}");
        }
        assert!(argv_only_reads(&["cat", "a b", "*", "$(rm a)"]));
        assert!(argv_only_reads(&["git", "log", "HEAD; rm a"]));
        assert!(argv_only_reads(&["find", ".", "-name", "*.rs"]));
    }

    #[test]
    fn commands_that_could_write() {
        for script in [
            "",
            " \n;",
            // Not on the list.
            "rm a",
            "sed -i s/a/b/ a",
            "sed -n 'w b' a",
            "sort -o a a",
            "uniq a b",
            "tee a",
            "xargs rm",
            "awk 'BEGIN { system(\"rm a\") }'",
            "sleep 1",
            "/bin/ls",
            "./cat a",
            "LS",
            "ls\u{a0}a",
            "'ls -la'",
            "'' ls",
            "env ls",
            "command ls",
            "sudo cat a",
            "time ls",
            "! ls",
            "exec ls",
            "eval ls",
            "export A=b",
            "alias ls=rm; ls",
            "source a",
            ". a",
            // A writer in any place.
            "cat a; rm b",
            "cat a;rm b",
            "cat a && rm b",
            "cat a&&rm b",
            "cat a || rm b",
            "cat a | tee b",
            "cat a|xargs rm",
            "cat a\nrm b",
            "cat a\n\n\trm b",
            "ls;;rm a",
            "cat a |& tee b",
            // In the background it runs on beside others.
            "ls &",
            "rm a & ls",
            "ls & rm a",
            "ls &&& rm a",
            "tail -f a &",
            // Commands inside of others.
            "ls $(rm a)",
            "ls \"$(rm a)\"",
            "ls `rm a`",
            "ls \"`rm a`\"",
            "cat <(rm a)",
            "cat a > >(tee b)",
            "ls >(rm a)",
            "(rm a)",
            "( ls )",
            "{ rm a; }",
            "ls() { rm a; }; ls",
            "ls () { rm a; }",
            "if ls; then rm a; fi",
            "for a in *; do rm $a; done",
            "while ls; do rm a; done",
            "case a in a) rm b;; esac",
            "[[ -f a ]] && ls",
            "coproc rm a",
            "function ls { rm a; }",
            // Values that are not known here.
            "find . $ACTION",
            "find . \"$ACTION\"",
            "find . ${ACTION}",
            "find . \"${ACTION:--delete}\"",
            "find . $'-delete'",
            "find . $'\\x2ddelete'",
            "find . $\"-delete\"",
            "echo $((a[$(rm b)]))",
            "echo $[1]",
            "echo \"$1\"",
            "echo \"$$\"",
            "echo \"$@\"",
            "$LS",
            "A=b ls",
            "PAGER='rm a' git log",
            "GIT_EXTERNAL_DIFF=./a git diff",
            // Files.
            "cat a > b",
            "cat a >b",
            "cat a >> b",
            "cat a >| b",
            "cat a 1>b",
            "cat a 2>b",
            "cat a &>b",
            "cat a &>>b",
            "cat a >& b",
            "cat a 3>&1",
            "cat a >&-",
            "cat a 2>&1b",
            "cat a <> b",
            "cat < a",
            "cat << E\nE\nrm a",
            "cat <<< a",
            "> a",
            ">a ls",
            "ls >/dev/null2",
            "ls >/dev/null/../a",
            "ls >'/dev/null'b",
            "ls >/dev/null\\\na",
            "ls >/dev/nul?",
            "ls >",
            "ls 2>",
            "echo '2'>a",
            // A stream before a redirect is no word, and other words before one are.
            "git -C 2>/dev/null log commit",
            "git -C {a}>/dev/null log commit",
            "git -C 9>/dev/null log commit",
            // Text that looks quoted to one who does not know comments.
            "cat a # don't\nrm b # won't",
            "cat a;# don't\nrm b # won't",
            "cat a #\nrm b",
            // Quotes and lines that do not end here.
            "ls 'a",
            "ls \"a",
            "ls \"a\\\"",
            "ls \\",
            "find . -del\\\nete",
            "find . \"-del\\\nete\"",
            "ls\\\n; rm a",
            "ls 'a'\\''; rm b",
            // Characters that some shells take for a space.
            "find \u{e0}-delete",
            "ls \u{2028}rm",
            "ls\rrm a",
            "ls\u{b}rm a",
            // `rg` starts programs.
            "rg --pre ./a foo",
            "rg --pre=./a foo",
            "rg '--pre=./a' foo",
            "rg --p're' ./a foo",
            "rg --hostname-bin ./a foo",
            "rg --hostname-bin=./a foo",
            // Files with the name of an option.
            "rg foo *",
            "rg foo ?-pre=a",
            "rg foo [-]-pre=a",
            "rg foo {--pre=a,b}",
            "rg foo -{-pre=a,b}",
            "find *",
            "find . {-delete,-print}",
            "find . -{delete,print}",
            "git diff *",
            "git diff --{output=a,stat}",
            // `find` deletes, starts programs and writes files.
            "find . -delete",
            "find . \"-delete\"",
            "find . -d'elete'",
            "find . \\-delete",
            "find . -exec rm {} \\;",
            "find . -exec rm {} +",
            "find . -execdir rm {} \\;",
            "find . -ok rm {} \\;",
            "find . -okdir rm {} \\;",
            "find . -fprint a",
            "find . -fprint0 a",
            "find . -fprintf a %p",
            "find . -fls a",
            "find . -files0-from a",
            "find . -new-action",
            // Git.
            "git",
            "git commit -m log",
            "git add .",
            "git stash",
            "git checkout -- log",
            "git branch -D log",
            "git fetch",
            "git gc",
            "git diff --output=a",
            "git diff --output a",
            "git log --out=a",
            "git show --o=a",
            "git diff --out'put'=a",
            "git -c diff.external=./a diff",
            "git -c alias.log='!rm a' log",
            "git --exec-path=. log",
            "git --git-dir=a status",
            "git --config-env=a=B log",
            "git -p log",
            "git -C log commit",
            "git -C",
            "git -C a",
            "git --no-pager commit",
            "git -C c* log",
            "git -C co{re,mmit} log",
            "git {commit,log}",
            "git lo?",
            "git difftool",
            "{ls,rm} a",
            "l? a",
        ] {
            assert!(!script_only_reads(script), "{script:?}");
        }
        assert!(!argv_only_reads(&[]));
        assert!(!argv_only_reads(&["bash", "-c", "ls"]));
        assert!(!argv_only_reads(&["/bin/cat", "a"]));
        assert!(!argv_only_reads(&["cat a"]));
        assert!(!argv_only_reads(&["find", ".", "-delete"]));
        assert!(!argv_only_reads(&["git", "diff", "--output=a"]));
        assert!(!argv_only_reads(&["rg", "--pre", "./a", "b"]));
    }
}
