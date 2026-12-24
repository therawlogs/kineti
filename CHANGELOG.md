## 1.4.0 — Agent-Native Core, Multi-CI Governance, Native Windows & MITNC-1.0 (candidate)

- **License switched to `MIT + NO CLAUDE License (MITNC-1.0)` (`LicenseRef-MITNC-1.0`):** Replace `LICENSE` and `core-native/crates/kineti-cli/LICENSE` with verbatim `MITNC-1.0` (preserving copyright holder `Praveen Kumar`), set `license-file = "LICENSE"` in `core-native/crates/kineti-cli/Cargo.toml` (removing workspace `license = "MIT"`), set `"license": "SEE LICENSE IN LICENSE"` in `package.json`, add `website/robots.txt` disallowing Anthropic crawlers, add `website/docs.html#license` and expanded `README.md` license docs, refresh `website/sitemap.xml` and legal dates, and enforce automated `MITNC-1.0` parity checks in `scripts/check-site-and-docs.py` (`#68`). Previously distributed `1.3.0` and earlier releases retain their original MIT License terms unchanged.
- **`1.3.0` published closeout:** Pin `setup.rs` workflow template and `native_gate.rs` assertions to published `v1.3.0` (`bcc87a3e20924e3fb9b956ceb586f4e43228604d`, `kineti-1.3.0.tgz` SHA-256 `dcd2ff4a56f792fcf0c76af98554c2389806417c79d3b4a6e71572042b6bddb2`), update `scripts/install.sh` default to `1.3.0`, refresh live docs and `website/` pages for `1.3.0`, and tighten `scripts/check-site-and-docs.py` against stale `1.2.0` references (`#69`).
- **Footprint, runtime & CI optimization (Phases 1–3):** Slim Rust dependencies, optimize hot loops, prune dead repository bloat, deduplicate core helpers, stream freshness checks, optimize website assets, collapse protected action logic into `scripts/action-verify.sh`, deduplicate workflows, and apply release-only `CARGO_ENCODED_RUSTFLAGS` with host-path hygiene checks (`#70`, `#71`, `#73`).
- **Local vs. CI framing (`website/` & `README.md`):** Clearly separate local developer checks on developer devices from protected CI merge gates for team leads and engineering managers (`#72`).
- **M1 Agent-Native Core:** Upgrade `kineti mcp` to MCP v2 (10 tools including `kineti_policy_inspect`, `kineti_pr_diff_scan`, and allowlisted `kineti_pr_review`; 4 resources; 3 prompts; `outputSchema` and `structuredContent`), add `kineti schema`, strictly read-only `kineti doctor`, structured `error_code` / `blockers[]` / `remediation` envelopes, random delimiter nonces and `--max-packet-bytes` for investigation packets, and agent-native website assets (`/llms.txt`, `/docs.md`, `/schemas/*.json`, `/.well-known/mcp/server-card.json`) (`#74`).
- **M2 Developer & Repo Onboarding:** Add `kineti review --diff-only` for working-tree and commit-range checks, preview-first `kineti hooks status|install|uninstall` (`automatic_interception: false`), and multi-host `kineti setup --host codex|cursor|antigravity|vscode|opencode|all|none` (rejecting Anthropic/Claude hosts under `MITNC-1.0` and reporting `config-generated-unverified` honestly until host protocol tests pass) (`#75`).
- **M3 Multi-CI, SARIF 2.1.0 & Offline Governance:** Add `kineti pr-check --ci-auto` across 6 CI providers, `--sarif-out` (SARIF 2.1.0), GitLab/Buildkite/CircleCI templates and GitLab override helper, `kineti audit verify`, offline static `kineti report` (HTML/JSON/Markdown with zero external network requests), and `kineti policy check` (`#77`).
- **M4 Native `windows-x64` support:** Extract `src/platform/{mod,unix,windows}.rs` using direct Win32 FFI (`BCryptGenRandom`, `CreateFileW` reparse-point/junction refusal, Job Object process-tree cleanup, and owner-only protected DACLs documented as DACL-equivalent rather than POSIX `0600`), add `scripts/install.ps1`, add `test-windows` (`windows-latest`) CI verification, and package standalone `kineti-v1.4.0-windows-x64.zip` while keeping the 4-target Unix npm tarball untouched for `G17` (`#78`, `#79`).
- **Pre-release audit fixes:** Fix `kineti doctor` checking `ks["pqc"]` instead of nonexistent `ks["pqc_signature"]` so `ML-DSA-87` issuer keys report `"status": "ok"`, add Windows runner OS handling in `scripts/native-runner-identity.py`, strip trailing POSIX/Windows separators in `scripts/ci_release.py`, gate the Unix `Read` import for macOS builds, and retry transient Windows NTFS `STATUS_DELETE_PENDING`/sharing errors in `Lock` and private file writes.
- **Release candidate status:** Unpublished `1.4.0` source-available (`MITNC-1.0`) release candidate (`1.3.0` remains the active published release on `crates.io`, `npm`, and GitHub Release `v1.3.0` under MIT); exact 5-platform candidate archives (`linux-x64`, `linux-arm64`, `darwin-x64`, `darwin-arm64` npm tarball + standalone `windows-x64` zip), SHA-256 digests, accounting review, registry publication, and live `getkineti.com` deployment require separate explicit owner approval.

