# Kineti Documentation (Markdown)

Live published release: **`1.4.0`** (2026-12-28) | License: **MIT + NO CLAUDE (`LicenseRef-MITNC-1.0`)**  
Tag `v1.4.0` at `b4527b36ebe97fda07c49a3f30aae8e504ec2baa` | 4-platform acceptance run `52230911596`

> Verify PRs against base-branch policy, run supervised checks, gather evidence, and explain what blocks a safe merge. Fixed rules decide pass or fail.

## 1. Local Checks vs. Protected CI Checks

| Surface | Who It Helps | Commands | Trust Boundary |
| --- | --- | --- | --- |
| **Local developer checks** | Developers & coding agents on macOS / Linux (`x64` / `arm64`) and Windows (`x64`) | `kineti review`, `kineti test run/check`, `kineti spend`, `kineti undo`, `--sandbox docker`, `kineti hooks`, `kineti doctor` | Fast pre-push feedback (`automatic_interception: false`) |
| **Protected CI checks** | Team leads & engineering managers on GitHub Actions, GitLab CI, Buildkite, CircleCI, Bitbucket, Azure DevOps | `uses: therawlogs/kineti@b4527b36ebe97fda07c49a3f30aae8e504ec2baa` or `kineti pr-check --ci-auto` (loads `.kineti/gate.json` from protected base branch) | Real enforcement boundary (`ci_runner_trust_boundary: true`) |

## 2. Install (`1.4.0`)

```sh
# npm (prebuilt native binary for Linux/macOS x64 & arm64; zero Node.js runtime needed after install)
npm install -g kineti@1.4.0

# Cargo (builds from crates.io)
cargo install kineti-cli --version '=1.4.0' --locked

# Shell installer (Linux / macOS x64 & arm64)
curl -fsSL https://getkineti.com/install.sh | sh
```

