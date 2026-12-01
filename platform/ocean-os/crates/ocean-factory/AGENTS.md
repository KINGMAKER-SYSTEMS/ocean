# ocean-factory — In-process work queue

## Purpose

Decide tailnet admission, harness placement, and CI merge for factory jobs.
The daemon hosts this crate in process. It is the Ocean factory, not a client
of the daemon.

## Ownership

- **Scope:** `crates/ocean-factory/`
- **Parent contracts:** `../../AGENTS.md` and `../AGENTS.md`
- **Does not own:** SQLite (`ocean-store`), HTTP (`ocean-daemon`), process
  spawn, or provider calls

## Local Contracts

- An empty enrollment does not demand a node key. A non-empty enrollment does.
- Humans submit work. Other author kinds do not.
- Placement requires a passing doctor, a free slot, `MIN_FREE_GB`, and the
  requested harness. Equal candidates sort by node key.
- A merge needs the observed head and at least one required check, all green.
- Harness arguments that disable a sandbox or an approval are refused.
- A Cursor local cwd is absolute and contains no `..` segment.

## Verification

- `cargo test -p ocean-factory`

## Child devlog Index

No child boundaries.
