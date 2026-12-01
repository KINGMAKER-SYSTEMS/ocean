time: [11:27 am America/New_York] [12-01-26]
agent: [Codex] [/root]
worktree: [codex/factory-backlog-dec1]
type: [handoff]
area: [review] [testing]

Recovered from the November 15 checkpoint by fetching public main af8eb605e882814360df82549c28326e247184e4 and reading the private orchestrator contracts. PR208 was independently observed merged November19 as d0e32410bdba9e0153813ad949b3d162c19bfe2e at changed head06b3e2e; this run did not merge it. Its original local checkout and pending history remain untouched.

PR227 exact ea7edb79d08875d8686884c29ca250911597d10c received an independent source ACK and 69 passing tests on an isolated Mac mini export: 28 unit and 41 integration. Corrected the PR description's mistaken parser/test-count labels. Review6135411673 records the evidence without claiming maintainer approval. Read-only merge-tree shows only legacy events.md conflicts against current main; source and devlog merge cleanly. No existing history file or PR head was changed.

PR228 exact b26f8e18968b47d54e0cfc7a0cf41db8dfd3afd4 received independent review6135412049. Source analysis found that main already bounds recv reads to the remaining frame budget; the claimed bypass needs a real transport reproducer. The proposed helper is defense in depth. No source edit or build was performed for228.

All four current PRs226/227/228/230 are conflicting and have no maintainer APPROVED review. Required Build Ocean/Build Surface checks and explicit54/90 holds remain. The immutable-history instruction prevents resolving the existing legacy ledger conflicts by editing events.md. This entry stays pending substantive branch work; no status-only PR or head-advancing ledger commit was created.

Desktop and mini storage recovered. Mini health/ready still report8a081d920e53; proxy reports ec61e413bad5384af038eaccd217e48b2d3c7b1b. No deploy or live product acceptance occurred. Installer run43595657800 now lists zero downloadable artifacts, and the previously recorded retained artifact directory is absent; alternate retention is unverified. Host uptime is about six days, not uninterrupted factory proof.

Contribution calendar observed December1: November30=100, December1=44. Account-wide calendar credit is separate from UTC/New_York merged-PR counts saved in the checkpoint. No contribution target claim. Existing worker handles were checked; completed workers were not redispatched. New read-only reviewers completed. Root retains this recovery branch. Source AGENTS contracts and indexes intentionally remain unchanged because this run changed no source behavior, structure or operating contract.