## 1.3.0 — PR-Scoped Maintainer Overrides, Native Polyglot Count Parsers & Linear Reviews riskScore (2026-12-16)

- **Fail-closed PR-scoped maintainer overrides (`pr_guard.rs`, `action.yml` & `scripts/action-verify.sh`):** Add base-branch `.kineti/gate.json` `overrides` policy (`maintainers`, `allow_self_approval`, `min_approvals`, distinct `allow_policy_change_token` / `allow_test_reduction_token`) and commit-bound `kineti-override-evidence-v1` / `--override-evidence` verification (`resolve-pr-overrides: "true"` in `action.yml` with `pull-requests: read` and exact PR head SHA checkout). Records approving maintainer login(s) and review IDs in signed `kineti-pr-audit-v1` without permitting skipped/disabled test markers or self-weakening base rules (`#61`, `#65`).
- **Native pure-Rust count parsers (`receipt.rs`):** Add first-class count-aware parsers (`--parser pytest|jest|vitest|go-test`, plus `auto` inference for explicit `pytest`/`jest`/`vitest`/`go-test` labels) covering `pytest` summaries, `jest`/`vitest` text and JSON reporters, and `go test -json` / `-v` fallback so `--compare-base`, `kineti test baseline`, and `kineti ci` measure executed counts directly without external JUnit plugins (`#61`).
- **Opt-in Linear Reviews `riskScore` integration (`pr_guard.rs` & `action.yml`):** Add `--linear-risk-score` (`linear-risk-score: "true"` in `action.yml`) embedding a deterministic `<!-- linear:extension ... -->` `riskScore` comment block inside `pr-summary.md` with zero external API calls (`levels 2–4` for tamper/override/count-drop findings; never emits `level 1`) alongside clear `CODEOWNERS` and Linear positioning docs (`#61`).
- **Self-dogfooding policy & CI job (`.kineti/gate.json` & `.github/workflows/kineti-gate.yml`):** Commit base-branch `.kineti/gate.json` and run `kineti-pr-gate` directly against repository pull requests (`#63`, `#65`).
- **Security, parity & release tooling hygiene (`#59`, `#60`, `#62`, `#64`):** Remove hardcoded release versions across CLI `help()`, `native_gate.rs`, `install.cjs`, `test-native-installer.cjs`, packaging/acceptance scripts, and `release.yml`/`verify-published.yml`; remove unreferenced legacy `public/` HTML; refresh `SECURITY.md`, `install.sh`, and offline pilot demo banners; expand `scripts/check-site-and-docs.py`; update `zeroize` to `1.9.2` and `sha2` to `0.11.3`; add crates.io discoverability metadata (`homepage`, `documentation`, `keywords`, `categories`) to `kineti-cli`.
- **Published archives & 4-platform acceptance (MIT License):** Tag `v1.3.0` (`bcc87a3e20924e3fb9b956ceb586f4e43228604d`) published under the MIT License; candidate run `49721376876`; `crates.io` (`kineti-cli 1.3.0`, `197,407` bytes, SHA-256 `05706ed9f30729abe6b0f80489b677d5d9d1f539ee7944985232fa70751d4cae`), `npm` (`kineti@1.3.0`, `4,613,866` bytes, SHA-256 `dcd2ff4a56f792fcf0c76af98554c2389806417c79d3b4a6e71572042b6bddb2`), and GitHub Release `v1.3.0`; post-publication 4-platform exact-archive acceptance passed across `linux-x64`, `linux-arm64`, `darwin-x64`, and `darwin-arm64` (Actions run `49776628027`).

