//! Executed test-count baseline (`kineti-test-baseline-v1`) export, loading,
//! signature verification, and regression comparison against `main`.

use crate::{
    compat::digest,
    crypto::{self, SigningAlgorithm, VerifyPolicy},
    receipt,
    store::{self, Error, Result},
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
};

/// Schema identifier for persisted test-count baseline artifacts.
pub const SCHEMA: &str = "kineti-test-baseline-v1";

/// Maximum integer representable accurately in JSON / `kineti-canonical-v2`.
pub const MAX_SAFE_INT: u64 = 9_007_199_254_740_991;

/// Loaded baseline test counts from a file, inline CLI flags, or `--compare-base`.
#[derive(Debug, Clone)]
pub struct LoadedBaseline {
    /// Origin of baseline data (`"file"`, `"inline"`, `"compare_base"`, or `"none"`).
    pub source: String,
    /// Optional Git commit SHA associated with this baseline.
    pub commit_sha: Option<String>,
    /// Optional SHA-256 digest of `.kineti/gate.json` used when recording this baseline.
    pub policy_sha256: Option<String>,
    /// Optional SHA-256 digest of the raw baseline file bytes.
    pub baseline_sha256: Option<String>,
    /// Whether the baseline signature was verified against a trusted SPKI public key.
    pub signature_verified: bool,
    /// Verified or declared signature algorithm (e.g. `"ml-dsa-87"`, `"ml-dsa-65"`, `"ed25519"`).
    pub signature_algorithm: Option<String>,
    /// Per-label baseline executed test counts (`passed + failed`, excluding skipped).
    pub checks: BTreeMap<String, u64>,
}

impl Default for LoadedBaseline {
    fn default() -> Self {
        Self {
            source: "none".to_owned(),
            commit_sha: None,
            policy_sha256: None,
            baseline_sha256: None,
            signature_verified: false,
            signature_algorithm: None,
            checks: BTreeMap::new(),
        }
    }
}

/// Blocking finding produced during baseline test-count comparison.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaselineFinding {
    /// Check label associated with the finding.
    pub label: String,
    /// Deterministic rule identifier (e.g. `executed_test_count_drop`).
    pub rule: String,
    /// Concise human-readable explanation of the count drop or missing baseline.
    pub detail: String,
}

/// Result of comparing observed head executed test counts against a baseline.
#[derive(Debug, Clone)]
pub struct BaselineEval {
    /// Structured JSON summary suitable for `kineti-pr-audit-v1` and `kineti ci`.
    pub summary: Value,
    /// Any blocking findings when executed counts dropped or baseline was required and missing.
    pub findings: Vec<BaselineFinding>,
}

fn verify_signature_detailed(
    doc: &Value,
    trusted_pem: &str,
    require_pqc: bool,
) -> std::result::Result<SigningAlgorithm, &'static str> {
    if doc.get("schema").and_then(Value::as_str) != Some(SCHEMA) {
        return Err("invalid_schema");
    }
    crypto::verify_canonical_v2_detailed(doc, trusted_pem, VerifyPolicy { require_pqc })
}

/// Verify the signature (`ML-DSA-87`, `ML-DSA-65`, or legacy `Ed25519`) of a `kineti-test-baseline-v1` document against a trusted SPKI PEM key.
pub fn verify_signature(doc: &Value, trusted_pem: &str) -> bool {
    verify_signature_detailed(doc, trusted_pem, false).is_ok()
}

/// Verify a `kineti-test-baseline-v1` signature with explicit post-quantum policy enforcement.
pub fn verify_signature_with_policy(doc: &Value, trusted_pem: &str, require_pqc: bool) -> bool {
    verify_signature_detailed(doc, trusted_pem, require_pqc).is_ok()
}

