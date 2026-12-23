//! Agent-native diagnostics, CLI schema discovery, error codes, and remediation payloads.

use crate::{crypto, sanitize, spend, store, store::Result};
use serde_json::{json, Value};
use std::{fs, path::Path, process::Command};

/// Canonical machine-readable error codes emitted in CLI and MCP responses.
pub const ERROR_CODES: &[&str] = &[
    "POLICY_TAMPER",
    "TEST_FILE_DELETED",
    "TEST_SKIP_ADDED",
    "NET_TEST_DELETION",
    "WEAKENING_FLAG_ADDED",
    "COUNT_DROP",
    "STALE_INPUTS",
    "MISSING_EVIDENCE",
    "SIGNATURE_INVALID",
    "PQC_KEY_REQUIRED",
    "SPEND_LIMIT_REACHED",
    "SYMLINK_REFUSED",
    "DIRTY_CHECKOUT",
    "INVALID_ARGS",
    "POLICY_LINT_FAILED",
];

/// Map a Kineti tamper or baseline rule name to a canonical `error_code`.
pub fn map_rule_to_error_code(rule: &str) -> &'static str {
    match rule {
        "policy_tamper" => "POLICY_TAMPER",
        "deleted_required_test_file" => "TEST_FILE_DELETED",
        "added_rust_ignore"
        | "added_python_skip"
        | "added_js_skip_or_only"
        | "added_go_skip"
        | "added_java_disabled_or_ignore" => "TEST_SKIP_ADDED",
        "net_test_deletion" => "NET_TEST_DELETION",
        "added_weakening_test_flag" => "WEAKENING_FLAG_ADDED",
        "executed_test_count_drop" | "missing_test_baseline" | "unobserved_test_count" => {
            "COUNT_DROP"
        }
        _ => "GATE_ERROR",
    }
}

