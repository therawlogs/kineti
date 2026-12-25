//! Multi-CI auto-detection, SARIF 2.1.0 output, offline audit verification,
//! static EM governance reporting (HTML/JSON/Markdown), and policy linting.

use crate::{
    crypto::{self, VerifyPolicy},
    diagnostics, sanitize,
    store::{self, Error, Result},
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};

/// Detected CI provider environment metadata used by `--ci-auto`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiAutoConfig {
    /// Canonical provider name (e.g. `github-actions`, `gitlab-ci`, `buildkite`).
    pub provider: &'static str,
    /// Detected base branch ref or commit SHA, if exposed by the CI environment.
    pub base_ref: Option<String>,
    /// Detected head commit SHA, if exposed by the CI environment.
    pub head_ref: Option<String>,
    /// Execution profile default (`"ci"`).
    pub execution_profile: &'static str,
}

fn nonempty<F: Fn(&str) -> Option<String>>(get: &F, key: &str) -> Option<String> {
    get(key)
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn is_truthy<F: Fn(&str) -> Option<String>>(get: &F, key: &str) -> bool {
    nonempty(get, key).is_some_and(|v| !v.eq_ignore_ascii_case("false"))
}

/// Detect CI provider metadata from a custom environment lookup function.
pub fn detect_ci_env_from<F: Fn(&str) -> Option<String>>(get: F) -> Option<CiAutoConfig> {
    if nonempty(&get, "GITHUB_ACTIONS").is_some_and(|v| v.eq_ignore_ascii_case("true")) {
        return Some(CiAutoConfig {
            provider: "github-actions",
            base_ref: nonempty(&get, "GITHUB_BASE_REF"),
            head_ref: nonempty(&get, "GITHUB_SHA"),
            execution_profile: "ci",
        });
    }
    if is_truthy(&get, "GITLAB_CI") {
        let base_ref = nonempty(&get, "CI_MERGE_REQUEST_DIFF_BASE_SHA")
            .or_else(|| nonempty(&get, "CI_MERGE_REQUEST_TARGET_BRANCH_NAME"));
        return Some(CiAutoConfig {
            provider: "gitlab-ci",
            base_ref,
            head_ref: nonempty(&get, "CI_COMMIT_SHA"),
            execution_profile: "ci",
        });
    }
    if is_truthy(&get, "BUILDKITE") {
        return Some(CiAutoConfig {
            provider: "buildkite",
            base_ref: nonempty(&get, "BUILDKITE_PULL_REQUEST_BASE_BRANCH"),
            head_ref: nonempty(&get, "BUILDKITE_COMMIT"),
            execution_profile: "ci",
        });
    }
    if is_truthy(&get, "CIRCLECI") {
        return Some(CiAutoConfig {
            provider: "circleci",
            base_ref: nonempty(&get, "CIRCLE_BASE_BRANCH"),
            head_ref: nonempty(&get, "CIRCLE_SHA1"),
            execution_profile: "ci",
        });
    }
    if nonempty(&get, "BITBUCKET_BUILD_NUMBER").is_some() {
        return Some(CiAutoConfig {
            provider: "bitbucket-pipelines",
            base_ref: nonempty(&get, "BITBUCKET_PR_DESTINATION_BRANCH"),
            head_ref: nonempty(&get, "BITBUCKET_COMMIT"),
            execution_profile: "ci",
        });
    }
    if nonempty(&get, "TF_BUILD").is_some_and(|v| v.eq_ignore_ascii_case("true")) {
        let base_ref = nonempty(&get, "SYSTEM_PULLREQUEST_TARGETBRANCH")
            .map(|r| r.strip_prefix("refs/heads/").unwrap_or(&r).to_owned());
        return Some(CiAutoConfig {
            provider: "azure-devops",
            base_ref,
            head_ref: nonempty(&get, "BUILD_SOURCEVERSION"),
            execution_profile: "ci",
        });
    }
    None
}

/// Detect CI provider metadata from the current process environment.
pub fn detect_ci_env() -> Option<CiAutoConfig> {
    detect_ci_env_from(|k| std::env::var(k).ok())
}

/// Resolve a CI-detected base branch or SHA against `origin/<branch>` when applicable.
pub fn resolve_ci_base_ref(root: &Path, raw: &str) -> String {
    if store::is_hex_sha(raw, true) || raw.starts_with("origin/") || raw.starts_with("refs/") {
        return raw.to_owned();
    }
    let remote = format!("origin/{raw}");
    let verify = format!("{remote}^{{commit}}");
    if store::run_git(root, &["rev-parse", "--verify", &verify]).is_ok_and(|o| o.status.success()) {
        remote
    } else {
        raw.to_owned()
    }
}

fn rule_short_description(rule_id: &str) -> &'static str {
    match rule_id {
        "POLICY_TAMPER" => {
            "Protected policy, workflow, or test-config file modified without override"
        }
        "TEST_FILE_DELETED" => {
            "Required test file deleted without approved test-reduction override"
        }
        "TEST_SKIP_ADDED" => "Test skip/ignore/disabled directive added in PR diff",
        "NET_TEST_DELETION" => "Net test definition count decreased beyond policy limit",
        "WEAKENING_FLAG_ADDED" => "Test-weakening build or CI flag added in PR diff",
        "COUNT_DROP" => "Executed test count dropped below baseline or was unobserved",
        "STALE_INPUTS" => "Recorded test evidence is stale for current inputs or runtime",
        "MISSING_EVIDENCE" => "Required signed test evidence is missing",
        "PQC_KEY_REQUIRED" => "Post-quantum signing policy rejected a legacy Ed25519 key",
        "SIGNATURE_INVALID" => "Cryptographic signature or issuer trust check failed",
        "SPEND_LIMIT_REACHED" => "Reported spending ceiling or 95% stop threshold reached",
        "SYMLINK_REFUSED" => "Symbolic link refused by nofollow safety boundary",
        "DIRTY_CHECKOUT" => "Working tree is dirty or does not match target head commit",
        _ => "Kineti verification gate blocked this pull request",
    }
}