/// Parse an inline `--base-executed <label>=<count>` CLI argument strictly.
pub fn parse_inline_arg(raw: &str) -> Result<(String, u64)> {
    let Some((label, count_str)) = raw.split_once('=') else {
        return store::fail(
            2,
            format!("invalid --base-executed '{raw}'; expected <label>=<count>"),
        );
    };
    let label = label.trim();
    if label.is_empty() || label.contains('\0') {
        return store::fail(
            2,
            "--base-executed label must be nonempty without NUL bytes",
        );
    }
    let count: u64 = count_str
        .trim()
        .parse()
        .map_err(|_| Error(2, format!("invalid integer in --base-executed '{raw}'")))?;
    if count > MAX_SAFE_INT {
        return store::fail(2, "--base-executed count exceeds safe integer range");
    }
    Ok((label.to_owned(), count))
}

/// Load and validate a `kineti-test-baseline-v1` JSON file without following symlinks.
/// When `trusted_key_pem` is provided, requires a valid signature (`exit 7` on mismatch).
pub fn load_file(path: &Path, trusted_key_pem: Option<&str>) -> Result<LoadedBaseline> {
    load_file_with_policy(path, trusted_key_pem, false)
}

/// Load and validate a `kineti-test-baseline-v1` JSON file with optional strict PQC enforcement (`exit 7` on legacy Ed25519).
pub fn load_file_with_policy(
    path: &Path,
    trusted_key_pem: Option<&str>,
    require_pqc: bool,
) -> Result<LoadedBaseline> {
    let bytes = store::read_bytes_nofollow(path)?;
    let baseline_sha256 = digest(&bytes);
    let doc: Value = serde_json::from_slice(&bytes).map_err(|e| {
        Error(
            3,
            format!("invalid baseline JSON in {}: {e}", path.display()),
        )
    })?;
    let obj = doc
        .as_object()
        .ok_or_else(|| Error(3, "baseline document must be a JSON object".into()))?;
    if obj.get("schema").and_then(Value::as_str) != Some(SCHEMA) {
        return store::fail(
            3,
            format!("unsupported baseline schema; expected '{SCHEMA}'"),
        );
    }

    let (signature_verified, signature_algorithm) = if let Some(pem) = trusted_key_pem {
        match verify_signature_detailed(&doc, pem, require_pqc) {
            Ok(alg) => (true, Some(alg.as_str().to_owned())),
            Err("pqc_required") => {
                return store::fail(
                    7,
                    "legacy Ed25519 signature rejected by PQC policy; rotate key with 'kineti key rotate --apply'",
                );
            }
            Err(_) => return store::fail(7, "baseline signature is invalid or untrusted"),
        }
    } else {
        let embedded_alg = obj
            .get("issuer_key")
            .and_then(Value::as_str)
            .and_then(|pem| crypto::PublicKey::parse_spki_pem(pem).ok())
            .map(|k| k.algorithm());
        if require_pqc && !embedded_alg.is_some_and(SigningAlgorithm::is_pqc) {
            return store::fail(
                7,
                "legacy Ed25519 signature rejected by PQC policy; rotate key with 'kineti key rotate --apply'",
            );
        }
        (
            false,
            embedded_alg.map(|a| a.as_str().to_owned()).or_else(|| {
                obj.get("signature_algorithm")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            }),
        )
    };

    let checks_obj = obj
        .get("checks")
        .and_then(Value::as_object)
        .ok_or_else(|| Error(3, "baseline document missing 'checks' object".into()))?;
    let mut checks = BTreeMap::new();
    for (label, entry) in checks_obj {
        if label.is_empty() || label.contains('\0') {
            return store::fail(3, "baseline check label must be nonempty without NUL bytes");
        }
        let executed = entry
            .get("executed")
            .and_then(Value::as_u64)
            .filter(|n| *n <= MAX_SAFE_INT)
            .ok_or_else(|| {
                Error(
                    3,
                    format!("baseline check '{label}' missing valid integer 'executed' count"),
                )
            })?;
        checks.insert(label.clone(), executed);
    }

    let commit_sha = obj
        .get("commit_sha")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let policy_sha256 = obj
        .get("policy_sha256")
        .and_then(Value::as_str)
        .map(str::to_owned);

    Ok(LoadedBaseline {
        source: "file".to_owned(),
        commit_sha,
        policy_sha256,
        baseline_sha256: Some(baseline_sha256),
        signature_verified,
        signature_algorithm,
        checks,
    })
}