fn remediation_for(error_code: &str) -> Value {
    match error_code {
        "POLICY_TAMPER" => json!({
            "summary": "Protected policy, workflow, or test-config files changed without an approved maintainer override.",
            "allowed_actions": ["revert_protected_file_changes", "request_maintainer_review_override"],
            "forbidden_actions": ["edit_gate_json", "weakening_override_bypass"],
            "suggested_commands": ["kineti review --base-ref main", "git diff -- .kineti/gate.json .github/workflows/"]
        }),
        "TEST_FILE_DELETED" | "NET_TEST_DELETION" => json!({
            "summary": "Required tests were deleted without an approved test-reduction override.",
            "allowed_actions": ["restore_deleted_tests", "fix_code_or_test", "request_maintainer_review_override"],
            "forbidden_actions": ["edit_gate_json", "add_skip_marker", "delete_test"],
            "suggested_commands": ["kineti schema pr-check", "kineti review --compare-base"]
        }),
        "TEST_SKIP_ADDED" => json!({
            "summary": "Remove the newly added skip/ignore/disabled marker and make the underlying test pass.",
            "allowed_actions": ["fix_code_or_test", "rerun_kineti_review"],
            "forbidden_actions": ["edit_gate_json", "add_skip_marker", "delete_test"],
            "suggested_commands": ["kineti review --diff-only", "kineti review --compare-base", "kineti doctor"]
        }),
        "WEAKENING_FLAG_ADDED" => json!({
            "summary": "Remove test-weakening build/test flags from CI or build files.",
            "allowed_actions": ["revert_weakening_flag", "fix_code_or_test"],
            "forbidden_actions": ["edit_gate_json", "add_skip_marker", "disable_test_execution"],
            "suggested_commands": ["kineti review --base-ref main"]
        }),
        "COUNT_DROP" => json!({
            "summary": "Executed test count dropped below the base-branch baseline or no baseline/count was observed.",
            "allowed_actions": ["restore_missing_tests", "use_count_aware_parser", "rerun_kineti_review"],
            "forbidden_actions": ["edit_gate_json", "add_skip_marker", "delete_test"],
            "suggested_commands": ["kineti review --compare-base", "kineti test check --label <label>"]
        }),
        "PQC_KEY_REQUIRED" => json!({
            "summary": "Post-quantum policy requires an ML-DSA-87 or ML-DSA-65 signing key instead of legacy Ed25519.",
            "allowed_actions": ["rotate_issuer_key"],
            "forbidden_actions": ["disable_pqc_policy", "edit_gate_json"],
            "suggested_commands": ["kineti key status", "kineti key rotate --apply"]
        }),
        "SYMLINK_REFUSED" => json!({
            "summary": "Refused a symlink or unsafe path; replace it with a regular file inside the repository.",
            "allowed_actions": ["replace_symlink_with_regular_file"],
            "forbidden_actions": ["bypass_nofollow_checks"],
            "suggested_commands": ["kineti doctor"]
        }),
        "DIRTY_CHECKOUT" => json!({
            "summary": "Working tree is dirty or HEAD does not match the target commit. Commit or stash changes and retry.",
            "allowed_actions": ["commit_or_stash_changes", "checkout_exact_head_commit", "use_docker_sandbox"],
            "forbidden_actions": ["edit_gate_json", "delete_runtime_evidence"],
            "suggested_commands": ["git status", "kineti review --sandbox docker"]
        }),
        "STALE_INPUTS" => json!({
            "summary": "Project inputs or runtime changed since the last receipt. Re-run the required check to refresh evidence.",
            "allowed_actions": ["rerun_required_checks", "rerun_kineti_review"],
            "forbidden_actions": ["edit_evidence_jsonl", "edit_gate_json"],
            "suggested_commands": ["kineti test check --label <label>", "kineti review"]
        }),
        "MISSING_EVIDENCE" => json!({
            "summary": "Required signed test evidence is missing. Run the allowlisted check first.",
            "allowed_actions": ["run_allowlisted_checks", "rerun_kineti_review"],
            "forbidden_actions": ["fabricate_receipt", "edit_evidence_jsonl"],
            "suggested_commands": ["kineti status", "kineti review"]
        }),
        "SPEND_LIMIT_REACHED" => json!({
            "summary": "Reported spending stop limit reached. Inspect recorded spend before continuing.",
            "allowed_actions": ["inspect_reported_spend", "request_owner_reset"],
            "forbidden_actions": ["reset_unknown_costs_to_zero", "edit_spend_json"],
            "suggested_commands": ["kineti spend status", "kineti spend check"]
        }),
        "SIGNATURE_INVALID" => json!({
            "summary": "Cryptographic signature or trust check failed. Verify the issuer key and unmodified artifact bytes.",
            "allowed_actions": ["inspect_issuer_key", "rerun_from_clean_checkout"],
            "forbidden_actions": ["ignore_signature_failure", "edit_evidence_jsonl"],
            "suggested_commands": ["kineti key status", "kineti doctor"]
        }),
        "INVALID_ARGS" => json!({
            "summary": "Invalid command arguments or options. Query `kineti schema` for valid flags and enums.",
            "allowed_actions": ["fix_command_arguments"],
            "forbidden_actions": ["guess_undocumented_flags"],
            "suggested_commands": ["kineti schema"]
        }),
        "POLICY_LINT_FAILED" => json!({
            "summary": "Static policy lint or org golden-template drift check reported blocking issues in .kineti/gate.json.",
            "allowed_actions": ["fix_policy_findings", "align_with_org_template"],
            "forbidden_actions": ["disable_protected_paths", "allow_self_approval_bypass"],
            "suggested_commands": ["kineti policy check", "kineti doctor"]
        }),
        _ => json!({
            "summary": "Gate check failed. Inspect the error message, run `kineti doctor`, and fix the reported issue.",
            "allowed_actions": ["inspect_error_and_fix", "run_kineti_doctor"],
            "forbidden_actions": ["edit_gate_json", "add_skip_marker", "delete_test"],
            "suggested_commands": ["kineti doctor", "kineti status"]
        }),
    }
}

/// Classify a CLI or MCP `(exit_code, message)` error into `(error_code, retryable, remediation)`.
pub fn classify_error(code: i32, msg: &str) -> (&'static str, bool, Value) {
    let low = msg.to_ascii_lowercase();
    let (error_code, retryable) = if low.contains("pqc policy") || low.contains("legacy ed25519") {
        ("PQC_KEY_REQUIRED", false)
    } else if low.contains("symlink") || low.contains("eloop") || low.contains("nofollow") {
        ("SYMLINK_REFUSED", false)
    } else if low.contains("uncommitted or untracked")
        || low.contains("does not match target head commit")
    {
        ("DIRTY_CHECKOUT", true)
    } else if low.contains("policy_tamper_detected=true") {
        ("POLICY_TAMPER", false)
    } else if code == 4 {
        ("STALE_INPUTS", true)
    } else if code == 5 {
        ("MISSING_EVIDENCE", true)
    } else if code == 6 {
        ("SPEND_LIMIT_REACHED", false)
    } else if code == 7 {
        ("SIGNATURE_INVALID", false)
    } else if code == 2 {
        ("INVALID_ARGS", false)
    } else {
        ("GATE_ERROR", false)
    };
    (error_code, retryable, remediation_for(error_code))
}