/// Render a `kineti-pr-audit-v1` bundle as a valid SARIF 2.1.0 JSON document.
pub fn render_sarif(audit: &Value) -> Value {
    let sensitive_env = sanitize::sensitive_host_env_values();
    let mut rules_seen: BTreeSet<String> = BTreeSet::new();
    let mut results: Vec<Value> = Vec::new();

    let mut push_result = |rule_id: &str, uri: &str, line: u64, msg: &str, label: Option<&str>| {
        rules_seen.insert(rule_id.to_owned());
        let redacted = sanitize::redact_secrets(msg, &sensitive_env);
        let safe_msg = sanitize::truncate_utf8(&redacted, 1024).0;
        let mut entry = json!({
            "ruleId": rule_id,
            "level": "error",
            "message": { "text": safe_msg },
            "locations": [{
                "physicalLocation": {
                    "artifactLocation": { "uri": uri },
                    "region": { "startLine": line.max(1) }
                }
            }]
        });
        if let Some(lbl) = label {
            entry["properties"] = json!({ "label": lbl });
        }
        results.push(entry);
    };

    if audit["policy_tamper_detected"].as_bool() == Some(true)
        && audit["policy_change_allowed"].as_bool() != Some(true)
    {
        if let Some(files) = audit["policy_tamper_files"].as_array() {
            for f in files {
                if let Some(path) = f.as_str() {
                    push_result(
                        "POLICY_TAMPER",
                        path,
                        1,
                        &format!(
                            "Protected file '{path}' modified without approved maintainer override"
                        ),
                        None,
                    );
                }
            }
        }
    }

    if let Some(findings) = audit["test_tamper_findings"].as_array() {
        for f in findings {
            let raw_rule = f["rule"].as_str().unwrap_or("");
            let rule_id = diagnostics::map_rule_to_error_code(raw_rule);
            let file = f["file"].as_str().unwrap_or("*");
            let line = f["line"].as_u64().unwrap_or(0);
            let snippet = f["snippet"].as_str().unwrap_or(raw_rule);
            let is_baseline = matches!(
                raw_rule,
                "executed_test_count_drop" | "missing_test_baseline" | "unobserved_test_count"
            );
            if is_baseline || file == "*" {
                let lbl = (file != "*").then_some(file);
                push_result(rule_id, ".kineti/gate.json", 1, snippet, lbl);
            } else {
                push_result(rule_id, file, line.max(1), snippet, None);
            }
        }
    }

    if let Some(failures) = audit["evidence_failures"].as_array() {
        for e in failures {
            let code = e["code"].as_i64().unwrap_or(1) as i32;
            let err = e["error"].as_str().unwrap_or("evidence check failed");
            let label = e["label"].as_str().unwrap_or("unknown");
            let (rule_id, _, _) = diagnostics::classify_error(code, err);
            push_result(
                rule_id,
                ".kineti/gate.json",
                1,
                &format!("Check '{label}': {err}"),
                Some(label),
            );
        }
    }

    let rules: Vec<Value> = rules_seen
        .into_iter()
        .map(|id| {
            let desc = rule_short_description(&id);
            json!({
                "id": id,
                "shortDescription": { "text": desc },
                "helpUri": "https://getkineti.com/docs"
            })
        })
        .collect();

    json!({
        "$schema": "https://json.schemastore.org/sarif-2.1.0.json",
        "version": "2.1.0",
        "runs": [{
            "tool": {
                "driver": {
                    "name": "Kineti",
                    "version": env!("CARGO_PKG_VERSION"),
                    "informationUri": "https://getkineti.com",
                    "rules": rules
                }
            },
            "invocations": [{
                "executionSuccessful": true,
                "properties": {
                    "verdict": audit["verdict"],
                    "base_sha": audit["base_sha"],
                    "head_sha": audit["head_sha"],
                    "signature_algorithm": audit["signature_algorithm"],
                    "pqc_signature": audit["pqc_signature"],
                    "independent_assertion_quality_proven": false,
                    "automatic_interception": false,
                    "provider_billing": "unknown"
                }
            }],
            "results": results
        }]
    })
}

fn collect_audit_files(target: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    let meta = fs::symlink_metadata(target)
        .map_err(|_| Error(3, format!("audit input not found: {}", target.display())))?;
    if crate::platform::is_symlink_or_reparse(&meta) {
        return store::fail(3, "symbolic-link audit input refused");
    }
    if meta.is_file() {
        out.push(target.to_path_buf());
        return Ok(());
    }
    if !meta.is_dir() {
        return store::fail(3, "audit input must be a regular file or directory");
    }
    let mut entries: Vec<PathBuf> = fs::read_dir(target)?
        .collect::<std::io::Result<Vec<_>>>()?
        .into_iter()
        .map(|e| e.path())
        .collect();
    entries.sort();
    for entry in entries {
        let emeta = fs::symlink_metadata(&entry)?;
        if crate::platform::is_symlink_or_reparse(&emeta) {
            return store::fail(3, "symbolic-link audit input refused");
        }
        if emeta.is_dir() {
            collect_audit_files(&entry, out)?;
        } else if emeta.is_file()
            && entry
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        {
            out.push(entry);
        }
    }
    Ok(())
}

struct VerifiedBundle {
    summary: Value,
    doc: Option<Value>,
}

fn verify_audit_collection(
    root: &Path,
    target: &Path,
    trusted_key_pem: Option<&str>,
    require_pqc: bool,
) -> Result<(bool, &'static str, Vec<VerifiedBundle>)> {
    let mut files = Vec::new();
    collect_audit_files(target, &mut files)?;
    files.sort();
    if files.is_empty() {
        return store::fail(5, "no audit JSON files found");
    }

    let local_pub = root.join(".kineti/evidence-issuer.pem");
    let (pinned_pem, trusted_key_pinned, trust_source): (Option<String>, bool, &'static str) =
        if let Some(pem) = trusted_key_pem {
            (Some(pem.to_owned()), true, "explicit_trusted_key")
        } else if fs::symlink_metadata(&local_pub).is_ok() {
            let pem = store::read_text_nofollow(&local_pub)?;
            (Some(pem), true, "local_issuer_key")
        } else {
            (None, false, "embedded_issuer_key_unpinned")
        };

    let policy = VerifyPolicy { require_pqc };
    let mut bundles = Vec::with_capacity(files.len());
    for file in files {
        let display_path = file
            .strip_prefix(root)
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| file.display().to_string());
        let bytes = store::read_bytes_nofollow(&file)?;
        let doc: Value = match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(_) => {
                bundles.push(VerifiedBundle {
                    summary: json!({
                        "path": display_path,
                        "verified": false,
                        "reason": "invalid_json",
                        "schema": Value::Null,
                        "verdict": Value::Null,
                        "signature_algorithm": Value::Null,
                        "pqc_signature": false,
                        "at": Value::Null,
                        "base_sha": Value::Null,
                        "head_sha": Value::Null,
                    }),
                    doc: None,
                });
                continue;
            }
        };
        let schema = doc.get("schema").and_then(Value::as_str);
        if schema != Some("kineti-pr-audit-v1") {
            bundles.push(VerifiedBundle {
                summary: json!({
                    "path": display_path,
                    "verified": false,
                    "reason": "invalid_schema",
                    "schema": doc["schema"],
                    "verdict": doc["verdict"],
                    "signature_algorithm": doc["signature_algorithm"],
                    "pqc_signature": false,
                    "at": doc["at"],
                    "base_sha": doc["base_sha"],
                    "head_sha": doc["head_sha"],
                }),
                doc: None,
            });
            continue;
        }
        let candidate_pem = pinned_pem
            .as_deref()
            .or_else(|| doc.get("issuer_key").and_then(Value::as_str));
        let (verified, reason, alg_opt) = match candidate_pem {
            Some(pem) => match crypto::verify_canonical_v2_detailed(&doc, pem, policy) {
                Ok(alg) => (true, "ok", Some(alg)),
                Err(r) => (false, r, None),
            },
            None => (false, "missing_issuer_key", None),
        };
        let alg_str = alg_opt
            .map(|a| a.as_str().to_owned())
            .or_else(|| doc["signature_algorithm"].as_str().map(str::to_owned));
        let pqc = alg_opt.is_some_and(|a| a.is_pqc());
        bundles.push(VerifiedBundle {
            summary: json!({
                "path": display_path,
                "verified": verified,
                "reason": reason,
                "schema": "kineti-pr-audit-v1",
                "verdict": doc["verdict"],
                "signature_algorithm": alg_str,
                "pqc_signature": pqc,
                "at": doc["at"],
                "base_sha": doc["base_sha"],
                "head_sha": doc["head_sha"],
            }),
            doc: verified.then_some(doc),
        });
    }
    Ok((trusted_key_pinned, trust_source, bundles))
}

