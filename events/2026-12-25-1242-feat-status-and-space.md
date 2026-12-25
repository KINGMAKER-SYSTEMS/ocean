time:      [12:42] [12-25-26]
agent:     [claude] [claude-opus-5-6]
worktree:  feat/status-and-space
type:      [review]
area:      [backend]

Corrected what two reviews found in the limit for disk space. Undo data that was dropped freed nothing when the record had been packed moments before, so copies went that could have stayed: the daemon now counts what the record no longer needs, packs it once at the end of a look, and lets the other parts make room only if that fails. It also stops as soon as the rest fits, instead of going on to a tenth below the limit that it may never reach. A folder of a job without an entry stays for a week, and as long as its command runs, which can happen after `ocean restore`. `ocean doctor` and `GET /v1/status` also name the browser pool with its virtual machine and the models of the Whisper server, which the limit does not count. While `ocean.toml` is not TOML, or has an unknown section and no `[storage]`, there is no limit, because the owner may have asked for a higher one. The documentation says that Oceans with one state folder share some parts, and that the smallest limit applies to those.
_________________________________________________________________________________