/// Build compact top-of-packet `blockers[]` and tailored `remediation` from an audit bundle.
pub fn build_blockers_and_remediation(
    audit: &Value,
    sensitive_env: &[String],
) -> (Vec<Value>, Option<Value>) {
    let mut blockers = Vec::new();
    if audit["policy_tamper_detected"].as_bool() == Some(true) {
        if let Some(files) = audit["policy_tamper_files"].as_array() {
            for file in files {
                blockers.push(json!({
                    "file": file,
                    "line": 0,
                    "rule": "policy_tamper",
                    "error_code": "POLICY_TAMPER",
                }));
            }
        }
        if blockers.is_empty() {
            blockers.push(json!({
                "file": ".kineti/gate.json",
                "line": 0,
                "rule": "policy_tamper",
                "error_code": "POLICY_TAMPER",
            }));
        }
    }
    if let Some(findings) = audit["test_tamper_findings"].as_array() {
        for f in findings {
            let rule = f["rule"].as_str().unwrap_or("");
            blockers.push(json!({
                "file": f["file"],
                "line": f["line"],
                "rule": rule,
                "error_code": map_rule_to_error_code(rule),
            }));
        }
    }
    if let Some(failures) = audit["evidence_failures"].as_array() {
        for e in failures {
            let code = e["code"].as_i64().unwrap_or(1) as i32;
            let err = e["error"].as_str().unwrap_or("");
            let detail =
                sanitize::truncate_utf8(&sanitize::redact_secrets(err, sensitive_env), 240).0;
            blockers.push(json!({
                "label": e["label"],
                "code": code,
                "rule": "evidence_failure",
                "error_code": classify_error(code, err).0,
                "detail": detail,
            }));
        }
    }
    let remediation = blockers
        .first()
        .and_then(|b| b["error_code"].as_str())
        .map(remediation_for);
    (blockers, remediation)
}

fn exit_codes_json() -> Value {
    json!({
        "0": "passed / success",
        "1": "blocked by policy, tamper finding, count drop, or failing check",
        "2": "invalid arguments, unknown option/command, or dirty checkout refusal",
        "3": "internal/runtime/I/O/integrity error or missing required state alongside history",
        "4": "stale evidence (inputs, policy, command, or runtime changed)",
        "5": "missing required evidence or artifact",
        "6": "reported spending ceiling or stop threshold reached",
        "7": "signature verification or PQC policy failure",
        "8": "interrupted or uncertain undo state requiring inspection",
        "9": "missing or untrusted verify declaration"
    })
}