/// Offline signature and schema verification across a single `kineti-pr-audit-v1` file or directory.
pub fn verify_audits(
    root: &Path,
    target: &Path,
    trusted_key_pem: Option<&str>,
    require_pqc: bool,
) -> Result<Value> {
    let (trusted_key_pinned, trust_source, bundles) =
        verify_audit_collection(root, target, trusted_key_pem, require_pqc)?;
    let mut valid_count = 0usize;
    let mut invalid_count = 0usize;
    let mut pqc_count = 0usize;
    let mut legacy_ed25519_count = 0usize;
    let mut pqc_violation_detected = false;
    let mut results = Vec::with_capacity(bundles.len());

    for b in bundles {
        let s = b.summary;
        if s["verified"].as_bool() == Some(true) {
            valid_count += 1;
            if s["pqc_signature"].as_bool() == Some(true) {
                pqc_count += 1;
            } else if s["signature_algorithm"].as_str() == Some("ed25519") {
                legacy_ed25519_count += 1;
            }
        } else {
            invalid_count += 1;
            if s["reason"].as_str() == Some("pqc_required") {
                pqc_violation_detected = true;
            }
        }
        results.push(s);
    }

    let mut out = json!({
        "schema": "kineti-audit-verify-v1",
        "all_valid": invalid_count == 0,
        "total": valid_count + invalid_count,
        "valid_count": valid_count,
        "invalid_count": invalid_count,
        "pqc_count": pqc_count,
        "legacy_ed25519_count": legacy_ed25519_count,
        "pqc_violation_detected": pqc_violation_detected,
        "require_pqc_signatures": require_pqc,
        "trusted_key_pinned": trusted_key_pinned,
        "trust_source": trust_source,
        "independent_assertion_quality_proven": false,
        "automatic_interception": false,
        "provider_billing": "unknown",
        "results": results,
    });
    if !trusted_key_pinned {
        out["warning"] = json!(
            "No --trusted-key or local .kineti/evidence-issuer.pem supplied; verified each bundle against its embedded issuer_key only."
        );
    }
    Ok(out)
}

fn round_pct(num: usize, den: usize) -> f64 {
    if den == 0 {
        0.0
    } else {
        ((num as f64 / den as f64) * 1000.0).round() / 10.0
    }
}

fn html_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn render_report_md(report: &Value) -> String {
    let s = &report["summary"];
    let pqc = &report["pqc_compliance"];
    let mut md = String::new();
    let _ = writeln!(md, "# Kineti Offline Governance Report\n");
    let _ = writeln!(
        md,
        "> Trust boundary: signatures attest recorded bytes relative to the issuer key (`independent_assertion_quality_proven: false`, `automatic_interception: false`, `provider_billing: \"unknown\"`).\n"
    );
    let _ = writeln!(md, "| Metric | Value |");
    let _ = writeln!(md, "| --- | --- |");
    let _ = writeln!(md, "| Total PR Audits | {} |", s["total_prs"]);
    let _ = writeln!(
        md,
        "| Passed / Blocked | {} / {} ({}%) |",
        s["passed_count"], s["blocked_count"], s["pass_rate_pct"]
    );
    let _ = writeln!(
        md,
        "| PQC Compliance | {} / {} ({}%) |",
        s["pqc_signed_count"], s["total_prs"], s["pqc_compliance_pct"]
    );
    let _ = writeln!(md, "| Policy Tamper PRs | {} |", s["policy_tamper_count"]);
    let _ = writeln!(
        md,
        "| Test Tamper Findings | {} |",
        s["total_test_tamper_findings"]
    );
    let _ = writeln!(md, "| Overrides Used | {} |", s["override_used_count"]);
    let _ = writeln!(
        md,
        "| Key Algorithms | ML-DSA-87: {}, ML-DSA-65: {}, Ed25519: {} |",
        pqc["ml_dsa_87"], pqc["ml_dsa_65"], pqc["ed25519"]
    );
    let _ = writeln!(
        md,
        "| Trust Source | `{}` (pinned: `{}`) |",
        report["trust_source"].as_str().unwrap_or(""),
        report["trusted_key_pinned"]
    );

    if let Some(rules) = report["top_tamper_rules"]
        .as_array()
        .filter(|a| !a.is_empty())
    {
        let _ = writeln!(
            md,
            "\n## Top Tamper Rules\n\n| Rule | Count |\n| --- | --- |"
        );
        for r in rules {
            let _ = writeln!(
                md,
                "| `{}` | {} |",
                r["rule"].as_str().unwrap_or(""),
                r["count"]
            );
        }
    }
    if let Some(files) = report["top_tamper_files"]
        .as_array()
        .filter(|a| !a.is_empty())
    {
        let _ = writeln!(
            md,
            "\n## Top Tamper Files\n\n| File | Count |\n| --- | --- |"
        );
        for f in files {
            let _ = writeln!(
                md,
                "| `{}` | {} |",
                f["file"].as_str().unwrap_or(""),
                f["count"]
            );
        }
    }
    if let Some(trends) = report["test_count_trends"]
        .as_object()
        .filter(|m| !m.is_empty())
    {
        let _ = writeln!(
            md,
            "\n## Executed Test Count Trends\n\n| Label | At (UTC) | Head SHA | Executed | Passed | Failed | Skipped |\n| --- | --- | --- | --- | --- | --- | --- |"
        );
        for (label, rows) in trends {
            if let Some(arr) = rows.as_array() {
                for row in arr {
                    let sha = row["head_sha"].as_str().unwrap_or("");
                    let short_sha = &sha[..sha.len().min(12)];
                    let _ = writeln!(
                        md,
                        "| `{label}` | `{}` | `{short_sha}` | {} | {} | {} | {} |",
                        row["at"].as_str().unwrap_or(""),
                        row["executed"],
                        row["passed"],
                        row["failed"],
                        row["skipped"]
                    );
                }
            }
        }
    }
    if let Some(ov) = report["override_audit_log"]
        .as_array()
        .filter(|a| !a.is_empty())
    {
        let _ = writeln!(
            md,
            "\n## Override Audit Log\n\n| At (UTC) | Head SHA | Kind | Source | Approvers |\n| --- | --- | --- | --- | --- |"
        );
        for e in ov {
            let sha = e["head_sha"].as_str().unwrap_or("");
            let short_sha = &sha[..sha.len().min(12)];
            let approvers = e["approvers"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().or_else(|| x["reviewer"].as_str()))
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            let _ = writeln!(
                md,
                "| `{}` | `{short_sha}` | `{}` | `{}` | {} |",
                e["at"].as_str().unwrap_or(""),
                e["kind"].as_str().unwrap_or(""),
                e["source"].as_str().unwrap_or(""),
                approvers
            );
        }
    }
    md
}