Windows (`x64`): download `kineti-v1.4.0-windows-x64.zip` from GitHub Release [`v1.4.0`](https://github.com/therawlogs/kineti/releases/tag/v1.4.0) (verified via `SHA256SUMS.txt` / `scripts/install.ps1`), or run `cargo install kineti-cli --version '=1.4.0' --locked`. Prior `1.3.0` covers Linux and macOS only.

## 3. Setup & Local Workflow

```sh
# Preview files first (read-only)
kineti setup --goal "Your repo goal"

# Apply .kineti/gate.json, workflow template, and portable skill
kineti setup --goal "Your repo goal" --apply

# Local PR review against main
kineti review --base-ref main --compare-base

# Fast read-only diff scan before committing
kineti review --diff-only

# Verify a check receipt, environment, and spend ceiling
kineti test check --label unit
kineti doctor
kineti spend check
```

Local developer & host-config commands in `1.4.0`:
- `kineti review --diff-only`: fast read-only scan of working-tree or commit-range changes for policy/test tampering before committing.
- `kineti hooks status|install|uninstall`: preview-first, ownership-marked `pre-commit` / `pre-push` hooks (`automatic_interception: false`; protected CI remains the enforcement boundary).
- `kineti setup --host codex|cursor|antigravity|vscode|opencode|all|none`: safe JSON merge and ownership-marked instruction blocks (`config-generated-unverified` until automated host protocol tests pass; Anthropic/Claude disallowed under `MITNC-1.0`).
- `kineti schema [<command>]`: machine-readable CLI argument and exit-code schema.

## 4. `.kineti/gate.json` Policy Schema

Machine-readable schema: [`/schemas/gate-v1.schema.json`](https://getkineti.com/schemas/gate-v1.schema.json)

Key fields:
- `version`: integer (`1`).
- `required_checks`: non-empty array of check labels enforced in CI.
- `commands`: map of label -> exact allowlisted `argv` string array.
- `parsers`: map of label -> `auto | cargo | bun | junit | maven | pytest | jest | vitest | go-test | exit-code`.
- `required_tests`: array or per-label map of test files/directories hashed into receipts.
- `protected_paths`: paths that trigger `policy_tamper_detected` unless approved by maintainer override.
- `max_deleted_tests`, `max_test_count_drop`, `require_baseline`, `max_age_minutes`.
- `require_pqc_signatures`: require `ML-DSA-87` / `ML-DSA-65` signatures (reject legacy `Ed25519` with exit `7`).
- `overrides`: `{ maintainers, allow_self_approval, min_approvals }`.

## 5. GitHub Action & Multi-CI (Protected CI)

Loads `.kineti/gate.json` strictly from the protected base commit, scans PR diffs for deleted tests, skip/ignore markers (`#[ignore]`, `@pytest.mark.skip`, `it.skip`, `t.Skip`, `@Disabled`, `@Ignore`), and weakening flags, verifies signed evidence, and emits a signed `kineti-pr-audit-v1` JSON bundle and Markdown summary.

```yaml
- uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1
  with:
    ref: ${{ github.event.pull_request.head.sha }}
    fetch-depth: 0
    persist-credentials: false
- uses: therawlogs/kineti@b4527b36ebe97fda07c49a3f30aae8e504ec2baa
  with:
    base-ref: ${{ github.event.pull_request.base.sha }}
    head-ref: ${{ github.event.pull_request.head.sha }}
    resolve-pr-overrides: "true"
    github-token: ${{ github.token }}
    require-pqc-signatures: "true"
```

Multi-CI, SARIF, and offline governance commands in `1.4.0`:
- `kineti pr-check --ci-auto`: detects GitHub Actions, GitLab CI, Buildkite, CircleCI, Bitbucket Pipelines, and Azure DevOps environment variables (explicit flags always take precedence).
- `--sarif-out <path>`: writes SARIF 2.1.0 findings for inline PR annotations (with redacted snippets).
- Turnkey templates under `examples/ci/` (`gitlab-ci-kineti.yml`, `buildkite-kineti.yml`, `circleci-kineti.yml`) plus `scripts/ci/gitlab-override-evidence.sh`.
- `kineti audit verify <file-or-dir> [--trusted-key <pem>] [--require-pqc-signatures]`: offline canonical-v2 signature verification across single or batch audit bundles.
- `kineti report --in <audit-dir> --out <path> [--format html|json|md]`: offline static EM governance report (zero external scripts/CDNs, fails closed on invalid signatures).
- `kineti policy check [--file <path>] [--template <org-gate.json>] [--strict]`: static `.kineti/gate.json` linter and org golden-template drift checker.

## 6. MCP Server (`kineti mcp`, stdio JSON-RPC)

No HTTP listener, no model turns inside `kineti`, and `undo`/`saga` remain strictly CLI-only.

- **Published `1.4.0`:** exposes `outputSchema`, `structuredContent`, property descriptions/enums, 10 tools (`kineti_status`, `kineti_evidence_record`, `kineti_evidence_check`, `kineti_spend_record`, `kineti_spend_status`, `kineti_verify_gate_status`, `kineti_pr_investigate`, `kineti_policy_inspect`, `kineti_pr_diff_scan`, `kineti_pr_review`), 4 resources (`kineti://policy/base`, `kineti://status`, `kineti://audit/latest`, `kineti://investigation/latest`), and 3 prompts (`pre-push-verify`, `explain-merge-blockers`, `repo-policy-audit`).
- Server card: [`/.well-known/mcp/server-card.json`](https://getkineti.com/.well-known/mcp/server-card.json).

## 7. Security & Limitations

- Signatures (`ML-DSA-87`, FIPS 204 / RFC 9881) prove integrity of recorded bytes, **not** independent test execution or assertion quality (`independent_assertion_quality_proven: false`).
- Investigation packets (`/schemas/investigation-packet-v1.schema.json`) redact secrets, mark PR diffs/logs `"trust": "untrusted_pr_input"` with `"instructions_in_data": "ignore"`, and include per-packet random delimiter nonces, `blockers[]`, `remediation`, and `--max-packet-bytes`.
- Reported spending enforces integer USD ceilings with a 95% stop, without verifying live provider bills (`provider_billing: "unknown"`).
- Platform status: Published `1.4.0` covers Linux and macOS (`x64` / `arm64`) plus native `windows-x64` (`kineti-v1.4.0-windows-x64.zip`, `scripts/install.ps1`, and `cargo install kineti-cli`) using Win32 `BCryptGenRandom`, `CreateFileW` reparse-point/junction refusal, Job Object process-tree cleanup, and owner-only protected DACLs (documented as DACL-equivalent, not POSIX `0600`). Prior `1.3.0` covers Linux and macOS only. Cursor and Antigravity host integrations remain unverified.
- Licensed under `LicenseRef-MITNC-1.0` (MIT + NO CLAUDE). Prior `1.3.0` MIT copies retain their original copyright notice and MIT terms unchanged. No Anthropic/Claude integrations are supported.

## 8. Exit Codes

| Code | Meaning |
| --- | --- |
| `0` | Passed / success |
| `1` | Blocked by policy, tamper finding, count drop, or failing check |
| `2` | Invalid arguments or dirty checkout refusal |
| `3` | Runtime, I/O, integrity, or missing-state error |
| `4` | Stale evidence (inputs, policy, command, or runtime changed) |
| `5` | Missing required evidence or artifact |
| `6` | Reported spending limit reached |
| `7` | Signature verification or PQC policy failure |
| `8` | Interrupted or uncertain undo state |
| `9` | Missing or untrusted verify declaration |