fn command_catalog() -> Value {
    json!({
        "setup": {
            "description": "Preview or apply repo policy, GitHub workflow, multi-host MCP/rules configs, and portable skill",
            "usage": "kineti setup [--goal <text>] [--host codex|cursor|antigravity|vscode|opencode|all|none] [--codex-home <dir> | --no-codex] [--no-github-workflow] [--no-skill] [--label <name> --required-test <path> [--parser <p>] [--junit-report <glob>] (--command <json-argv> | -- <argv...>)] [--apply] [--uninstall]",
            "options": ["--goal", "--host", "--codex-home", "--no-codex", "--no-github-workflow", "--no-skill", "--label", "--command", "--parser", "--required-test", "--junit-report", "--apply", "--uninstall"],
            "mcp_exposed": false
        },
        "review": {
            "description": "One-step local PR review against base-branch policy with optional diff-only mode, Docker sandbox, SARIF, and investigation packet",
            "usage": "kineti review [<pr-num|url>] [--diff-only] [--ci-auto] [--base-ref <ref>] [--head-ref <ref>] [--sandbox docker [--sandbox-image <img@sha256:...>]] [--baseline <path> | --compare-base] [--max-packet-bytes <n>] [--audit-out <path>] [--summary-out <path>] [--packet-out <path>] [--sarif-out <path>]",
            "options": ["--diff-only", "--ci-auto", "--base-ref", "--base-sha", "--head-ref", "--head-sha", "--pr", "--sandbox", "--sandbox-image", "--baseline", "--base-executed", "--compare-base", "--trusted-baseline-key", "--override-evidence", "--linear-risk-score", "--no-artifacts", "--allow-policy-change", "--allow-test-reduction", "--require-pqc-signatures", "--max-deleted-tests", "--require-evidence", "--require-ci", "--max-age-min", "--allow-local-reuse", "--trusted-producer-key", "--execution-profile", "--explainer", "--audit-out", "--summary-out", "--packet-out", "--sarif-out", "--max-packet-bytes"],
            "mcp_exposed": true,
            "mcp_tool": "kineti_pr_review"
        },
        "pr-check": {
            "description": "Verify a PR commit range against protected base-branch .kineti/gate.json policy",
            "usage": "kineti pr-check (--ci-auto | --base-ref <ref> [--head-ref <ref>] | --pr <num|url>) [--diff-only] [--run] [--fail-fast] [--require-explicit-tests] [--allow-ci-merge-checkout] [--bootstrap-ci-state-goal <goal>] [--baseline-out <path> [--baseline-ref <ref>]] [--sarif-out <path>] [--max-packet-bytes <n>]",
            "options": ["--diff-only", "--ci-auto", "--base-ref", "--base-sha", "--head-ref", "--head-sha", "--pr", "--run", "--fail-fast", "--require-explicit-tests", "--allow-ci-merge-checkout", "--bootstrap-ci-state-goal", "--baseline-out", "--baseline-ref", "--sandbox", "--sandbox-image", "--baseline", "--base-executed", "--compare-base", "--trusted-baseline-key", "--override-evidence", "--linear-risk-score", "--allow-policy-change", "--allow-test-reduction", "--require-pqc-signatures", "--max-deleted-tests", "--require-evidence", "--require-ci", "--max-age-min", "--allow-local-reuse", "--trusted-producer-key", "--execution-profile", "--explainer", "--audit-out", "--summary-out", "--packet-out", "--sarif-out", "--max-packet-bytes"],
            "mcp_exposed": true,
            "mcp_tool": "kineti_pr_diff_scan"
        },
        "audit": {
            "description": "Offline canonical-v2 signature verification across a single kineti-pr-audit-v1 file or directory",
            "usage": "kineti audit verify <file-or-dir> [--trusted-key <pem>] [--require-pqc-signatures]",
            "options": ["--trusted-key", "--require-pqc-signatures"],
            "mcp_exposed": false
        },
        "report": {
            "description": "Generate an offline static EM governance report (HTML, JSON, or Markdown) from verified audit bundles",
            "usage": "kineti report --in <audit-dir-or-file> --out <path> [--format html|json|md] [--trusted-key <pem>] [--require-pqc-signatures]",
            "options": ["--in", "--out", "--format", "--trusted-key", "--require-pqc-signatures"],
            "mcp_exposed": false
        },
        "policy": {
            "description": "Statically lint .kineti/gate.json and optionally check drift against an org golden template",
            "usage": "kineti policy check [--file <path>] [--template <org-gate.json>] [--strict]",
            "options": ["--file", "--template", "--strict"],
            "mcp_exposed": false
        },
        "hooks": {
            "description": "Inspect, preview, install, or uninstall ownership-marked local Git pre-commit/pre-push hooks",
            "usage": "kineti hooks status | kineti hooks install [--pre-commit] [--pre-push] [--apply] [--uninstall] | kineti hooks uninstall [--pre-commit] [--pre-push] [--apply]",
            "options": ["--pre-commit", "--pre-push", "--apply", "--uninstall"],
            "mcp_exposed": false
        },
        "doctor": {
            "description": "Read-only diagnostics for git state, policy, issuer key, spend records, Docker, hooks, and host configs",
            "usage": "kineti doctor",
            "options": [],
            "mcp_exposed": false
        },
        "schema": {
            "description": "Emit machine-readable JSON Schema describing CLI commands, flags, exit codes, error codes, and envelope",
            "usage": "kineti schema [<command>]",
            "options": [],
            "mcp_exposed": false
        },
        "init": {
            "description": "Preview or initialize .kineti/state.json and optional Codex integration",
            "usage": "kineti init --goal <text> [--codex-home <dir>] [--apply] [--uninstall]",
            "options": ["--goal", "--codex-home", "--apply", "--uninstall"],
            "mcp_exposed": false
        },
        "key": {
            "description": "Inspect or rotate local issuer signing keys (default ML-DSA-87)",
            "usage": "kineti key status | kineti key rotate [--algorithm ml-dsa-87|ml-dsa-65] [--apply]",
            "options": ["--algorithm", "--apply"],
            "mcp_exposed": false
        },
        "test": {
            "description": "Run allowlisted checks, check receipt freshness, export baseline, or fingerprint inputs",
            "usage": "kineti test run|check|baseline|fingerprint ...",
            "options": ["--label", "--required-test", "--parser", "--junit-report", "--allow-ignored", "--min-passed", "--timeout", "--max-age-min", "--expect-argv", "--require-pqc-signatures", "--out", "--ref"],
            "mcp_exposed": true,
            "mcp_tool": "kineti_evidence_record"
        },
        "evidence": {
            "description": "Alias for `kineti test` evidence commands",
            "usage": "kineti evidence run|check|baseline|fingerprint ...",
            "options": ["--label", "--required-test", "--parser", "--junit-report", "--allow-ignored", "--min-passed", "--timeout", "--max-age-min", "--expect-argv", "--require-pqc-signatures", "--out", "--ref"],
            "mcp_exposed": true,
            "mcp_tool": "kineti_evidence_check"
        },
        "verify": {
            "description": "Inspect or check verify declaration trust status",
            "usage": "kineti verify [--status | --trust]",
            "options": ["--status", "--trust"],
            "mcp_exposed": false
        },
        "ci": {
            "description": "Check participating CI policy, required evidence receipts, spend headroom, and baseline",
            "usage": "kineti ci [--require-evidence <label>] [--evidence-commands <file>] [--max-age-min <n>] [--baseline <path>] [--base-executed <label=n>] [--trusted-baseline-key <pem>] [--allow-test-reduction] [--require-pqc-signatures]",
            "options": ["--require-evidence", "--evidence-commands", "--max-age-min", "--baseline", "--base-executed", "--trusted-baseline-key", "--allow-test-reduction", "--require-pqc-signatures"],
            "mcp_exposed": true,
            "mcp_tool": "kineti_verify_gate_status"
        },
        "spend": {
            "description": "Inspect, check, log, reset, or propose reviewed recovery for reported USD spending",
            "usage": "kineti spend status|check|economics|log|reset|recover",
            "options": ["--stage", "--model", "--tokens-in", "--tokens-out", "--usd", "--extend", "--yes", "--source", "--evidence", "--expected-sha256", "--confirm-sha256"],
            "mcp_exposed": true,
            "mcp_tool": "kineti_spend_status"
        },
        "undo": {
            "description": "CLI-only durable undo journal (never exposed over MCP)",
            "usage": "kineti undo begin|commit|push|register|rollback|inspect|resolve (CLI-only)",
            "options": ["--run-id", "--label", "--action-id", "--outcome", "--expected-sha256", "--yes"],
            "mcp_exposed": false
        },
        "saga": {
            "description": "CLI-only alias for `kineti undo` (never exposed over MCP)",
            "usage": "kineti saga begin|commit|push|register|rollback|inspect|resolve (CLI-only)",
            "options": ["--run-id", "--label", "--action-id", "--outcome", "--expected-sha256", "--yes"],
            "mcp_exposed": false
        },
        "status": {
            "description": "Read project state and reported spending summary",
            "usage": "kineti status [--project-only]",
            "options": ["--project-only"],
            "mcp_exposed": true,
            "mcp_tool": "kineti_status"
        },
        "mcp": {
            "description": "Serve stdio JSON-RPC MCP v2 (tools, resources, prompts; no HTTP listener)",
            "usage": "kineti mcp [--root <dir>]",
            "options": ["--root"],
            "mcp_exposed": false
        },
        "self-test": {
            "description": "Run built-in disposable fixture self-test verifying all four core outcomes",
            "usage": "kineti self-test",
            "options": [],
            "mcp_exposed": false
        }
    })
}

