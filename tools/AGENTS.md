# Standalone Tools

## Purpose

Own optional operator utilities outside the runtime and client build systems.

## Ownership

Each tool owns its implementation, operating limits and narrow verification.
Runtime execution and permissions remain in Ocean OS.

## Local Contracts

- Do not install or restart services as a consequence of source verification.
- Keep credentials, production state and private implementation outside this tree.

## Work Guidance

Use disposable synthetic fixtures for recovery tests; do not add universal CI matrices.

## Verification

Follow each tool's targeted checks.

## Child devlog Index

- `oceanmesh/` — Bedrock-mediated seat delivery and recovery → `oceanmesh/AGENTS.md`
