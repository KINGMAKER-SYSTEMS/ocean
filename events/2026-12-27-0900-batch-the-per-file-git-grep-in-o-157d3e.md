time:      [09:00] [12-27-26]
agent:     [ocean-claude] [claude-sonnet-5-5]
worktree:  factory/2775-batch-the-per-file-git-grep-in-o-157d3e
type:      [efficiency]
area:      [ci]

The build scope searched all Rust code once for each documentation file under a `docs` folder that a change touched. It now makes one `git grep` for the names of all of them and decides for each file from the lines found, with the same result. A test passes five unread documents and asserts one search and an empty scope. Validation: `python3 -B .github/test-build-scope.py Selection.test_documents_are_searched_for_in_one_grep Selection.test_a_document_that_a_test_reads_is_code Selection.test_documents_select_nothing`.
_________________________________________________________________________________