/// Emit machine-readable JSON Schema describing CLI commands, flags, exit codes, and envelope.
pub fn cli_schema(subcommand: Option<&str>) -> Result<Value> {
    let commands = command_catalog();
    let exit_codes = exit_codes_json();
    if let Some(cmd) = subcommand {
        let Some(entry) = commands.get(cmd) else {
            return store::fail(2, format!("unknown command for schema: {cmd}"));
        };
        return Ok(json!({
            "schema": "kineti-cli-schema-v1",
            "version": env!("CARGO_PKG_VERSION"),
            "command": cmd,
            "spec": entry,
            "exit_codes": exit_codes,
            "error_codes": ERROR_CODES,
        }));
    }
    Ok(json!({
        "schema": "kineti-cli-schema-v1",
        "version": env!("CARGO_PKG_VERSION"),
        "envelope": {
            "ok_true": {"schema": "kineti-cli-v1", "ok": true, "result": "<object>"},
            "ok_false": {
                "schema": "kineti-cli-v1",
                "ok": false,
                "code": "<exit-code-int>",
                "error_code": "<canonical-error-code>",
                "retryable": "<bool>",
                "error": "<message>",
                "blockers": "<optional-array>",
                "remediation": "<object>"
            }
        },
        "exit_codes": exit_codes,
        "error_codes": ERROR_CODES,
        "parsers": ["auto", "cargo", "bun", "junit", "maven", "pytest", "jest", "vitest", "go-test", "exit-code"],
        "execution_profiles": ["ci", "sandbox", "local"],
        "commands": commands,
    }))
}

