# Let grep search with ocean-search behind a switch

- worktree: feat/search-engine-switch
- date: 2026-12-23
- time: 19:56 UTC
- agent: Claude Opus 5.6
- type: feature-request
- area: ocean-os ocean-runtime ocean-agent ocean-search
- validation: on macOS: `cargo test --locked -p ocean-search -p ocean-walker -p ocean-runtime -p ocean-agent` (1,512 passed, 6 ignored); clippy with warnings denied for these crates, except the tests of `ocean-agent`, which have six older findings; the format check; `cargo xtask docs-check`; the 54 tests of the evaluation runner with a real daemon. On Linux x86-64, in a container: the suites of `ocean-search` and `ocean-walker`, `search_parity` and the `grep` tests. 60,000 random folders and 400,000 random patterns on macOS, and 40,000 of each on Linux, showed no difference that is not listed. Twelve ordinary searches of this repository returned the same lines from both. Each of 15 faults planted in the new code failed a test. A real daemon searched a project of about 10,500 files with each engine: the matches differed only as listed, and the tool definitions in all requests were the same bytes.

`OCEAN_SEARCH_ENGINE=native` makes the agent's `grep` search with `ocean-search`, on macOS and Linux. Without the setting `grep` searches as before. The agent sees the same tool either way: its name, description, parameters and place in the list are the same bytes, so a provider still finds the prompt in its cache. `BuiltinProvider::with_search_engine` holds the choice and `ocean-agent` reads the setting. Every result names its engine in `details.search`; `native` also says how many files it searched and why it skipped others.

The rule that kept `ocean-search` and `ocean-walker` out of the runtime is replaced wherever it was written down. Runtime grep may use them behind the setting, it must be no less strict than the grep it replaces, and path authorization for all file tools is separate work.

`tests/search_parity.rs` now runs the tool itself with both engines, on 87 recorded cases and on random folders, ignore rules, links, roots and patterns. The differences left are accepted and listed there: path order, links to files, `.git` folders, zero bytes, older encodings, the byte-order mark, and three rare ones. Two patterns needed a decision. `(?-u:.)foo` is searched as plain text by both, with today's note. `(?x)foo # note` finds `foo` in both, because `ocean-search` now ends such a comment itself. A file that cannot be read adds no lines, and the result says that it is incomplete.

`ocean-search` also got cheaper: a window no longer looks up each file by its path, and only a file with a carriage return is searched for Windows line endings. An empty search path is now an error there, not the current folder.

The evaluation runner takes `--search-engine`, can script one call of `glob`, `grep`, `ls` or `read` in place of a write, and saves the tool definitions of each request, so that two runs can be compared byte for byte.