## 1.2.0 — Post-Quantum ML-DSA-87 Signatures, Java/JVM Guardrails & Executed Test Baselines (2026-12-07)

- **Post-quantum FIPS 204 / RFC 9881 `ML-DSA-87` default signatures (`crypto.rs` & `kineti key`):** Migrate default signing for test receipts, `kineti-test-baseline-v1` baselines, and `kineti-pr-audit-v1` PR audit bundles to pure-Rust NIST FIPS 204 `ML-DSA-87` (Security Category 5 / CNSA 2.0, RFC 9881 seed-only PKCS#8 private keys with mandatory Section 8.2 `both` seed consistency checks and zeroized secret buffers), while retaining read-only legacy `Ed25519` verification and `ML-DSA-65` support with strict `"signature_algorithm"` + `"issuer_key"` canonical payload binding. Add preview-first `kineti key status` and `kineti key rotate [--algorithm ml-dsa-87|ml-dsa-65] [--apply]` (archiving prior keys in `.kineti/keys/` without deleting historical records), optional base-branch `require_pqc_signatures` / `--require-pqc-signatures`, and the `getkineti.com` WebPKI TLS chain audit runbook (`docs/HOSTING-MIGRATION-CHECKLIST.md`).
- **Java/Kotlin PR diff anti-tampering & Maven/Gradle weakening guardrails (`pr_guard.rs`):** Detect newly added `@Disabled`, `@Ignore`, JUnit 5 conditional disable annotations (`@DisabledIf*`, `@DisabledOnOs`, `@DisabledOnJre`, `@DisabledForJreRange`, `@DisabledInNativeImage`), TestNG `@Test(enabled = false)`, and `Assumptions.abort(...)` (`added_java_disabled_or_ignore`) with string-masked and XML-comment-aware scanning, track JVM `@Test` / `@ParameterizedTest` / `@RepeatedTest` / `@TestFactory` / `@TestTemplate` net deletions, and block Maven/Gradle test-skip edits (`-DskipTests`, `-Dmaven.test.skip`, `-DskipITs`, `<skipTests>true</skipTests>`, `gradle -x test` / `--exclude-task`, `test.enabled = false`).
- **JUnit XML disk reports, Maven Surefire parser & executed test counts (`receipt.rs`):** Record explicit `executed = passed + failed` on count-aware receipts, add `--parser maven` (and `auto` fallback) for Maven Surefire/Failsafe summaries, and add repeatable `--junit-report` / `junit_reports` file/dir/glob verification with `O_NOFOLLOW` symlink refusal and pre/post-run freshness snapshots that exclude stale leftover XML files (`stale_reports_skipped`).
- **Signed executed test-count baselines (`kineti test baseline` & `baseline.rs`):** Export signed `kineti-test-baseline-v1` snapshots from fresh count-aware receipts, verify PR executed counts against `--baseline`, `--base-executed`, or automatic merge-base `--compare-base` in `review`, `pr-check`, `ci`, and `action.yml` (`executed_test_count_drop`), refuse PR-modified in-repo baseline files, enforce base-branch `require_baseline` / `max_test_count_drop` and `--trusted-baseline-key`, and update `kineti setup` for Maven/Gradle projects.
- **Published archives & 4-platform acceptance:** Tag `v1.2.0` (`059631e2c91561ccb61691f67bdfa85a7a85d9af`) preserves all dated historical releases and the 13 unresolved historical monetary records at `$0` new paid spending under the owner-approved narrow publication-policy exception. Exact bit-for-bit verified archives (candidate run `47792441565`, publish run `47795430550`) published to `crates.io` (`kineti-cli 1.2.0`, `182,475` bytes, SHA-256 `48c1c4e732c19c676a254acf74527a8d038ae481a5865aa1b140b4b7ce410112`), `npm` (`kineti@1.2.0` with provenance, `4,521,950` bytes, SHA-256 `df1b81bb5a4e173404a7fd58bf41dd686cf82a24cfcfa8c9741e1e4211af3c98`), and GitHub Release `v1.2.0`; post-publication exact-archive acceptance passed across `linux-x64`, `linux-arm64`, `darwin-x64`, and `darwin-arm64` (Actions run `47795958380`), and `kineti setup` workflow pins were updated post-publication to `v1.2.0` (`therawlogs/kineti@059631e2c91561ccb61691f67bdfa85a7a85d9af`).

## 1.1.0 — 1-Step PR Verification Front Door, Setup & Isolated Docker Sandbox (2026-11-28)

- **Unified PR verification front door (`kineti review`):** Auto-detects the default base branch, locks `.kineti/gate.json` strictly from the resolved `base_sha`, enforces a strict local checkout guard (`HEAD == head_sha` and clean working tree before running checks locally), runs checks under credential-scrubbed execution (`env_clear()` + safe allowlist + Unix resource limits), enforces 5-part receipt reuse binding (`can_reuse_receipt`), writes ignored `.kineti/pr-audit.json` / `pr-summary.md` / `pr-investigation.json` artifacts by default (`--no-artifacts` opt-out), renders readable blocker output in interactive TTYs and `kineti-cli-v1` JSON when piped/`--json`, and reports **`Configured checks passed`** (never *"READY TO MERGE"*).
- **One-command repo & CI onboarding (`kineti setup`):** Preview-first setup (strictly read-only in non-TTY unless `--apply`; guided interactive TTY wizard with numbered read-only suggestions, exact diff preview, and `[y/N]` confirmation; runs zero tests and never silently guesses required policy) supporting raw `-- <argv...>`, fail-closed starter `.kineti/gate.json`, `.gitignore` owned block, Codex MCP registration, one portable skill (`.agents/skills/kineti-pr-review/SKILL.md`), and a commit-pinned `.github/workflows/kineti-pr-gate.yml` (updated post-publication to pin the verified `v1.1.0` release archive and `therawlogs/kineti@3d70566f5c64c71eef48c37354d0686c202c71d3`).
- **Reproducible digest-pinned Docker sandbox (`--sandbox docker`):** Materializes and SHA-256-verifies the exact `head_sha` Git tree via `git ls-tree -r -z` + `git cat-file --batch` (immune to PR `.gitattributes` `export-ignore`/`export-subst`, excluding `.git/`, rejecting submodules and escaping/absolute symlinks), requires immutable `<name>@sha256:<64-hex>` images (refusing CLI override of base-branch pinned `sandbox.image`), runs with `--network=none`, `--read-only`, `--cap-drop=ALL`, bounded writable `/tmp` tmpfs build outputs, and zero host credentials, logs durable cleanup intent/outcomes in `.kineti/sandbox-cleanup.jsonl`, handles `SIGINT`/`SIGTERM` cancellation, and surfaces explicit `exit 3` manual cleanup commands if removal fails. Supports zero-init PR review while enforcing parent-repo historical-record integrity (G09).
- **Sanitized AI investigation packet & read-only MCP tool:** Emits secret-redacted `kineti-investigation-packet-v1` tagged `"trust": "untrusted_pr_input"` (`instructions_in_data: "ignore"`), adds read-only `kineti_pr_investigate` as the 7th MCP tool, and supports post-verdict advisory `--explainer <cmd>` without altering the signed verdict.
- **JUnit XML parser & release tooling:** Adds count-aware `--parser junit` support for `pytest`, `jest`, `vitest`, and Go JUnit XML output, consolidated OIDC release/acceptance workflows (`publish.yml`, `verify-published.yml`), standalone shell installer (`scripts/install.sh`), and aligned website/README positioning.
- **Published archives & 4-platform acceptance:** Tag `v1.1.0` (`3d70566f5c64c71eef48c37354d0686c202c71d3`) preserves all dated historical releases and the 13 unresolved historical monetary records at `$0` new paid spending under the owner-approved narrow publication-policy exception. Exact bit-for-bit verified archives (candidate run `46187603741`, publish run `46188745536`) published to `crates.io` (`kineti-cli 1.1.0`, `142,469` bytes, SHA-256 `1f178bf5b4d4319809100185fb33461b050753e06790481bc33a5a864bd94c92`), `npm` (`kineti@1.1.0` with provenance, `4,203,019` bytes, SHA-256 `e56e831a87a936fb0a1a4158b9f3df32ba3fb323790969f66319e39b5ff11aeb`), and GitHub Release `v1.1.0`; post-publication exact-archive acceptance passed across `linux-x64`, `linux-arm64`, `darwin-x64`, and `darwin-arm64` (Actions run `46188997336`).

## 1.0.1 — Open-Core AI-PR Verification & Anti-Tampering Gate (2026-11-24)

- **Base-branch PR policy & anti-tampering gate (`kineti pr-check`):** Load `.kineti/gate.json` strictly from the protected base commit (`git show <base>:.kineti/gate.json`), fail closed on unauthorized policy/workflow edits (`policy_tamper_detected`), and scan PR diffs across Rust, Python, JS/TS, and Go for deleted required test files, net test deletions, added skip/ignore/only/xfail/todo markers (including inline and multi-line block-comment smuggling), and weakened runner flags or `package.json` `"test"` scripts.
- **Signed compliance packs (`kineti-pr-audit-v1`):** Emit canonical Ed25519-signed JSON audit bundles and Markdown PR summary tables with `--require-ci` consistency verification and explicit honesty flags (`independent_assertion_quality_proven: false`, `ci_runner_trust_boundary: true`, `automatic_interception: false`).
- **Upgraded Linux GitHub Action (`action.yml`):** Preflight fail-fast `pr-check`, base-branch command/parser/min-passed extraction, supervised `kineti test run` + `kineti ci`, final `pr-check --require-ci --require-evidence`, and `$GITHUB_STEP_SUMMARY` output with read-only permissions and zero `${{` inside `run:` blocks.
- **Two-tier streaming `O_NOFOLLOW` freshness & constant-size receipts:** Stream-hash files in 64 KiB `O_NOFOLLOW` chunks (Tier 1 Git index + root/nested `.gitignore` + `.git/info/exclude`; Tier 2 bounded pure-Rust walker without `legacy`/`build`/`target` blind spots); store constant-size `inventory_sha256` + `inventory_count` in `.kineti/evidence.jsonl` with single-buffer appends and locked reads.
- **Polyglot test verification & parser fixes:** Fix multi-suite `bun test` parsing to sum all suites; add `--allow-ignored` and unified scalar/map `min_passed` support; add allowlisted `--parser exit-code` (`kineti-exit-code-v1`, `count_observed: false`) for `pytest`, `jest`, `vitest`, `go test`, `node --test`, and `make test`.
- **Security hardening:** Close both MCP host-RCE vectors (strict `.kineti/gate.json` command allowlisting on `kineti_evidence_record`; remove `kineti_saga_push` and `kineti_saga_rollback` from MCP); fail closed in `kineti ci` when required labels lack declared command mappings; fix multi-project Codex `init` collision and keep backups out of project trees (`<codex-home>/.kineti-backups`, `0600`); delete the unbounded `.kineti/mirror.json` ceiling override; resolve relative executables against `--root`; enforce `O_NOFOLLOW` across state/key/audit paths; add `kineti status --project-only` and subcommand `--help`.
- **Open-core (MIT) & offline pilot kit:** Keep the CLI, GitHub Action, and 4-scene offline demo (`examples/pilot-demo/run-demo.sh`) open-core MIT alongside optional paid Founding Team Pilot onboarding; redesign `website/` with zero trackers or external CDN scripts.
- **Published archives & 4-platform acceptance:** Tag `v1.0.1` (`de407ee559d4828e390e166fc30cbbf4c79fa43c`) leaves the dated `2026-09-07` historical `v1.0.0` GitHub tag/release (`1d1d63b`) untouched and preserves all 13 unresolved historical monetary records at `$0` new paid spending under the owner-approved narrow publication-policy exception. Exact bit-for-bit verified archives published to `crates.io` (`kineti-cli 1.0.1`, `100,288` bytes, SHA-256 `37088afe55bf7b45b050e3da49932ecd982827b6d86c88bd3a61554078e51c2f`), `npm` (`kineti@1.0.1`, `3,884,179` bytes, SHA-256 `81c5729a51d21fe7f414c33433f6055bdc0dcfe498ab25fee7c94612dc08f886`), and GitHub Release `v1.0.1`; post-publication exact-archive acceptance passed across `linux-x64`, `linux-arm64`, `darwin-x64`, and `darwin-arm64` (Actions run `45355978482`).

The historical 0.6.1 and earlier entries below are retained verbatim.

## 0.6.1 — unreleased native gate repair candidate

- Use one deadline for child completion and both output streams; bound cleanup and preserve uncertain undo intent.
- Keep exact argv, exit meanings, output retention and legacy signature compatibility; add live fault and lifecycle regressions.
- Request owner-only permissions for new append and lock files. Historical files keep their modes pending separately approved recovery.
- Refresh native contributor and security guidance, retaining disclosure/support commitments and documenting exact-argv secret-handling limits.
- Declare the exact Cargo verification argv without granting trust or rewriting old receipts.
- Prepare consistent Cargo/npm/runtime metadata for 0.6.1. Exact final artifacts, installed footprints, fresh host/platform evidence and publication approval remain separate requirements.

The previous 0.6.0 candidate entry below is retained verbatim as history. Its
[dated closeout](docs/GATE-0.6.0-CLOSEOUT.md) records the later published result;
those original artifacts and approvals do not authorize 0.6.1 publication.

## 0.6.0 — unreleased native gate candidate

- Replace the assistant/harness product with one native safety and reported-spending gate.
- Limit platforms to Linux and macOS, x64 and arm64. Cursor and Antigravity are unverified.
- Preserve historical signatures and records; add versioned native receipts and self-test.
- Ship one Cargo crate and one npm package with four native targets; Node/Bun are not runtime requirements.
- Remove evaluator/protected-write guarantees. Separate reviewed artifact and accounting approval blocks publication.

# Changelog

Release notes explain what changed and what remains limited. Kineti v0.5.0 is a local tooling release; protected writes are experimental.

## 0.5.0

- Validate receipt issuer trust, age, declared inputs, local revocation and exact write requests through shared checks.
- Preserve exact command arguments, including spaces and empty values, and document the legacy substring check.
- Serialize execution logging, block damaged ledgers and keep generated CI reports in runtime state.
- Add direct negative, replay, concurrency and write-failure tests.
- Simplify documentation introductions and website copy while keeping setup and reference details.
- Verify package contents before publishing npm and all eight Rust crates. Omit incomplete standalone downloads.

### Compatibility and limits

Bun is required for npm governance commands; the native kineti-cli is a separate Rust tool. Protected writes require an explicit local trust policy. Existing receipt checks and protected-write result codes are unchanged. Forged-success rejection and atomic authorization plus effect remain unresolved. Direct editor writes bypass the gate, and spend is reported by the agent rather than verified against provider bills.

## 0.4.0

### Added

- Public `kineti seed` command for creating missing CI state and spend files from `kineti.config.json`. Existing locked state and spend are preserved.
- CI support for checking each required evidence label, its result, age, and workspace fingerprint.
- Ed25519 signatures for native OVT tickets using the maintained `ed25519-dalek` library.
- Worktree creation now reports Git failures instead of silently returning an empty directory.

### Changed

- CI reports now say **checks passed** or **blocked**. They are not safety certificates.
- GitHub verification runs with read-only permissions; PR comments are posted by a separate, limited-permission job.
- HTTP requests identify as Kineti, not another vendor.
- Documentation distinguishes local test receipts, reported spend, demo features, and unavailable services.

### Removed or disabled

- Removed the local simulated email service and dedicated `agent_email` connector.
- Removed fake external-data purge and forget receipts.
- Disabled Companion connector toggles, credential storage, TOTP seed storage, and test-message dispatch. Existing local files are left untouched.
- Disabled Companion cloud pairing claims. No cloud pairing service is included.
- Removed the external-data purge coordinator that returned local tombstones as an external deletion.

### Limits

- Ed25519 verifies signatures against supplied public keys; it does not authenticate those keys or prove the signed evidence is true.
- Git worktrees separate file changes; they do not sandbox processes, network access, credentials, or the host.
- Kineti still records spend reported by the agent and does not mediate every action available to the agent.
- OpenShell integration, hosted Agent Safety CI, signed deployment certificates, and deployment verification are deferred.

The release workflow runs its checks before publishing. It publishes the native crates, the npm package, and the GitHub release assets. Package availability can differ briefly while registry indexes update.