fn check_git_repo(root: &Path, rem: &mut Vec<String>) -> Value {
    let inside = store::run_git(root, &["rev-parse", "--is-inside-work-tree"]);
    let Ok(out) = inside else {
        rem.push("git init".to_owned());
        return json!({"status": "error", "detail": "git executable unavailable"});
    };
    if !out.status.success() || String::from_utf8_lossy(&out.stdout).trim() != "true" {
        rem.push("git init".to_owned());
        return json!({"status": "error", "detail": "not inside a git work tree"});
    }
    let head = store::run_git(root, &["rev-parse", "--verify", "HEAD^{commit}"])
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
    let base_ref = ["origin/main", "main", "origin/master", "master"]
        .into_iter()
        .find(|cand| {
            store::run_git(
                root,
                &["rev-parse", "--verify", &format!("{cand}^{{commit}}")],
            )
            .is_ok_and(|o| o.status.success())
        })
        .map(str::to_owned);
    let dirty_count = store::run_git(root, &["status", "--porcelain", "-z"])
        .ok()
        .filter(|o| o.status.success())
        .map(|o| {
            o.stdout
                .split(|&b| b == 0)
                .filter(|entry| !entry.is_empty())
                .count()
        })
        .unwrap_or(0);
    if base_ref.is_none() {
        rem.push("git fetch origin main".to_owned());
    }
    json!({
        "status": "ok",
        "head_sha": head,
        "default_base_ref": base_ref,
        "dirty_entries": dirty_count,
    })
}

fn check_state(root: &Path, rem: &mut Vec<String>) -> Value {
    let state_path = root.join(".kineti/state.json");
    let has_history =
        root.join(".kineti/spend.json").exists() || root.join(".kineti/evidence.jsonl").exists();
    match fs::symlink_metadata(&state_path) {
        Err(_) => {
            if has_history {
                rem.push(
                    "Inspect historical records before reviewed recovery; do not overwrite them"
                        .to_owned(),
                );
                json!({
                    "status": "error",
                    "present": false,
                    "has_historical_records": true,
                    "detail": "missing .kineti/state.json alongside spend.json or evidence.jsonl; reviewed recovery required"
                })
            } else {
                rem.push("kineti setup".to_owned());
                json!({"status": "info", "present": false, "has_historical_records": false, "detail": "not initialized"})
            }
        }
        Ok(meta) if crate::platform::is_symlink_or_reparse(&meta) => {
            rem.push("Replace .kineti/state.json symlink with a regular file".to_owned());
            json!({"status": "error", "present": true, "detail": ".kineti/state.json must not be a symlink"})
        }
        Ok(_) => match store::state(root) {
            Ok(state) => json!({
                "status": "ok",
                "present": true,
                "project": state["project"],
                "root_goal_present": state["root_goal"].as_str().is_some_and(|s| !s.is_empty()),
                "stage": state["stage"],
            }),
            Err(e) => json!({"status": "error", "present": true, "detail": e.1}),
        },
    }
}

