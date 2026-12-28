# Kineti 1.4.0 — AI-PR Verification & Anti-Tampering Gate

[![License: MITNC-1.0](https://img.shields.io/badge/License-MITNC--1.0-red.svg)](LICENSE)

**Fixed rules decide pass or fail. AI investigates and explains what's blocking a safe merge.**

AI coding agents (Claude Code, Codex CLI, Cursor, Copilot, Antigravity) made opening pull requests cheap—shifting the bottleneck to **trusting and reviewing PRs**. Kineti is a source-available (MIT + NO CLAUDE / MITNC-1.0) offline Rust CLI and Linux GitHub Actions merge gate that locks test rules to your protected base branch, catches skipped or deleted tests and workflow edits in PR diffs, proves tests ran on the exact final code, and outputs tamper-evident signed audit bundles and redacted investigation packets.

> **Honest scope:** Kineti checks participating workflows, detects changed inputs and PR-diff tampering, and blocks participating CI commands when evidence or reported spending fails policy. Passing reports **`Configured checks passed`** (never *"READY TO MERGE"*). Kineti does **not** prove test assertion quality, provide automatic local interception or protected writes, verify provider invoices, or guarantee that an AI agent will call MCP tools.

---

## Two Ways to Run Kineti

| Mode | Audience & Platforms | Commands / Entry Points | Trust Boundary & Honest Limits |
| --- | --- | --- | --- |
| **1. Local checks on your device** | **Developers** — macOS & Linux (`x86_64`, `arm64`) plus native `windows-x64` (`scripts/install.ps1` / zip) | `kineti review --compare-base`, `--diff-only`, `--sandbox docker`, `kineti hooks`, `kineti doctor`, `kineti test run/check/baseline`, `kineti spend`, `kineti undo`, `kineti mcp` | Fast pre-push safety net for skips, deleted/shrinking tests, and 1-byte stale edits (`exit 4`). Does **not** block local editor edits (`automatic_interception: false`); Windows uses owner-only protected DACLs (not POSIX `0600`); MCP tested only on specific macOS arm64 Codex versions (Cursor/Antigravity unverified). |
| **2. Protected CI checks on every PR** | **Team leads & engineering managers** — Linux GitHub Actions (`ubuntu-24.04`, `permissions: contents: read`) + `--ci-auto` across 6 CI providers | Commit-pinned `action.yml`, `kineti pr-check --ci-auto --sarif-out`, `kineti ci`, `kineti audit verify`, `kineti report`, `kineti policy check`, `main:.kineti/gate.json` | Protected enforcement boundary with commit-bound maintainer overrides, `main` test-count baselines, Step Summaries, SARIF 2.1.0 annotations, opt-in Linear `riskScore` (levels `2`–`4`), and `ML-DSA-87` signed `kineti-pr-audit-v1` bundles. Self-hosted artifacts only — **no** hosted SaaS dashboard, and passing never proves assertion quality (`independent_assertion_quality_proven: false`). |

---

## Why Teams Use Kineti

Two failure modes hit teams adopting AI coding agents:

1. **Standard CI has a PR-trust blind spot:** CI runs whatever tests and scripts sit on the PR branch. When an agent hits a stubborn failure, it can turn standard CI green by weakening `.kineti/gate.json`, `.github/workflows/**`, `pom.xml`, `build.gradle*`, `pytest.ini`, or `jest.config.*`, slipping in `@Disabled`, `@Ignore`, `@pytest.mark.skip`, `it.skip`, `#[ignore]`, or `t.Skip`, deleting or filtering out tests so fewer execute than on `main`, or leaving stale test results behind after a final edit.
2. **AI-only PR reviewers grade their own homework:** Asking an LLM alone to pronounce a PR *"safe to merge"* is non-deterministic, prompt-injectable from the PR diff itself, and untrustworthy as a merge gate.

Kineti separates deterministic gating from AI explanation—in two 1-step commands (**`kineti setup`** once per repo, **`kineti review`** on every PR) running on your own Linux runner (`permissions: contents: read`) with zero data leaving your infrastructure:

### How Kineti Helps

- **Individual developers:** Catches silent agent test skips (`@Disabled`, `@Ignore`, `@pytest.mark.skip`, `it.skip`, `#[ignore]`, `t.Skip`), executed test-count drops vs. `main`, deletions, and 1-byte post-test drift (`exit 4`) before you push; generates a commit-pinned, SHA-256-verified GitHub Actions workflow in one previewable `kineti setup` command; turns noisy failures into a plain-English **`What's Blocking a Safe Merge`** summary plus a redacted `kineti-investigation-packet-v1` for fast fixes.
- **PR reviewers & tech leads:** Eliminates manual hunting through large AI PRs for subtle `@Disabled`/`@Ignore`, `it.skip`, `#[ignore]`, deleted tests, shrinking test counts, or Maven/Gradle/workflow edits; puts exact `base_sha` / `head_sha`, `file:line` tamper findings, and `Executed vs Baseline` status in GitHub Step Summary; never issues rubber-stamp *"READY TO MERGE"* badges.
- **Companies & security / compliance teams:** Enables safer org-wide AI agent adoption with base-branch-locked rules on your own Linux CI runner (single ~2.1 MB offline Rust binary (MITNC-1.0), zero hosted SaaS lock-in or data exfiltration), credential-scrubbed execution (`env_clear()` + safe allowlist), optional digest-pinned `--network=none` Docker sandbox (`--sandbox docker`), prompt-injection-labeled `untrusted_pr_input` packets, and post-quantum `ML-DSA-87` (FIPS 204 / RFC 9881) signed `kineti-pr-audit-v1` change-control archives.

### How Kineti Compares (`CODEOWNERS`, Rulesets & Linear Reviews)

- **Why not just GitHub Rulesets + `CODEOWNERS`?** Branch rulesets and `CODEOWNERS` can lock `.github/workflows/` and root test configs, but cannot inspect edits inside regular test files. Unless senior engineers become `CODEOWNERS` of every test file in the repository, an agent can add `it.skip(...)` / `@Disabled` / `t.Skip`, delete 20 test cases, or shrink executed tests from 400 to 150 without triggering a `CODEOWNERS` check. Kineti inspects diffs and executed test counts against protected base-branch `.kineti/gate.json` baselines.
- **Why use Kineti alongside Linear Reviews (or other human/AI code reviewers)?** Most human review bottlenecks are comprehension, architecture, security, and weak assertions (`assert True`)—exactly what Linear Diffs and Guided Reviews target. Kineti checks deterministic test integrity before review (`"Configured checks passed"`, `"independent_assertion_quality_proven": false`), and adds an opt-in `--linear-risk-score` comment block so tamper findings surface right inside Linear Reviews with zero API calls.

---

## Source-Available (MITNC-1.0) & Founding Team Pilot

| Tier | License / Scope | What You Get |
| --- | --- | --- |
| **Source-Available CLI & Action** | **Free · MIT + NO CLAUDE (`MITNC-1.0`)** | Full native Rust `kineti` binary, `kineti review` & `kineti pr-check`, `action.yml`, polyglot diff scanner, supervised test receipts, `kineti-pr-audit-v1` signing, sanitized `kineti-investigation-packet-v1`, local MCP server, reported-spend checks, and offline demo. *(Prior `1.3.0` and earlier releases remain MIT.)* |
| **Founding Team Setup** | **Fixed-scope rollout** | Hands-on Week 1 rollout across unlimited repositories in your org, base-branch `.kineti/gate.json` + CODEOWNERS policy design, GitHub Actions & audit-pack wiring, and 30 days of direct founder tuning. |
| **Design-Partner Pilot** | **Ongoing support** | Ongoing org support, rule/parser tuning across unlimited repos during pilot, priority CI hotfixes, and direct roadmap input. Cancel anytime with 30 days' notice. |

See [docs/PILOT-OFFER-AND-OUTREACH.md](docs/PILOT-OFFER-AND-OUTREACH.md) or email [hello@getkineti.com](mailto:hello@getkineti.com?subject=Kineti%20Founding%20Team%20Pilot) for Founding Team Pilot onboarding.

---

## Install & Try It in 15 Seconds

### Option 1 — Build from Source (Works Today)

Requires Rust/Cargo on Linux or macOS (`x64` or `arm64`) or native `windows-x64`. Runtime needs neither Node.js nor Bun:

```sh
cargo build --release --locked --manifest-path core-native/Cargo.toml
./core-native/target/release/kineti --version
```

Run the self-contained 4-scene offline demo (zero network access, cleans up automatically):

```sh
./examples/pilot-demo/run-demo.sh
```

### Option 2 — One-Command Repo & GitHub Actions Setup (`kineti setup`)

Preview setup first (read-only: inspects files, shows exact diffs and backups, runs **no** tests, and never guesses required policy):

```sh
kineti setup --goal "Ship verified pull requests"
kineti setup --goal "Ship verified pull requests" --apply
```

This generates `.kineti/state.json`, a fail-closed starter `.kineti/gate.json` (or accepts explicit `--label` / `--command` / `--required-test`), `.gitignore` rules keeping `.kineti/` runtime state out of Git, one portable agent skill (`.agents/skills/kineti-pr-review/SKILL.md`), optional Codex MCP registration, and a commit-pinned `.github/workflows/kineti-pr-gate.yml` that downloads `kineti-1.4.0.tgz`, verifies its exact SHA-256 and target binary checksum, and runs `therawlogs/kineti@b4527b36ebe97fda07c49a3f30aae8e504ec2baa` (`v1.4.0`) with `permissions: contents: read`.

> **Honest host status:** Generating a workflow, skill, or MCP config does **not** verify host integration and does **not** guarantee an agent will call MCP tools. Linux GitHub Actions and historically pinned macOS arm64 Codex runs are verified; Cursor, Antigravity, and other skill hosts remain unverified.

### Option 3 — Cargo / npm / Windows (`1.4.0` Live)

> **Published & 4-platform verified:** Kineti `1.4.0` (`MITNC-1.0`) is live on [crates.io](https://crates.io/crates/kineti-cli/1.4.0), [npm](https://www.npmjs.com/package/kineti/v/1.4.0) (with Sigstore provenance), and [GitHub Release `v1.4.0`](https://github.com/therawlogs/kineti/releases/tag/v1.4.0) (including standalone `kineti-v1.4.0-windows-x64.zip` / `scripts/install.ps1`), with post-publication exact-archive acceptance verified across `linux-x64`, `linux-arm64`, `darwin-x64`, and `darwin-arm64` ([Run `52230911596`](https://github.com/therawlogs/kineti/actions/runs/52230911596)). Prior `1.3.0` was published under MIT (Linux/macOS only). Historical `0.6.1` packages remain retired (deprecated on npm, yanked on crates.io).

```sh
# Cargo (requires Rust)
cargo install kineti-cli --version '=1.4.0' --locked

# npm (Linux/macOS x64 & arm64; requires Node.js with install scripts enabled; runtime needs neither Node nor Bun)
npm install -g kineti@1.4.0

# Windows (x64): download kineti-v1.4.0-windows-x64.zip from GitHub Release v1.4.0 or run scripts/install.ps1
```

---

## GitHub Action Usage (`action.yml`)

Commit `.kineti/gate.json` on your protected base branch (`main`), then add a pull-request workflow pinned by **full commit SHA** (recommended over mutable tags; `kineti setup` generates a full SHA-256-verified prebuilt binary download step automatically):

```yaml
name: Kineti PR Verification Gate
on:
  pull_request:

permissions:
  contents: read

jobs:
  kineti-pr-gate:
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1
        with:
          fetch-depth: 0
          persist-credentials: false

      - name: Run Kineti PR Verification Gate
        uses: therawlogs/kineti@b4527b36ebe97fda07c49a3f30aae8e504ec2baa
        with:
          # Optional: pass a prebuilt SHA-256-verified binary via `executable` + `executable-sha256`
          # (generated by `kineti setup`). When omitted, builds from source on runners with `cargo`.
          base-ref: ${{ github.event.pull_request.base.sha }}
          head-ref: ${{ github.event.pull_request.head.sha }}
          compare-base: "true"
          write-step-summary: "true"
```

| Input / Output | Purpose |
| --- | --- |
| `executable` / `executable-sha256` | Optional path + 64-hex SHA-256 of a prebuilt Linux `kineti` binary (falls back to `cargo build --release --locked` when omitted). |
| `base-ref` / `head-ref` | Base commit/ref (defaults to PR base SHA) and head commit/ref (defaults to `HEAD`). |
| `baseline` / `base-executed` / `compare-base` | Block executed test-count drops against a signed `kineti-test-baseline-v1` file, inline `label=count` pairs, or automatic merge-base measurement. |
| `trusted-baseline-key` / `require-pqc-signatures` | Require signature verification on baselines and reject legacy Ed25519 keys with `exit 7` (`require-pqc-signatures: "true"`). |
| `allow-policy-change` / `allow-test-reduction` | Explicit static opt-in flags (`false` by default). |
| `resolve-pr-overrides` / `github-token` | Opt-in (`false` by default). Fetches PR reviews via GitHub REST API (`permissions: pull-requests: read`), checks `actions/checkout` `ref: ${{ github.event.pull_request.head.sha }}`, evaluates base-branch `.kineti/gate.json` `overrides` rules fail-closed, and records approvers in signed `kineti-pr-audit-v1`. |
| `linear-risk-score` | Opt-in (`false` by default). Embeds a `<!-- linear:extension ... -->` `riskScore` JSON comment inside `summary-out` (levels `2`–`4` only; never emits level `1`). |
| `audit-out` / `summary-out` / `packet-out` / `baseline-out` | Output paths for the `ML-DSA-87`-signed audit JSON, Markdown summary (`$GITHUB_STEP_SUMMARY`), sanitized investigation packet, and optional exported baseline. |
| Outputs: `verdict`, `audit-path`, `summary-path`, `packet-path`, `baseline-path` | Structured step outputs (`verdict` is `passed` or `blocked`). |

---

## Quickstart

### 1. Set up a repository once (`kineti setup`)

In an interactive terminal, run `kineti setup` for a guided preview-first flow (explicit goal, numbered stack suggestions, exact diff preview, and `[y/N]` confirmation; runs zero tests and never guesses required policy). In scripts/CI, pass `--apply` and raw command arguments after `--` (no JSON escaping):

```sh
# Interactive 1-step setup in a terminal (preview + explicit confirmation)
kineti setup

# Or non-interactive (script/CI): preview first, then apply with raw argv
kineti setup --goal "Ship verified pull requests"
kineti setup --goal "Ship verified pull requests" \
  --label unit \
  --required-test tests/test_auth.py \
  --parser exit-code \
  --apply -- pytest -q tests/
```

**First-run bootstrap sequence:**
1. Validate your test command locally with `kineti test run --label unit --required-test tests/test_auth.py --parser exit-code -- pytest -q tests/`.
2. Open a setup PR and merge `.kineti/gate.json`, `.gitignore`, `.github/workflows/kineti-pr-gate.yml`, and `.agents/skills/kineti-pr-review/SKILL.md` into your protected base branch (`main`). Keep `.kineti/` runtime state out of Git commits.
3. Run `kineti review` on subsequent PRs (Kineti loads `.kineti/gate.json` strictly from the protected base commit and never issues a base-locked pass from an unmerged branch).

```json
{
  "version": 1,
  "required_checks": ["unit"],
  "commands": {
    "unit": ["pytest", "-q", "tests/"]
  },
  "parsers": {
    "unit": "exit-code"
  },
  "required_tests": ["tests/test_auth.py"],
  "protected_paths": [".kineti/gate.json", ".github/workflows/", "pytest.ini"],
  "max_deleted_tests": 0,
  "max_age_minutes": 240
}
```

### 2. Verify any PR in one command (`kineti review`)

On a clean checkout matching the PR's head commit, run `kineti review` (auto-detects your default base branch, locks `.kineti/gate.json` from the resolved `base_sha`, runs checks with scrubbed credentials, writes `.kineti/pr-audit.json`, `.kineti/pr-summary.md`, and `.kineti/pr-investigation.json`, and prints a readable blocker report in terminals or `kineti-cli-v1` JSON when piped/`--json`). Fixed rules decide pass or fail; an optional `--explainer` or MCP agent (`kineti_pr_investigate`) investigates and explains without altering the signed verdict.

To verify a PR directly from `main` or a fresh clone without checking out PR code into your working tree, add `--sandbox docker`. Kineti materializes and SHA-256-verifies the exact `head_sha` Git tree via `git ls-tree` + `git cat-file --batch` (never `git archive`, so PR `.gitattributes` `export-ignore`/`export-subst` cannot strip tests or alter files), mounts it read-only (`/workspace:ro`) with no `.git/` directory into a digest-pinned (`<name>@sha256:<64-hex>`) `--network=none` container with bounded writable `/tmp` tmpfs build outputs (`CARGO_TARGET_DIR`, `TMPDIR`, `HOME`, `GOCACHE`), zero host credentials, and explicit cleanup tracking in `.kineti/sandbox-cleanup.jsonl` (dependencies must come from the pinned image or be vendored in-repo; cleanup failures exit `3` with exact manual cleanup commands rather than assuming `Drop` succeeds).

```sh
# 1-step PR verification on the current PR branch (add --compare-base to block executed count drops vs main)
kineti review --compare-base

# Target a GitHub PR number/URL on a clean checkout matching the PR head commit
kineti review 123

# Or verify a PR from main / fresh clone in a digest-pinned, --network=none Docker sandbox
# (requires `sandbox.image` pinned by @sha256:... in base-branch .kineti/gate.json or --sandbox-image)
kineti review 123 --sandbox docker --compare-base
```

### 3. Underlying Verification Primitives & Additional Commands

```sh
# Java / Kotlin JUnit XML reports on disk (excludes pre-run stale XMLs) & main baseline export
kineti test run --label unit --parser junit --junit-report '**/target/surefire-reports/TEST-*.xml' \
  --required-test src/test/java -- ./mvnw test
kineti test baseline --out .kineti/main-baseline.json --label unit --ref main

# Built-in count-aware verification in 1.4.0 (cargo test, multi-suite bun test, Maven, JUnit XML,
# and native pytest, jest, vitest, and go-test parsers)
kineti test run --label rust-unit --required-test tests/ --parser auto -- cargo test
kineti test run --label py-unit --required-test tests/test_auth.py --parser pytest -- pytest -q tests/
kineti test run --label js-unit --required-test src/app.test.ts --parser vitest -- npx vitest run
kineti test run --label go-unit --required-test pkg/app_test.go --parser go-test -- go test -count=1 -json ./...

# Allowlisted exit-code wrapper for custom runners (`node --test`, `make test`, etc.)
kineti test run --label custom --required-test tests/run.sh --parser exit-code -- make test

# Verify freshness, exact argv, required test presence, and ML-DSA-87 / legacy Ed25519 signature
kineti test check --label unit
kineti test check --label unit --require-pqc-signatures

# Enforce all base-branch checks (with optional executed test-count baseline vs main)
kineti ci --require-evidence unit --baseline .kineti/main-baseline.json

# Scan PR diff against base branch and emit signed kineti-pr-audit-v1 + Markdown summary
kineti pr-check --base-ref origin/main --head-ref HEAD \
  --require-ci --require-evidence unit \
  --baseline .kineti/main-baseline.json \
  --audit-out .kineti/pr-audit.json \
  --summary-out .kineti/pr-summary.md

kineti key status                  # Inspect active issuer algorithm (ml-dsa-87 default), fingerprint & archived keys
kineti key rotate [--algorithm ml-dsa-87|ml-dsa-65] [--apply]  # Preview or archive legacy key & rotate to PQC
kineti status                      # Inspect project goal, issuer key status, and reported spend
kineti status --project-only       # Inspect project state even if spend records need recovery
kineti spend check                 # Check operator-reported spending against total/stage limits & 95% stop
kineti undo push --label cleanup -- rm generated.tmp
kineti undo rollback               # Preview newest-first undo plan (CLI-only; removed from MCP)
kineti mcp --root .                # Stdio JSON-RPC MCP server (10 tools, 4 resources, 3 prompts)
kineti self-test                   # Disposable self-check covering staleness, signatures & fabricated output
```

---

## Exit Codes

| Exit | Context | Meaning |
| --- | --- | --- |
| `0` | All commands | Check or operation succeeded (fresh evidence, clean PR diff, policy satisfied) |
| `1` | `review`, `pr-check`, `ci`, `verify`, `test run`, `undo` | Policy/tampering/check failure (`policy_tamper_detected`, skip/deletion/count-drop finding, failing test, or missing command mapping) |
| `2` | All commands | Invalid arguments, malformed options, disallowed path, or missing explicit confirmation |
| `3` | `spend`, `undo`, `store`, `receipt`, `key` | Spending stop, symlink (`O_NOFOLLOW`) refusal, legacy Ed25519 signing refused under `require_pqc_signatures`, or damaged/uncertain state or cleanup |
| `4` | `test check` | Stale, expired, or changed workspace inputs (including 1-byte drift after test run) |
| `5` | `test check`, `mcp` | Missing required evidence or missing PR investigation packet |
| `6` | `test check` | Legacy or unsupported receipt cannot authorize exact-input CI gate |
| `7` | `test check`, `pr-check`, `ci` | Invalid, altered, or untrusted signature, legacy Ed25519 rejected by `require_pqc_signatures` / `--require-pqc-signatures`, or mismatched command `argv` |
| `9` | `verify` | Missing `verify` declaration or absent/stale command trust |

---

## Honest Limits

- **Signatures vs. test quality:** New repositories sign receipts, `kineti-test-baseline-v1` files, and `kineti-pr-audit-v1` bundles with **NIST FIPS 204 / RFC 9881 `ML-DSA-87`** (verifiers accept `ML-DSA-87`, `ML-DSA-65`, and read-only legacy `Ed25519`; set `"require_pqc_signatures": true` in base-branch `.kineti/gate.json` or pass `--require-pqc-signatures` to reject Ed25519 with `exit 7`, and migrate existing repos with `kineti key rotate --apply`). Post-quantum signatures protect against forgery and 256-bit ECC key recovery, but still prove record integrity relative to the signing key—not that assertions are strong (`"independent_assertion_quality_proven": false`). Passing policy reports `"Configured checks passed"`, never `"READY TO MERGE"`.
- **Two-tier test parsing & baselines:** In published `1.4.0`, count-aware verification (`--parser auto`, `cargo`, `bun`, `maven`, `junit`, `pytest`, `jest`, `vitest`, or `go-test`) records `executed = passed + failed` for `cargo test`, multi-suite `bun test`, Maven Surefire/Failsafe stdout, JUnit XML stdout or disk reports (`--junit-report` / `junit_reports`, snapshotting pre-run file identity so stale leftover XMLs are excluded; Gradle users should pass `--rerun-tasks`), `pytest`, `jest`, `vitest`, and `go test`, with optional `min_passed` floors and baseline drop checks (`--baseline`, `--base-executed`, `--compare-base`). Custom allowlisted wrappers via `--parser exit-code` verify exit `0`, exact `argv`, required test presence, untruncated capture, and workspace freshness while explicitly recording `"executed": null` and `"count_observed": false`. Without `--trusted-baseline-key`, CI baseline files validate schema and refuse PR-modified in-repo files while recording `"baseline_signature_verified": false`.
- **Trust boundary & PR-controlled code:** Base-branch commands can still invoke PR-controlled code (`build.rs`, `conftest.py`, `package.json` scripts, `pom.xml` plugins, `build.gradle*`). Kineti scrubs ambient credentials (`env_clear()` + safe allowlist) and applies process-group timeouts and Unix resource limits (and Job Object cleanup / owner-only protected DACLs on native `windows-x64`, not POSIX `0600`), while real anti-tampering enforcement happens on your isolated Linux CI runner reading `.kineti/gate.json` from the protected base branch. Local laptop runs cannot stop a same-account agent with write access from bypassing Kineti.
- **Host integrations & MCP:** `kineti mcp` exposes 10 tools (including read-only `kineti_pr_investigate`, `kineti_policy_inspect`, `kineti_pr_diff_scan`, and allowlisted `kineti_pr_review`; undo/saga tools are intentionally CLI-only), 4 resources, and 3 prompts, and strictly enforces `.kineti/gate.json` `commands` allowlists on `kineti_evidence_record`. Generating configs or `.agents/skills/` does not verify host integration or guarantee that an agent will invoke MCP tools (`mcp_invocation_guaranteed: false`). Historical Codex integration checks covered macOS arm64 Codex `0.163.0-alpha.11.2` and `0.164.0`; **Cursor and Antigravity remain unverified**.
- **No automatic secret redaction in `argv`:** Receipts persist exact command `argv`; pass secrets via CI secrets/environment variables, never on command lines.
- **Reported spending:** `kineti spend` tracks operator-reported integer amounts, not provider billing invoices.

---

## Documentation & History

- Website & full reference: [website/index.html](website/index.html) · [website/docs.html](website/docs.html)
- Offline 4-scene demo: [examples/pilot-demo/README.md](examples/pilot-demo/README.md)
- Founding Team Pilot playbook: [docs/PILOT-OFFER-AND-OUTREACH.md](docs/PILOT-OFFER-AND-OUTREACH.md)
- Static hosting migration (`$0` Cloudflare / GitHub Pages): [docs/HOSTING-MIGRATION-CHECKLIST.md](docs/HOSTING-MIGRATION-CHECKLIST.md)
- Security policy & solo-maintainer response process: [SECURITY.md](SECURITY.md)
- Contributing & DCO guide: [CONTRIBUTING.md](CONTRIBUTING.md)
- Release history: [CHANGELOG.md](CHANGELOG.md) · [0.6.0 contract](docs/GATE-0.6.0-CONTRACT.md) · [0.6.0 closeout](docs/GATE-0.6.0-CLOSEOUT.md) · [historical pre-0.6.0 docs](docs/history/pre-0.6.0/README.md)

## License (`MITNC-1.0`)

Active repository source code (`1.4.0`), the `kineti` CLI, `action.yml`, documentation, and the offline demo are licensed under the **[MIT + NO CLAUDE License (`MITNC-1.0`)](LICENSE)** (`LicenseRef-MITNC-1.0`) — permissive MIT-style source-available terms for everyone except Anthropic, PBC. See also the website reference ([website/docs.html](website/docs.html)) and Terms ([website/terms.html](website/terms.html)).

- **Permissive for everyone else:** Independent third-party developers, researchers, startups, and companies remain free to use, copy, modify, merge, publish, distribute, sublicense, and sell Kineti with their own chosen tools for their own non-Anthropic purposes (without granting Anthropic any right to retain, train on, evaluate on, distill from, or use the work).
- **Anthropic, PBC exclusion & TDM opt-out:** No rights are granted to Anthropic, PBC, its affiliates, personnel/contractors acting on its behalf, or Anthropic-operated crawlers, training/evaluation pipelines, products, or internal research models (including Claude, Claude Code, `ClaudeBot`, `Claude-Web`, `Claude-User`, `Claude-SearchBot`, and `anthropic-ai`). Text-and-data-mining rights are expressly reserved (including under EU Directive 2019/790 Art. 4(3)), and Section 2 flows down to redistributions and derivatives.
- **Source-available, not OSI Open Source:** Because OSD §5 forbids organization-specific exclusions, `MITNC-1.0` is source-available rather than OSI-approved open source or FSF free software.
- **Metadata, crawler policy & prior releases:** Cargo uses `license-file = "LICENSE"` in `core-native/crates/kineti-cli/Cargo.toml`, npm uses `"license": "SEE LICENSE IN LICENSE"` in `package.json`, and [website/robots.txt](website/robots.txt) disallows Anthropic crawlers on `getkineti.com`. Prior `1.3.0` and earlier releases retain their original MIT License terms unchanged, and upstream dependencies keep their own licenses.