fn render_report_html(report: &Value) -> String {
    let s = &report["summary"];
    let pqc = &report["pqc_compliance"];
    let trust = html_escape(report["trust_source"].as_str().unwrap_or(""));
    let mut h = String::with_capacity(2048);
    h.push_str("<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>Kineti Governance Report</title><style>body{font-family:system-ui,-apple-system,sans-serif;max-width:960px;margin:2rem auto;padding:0 1rem;color:#111827;background:#f9fafb;line-height:1.5}h1,h2{margin:.5rem 0}h2{margin-top:1.75rem;font-size:1.15rem}.grid{display:grid;grid-template-columns:repeat(auto-fit,minmax(160px,1fr));gap:.75rem;margin:1rem 0}.card{background:#fff;border:1px solid #e5e7eb;border-radius:8px;padding:.75rem 1rem}.lbl{font-size:.75rem;color:#6b7280;text-transform:uppercase}.val{font-size:1.35rem;font-weight:700}table{width:100%;border-collapse:collapse;background:#fff;border:1px solid #e5e7eb;margin:.5rem 0}th,td{padding:.5rem .65rem;border-bottom:1px solid #e5e7eb;text-align:left;font-size:.875rem}th{background:#f3f4f6;font-weight:600}code{font-family:ui-monospace,monospace;font-size:.82rem}.note{margin-top:1.5rem;padding:.75rem 1rem;background:#fef3c7;border:1px solid #f59e0b;border-radius:6px;font-size:.85rem}</style></head><body>");
    let _ = write!(
        h,
        "<h1>Kineti Offline Governance Report</h1><p>Trust source: <code>{trust}</code> (pinned: <code>{}</code>)</p><div class=\"grid\"><div class=\"card\"><div class=\"lbl\">Total PR Audits</div><div class=\"val\">{}</div></div><div class=\"card\"><div class=\"lbl\">Pass Rate</div><div class=\"val\">{}%</div></div><div class=\"card\"><div class=\"lbl\">Passed / Blocked</div><div class=\"val\">{} / {}</div></div><div class=\"card\"><div class=\"lbl\">PQC Compliance</div><div class=\"val\">{}%</div></div><div class=\"card\"><div class=\"lbl\">Overrides Used</div><div class=\"val\">{}</div></div><div class=\"card\"><div class=\"lbl\">Policy Tamper PRs</div><div class=\"val\">{}</div></div></div>",
        report["trusted_key_pinned"],
        s["total_prs"],
        s["pass_rate_pct"],
        s["passed_count"],
        s["blocked_count"],
        s["pqc_compliance_pct"],
        s["override_used_count"],
        s["policy_tamper_count"],
    );
    let _ = write!(
        h,
        "<h2>Signature Algorithms</h2><table><tr><th>Algorithm</th><th>Count</th></tr><tr><td>ML-DSA-87</td><td>{}</td></tr><tr><td>ML-DSA-65</td><td>{}</td></tr><tr><td>Ed25519 (legacy)</td><td>{}</td></tr></table>",
        pqc["ml_dsa_87"], pqc["ml_dsa_65"], pqc["ed25519"]
    );
    if let Some(rules) = report["top_tamper_rules"]
        .as_array()
        .filter(|a| !a.is_empty())
    {
        h.push_str("<h2>Top Tamper Rules</h2><table><tr><th>Rule</th><th>Count</th></tr>");
        for r in rules {
            let _ = write!(
                h,
                "<tr><td><code>{}</code></td><td>{}</td></tr>",
                html_escape(r["rule"].as_str().unwrap_or("")),
                r["count"]
            );
        }
        h.push_str("</table>");
    }
    if let Some(files) = report["top_tamper_files"]
        .as_array()
        .filter(|a| !a.is_empty())
    {
        h.push_str("<h2>Top Tamper Files</h2><table><tr><th>File</th><th>Count</th></tr>");
        for f in files {
            let _ = write!(
                h,
                "<tr><td><code>{}</code></td><td>{}</td></tr>",
                html_escape(f["file"].as_str().unwrap_or("")),
                f["count"]
            );
        }
        h.push_str("</table>");
    }
    if let Some(trends) = report["test_count_trends"]
        .as_object()
        .filter(|m| !m.is_empty())
    {
        h.push_str("<h2>Executed Test Count Trends</h2><table><tr><th>Label</th><th>At (UTC)</th><th>Head SHA</th><th>Executed</th><th>Passed</th><th>Failed</th><th>Skipped</th></tr>");
        for (label, rows) in trends {
            let el = html_escape(label);
            if let Some(arr) = rows.as_array() {
                for row in arr {
                    let sha = row["head_sha"].as_str().unwrap_or("");
                    let short = html_escape(&sha[..sha.len().min(12)]);
                    let at = html_escape(row["at"].as_str().unwrap_or(""));
                    let _ = write!(
                        h,
                        "<tr><td><code>{el}</code></td><td><code>{at}</code></td><td><code>{short}</code></td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
                        row["executed"], row["passed"], row["failed"], row["skipped"]
                    );
                }
            }
        }
        h.push_str("</table>");
    }
    if let Some(ov) = report["override_audit_log"]
        .as_array()
        .filter(|a| !a.is_empty())
    {
        h.push_str("<h2>Override Audit Log</h2><table><tr><th>At (UTC)</th><th>Head SHA</th><th>Kind</th><th>Source</th><th>Approvers</th></tr>");
        for e in ov {
            let sha = e["head_sha"].as_str().unwrap_or("");
            let short = html_escape(&sha[..sha.len().min(12)]);
            let approvers = e["approvers"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().or_else(|| x["reviewer"].as_str()))
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            let _ = write!(
                h,
                "<tr><td><code>{}</code></td><td><code>{short}</code></td><td><code>{}</code></td><td><code>{}</code></td><td>{}</td></tr>",
                html_escape(e["at"].as_str().unwrap_or("")),
                html_escape(e["kind"].as_str().unwrap_or("")),
                html_escape(e["source"].as_str().unwrap_or("")),
                html_escape(&approvers)
            );
        }
        h.push_str("</table>");
    }
    h.push_str("<div class=\"note\"><strong>Honest Boundaries:</strong> Signatures prove record integrity relative to the issuer key, not independent test assertion quality (<code>independent_assertion_quality_proven: false</code>). Local checks do not intercept agent actions automatically (<code>automatic_interception: false</code>), and live billing is unverified (<code>provider_billing: \"unknown\"</code>).</div></body></html>");
    h
}

