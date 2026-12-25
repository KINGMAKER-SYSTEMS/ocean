time:      [12:21] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/codesense
type:      [feature-request]
area:      [backend]

An agent now sees what a long source file holds when a print of it was cut, and `read` opens PDFs, notebooks and zip files. A cut `read`, `cat`, `head`, `tail`, `nl` or `sed` of one source file over 400 lines ends with the outline of the file, once per chat and file version. A PDF shows its text by page, a notebook its cells with short outputs, and a zip file its entries; the path of a zip file plus an entry's name reads that entry. Such a file can come from anybody, so none of it is taken apart in the daemon: a child process gets the open file and nothing else, can open no files or connections, and ends at 512 MB or 10 seconds. A file may have 20 MB and give 2 MB of text. The zip crate that was in the lock file has known faults, so Ocean uses 9.7 instead. The daemon's program grows by 1.7 MB, or 3%. Checked with formatting, Clippy and the tests of the touched crates on Linux, the new tests on macOS, cargo deny, docs-check, and eight real PDFs of up to 311 pages, which took at most 5 seconds in a build without optimization.
_________________________________________________________________________________