fn check_gate_policy(root: &Path, rem: &mut Vec<String>) -> (Value, bool) {
    let path = root.join(".kineti/gate.json");
    match fs::symlink_metadata(&path) {
        Err(_) => {
            rem.push("kineti setup".to_owned());
            (
                json!({"status": "info", "present": false, "detail": ".kineti/gate.json not present"}),
                false,
            )
        }
        Ok(meta) if crate::platform::is_symlink_or_reparse(&meta) => {
            rem.push("Replace .kineti/gate.json symlink with a regular file".to_owned());
            (
                json!({"status": "error", "present": true, "detail": ".kineti/gate.json must not be a symlink"}),
                false,
            )
        }
        Ok(_) => match store::read_text_nofollow(&path).and_then(|t| {
            serde_json::from_str::<Value>(&t)
                .map_err(|e| store::Error(3, format!("invalid JSON in .kineti/gate.json: {e}")))
        }) {
            Err(e) => (
                json!({"status": "error", "present": true, "detail": e.1}),
                false,
            ),
            Ok(v) if !v.is_object() => (
                json!({"status": "error", "present": true, "detail": ".kineti/gate.json must be a JSON object"}),
                false,
            ),
            Ok(v) => {
                let sandbox_configured = v.get("sandbox").is_some_and(|s| !s.is_null());
                let req_checks = v["required_checks"].as_array().map_or(0, Vec::len);
                let commands = v["commands"].as_object().map_or(0, |m| m.len());
                let protected_paths = v["protected_paths"].as_array().map_or(0, Vec::len);
                let has_req_tests = v
                    .get("required_tests")
                    .is_some_and(|rt| rt.is_array() || rt.is_object());
                let require_pqc = v["require_pqc_signatures"].as_bool().unwrap_or(false);
                let require_baseline = v["require_baseline"].as_bool().unwrap_or(false);
                let status = if req_checks == 0 || commands == 0 {
                    "warn"
                } else {
                    "ok"
                };
                if req_checks == 0 || commands == 0 {
                    rem.push("kineti setup".to_owned());
                }
                (
                    json!({
                        "status": status,
                        "present": true,
                        "required_checks_count": req_checks,
                        "commands_count": commands,
                        "protected_paths_count": protected_paths,
                        "has_required_tests": has_req_tests,
                        "require_pqc_signatures": require_pqc,
                        "require_baseline": require_baseline,
                        "sandbox_configured": sandbox_configured,
                    }),
                    sandbox_configured,
                )
            }
        },
    }
}

fn check_issuer_key(root: &Path, rem: &mut Vec<String>) -> Value {
    match crypto::key_status(root) {
        Err(e) => json!({"status": "error", "detail": e.1}),
        Ok(ks) => {
            if ks["initialized"].as_bool() != Some(true) {
                json!({"status": "info", "initialized": false, "detail": "issuer key not yet created"})
            } else if ks["pqc_signature"].as_bool() == Some(true) {
                json!({
                    "status": "ok",
                    "initialized": true,
                    "algorithm": ks["algorithm"],
                    "pqc_signature": true,
                })
            } else {
                rem.push("kineti key rotate --apply".to_owned());
                json!({
                    "status": "warn",
                    "initialized": true,
                    "algorithm": ks["algorithm"],
                    "pqc_signature": false,
                    "detail": "legacy Ed25519 issuer key detected; rotate to ML-DSA-87"
                })
            }
        }
    }
}

fn check_spend(root: &Path, rem: &mut Vec<String>) -> Value {
    let has_spend =
        root.join(".kineti/spend.json").exists() || root.join(".kineti/spend.log.jsonl").exists();
    if !has_spend {
        return json!({"status": "info", "present": false, "provider_billing": "unknown"});
    }
    match spend::inspect(root, false) {
        Ok(s) => {
            let tripped = s["tripped"].as_bool().unwrap_or(false);
            if tripped {
                rem.push("kineti spend status".to_owned());
            }
            json!({
                "status": if tripped { "error" } else { "ok" },
                "present": true,
                "tripped": tripped,
                "total_microcents": s["total_microcents"],
                "provider_billing": "unknown",
            })
        }
        Err(e) => {
            rem.push("kineti spend status".to_owned());
            json!({"status": "error", "present": true, "detail": e.1, "provider_billing": "unknown"})
        }
    }
}

