"""Count the searches an agent ran: grep tool calls and shell commands that search."""
import re
import shlex

GREP_TOOLS = frozenset({"grep"})
SHELL_TOOLS = frozenset({"bash", "shell"})
SEARCH_COMMANDS = frozenset({"grep", "egrep", "fgrep", "rg", "ag", "ack", "find"})
WRAPPERS = frozenset({"sudo", "command", "time", "nice", "nohup", "exec", "env", "xargs", "builtin"})
KEYWORDS = frozenset({"if", "then", "else", "elif", "do", "while", "until", "!", "{", "}"})
SEPARATORS = frozenset(";&|()")
GIT_OPTIONS_WITH_VALUE = frozenset({"-C", "-c", "--git-dir", "--work-tree", "--namespace"})
ASSIGNMENT = re.compile(r"[A-Za-z_][A-Za-z0-9_]*=")


def segments(command):
    """Split a shell command into simple commands at pipes, `&&`, `||`, `;`, `&`, parentheses and newlines."""
    lexer = shlex.shlex(command.replace("\n", " ; "), posix=True, punctuation_chars=True)
    lexer.whitespace_split = True
    try:
        tokens = list(lexer)
    except ValueError:
        tokens = re.split(r"(\s+|[;&|()]+)", command)
        tokens = [token if not set(token) <= SEPARATORS else ";" for token in tokens if token.strip()]
    current = []
    for token in tokens:
        if set(token) <= SEPARATORS:
            if current:
                yield current
            current = []
        else:
            current.append(token)
    if current:
        yield current


def runs_search(words):
    """True when the simple command in `words` starts a search program."""
    index = 0
    while index < len(words):
        word = words[index]
        if ASSIGNMENT.match(word) or word in KEYWORDS:
            index += 1
        elif word in WRAPPERS:
            index += 1
            while index < len(words) and words[index].startswith("-"):
                index += 1
        else:
            break
    if index >= len(words):
        return False
    name = words[index].rsplit("/", 1)[-1]
    if name in SEARCH_COMMANDS:
        return True
    if name != "git":
        return False
    rest = iter(words[index + 1:])
    for word in rest:
        if word in GIT_OPTIONS_WITH_VALUE:
            next(rest, None)
        elif not word.startswith("-"):
            return word == "grep"
    return False


def shell_search(command):
    """True when any simple command in the shell command line runs a search."""
    return isinstance(command, str) and any(runs_search(words) for words in segments(command))


def count_call(name, args, counts):
    """Add one tool call to counts: a dict with grep_calls and shell_searches."""
    if name in GREP_TOOLS:
        counts["grep_calls"] += 1
    elif name in SHELL_TOOLS and isinstance(args, dict) and shell_search(args.get("command") or args.get("cmd")):
        counts["shell_searches"] += 1
