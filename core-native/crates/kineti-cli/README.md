# `kineti-cli` 1.4.0 — AI-PR Verification & Anti-Tampering Gate

**Fixed rules decide pass or fail. AI investigates and explains what's blocking a safe merge.**

`kineti-cli` ships the standalone, offline, source-available (MITNC-1.0) `kineti` executable for Linux and macOS (`x64` and `arm64`) plus native `windows-x64` (release zip / `scripts/install.ps1` using owner-only protected DACLs, not POSIX `0600`). It locks test policy to your protected base branch, scans PR diffs across Rust, Python, JS/TS, Go, and Java/Kotlin for skipped/disabled (`@Disabled`, `@Ignore`, `#[ignore]`, `it.skip`, `@pytest.mark.skip`, `t.Skip`) or deleted tests and build/workflow edits, blocks executed test-count drops versus `main`, enforces fail-closed PR-scoped maintainer overrides (`overrides.maintainers`), supervises allowlisted test runs with credential scrubbing or a digest-pinned `--network=none` Docker sandbox, and emits post-quantum `ML-DSA-87` (FIPS 204 / RFC 9881) signed `kineti-pr-audit-v1` bundles (with read-only legacy Ed25519 verification), redacted `kineti-investigation-packet-v1` packets, and optional offline Linear Reviews `riskScore` blocks.

> **Release status (`1.4.0`, live — `MITNC-1.0`):** `1.4.0` is published on `crates.io`, `npm` (`kineti@1.4.0` with Sigstore provenance), and GitHub Release `v1.4.0` (tag `v1.4.0` at `b4527b36ebe97fda07c49a3f30aae8e504ec2baa`, 4-platform acceptance run `52230911596`). Prior `1.3.0` was published under MIT and remains preserved in release history (prior `1.3.0` covers Linux/macOS only). Historical `0.6.1` packages remain retired (yanked on crates.io, deprecated on npm). Older pre-0.6.0 assistant releases remain in Git history; harness execution, model routing, delegation, swarm, dashboard, memory, evaluator services, and protected writes are removed from the active product.

## Install & Run

Install the latest published release (`1.4.0`, `MITNC-1.0`) from `crates.io`:

```sh
cargo install kineti-cli --version '=1.4.0' --locked
```

Or build `1.4.0` directly from source (requires Rust/Cargo; runtime needs neither Node.js nor Bun):

```sh
cargo build --release --locked --manifest-path core-native/Cargo.toml
./core-native/target/release/kineti --version
```

## Core Workflow

```sh
# 1. Once per repo: preview-first setup (runs zero tests; never guesses required policy)
kineti setup

# 2. Validate locally, then merge the setup PR (.kineti/gate.json + commit-pinned workflow) to main

# 3. Every PR: auto-detect base branch, lock policy, run checks, explain blockers
#    (add --compare-base to measure & cache merge-base executed test counts automatically)
kineti review --compare-base

# Or review PR #42 from main in a digest-pinned, --network=none Docker sandbox
kineti review 42 --sandbox docker --compare-base

# Native count-aware polyglot parsers & Java/Kotlin JUnit XML disk reports
kineti test run --label py-unit --parser pytest --required-test tests/test_auth.py -- pytest -q tests/
kineti test run --label js-unit --parser vitest --required-test src/app.test.ts -- npx vitest run
kineti test run --label go-unit --parser go-test --required-test pkg/app_test.go -- go test -count=1 -json ./...
kineti test run --label unit --parser junit --junit-report '**/target/surefire-reports/TEST-*.xml' \
  --required-test src/test/java -- ./mvnw test
kineti test baseline --out .kineti/main-baseline.json --label unit --ref main

# Underlying primitives, PR-scoped overrides, Linear riskScore & PQC key management
kineti test run --label rust-unit --required-test tests/ --parser auto -- cargo test
kineti test check --label rust-unit --require-pqc-signatures
kineti ci --require-evidence rust-unit --baseline .kineti/main-baseline.json
kineti pr-check --base-ref origin/main --head-ref HEAD --require-ci --require-evidence rust-unit \
  --baseline .kineti/main-baseline.json --override-evidence .kineti/override-evidence.json --linear-risk-score
kineti key status
kineti key rotate [--algorithm ml-dsa-87|ml-dsa-65] [--apply]
kineti status [--project-only]
kineti spend check
kineti undo push --label cleanup -- rm generated.tmp
kineti undo rollback
kineti mcp --root .
kineti self-test
```

## Honest Limits

- Post-quantum `ML-DSA-87` (FIPS 204 / RFC 9881) signatures (and read-only legacy `Ed25519` verification) prove record integrity relative to the signing key—not assertion quality (`"independent_assertion_quality_proven": false`). Passing reports `"Configured checks passed"`, never `"READY TO MERGE"`.
- Count-aware parsing covers `cargo test`, multi-suite `bun test`, Maven Surefire/Failsafe stdout (`maven`), JUnit XML stdout or disk reports (`junit` / `--junit-report`, excluding pre-run stale XMLs), and native `pytest`, `jest`, `vitest`, and `go-test` parsers (`auto` or explicit `--parser`); `--parser exit-code` runners explicitly record `"executed": null` and `"count_observed": false`. Without `--trusted-baseline-key`, CI baseline files validate schema and refuse PR-modified in-repo files while recording `"baseline_signature_verified": false`.
- Opt-in PR-scoped overrides (`overrides.maintainers` / `--override-evidence` / `resolve-pr-overrides`) remain fail-closed by default, require exact PR head-SHA review binding (`kineti-override-evidence-v1`), ignore PR edits to `overrides.maintainers`, never override skip/ignore markers, and reflect GitHub account authorization rather than independent human-identity proof. Opt-in `--linear-risk-score` embeds a deterministic `riskScore` comment in `pr-summary.md` with zero external API calls.
- Real anti-tampering enforcement requires running `kineti review` / `action.yml` on a protected Linux CI runner reading `.kineti/gate.json` from the protected base branch. Optional `--sandbox docker` isolates PR-head checks in a digest-pinned `--network=none` container with explicit cleanup tracking.
- `kineti mcp` exposes 10 tools (including read-only `kineti_pr_investigate`, `kineti_policy_inspect`, `kineti_pr_diff_scan`, and allowlisted `kineti_pr_review`; undo/saga tools are CLI-only), 4 resources, and 3 prompts, and strictly enforces `.kineti/gate.json` command allowlists on `kineti_evidence_record`. Generating configs or skills does not verify host integration or guarantee MCP invocation (`mcp_invocation_guaranteed: false`); Cursor and Antigravity remain unverified.
- Receipts persist exact command `argv` without automatic secret redaction; pass credentials via environment/CI secrets only.
- Reported spending records operator-entered amounts, not provider bills.

## Links

- Documentation & Founding Team Pilot: [https://getkineti.com](https://getkineti.com)
- Repository: [https://github.com/therawlogs/kineti](https://github.com/therawlogs/kineti)
- License: MIT + NO CLAUDE License (MITNC-1.0 / LicenseRef-MITNC-1.0) — see LICENSE