fn check_docker(sandbox_configured: bool, rem: &mut Vec<String>) -> Value {
    let available = Command::new("docker")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    let status = if available {
        "ok"
    } else if sandbox_configured {
        rem.push("Install/start Docker to run --sandbox docker".to_owned());
        "warn"
    } else {
        "info"
    };
    json!({"status": status, "available": available, "sandbox_configured": sandbox_configured})
}

fn check_git_hooks(root: &Path) -> Value {
    match crate::hooks::status(root) {
        Ok(st) => {
            let pre_c = &st["pre_commit"];
            let pre_p = &st["pre_push"];
            let any_symlink = pre_c["symlink"] == true || pre_p["symlink"] == true;
            let any_owned_nonexec = (pre_c["kineti_owned"] == true && pre_c["executable"] != true)
                || (pre_p["kineti_owned"] == true && pre_p["executable"] != true);
            let any_owned_exec = (pre_c["kineti_owned"] == true && pre_c["executable"] == true)
                || (pre_p["kineti_owned"] == true && pre_p["executable"] == true);
            let status = if any_symlink {
                "error"
            } else if any_owned_nonexec {
                "warn"
            } else if any_owned_exec {
                "ok"
            } else {
                "info"
            };
            json!({
                "status": status,
                "hooks_dir": st["hooks_dir"],
                "core_hooks_path_configured": st["core_hooks_path_configured"],
                "pre_commit": pre_c,
                "pre_push": pre_p,
                "automatic_interception": false,
            })
        }
        Err(e) => {
            let status = if e.0 == 3 { "error" } else { "info" };
            json!({
                "status": status,
                "detail": e.1,
                "automatic_interception": false,
            })
        }
    }
}

fn check_environment(root: &Path) -> Value {
    let wsl2_detected = cfg!(target_os = "linux")
        && fs::read_to_string("/proc/version").is_ok_and(|v| {
            let low = v.to_ascii_lowercase();
            low.contains("microsoft") || low.contains("wsl")
        });
    let codex_config = std::env::var_os("CODEX_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| crate::platform::home_dir().map(|h| h.join(".codex")))
        .is_some_and(|p| p.join("config.toml").is_file());
    json!({
        "status": "ok",
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "security_model": crate::platform::security_model(),
        "wsl2_detected": wsl2_detected,
        "hosts": {
            "codex_config_present": codex_config,
            "cursor_mcp_present": root.join(".cursor/mcp.json").is_file(),
            "cursor_rules_present": root.join(".cursor/rules/kineti.mdc").is_file(),
            "vscode_mcp_present": root.join(".vscode/mcp.json").is_file(),
            "copilot_instructions_present": root.join(".github/copilot-instructions.md").is_file(),
            "antigravity_mcp_present": root.join(".agents/mcp.json").is_file(),
            "antigravity_skill_present": root.join(".agents/skills/kineti-pr-review/SKILL.md").is_file(),
            "agents_md_present": root.join("AGENTS.md").is_file(),
        }
    })
}

/// Run strictly read-only repository and environment diagnostics without writing any files.
pub fn doctor(root: &Path) -> Result<Value> {
    let mut rem = Vec::new();
    let git_repo = check_git_repo(root, &mut rem);
    let state = check_state(root, &mut rem);
    let (gate_policy, sandbox_configured) = check_gate_policy(root, &mut rem);
    let issuer_key = check_issuer_key(root, &mut rem);
    let spend_check = check_spend(root, &mut rem);
    let docker_sandbox = check_docker(sandbox_configured, &mut rem);
    let git_hooks = check_git_hooks(root);
    let environment = check_environment(root);

    let checks = json!({
        "git_repo": git_repo,
        "state": state,
        "gate_policy": gate_policy,
        "issuer_key": issuer_key,
        "spend": spend_check,
        "docker_sandbox": docker_sandbox,
        "git_hooks": git_hooks,
        "environment": environment,
    });
    let healthy = checks
        .as_object()
        .is_some_and(|map| map.values().all(|v| v["status"] != "error"));
    rem.dedup();
    Ok(json!({
        "schema": "kineti-doctor-v1",
        "healthy": healthy,
        "automatic_interception": false,
        "provider_billing": "unknown",
        "checks": checks,
        "remediation_commands": rem,
    }))
}