fn resolve_project_output_path(root: &Path, path: &Path) -> Result<PathBuf> {
    let raw = path.as_os_str();
    if raw.is_empty() || raw.as_bytes().contains(&0) {
        return store::fail(2, "baseline output path must be nonempty without NUL bytes");
    }
    let canon_root = root.canonicalize()?;
    let rel: PathBuf = if path.is_absolute() {
        if path.components().any(|c| matches!(c, Component::ParentDir)) {
            return store::fail(
                2,
                "baseline output path must not traverse parent directories",
            );
        }
        if let Ok(stripped) = path.strip_prefix(&canon_root) {
            stripped.to_path_buf()
        } else if let Ok(stripped) = path.strip_prefix(root) {
            stripped.to_path_buf()
        } else {
            return store::fail(
                2,
                "baseline output path must remain inside the project root",
            );
        }
    } else {
        if path.components().any(|c| matches!(c, Component::ParentDir)) {
            return store::fail(
                2,
                "relative baseline output path must not traverse parent directories",
            );
        }
        path.to_path_buf()
    };
    if rel.as_os_str().is_empty() {
        return store::fail(
            2,
            "baseline output path must name a file inside the project root",
        );
    }
    let mut cur = canon_root.clone();
    for comp in rel.components() {
        match comp {
            Component::CurDir => continue,
            Component::Normal(seg) => {
                cur.push(seg);
                if let Ok(meta) = fs::symlink_metadata(&cur) {
                    if meta.file_type().is_symlink() {
                        return store::fail(3, "symbolic-link baseline output destination refused");
                    }
                }
            }
            _ => return store::fail(2, "invalid baseline output path component"),
        }
    }
    store::safe_destination(&cur)?;
    Ok(cur)
}

fn git_head_sha(root: &Path) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "--verify", "HEAD^{commit}"])
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let valid = (sha.len() == 40 || sha.len() == 64)
        && sha
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    valid.then_some(sha)
}

