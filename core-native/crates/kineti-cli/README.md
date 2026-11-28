# `kineti-cli` 1.1.0 — AI-PR Verification & Anti-Tampering Gate

**Fixed rules decide pass or fail. AI investigates and explains what's blocking a safe merge.**

`kineti-cli` ships the standalone, offline, MIT-licensed `kineti` executable for Linux and macOS (`x64` and `arm64`). It locks test policy to your protected base branch, scans PR diffs across Rust, Python, JS/TS, and Go for skipped or deleted tests and workflow edits, supervises allowlisted test runs with credential scrubbing or a digest-pinned `--network=none` Docker sandbox, and emits Ed25519-signed `kineti-pr-audit-v1` bundles and redacted `kineti-investigation-packet-v1` packets.

> **Release status (`1.1.0` candidate; `1.0.1` live):** `1.1.0` is prepared from source pending 4-platform candidate validation and separate publication approval. Published `1.0.1` remains live on `crates.io`, `npm`, and GitHub Release `v1.0.1`. Historical `0.6.1` packages remain retired (yanked on crates.io, deprecated on npm). Older pre-0.6.0 assistant releases remain in Git history; harness execution, model routing, delegation, swarm, dashboard, memory, evaluator services, and protected writes are removed from the active product.

## Install & Run

Build `1.1.0` from source (requires Rust/Cargo; runtime needs neither Node.js nor Bun):

```sh
cargo build --release --locked --manifest-path core-native/Cargo.toml
./core-native/target/release/kineti --version
```

Or install the latest published release from `crates.io`:

```sh
cargo install kineti-cli --version '=1.0.1' --locked
```

## Core Workflow

```sh
# 1. Once per repo: preview-first setup (runs zero tests; never guesses required policy)
kineti setup

# 2. Validate locally, then merge the setup PR (.kineti/gate.json + commit-pinned workflow) to main

# 3. Every PR: auto-detect base branch, lock policy, run checks, explain blockers
kineti review

# Or review PR #42 from main in a digest-pinned, --network=none Docker sandbox
kineti review 42 --sandbox docker

# Underlying primitives & local utilities
kineti test run --label rust-unit --required-test tests/ --parser auto -- cargo test
kineti test check --label rust-unit
kineti ci --require-evidence rust-unit
kineti pr-check --base-ref origin/main --head-ref HEAD --require-ci --require-evidence rust-unit
kineti status [--project-only]
kineti spend check
kineti undo push --label cleanup -- rm generated.tmp
kineti undo rollback
kineti mcp --root .
kineti self-test
```

## Honest Limits

- Ed25519 signatures prove record integrity relative to the signing key—not assertion quality (`"independent_assertion_quality_proven": false`). Passing reports `"Configured checks passed"`, never `"READY TO MERGE"`.
- Count-aware parsing (`--parser auto` or explicit `--parser junit`) covers `cargo test`, multi-suite `bun test`, and JUnit XML; `--parser exit-code` runners explicitly record `"count_observed": false`.
- Real anti-tampering enforcement requires running `kineti review` / `action.yml` on a protected Linux CI runner reading `.kineti/gate.json` from the protected base branch. Optional `--sandbox docker` isolates PR-head checks in a digest-pinned `--network=none` container with explicit cleanup tracking.
- `kineti mcp` exposes 7 tools (including read-only `kineti_pr_investigate`; undo/saga tools are CLI-only) and strictly enforces `.kineti/gate.json` command allowlists on `kineti_evidence_record`. Generating configs or skills does not verify host integration or guarantee MCP invocation (`mcp_invocation_guaranteed: false`); Cursor and Antigravity remain unverified.
- Receipts persist exact command `argv` without automatic secret redaction; pass credentials via environment/CI secrets only.
- Reported spending records operator-entered amounts, not provider bills.

## Links

- Documentation & Open-Core Pilot: [https://getkineti.com](https://getkineti.com)
- Repository: [https://github.com/therawlogs/kineti](https://github.com/therawlogs/kineti)
- License: MIT