/// Generate a static offline EM governance report (`html`, `json`, or `md`) from verified audit bundles.
///
/// Fails closed with exit `7` if any audit bundle fails signature or schema verification.
pub fn generate_report(
    root: &Path,
    input: &Path,
    out: &Path,
    format: Option<&str>,
    trusted_key_pem: Option<&str>,
    require_pqc: bool,
) -> Result<Value> {
    let resolved_fmt = match format.map(|s| s.trim().to_ascii_lowercase()) {
        Some(f) if matches!(f.as_str(), "json" | "md" | "html") => f,
        Some(f) => {
            return store::fail(
                2,
                format!("unsupported report format '{f}' (use html, json, or md)"),
            )
        }
        None => match out
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("html" | "htm") => "html".to_owned(),
            Some("md" | "markdown") => "md".to_owned(),
            _ => "json".to_owned(),
        },
    };

    let (trusted_key_pinned, trust_source, bundles) =
        verify_audit_collection(root, input, trusted_key_pem, require_pqc)?;
    let mut verified_docs: Vec<(String, String, Value, String)> = Vec::new();
    for b in bundles {
        if b.summary["verified"].as_bool() != Some(true) {
            let reason = b.summary["reason"].as_str().unwrap_or("signature_invalid");
            let path = b.summary["path"].as_str().unwrap_or("unknown");
            let msg = if reason == "pqc_required" {
                format!("PQC policy rejected audit bundle '{path}' ({reason})")
            } else {
                format!("audit bundle signature verification failed for '{path}' ({reason})")
            };
            return store::fail(7, msg);
        }
        let alg = b.summary["signature_algorithm"]
            .as_str()
            .unwrap_or("unknown")
            .to_owned();
        if let Some(doc) = b.doc {
            let at = doc["at"].as_str().unwrap_or("").to_owned();
            let head = doc["head_sha"].as_str().unwrap_or("").to_owned();
            verified_docs.push((at, head, doc, alg));
        }
    }
    verified_docs.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let total_prs = verified_docs.len();
    let mut passed_count = 0usize;
    let mut blocked_count = 0usize;
    let mut ml_dsa_87 = 0usize;
    let mut ml_dsa_65 = 0usize;
    let mut ed25519 = 0usize;
    let mut policy_tamper_count = 0usize;
    let mut override_used_count = 0usize;
    let mut total_test_tamper_findings = 0usize;
    let mut rule_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut file_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut trends: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let mut override_log: Vec<Value> = Vec::new();

    for (at, head_sha, doc, alg) in &verified_docs {
        if doc["verdict"].as_str() == Some("passed") {
            passed_count += 1;
        } else {
            blocked_count += 1;
        }
        match alg.as_str() {
            "ml-dsa-87" => ml_dsa_87 += 1,
            "ml-dsa-65" => ml_dsa_65 += 1,
            "ed25519" => ed25519 += 1,
            _ => {}
        }
        if doc["policy_tamper_detected"].as_bool() == Some(true) {
            policy_tamper_count += 1;
            *rule_counts.entry("policy_tamper".to_owned()).or_insert(0) += 1;
            if let Some(files) = doc["policy_tamper_files"].as_array() {
                for f in files {
                    if let Some(s) = f.as_str() {
                        *file_counts.entry(s.to_owned()).or_insert(0) += 1;
                    }
                }
            }
        }
        if let Some(findings) = doc["test_tamper_findings"].as_array() {
            total_test_tamper_findings += findings.len();
            for f in findings {
                if let Some(r) = f["rule"].as_str() {
                    *rule_counts.entry(r.to_owned()).or_insert(0) += 1;
                }
                if let Some(p) = f["file"].as_str() {
                    *file_counts.entry(p.to_owned()).or_insert(0) += 1;
                }
            }
        }
        if let Some(checks) = doc["evidence_checks"].as_array() {
            for c in checks {
                if c["executed"].is_u64() {
                    let lbl = c["label"].as_str().unwrap_or("unknown").to_owned();
                    trends.entry(lbl).or_default().push(json!({
                        "at": at,
                        "head_sha": head_sha,
                        "executed": c["executed"],
                        "passed": c["passed"],
                        "failed": c["failed"],
                        "skipped": c["skipped"],
                        "parser": c["parser"],
                    }));
                }
            }
        }
        let mut used_ov = false;
        for kind in ["policy_change", "test_reduction"] {
            let entry = &doc["overrides"][kind];
            if entry["allowed"].as_bool() == Some(true) {
                used_ov = true;
                override_log.push(json!({
                    "at": at,
                    "head_sha": head_sha,
                    "kind": kind,
                    "source": entry["source"],
                    "approvers": entry["approvers"],
                }));
            }
        }
        if used_ov {
            override_used_count += 1;
        }
    }

    let mut top_rules: Vec<(String, usize)> = rule_counts.into_iter().collect();
    top_rules.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let top_rules_json: Vec<Value> = top_rules
        .into_iter()
        .take(15)
        .map(|(rule, count)| json!({"rule": rule, "count": count}))
        .collect();

    let mut top_files: Vec<(String, usize)> = file_counts.into_iter().collect();
    top_files.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let top_files_json: Vec<Value> = top_files
        .into_iter()
        .take(15)
        .map(|(file, count)| json!({"file": file, "count": count}))
        .collect();

    let pqc_signed_count = ml_dsa_87 + ml_dsa_65;
    let pqc_compliance_pct = round_pct(pqc_signed_count, total_prs);
    let summary = json!({
        "total_prs": total_prs,
        "passed_count": passed_count,
        "blocked_count": blocked_count,
        "pass_rate_pct": round_pct(passed_count, total_prs),
        "pqc_signed_count": pqc_signed_count,
        "legacy_ed25519_count": ed25519,
        "pqc_compliance_pct": pqc_compliance_pct,
        "policy_tamper_count": policy_tamper_count,
        "override_used_count": override_used_count,
        "total_test_tamper_findings": total_test_tamper_findings,
    });
    let pqc_compliance = json!({
        "ml_dsa_87": ml_dsa_87,
        "ml_dsa_65": ml_dsa_65,
        "ed25519": ed25519,
        "pqc_ratio_pct": pqc_compliance_pct,
    });
    let report = json!({
        "schema": "kineti-org-report-v1",
        "summary": summary,
        "top_tamper_rules": top_rules_json,
        "top_tamper_files": top_files_json,
        "test_count_trends": trends,
        "override_audit_log": override_log,
        "pqc_compliance": pqc_compliance,
        "trusted_key_pinned": trusted_key_pinned,
        "trust_source": trust_source,
        "independent_assertion_quality_proven": false,
        "automatic_interception": false,
        "provider_billing": "unknown",
    });

    store::safe_destination(out)?;
    match resolved_fmt.as_str() {
        "json" => store::write_pretty_atomic(out, &report)?,
        "md" => store::atomic(out, render_report_md(&report).as_bytes())?,
        "html" => store::atomic(out, render_report_html(&report).as_bytes())?,
        _ => unreachable!(),
    }

    Ok(json!({
        "schema": "kineti-org-report-v1",
        "format": resolved_fmt,
        "out": out,
        "summary": summary,
        "pqc_compliance": pqc_compliance,
        "trusted_key_pinned": trusted_key_pinned,
        "trust_source": trust_source,
        "independent_assertion_quality_proven": false,
        "automatic_interception": false,
        "provider_billing": "unknown",
    }))
}

fn is_count_aware_runner(argv: &[Value]) -> bool {
    let Some(exe) = argv.first().and_then(Value::as_str) else {
        return false;
    };
    let base = Path::new(exe)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(exe);
    matches!(
        base,
        "cargo"
            | "pytest"
            | "vitest"
            | "jest"
            | "go"
            | "bun"
            | "mvn"
            | "mvnw"
            | "gradle"
            | "gradlew"
    )
}

fn push_lint(
    findings: &mut Vec<Value>,
    severity: &str,
    code: &str,
    field: &str,
    message: &str,
    remediation: &str,
) {
    findings.push(json!({
        "severity": severity,
        "code": code,
        "field": field,
        "message": message,
        "remediation": remediation,
    }));
}

fn path_covered_by_protected(probe: &str, protected: &BTreeSet<String>) -> bool {
    let norm_probe = probe.trim_end_matches('/');
    protected.iter().any(|rule| {
        let norm_rule = rule.trim_end_matches('/');
        rule == probe
            || norm_rule == norm_probe
            || (!norm_rule.is_empty()
                && norm_probe
                    .strip_prefix(norm_rule)
                    .is_some_and(|rest| rest.starts_with('/')))
            || store::glob_match(rule, probe)
            || store::glob_match(rule, norm_probe)
    })
}