/// Export a signed `kineti-test-baseline-v1` JSON file from fresh, count-aware passing receipts.
///
/// Fails closed (`exit 1`) if any requested check lacks a fresh receipt or did not observe test counts
/// (for example, `--parser exit-code`).
pub fn export_from_receipts(
    root: &Path,
    labels: Vec<String>,
    out_path: &Path,
    git_ref: Option<&str>,
    max_age: u64,
) -> Result<Value> {
    if max_age == 0 || max_age > 5_256_000 {
        return store::fail(2, "max evidence age must be 1..=5256000 minutes");
    }
    let resolved_out = resolve_project_output_path(root, out_path)?;
    store::state(root)?;

    let gate_path = root.join(".kineti/gate.json");
    let (gate_policy, policy_sha256) = if fs::symlink_metadata(&gate_path).is_ok() {
        let bytes = store::read_bytes_nofollow(&gate_path)?;
        let sha = digest(&bytes);
        let val: Value = serde_json::from_slice(&bytes)?;
        (Some(val), Some(sha))
    } else {
        (None, None)
    };

    let target_labels = if !labels.is_empty() {
        labels
    } else if let Some(ref policy) = gate_policy {
        policy
            .get("required_checks")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                Error(
                    1,
                    "required_checks missing in .kineti/gate.json; pass --label explicitly".into(),
                )
            })?
            .iter()
            .map(|v| {
                v.as_str()
                    .filter(|s| !s.is_empty() && !s.contains('\0'))
                    .map(String::from)
                    .ok_or_else(|| Error(1, "invalid required_checks label".into()))
            })
            .collect::<Result<Vec<_>>>()?
    } else {
        return store::fail(
            1,
            "provide --label <name> or configure required_checks in .kineti/gate.json",
        );
    };

    if target_labels.is_empty() {
        return store::fail(
            1,
            "at least one check label is required to export a baseline",
        );
    }

    let require_pqc = gate_policy
        .as_ref()
        .map(crypto::policy_require_pqc_signatures)
        .transpose()?
        .unwrap_or(false);

    let mut checks_map = serde_json::Map::new();
    for label in &target_labels {
        if label.is_empty() || label.contains('\0') {
            return store::fail(2, "label must be nonempty without NUL bytes");
        }
        let checked = receipt::check_kind_with_pqc(root, label, max_age, None, false, require_pqc)
            .map_err(|e| {
                if require_pqc && e.0 == 7 && e.1.contains("PQC policy") {
                    Error(7, format!("baseline export check '{label}': {}", e.1))
                } else {
                    Error(
                        1,
                        format!(
                            "baseline export check '{label}' failed: {} (code {})",
                            e.1, e.0
                        ),
                    )
                }
            })?;
        let r = &checked["receipt"];
        let Some(executed) = receipt::receipt_executed_count(r) else {
            return store::fail(
                1,
                format!(
                    "check '{label}' did not observe test counts (count_observed=false); baseline requires a count-aware parser (cargo, bun, junit, maven, pytest, jest, vitest, or go-test)"
                ),
            );
        };
        let ver = &r["verification"];
        let manifest = &r["manifest"];
        let mut entry = json!({
            "executed": executed,
            "passed": ver["passed"],
            "failed": ver["failed"],
            "skipped": ver["skipped"],
            "parser": manifest["parser_mode"],
            "command": manifest["command"],
            "run_id": r["run_id"],
        });
        if let Some(jreports) = manifest.get("junit_reports") {
            entry["junit_reports"] = jreports.clone();
        }
        checks_map.insert(label.clone(), entry);
    }

    let mut doc = json!({
        "schema": SCHEMA,
        "encoding": "kineti-canonical-v2",
        "at": store::now(),
        "commit_sha": git_head_sha(root),
        "ref": git_ref,
        "policy_sha256": policy_sha256,
        "execution_profile": receipt::detect_execution_profile(),
        "checks": Value::Object(checks_map),
    });
    let _ = receipt::sign_object_with_policy(root, &mut doc, require_pqc)?;
    let pretty = format!("{}\n", serde_json::to_string_pretty(&doc)?);
    store::atomic(&resolved_out, pretty.as_bytes())?;
    Ok(doc)
}

/// Compare observed head executed test counts against a loaded baseline.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_counts(
    required_labels: &[String],
    observed: &BTreeMap<String, Option<u64>>,
    baseline: &LoadedBaseline,
    max_drop: u64,
    require_baseline: bool,
    allow_test_reduction: bool,
    diff_base_sha: Option<&str>,
) -> BaselineEval {
    let active = require_baseline || baseline.source != "none" || !baseline.checks.is_empty();
    if !active || required_labels.is_empty() {
        return BaselineEval {
            summary: json!({
                "source": baseline.source,
                "required": require_baseline,
                "baseline_commit_sha": baseline.commit_sha,
                "baseline_sha256": baseline.baseline_sha256,
                "baseline_signature_verified": baseline.signature_verified,
                "baseline_signature_algorithm": baseline.signature_algorithm,
                "max_test_count_drop": max_drop,
                "test_reduction_allowed": allow_test_reduction,
                "checks": [],
            }),
            findings: vec![],
        };
    }

    let mut check_rows = Vec::new();
    let mut findings = Vec::new();
    for label in required_labels {
        let base_opt = baseline.checks.get(label).copied();
        let head_opt = observed.get(label).copied().flatten();
        match (base_opt, head_opt) {
            (None, _) => {
                if require_baseline {
                    let detail = format!(
                        "check '{label}': base-branch policy requires a main test-count baseline, but no baseline count was provided (pass --baseline, --base-executed, or --compare-base)"
                    );
                    findings.push(BaselineFinding {
                        label: label.clone(),
                        rule: "missing_test_baseline".to_owned(),
                        detail: detail.clone(),
                    });
                    check_rows.push(json!({
                        "label": label,
                        "base_executed": Value::Null,
                        "head_executed": head_opt,
                        "delta": Value::Null,
                        "drop": Value::Null,
                        "status": "missing_baseline",
                    }));
                } else {
                    check_rows.push(json!({
                        "label": label,
                        "base_executed": Value::Null,
                        "head_executed": head_opt,
                        "delta": Value::Null,
                        "drop": Value::Null,
                        "status": "no_baseline",
                    }));
                }
            }
            (Some(base_executed), None) => {
                let detail = format!(
                    "check '{label}': baseline expects {base_executed} executed test(s), but head check did not observe test counts (use a count-aware parser such as junit, maven, cargo, bun, pytest, jest, vitest, or go-test)"
                );
                findings.push(BaselineFinding {
                    label: label.clone(),
                    rule: "unobserved_test_count".to_owned(),
                    detail,
                });
                check_rows.push(json!({
                    "label": label,
                    "base_executed": base_executed,
                    "head_executed": Value::Null,
                    "delta": Value::Null,
                    "drop": Value::Null,
                    "status": "unobserved_count",
                }));
            }
            (Some(base_executed), Some(head_executed)) => {
                let delta = (head_executed as i64) - (base_executed as i64);
                let drop = base_executed.saturating_sub(head_executed);
                let status = if drop > max_drop {
                    if allow_test_reduction {
                        "allowed_drop"
                    } else {
                        let rebase_hint = match (baseline.commit_sha.as_deref(), diff_base_sha) {
                            (Some(bsha), Some(dsha)) if bsha != dsha => {
                                let short = bsha.get(..12).unwrap_or(bsha);
                                format!("; baseline commit {short} differs from branch merge-base — rebase onto main if main added tests")
                            }
                            _ => String::new(),
                        };
                        let detail = format!(
                            "check '{label}': executed test count dropped from {base_executed} (main) to {head_executed} ({delta}, max allowed drop {max_drop}){rebase_hint}"
                        );
                        findings.push(BaselineFinding {
                            label: label.clone(),
                            rule: "executed_test_count_drop".to_owned(),
                            detail,
                        });
                        "blocked"
                    }
                } else {
                    "passed"
                };
                check_rows.push(json!({
                    "label": label,
                    "base_executed": base_executed,
                    "head_executed": head_executed,
                    "delta": delta,
                    "drop": drop,
                    "status": status,
                }));
            }
        }
    }

    BaselineEval {
        summary: json!({
            "source": baseline.source,
            "required": require_baseline,
            "baseline_commit_sha": baseline.commit_sha,
            "baseline_sha256": baseline.baseline_sha256,
            "baseline_signature_verified": baseline.signature_verified,
            "baseline_signature_algorithm": baseline.signature_algorithm,
            "max_test_count_drop": max_drop,
            "test_reduction_allowed": allow_test_reduction,
            "checks": check_rows,
        }),
        findings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../../.kineti/native-gate-tests")
                .join(store::nonce().unwrap());
            fs::create_dir_all(p.join(".kineti")).unwrap();
            store::write(
                &p.join(".kineti/state.json"),
                &json!({"version":1,"root_goal":"Baseline test","stage":1,"gates":{"spec":"pending","security":"pending"}}),
            )
            .unwrap();
            fs::write(p.join("test.txt"), "test input\n").unwrap();
            Self(p.canonicalize().unwrap())
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn parses_inline_base_executed_args_strictly() {
        assert_eq!(parse_inline_arg("unit=42").unwrap(), ("unit".into(), 42));
        assert_eq!(parse_inline_arg("it = 0").unwrap(), ("it".into(), 0));
        assert_eq!(parse_inline_arg("unit").unwrap_err().0, 2);
        assert_eq!(parse_inline_arg("=5").unwrap_err().0, 2);
        assert_eq!(parse_inline_arg("unit=-1").unwrap_err().0, 2);
        assert_eq!(parse_inline_arg("unit=abc").unwrap_err().0, 2);
    }

    #[test]
    fn exports_signs_loads_and_verifies_baseline_from_receipts() {
        let fx = Fixture::new();
        receipt::run(
            &fx.0,
            receipt::Run {
                label: "unit".into(),
                argv: vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    "printf '[INFO] Tests run: 14, Failures: 0, Errors: 0, Skipped: 0\\n'".into(),
                ],
                tests: vec!["test.txt".into()],
                timeout: 5,
                kind: "test".into(),
                parser: "maven".into(),
                ..Default::default()
            },
        )
        .unwrap();

        let out_rel = Path::new(".kineti/test-baseline.json");
        let doc = export_from_receipts(&fx.0, vec!["unit".into()], out_rel, Some("main"), 60)
            .expect("export should succeed");
        assert_eq!(doc["schema"], SCHEMA);
        assert_eq!(doc["signature_algorithm"], "ml-dsa-87");
        assert_eq!(doc["checks"]["unit"]["executed"], 14);
        let pub_pem = fs::read_to_string(fx.0.join(".kineti/evidence-issuer.pem")).unwrap();
        assert!(verify_signature(&doc, &pub_pem));
        assert!(verify_signature_with_policy(&doc, &pub_pem, true));

        let loaded = load_file_with_policy(&fx.0.join(out_rel), Some(&pub_pem), true).unwrap();
        assert_eq!(loaded.checks.get("unit"), Some(&14));
        assert!(loaded.signature_verified);
        assert_eq!(loaded.signature_algorithm.as_deref(), Some("ml-dsa-87"));

        // Tampering with the baseline file breaks trusted-key verification (exit 7).
        let mut tampered = doc.clone();
        tampered["checks"]["unit"]["executed"] = json!(1);
        fs::write(fx.0.join(out_rel), tampered.to_string()).unwrap();
        let err = load_file(&fx.0.join(out_rel), Some(&pub_pem)).unwrap_err();
        assert_eq!(err.0, 7);
    }

    #[test]
    fn export_fails_closed_for_exit_code_receipt() {
        let fx = Fixture::new();
        receipt::run(
            &fx.0,
            receipt::Run {
                label: "py".into(),
                argv: vec!["/bin/sh".into(), "-c".into(), "true".into()],
                tests: vec!["test.txt".into()],
                timeout: 5,
                kind: "test".into(),
                parser: "exit-code".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let err = export_from_receipts(
            &fx.0,
            vec!["py".into()],
            Path::new(".kineti/base.json"),
            None,
            60,
        )
        .unwrap_err();
        assert_eq!(err.0, 1);
    }

    #[test]
    fn evaluate_counts_blocks_drops_allows_override_and_requires_baseline_when_configured() {
        let mut base_checks = BTreeMap::new();
        base_checks.insert("unit".to_owned(), 100);
        let base = LoadedBaseline {
            source: "file".to_owned(),
            commit_sha: Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned()),
            policy_sha256: None,
            baseline_sha256: Some("bb".repeat(32)),
            signature_verified: false,
            signature_algorithm: None,
            checks: base_checks,
        };
        let mut head = BTreeMap::new();
        head.insert("unit".to_owned(), Some(97));

        let blocked = evaluate_counts(
            &["unit".into()],
            &head,
            &base,
            0,
            true,
            false,
            Some("cccccccccccccccccccccccccccccccccccccccc"),
        );
        assert_eq!(blocked.findings.len(), 1);
        assert_eq!(blocked.findings[0].rule, "executed_test_count_drop");
        assert!(blocked.findings[0].detail.contains("rebase onto main"));
        assert_eq!(blocked.summary["checks"][0]["delta"], -3);
        assert_eq!(blocked.summary["checks"][0]["status"], "blocked");

        let allowed = evaluate_counts(&["unit".into()], &head, &base, 0, true, true, None);
        assert!(allowed.findings.is_empty());
        assert_eq!(allowed.summary["checks"][0]["status"], "allowed_drop");

        let missing = evaluate_counts(
            &["unit".into()],
            &head,
            &LoadedBaseline::default(),
            0,
            true,
            false,
            None,
        );
        assert_eq!(missing.findings.len(), 1);
        assert_eq!(missing.findings[0].rule, "missing_test_baseline");
    }
}