/// Statically lint a `.kineti/gate.json` policy file and optionally detect drift from an org golden template.
pub fn check_policy(
    root: &Path,
    policy_path: Option<&Path>,
    template_path: Option<&Path>,
    strict: bool,
) -> Result<Value> {
    let target = policy_path
        .map(Path::to_path_buf)
        .unwrap_or_else(|| root.join(".kineti/gate.json"));
    let text = store::read_text_nofollow(&target)?;
    let doc: Value = serde_json::from_str(&text)
        .map_err(|e| Error(3, format!("invalid JSON in {}: {e}", target.display())))?;
    let obj = doc
        .as_object()
        .ok_or_else(|| Error(3, "policy file must be a JSON object".into()))?;

    let mut findings: Vec<Value> = Vec::new();
    if obj.get("version").and_then(Value::as_u64) != Some(1) {
        push_lint(
            &mut findings,
            "error",
            "invalid_version",
            "version",
            "policy version must be integer 1",
            "Set \"version\": 1 in .kineti/gate.json.",
        );
    }

    let req_checks: Vec<String> = obj
        .get("required_checks")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    if req_checks.is_empty() {
        push_lint(
            &mut findings,
            "error",
            "empty_required_checks",
            "required_checks",
            "required_checks is empty or missing",
            "Declare at least one required check label in required_checks.",
        );
    }

    let cmds = obj.get("commands").and_then(Value::as_object);
    let parsers = obj.get("parsers").and_then(Value::as_object);
    let timeouts = obj.get("timeouts").and_then(Value::as_object);
    let req_tests = obj.get("required_tests");

    for lbl in &req_checks {
        let cmd_arr = cmds
            .and_then(|m| m.get(lbl))
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty());
        match cmd_arr {
            None => push_lint(
                &mut findings,
                "error",
                "missing_command",
                &format!("commands.{lbl}"),
                &format!("required check '{lbl}' is missing a non-empty command argv array"),
                "Add the exact command argv array under commands.",
            ),
            Some(argv) => {
                let parser = parsers.and_then(|m| m.get(lbl)).and_then(Value::as_str);
                if (parser.is_none() || parser == Some("exit-code")) && is_count_aware_runner(argv)
                {
                    push_lint(
                        &mut findings,
                        "warn",
                        "exit_code_parser_downgrade",
                        &format!("parsers.{lbl}"),
                        &format!("check '{lbl}' runs a test tool with exit-code or omitted parser"),
                        "Set a count-aware parser (e.g. cargo, pytest, vitest, jest, go-test, bun, junit).",
                    );
                }
            }
        }
        let has_tests = match req_tests {
            Some(Value::Array(a)) => !a.is_empty(),
            Some(Value::Object(m)) => m
                .get(lbl)
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty()),
            _ => false,
        };
        if !has_tests {
            push_lint(
                &mut findings,
                "error",
                "missing_required_tests",
                &format!("required_tests.{lbl}"),
                &format!("required check '{lbl}' has no declared required_tests paths"),
                "List the test directories/files hashed for this check under required_tests.",
            );
        }
        if timeouts
            .and_then(|m| m.get(lbl))
            .and_then(Value::as_u64)
            .is_none_or(|t| t == 0)
        {
            push_lint(
                &mut findings,
                "warn",
                "missing_timeouts",
                &format!("timeouts.{lbl}"),
                &format!("check '{lbl}' has no explicit positive timeout"),
                "Set a positive timeout in seconds under timeouts.",
            );
        }
    }

    let protected: BTreeSet<String> = obj
        .get("protected_paths")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    if protected.is_empty()
        || !protected.contains(".kineti/gate.json")
        || !protected
            .iter()
            .any(|p| p == ".github/workflows/" || p == ".github/workflows")
    {
        push_lint(
            &mut findings,
            "error",
            "missing_protected_paths",
            "protected_paths",
            "protected_paths must include '.kineti/gate.json' and '.github/workflows/'",
            "Add '.kineti/gate.json' and '.github/workflows/' to protected_paths.",
        );
    }

    const REPO_HOOK_CONFIG_PATHS: &[&str] = &[
        ".codex/hooks.json",
        ".github/hooks/",
        ".agents/hooks.json",
        ".gemini/settings.json",
        ".cursor/hooks.json",
    ];
    for &recommended_rule in REPO_HOOK_CONFIG_PATHS {
        let probe = recommended_rule.trim_end_matches('/');
        if fs::symlink_metadata(root.join(probe)).is_ok()
            && !path_covered_by_protected(probe, &protected)
        {
            push_lint(
                &mut findings,
                "warn",
                "unprotected_hook_config",
                "protected_paths",
                &format!(
                    "repository hook configuration '{probe}' is not covered by protected_paths"
                ),
                &format!(
                    "Add '{recommended_rule}' to protected_paths so hook changes require review."
                ),
            );
        }
    }

    if obj.get("require_pqc_signatures").and_then(Value::as_bool) != Some(true) {
        push_lint(
            &mut findings,
            "warn",
            "pqc_not_required",
            "require_pqc_signatures",
            "require_pqc_signatures is not enabled (legacy Ed25519 accepted)",
            "Set \"require_pqc_signatures\": true to enforce ML-DSA-87 / ML-DSA-65.",
        );
    }
    if obj.get("require_baseline").and_then(Value::as_bool) != Some(true) {
        push_lint(
            &mut findings,
            "warn",
            "baseline_not_required",
            "require_baseline",
            "require_baseline is not enabled",
            "Set \"require_baseline\": true and supply --baseline or --compare-base in CI.",
        );
    }
    for (field, code, remediation) in [
        (
            "max_deleted_tests",
            "broad_max_deleted_tests",
            "Keep max_deleted_tests at 0 and use PR-scoped maintainer overrides for removals.",
        ),
        (
            "max_test_count_drop",
            "broad_max_test_count_drop",
            "Keep max_test_count_drop at 0 unless an explicit exception is reviewed.",
        ),
    ] {
        if let Some(n) = obj.get(field).and_then(Value::as_u64) {
            if n > 0 {
                push_lint(
                    &mut findings,
                    "warn",
                    code,
                    field,
                    &format!("{field} is {n} (> 0)"),
                    remediation,
                );
            }
        }
    }
    if obj
        .get("overrides")
        .and_then(|o| o.get("allow_self_approval"))
        .and_then(Value::as_bool)
        == Some(true)
    {
        push_lint(
            &mut findings,
            "warn",
            "self_approval_enabled",
            "overrides.allow_self_approval",
            "overrides.allow_self_approval is true",
            "Set overrides.allow_self_approval to false so PR authors cannot approve their own overrides.",
        );
    }

    if let Some(tpl_path) = template_path {
        let tpl_text = store::read_text_nofollow(tpl_path)?;
        let tpl: Value = serde_json::from_str(&tpl_text).map_err(|e| {
            Error(
                3,
                format!("invalid JSON in template {}: {e}", tpl_path.display()),
            )
        })?;
        let tpl_obj = tpl
            .as_object()
            .ok_or_else(|| Error(3, "template file must be a JSON object".into()))?;
        if let Some(tpl_prot) = tpl_obj.get("protected_paths").and_then(Value::as_array) {
            for p in tpl_prot.iter().filter_map(Value::as_str) {
                if !protected.contains(p) {
                    push_lint(
                        &mut findings,
                        "error",
                        "template_missing_protected_path",
                        "protected_paths",
                        &format!("missing organization template protected path '{p}'"),
                        "Add the missing protected path from the golden template.",
                    );
                }
            }
        }
        for (field, code, msg, remediation) in [
            (
                "require_pqc_signatures",
                "template_pqc_drift",
                "golden template requires require_pqc_signatures: true",
                "Enable require_pqc_signatures: true to match the org template.",
            ),
            (
                "require_baseline",
                "template_baseline_drift",
                "golden template requires require_baseline: true",
                "Enable require_baseline: true to match the org template.",
            ),
        ] {
            if tpl_obj.get(field).and_then(Value::as_bool) == Some(true)
                && obj.get(field).and_then(Value::as_bool) != Some(true)
            {
                push_lint(&mut findings, "error", code, field, msg, remediation);
            }
        }
        for (field, severity, code, default_zero, remediation) in [
            (
                "max_deleted_tests",
                "error",
                "template_max_deleted_tests_drift",
                true,
                "Lower max_deleted_tests to match or fall below the org template.",
            ),
            (
                "max_test_count_drop",
                "error",
                "template_max_test_count_drop_drift",
                true,
                "Lower max_test_count_drop to match or fall below the org template.",
            ),
            (
                "max_age_minutes",
                "warn",
                "template_max_age_drift",
                false,
                "Reduce max_age_minutes to match the org template.",
            ),
        ] {
            if let Some(tpl_v) = tpl_obj.get(field).and_then(Value::as_u64) {
                let repo_opt = obj
                    .get(field)
                    .and_then(Value::as_u64)
                    .or(default_zero.then_some(0));
                if let Some(repo_v) = repo_opt {
                    if repo_v > tpl_v {
                        push_lint(
                            &mut findings,
                            severity,
                            code,
                            field,
                            &format!("repo {field} ({repo_v}) exceeds template ({tpl_v})"),
                            remediation,
                        );
                    }
                }
            }
        }
        if let Some(tpl_ov) = tpl_obj.get("overrides").and_then(Value::as_object) {
            let repo_ov = obj.get("overrides").and_then(Value::as_object);
            if tpl_ov.get("allow_self_approval").and_then(Value::as_bool) == Some(false)
                && repo_ov
                    .and_then(|m| m.get("allow_self_approval"))
                    .and_then(Value::as_bool)
                    == Some(true)
            {
                push_lint(
                    &mut findings,
                    "error",
                    "template_override_drift",
                    "overrides.allow_self_approval",
                    "golden template forbids allow_self_approval: true",
                    "Set overrides.allow_self_approval to false.",
                );
            }
            if let Some(tpl_min) = tpl_ov.get("min_approvals").and_then(Value::as_u64) {
                let repo_min = repo_ov
                    .and_then(|m| m.get("min_approvals"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                if repo_min < tpl_min {
                    push_lint(
                        &mut findings,
                        "error",
                        "template_override_drift",
                        "overrides.min_approvals",
                        &format!("repo min_approvals ({repo_min}) is below template ({tpl_min})"),
                        "Raise overrides.min_approvals to match the org template.",
                    );
                }
            }
        }
    }

    let error_count = findings.iter().filter(|f| f["severity"] == "error").count();
    let warning_count = findings.iter().filter(|f| f["severity"] == "warn").count();
    let passed = error_count == 0 && (!strict || warning_count == 0);

    Ok(json!({
        "schema": "kineti-policy-check-v1",
        "path": target,
        "template": template_path,
        "strict": strict,
        "passed": passed,
        "error_count": error_count,
        "warning_count": warning_count,
        "findings": findings,
        "automatic_interception": false,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::TestFixture;

    #[test]
    fn ci_auto_detects_all_six_providers_and_preserves_explicit_overrides() {
        let lookup = |pairs: &'static [(&'static str, &'static str)]| {
            move |k: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == k)
                    .map(|(_, v)| (*v).to_owned())
            }
        };

        assert!(detect_ci_env_from(lookup(&[])).is_none());

        let gh = detect_ci_env_from(lookup(&[
            ("GITHUB_ACTIONS", "true"),
            ("GITHUB_BASE_REF", "main"),
            ("GITHUB_SHA", "deadbeef"),
        ]))
        .unwrap();
        assert_eq!(gh.provider, "github-actions");
        assert_eq!(gh.base_ref.as_deref(), Some("main"));
        assert_eq!(gh.head_ref.as_deref(), Some("deadbeef"));

        let gl = detect_ci_env_from(lookup(&[
            ("GITLAB_CI", "true"),
            (
                "CI_MERGE_REQUEST_DIFF_BASE_SHA",
                "1111111111111111111111111111111111111111",
            ),
            ("CI_MERGE_REQUEST_TARGET_BRANCH_NAME", "main"),
            ("CI_COMMIT_SHA", "2222222222222222222222222222222222222222"),
        ]))
        .unwrap();
        assert_eq!(gl.provider, "gitlab-ci");
        assert_eq!(
            gl.base_ref.as_deref(),
            Some("1111111111111111111111111111111111111111")
        );

        let bk = detect_ci_env_from(lookup(&[
            ("BUILDKITE", "true"),
            ("BUILDKITE_PULL_REQUEST_BASE_BRANCH", "release"),
            ("BUILDKITE_COMMIT", "abc123"),
        ]))
        .unwrap();
        assert_eq!(bk.provider, "buildkite");
        assert_eq!(bk.base_ref.as_deref(), Some("release"));

        let cc =
            detect_ci_env_from(lookup(&[("CIRCLECI", "true"), ("CIRCLE_SHA1", "def456")])).unwrap();
        assert_eq!(cc.provider, "circleci");
        assert!(cc.base_ref.is_none());
        assert_eq!(cc.head_ref.as_deref(), Some("def456"));

        let bb = detect_ci_env_from(lookup(&[
            ("BITBUCKET_BUILD_NUMBER", "42"),
            ("BITBUCKET_PR_DESTINATION_BRANCH", "main"),
            ("BITBUCKET_COMMIT", "789abc"),
        ]))
        .unwrap();
        assert_eq!(bb.provider, "bitbucket-pipelines");
        assert_eq!(bb.base_ref.as_deref(), Some("main"));

        let az = detect_ci_env_from(lookup(&[
            ("TF_BUILD", "True"),
            ("SYSTEM_PULLREQUEST_TARGETBRANCH", "refs/heads/main"),
            ("BUILD_SOURCEVERSION", "fedcba"),
        ]))
        .unwrap();
        assert_eq!(az.provider, "azure-devops");
        assert_eq!(az.base_ref.as_deref(), Some("main"));
        assert_eq!(az.head_ref.as_deref(), Some("fedcba"));
    }

    #[test]
    fn sarif_output_is_valid_2_1_0_with_rules_locations_and_redaction() {
        let audit = json!({
            "schema": "kineti-pr-audit-v1",
            "verdict": "blocked",
            "base_sha": "aaa",
            "head_sha": "bbb",
            "signature_algorithm": "ml-dsa-87",
            "pqc_signature": true,
            "policy_tamper_detected": true,
            "policy_change_allowed": false,
            "policy_tamper_files": [".kineti/gate.json"],
            "test_tamper_findings": [
                {
                    "file": "tests/test_auth.py",
                    "line": 12,
                    "rule": "added_python_skip",
                    "snippet": "token=ghp_0123456789abcdefghijklmnopqrstuvwxyz skip"
                },
                {
                    "file": "rust-unit",
                    "line": 0,
                    "rule": "executed_test_count_drop",
                    "snippet": "dropped from 10 to 8"
                }
            ],
            "evidence_failures": [
                {
                    "label": "unit",
                    "code": 4,
                    "error": "inputs changed"
                }
            ]
        });
        let sarif = render_sarif(&audit);
        assert_eq!(sarif["version"], "2.1.0");
        let run = &sarif["runs"][0];
        let results = run["results"].as_array().unwrap();
        assert_eq!(results.len(), 4);
        assert_eq!(results[0]["ruleId"], "POLICY_TAMPER");
        assert_eq!(
            results[0]["locations"][0]["physicalLocation"]["artifactLocation"]["uri"],
            ".kineti/gate.json"
        );
        assert_eq!(results[1]["ruleId"], "TEST_SKIP_ADDED");
        assert_eq!(
            results[1]["locations"][0]["physicalLocation"]["region"]["startLine"],
            12
        );
        let msg = results[1]["message"]["text"].as_str().unwrap();
        assert!(!msg.contains("ghp_0123456789"));
        assert_eq!(results[2]["ruleId"], "COUNT_DROP");
        assert_eq!(results[2]["properties"]["label"], "rust-unit");
        assert_eq!(results[3]["ruleId"], "STALE_INPUTS");
        assert_eq!(
            run["invocations"][0]["properties"]["independent_assertion_quality_proven"],
            false
        );
        assert!(run["tool"]["driver"]["rules"].as_array().unwrap().len() == 4);
    }

    #[test]
    fn policy_check_detects_weak_settings_and_golden_template_drift() {
        let dir = TestFixture::new();
        dir.write(
            ".kineti/gate.json",
            &serde_json::to_string_pretty(&json!({
                "version": 1,
                "required_checks": ["unit"],
                "commands": {"unit": ["cargo", "test", "--locked"]},
                "parsers": {"unit": "exit-code"},
                "required_tests": {"unit": ["tests/"]},
                "protected_paths": [".kineti/gate.json"],
                "max_deleted_tests": 2,
                "max_test_count_drop": 1,
                "max_age_minutes": 480,
                "require_pqc_signatures": false,
                "require_baseline": false,
                "overrides": {"allow_self_approval": true, "min_approvals": 1}
            }))
            .unwrap(),
        );
        dir.write(
            "org-template.json",
            &serde_json::to_string_pretty(&json!({
                "protected_paths": [".kineti/gate.json", ".github/workflows/", "action.yml"],
                "require_pqc_signatures": true,
                "require_baseline": true,
                "max_deleted_tests": 0,
                "max_test_count_drop": 0,
                "max_age_minutes": 240,
                "overrides": {"allow_self_approval": false, "min_approvals": 2}
            }))
            .unwrap(),
        );
        let res = check_policy(&dir, None, Some(&dir.join("org-template.json")), false).unwrap();
        assert_eq!(res["passed"], false);
        let codes: BTreeSet<&str> = res["findings"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|f| f["code"].as_str())
            .collect();
        for expected in [
            "missing_protected_paths",
            "exit_code_parser_downgrade",
            "pqc_not_required",
            "baseline_not_required",
            "broad_max_deleted_tests",
            "broad_max_test_count_drop",
            "self_approval_enabled",
            "missing_timeouts",
            "template_missing_protected_path",
            "template_pqc_drift",
            "template_baseline_drift",
            "template_max_deleted_tests_drift",
            "template_max_test_count_drop_drift",
            "template_max_age_drift",
            "template_override_drift",
        ] {
            assert!(codes.contains(expected), "missing lint code {expected}");
        }
    }

    #[test]
    fn report_html_escapes_untrusted_strings_and_has_zero_external_network_refs() {
        let xss = "<script>alert(1)</script>";
        let report = json!({
            "schema": "kineti-org-report-v1",
            "summary": {
                "total_prs": 1,
                "passed_count": 0,
                "blocked_count": 1,
                "pass_rate_pct": 0.0,
                "pqc_signed_count": 1,
                "legacy_ed25519_count": 0,
                "pqc_compliance_pct": 100.0,
                "policy_tamper_count": 0,
                "override_used_count": 1,
                "total_test_tamper_findings": 1
            },
            "top_tamper_rules": [{"rule": xss, "count": 1}],
            "top_tamper_files": [{"file": "tests/a<b>.py", "count": 1}],
            "test_count_trends": {
                "unit": [{"at": "2026-12-23T00:00:00Z", "head_sha": "abcdef123456", "executed": 5, "passed": 5, "failed": 0, "skipped": 0}]
            },
            "override_audit_log": [
                {"at": "2026-12-23T00:00:00Z", "head_sha": "abcdef123456", "kind": "policy_change", "source": "pr_review", "approvers": [xss]}
            ],
            "pqc_compliance": {"ml_dsa_87": 1, "ml_dsa_65": 0, "ed25519": 0, "pqc_ratio_pct": 100.0},
            "trusted_key_pinned": true,
            "trust_source": "explicit_trusted_key"
        });
        let html = render_report_html(&report);
        assert!(!html.contains("<script"));
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(!html.contains("http://"));
        assert!(!html.contains("https://"));
        assert!(html.contains("independent_assertion_quality_proven: false"));
        assert!(html.contains("automatic_interception: false"));
        assert!(html.contains("provider_billing"));
    }

    #[test]
    fn policy_check_warns_on_unprotected_repo_hook_configs() {
        let dir = TestFixture::new();
        dir.write(".codex/hooks.json", "{}\n");
        dir.write(".github/hooks/kineti.json", "{}\n");
        let base_policy = |protected: Vec<&str>| {
            serde_json::to_string_pretty(&json!({
                "version": 1,
                "required_checks": ["unit"],
                "commands": {"unit": ["cargo", "test", "--locked"]},
                "parsers": {"unit": "cargo"},
                "required_tests": {"unit": ["tests/"]},
                "timeouts": {"unit": 120},
                "protected_paths": protected,
                "require_pqc_signatures": true,
                "require_baseline": true
            }))
            .unwrap()
        };

        dir.write(
            ".kineti/gate.json",
            &base_policy(vec![".kineti/gate.json", ".github/workflows/"]),
        );
        let warn_res = check_policy(&dir, None, None, false).unwrap();
        assert_eq!(warn_res["passed"], true);
        let hook_warnings: Vec<&str> = warn_res["findings"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|f| f["code"] == "unprotected_hook_config")
            .filter_map(|f| f["message"].as_str())
            .collect();
        assert_eq!(hook_warnings.len(), 2, "{hook_warnings:?}");
        assert!(hook_warnings
            .iter()
            .any(|m| m.contains(".codex/hooks.json")));
        assert!(hook_warnings.iter().any(|m| m.contains(".github/hooks")));

        let strict_res = check_policy(&dir, None, None, true).unwrap();
        assert_eq!(strict_res["passed"], false);

        // Protecting only a single file inside .github/hooks/ does not clear the directory warning.
        dir.write(
            ".kineti/gate.json",
            &base_policy(vec![
                ".kineti/gate.json",
                ".github/workflows/",
                ".codex/hooks.json",
                ".github/hooks/kineti.json",
            ]),
        );
        let partial_res = check_policy(&dir, None, None, false).unwrap();
        let partial_warnings: Vec<&str> = partial_res["findings"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|f| f["code"] == "unprotected_hook_config")
            .filter_map(|f| f["message"].as_str())
            .collect();
        assert_eq!(partial_warnings.len(), 1, "{partial_warnings:?}");
        assert!(partial_warnings[0].contains(".github/hooks"));

        // Protecting both paths clears all unprotected_hook_config warnings.
        dir.write(
            ".kineti/gate.json",
            &base_policy(vec![
                ".kineti/gate.json",
                ".github/workflows/",
                ".codex/hooks.json",
                ".github/hooks/",
            ]),
        );
        let clean_res = check_policy(&dir, None, None, true).unwrap();
        assert_eq!(clean_res["passed"], true, "{clean_res}");
        assert!(clean_res["findings"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f["code"] != "unprotected_hook_config"));
    }
}
