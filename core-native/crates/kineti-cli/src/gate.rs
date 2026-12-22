//! Participating CI checks and declared command trust.
use crate::{
    baseline,
    compat::digest,
    crypto, receipt, spend,
    store::{self, Error, Result},
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
};

/// Optional baseline comparison and signature policy parameters for `kineti ci`.
#[derive(Debug, Default, Clone)]
pub struct CiBaselineOpts {
    /// Optional path to a `kineti-test-baseline-v1` JSON file from `main`.
    pub baseline_path: Option<PathBuf>,
    /// Optional inline per-label executed test counts (`--base-executed label=count`).
    pub base_executed: BTreeMap<String, u64>,
    /// Optional SPKI PEM public key (`ML-DSA-87`, `ML-DSA-65`, or legacy `Ed25519`) required to verify `--baseline` signature.
    pub trusted_baseline_key: Option<String>,
    /// Explicitly permit executed test-count drops below baseline.
    pub allow_test_reduction: bool,
    /// Reject legacy Ed25519 receipts, baselines, and trusted keys (`exit 7`).
    pub require_pqc_signatures: bool,
}

/// Check state, reported spending and every required exact-command receipt.
pub fn ci(
    root: &Path,
    required: Vec<String>,
    commands: Option<Value>,
    max_age: u64,
) -> Result<Value> {
    ci_with_baseline(root, required, commands, max_age, CiBaselineOpts::default())
}

/// Check state, reported spending, required exact-command receipts, and optional executed-count baseline.
pub fn ci_with_baseline(
    root: &Path,
    required: Vec<String>,
    commands: Option<Value>,
    max_age: u64,
    baseline_opts: CiBaselineOpts,
) -> Result<Value> {
    if baseline_opts.trusted_baseline_key.is_some() && baseline_opts.baseline_path.is_none() {
        return store::fail(2, "--trusted-baseline-key requires --baseline");
    }
    let state = store::state(root).map_err(|e| Error(1, e.1))?;
    spend::inspect(root, true).map_err(|e| Error(1, e.1))?;
    let config = if root.join(".kineti/gate.json").exists() {
        store::read(&root.join(".kineti/gate.json"))?
    } else {
        json!({})
    };
    let require_pqc =
        baseline_opts.require_pqc_signatures || crypto::policy_require_pqc_signatures(&config)?;
    if require_pqc {
        if let Some(ref pem) = baseline_opts.trusted_baseline_key {
            crypto::require_pqc_spki_pem(pem, "--trusted-baseline-key")?;
        }
    }
    let labels = if required.is_empty() {
        config["required_checks"]
            .as_array()
            .ok_or_else(|| {
                Error(
                    1,
                    "required checks missing; configure them explicitly".into(),
                )
            })?
            .iter()
            .map(|v| {
                v.as_str()
                    .map(String::from)
                    .ok_or_else(|| Error(1, "required check label invalid".into()))
            })
            .collect::<Result<Vec<_>>>()?
    } else {
        required
    };
    if labels.is_empty() {
        return store::fail(
            1,
            "required checks empty; configure at least one required label",
        );
    }
    check_state_gates(&state).map_err(|(_, code, msg)| Error(code, msg))?;
    let mut check_ctx = receipt::CheckContext::load(root, Some(&config), require_pqc)?;
    let mut checks = vec![];
    let mut observed_executed: BTreeMap<String, Option<u64>> = BTreeMap::new();
    for label in &labels {
        let configured = if commands.is_none() {
            configured_from_config(root, &config, label, true)?
        } else {
            None
        };
        let expected = if let Some(map) = &commands {
            map.get(label)
        } else {
            configured.as_ref()
        };
        let expected = expected.ok_or_else(|| {
            Error(
                1,
                format!(
                    "required command mapping missing for label {label}; declare commands in .kineti/gate.json or pass --evidence-commands"
                ),
            )
        })?;
        validate_argv(expected)?;
        let check =
            receipt::check_with_context(&mut check_ctx, label, max_age, Some(expected), false)
                .map_err(|e| {
                    if require_pqc && e.0 == 7 && e.1.contains("PQC policy") {
                        Error(7, format!("required check {label}: {}", e.1))
                    } else {
                        Error(
                            1,
                            format!("required check {label}: {} (evidence code {})", e.1, e.0),
                        )
                    }
                })?;
        if let Some(min) = parse_min_passed_value(&config, label)? {
            let passed = check["receipt"]["verification"]["passed"].as_u64();
            if passed.is_none_or(|n| n < min) {
                return store::fail(
                    1,
                    format!(
                        "required check {label}: passed test count {} is below required min_passed {min}",
                        passed.map_or_else(|| "missing".into(), |n| n.to_string())
                    ),
                );
            }
        }
        let executed = receipt::receipt_executed_count(&check["receipt"]);
        observed_executed.insert(label.clone(), executed);
        checks.push(json!({
            "label": label,
            "status": check["status"],
            "executed": executed,
            "signature_algorithm": check["signature_algorithm"],
        }));
    }

    let require_baseline = config
        .get("require_baseline")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let max_drop = config
        .get("max_test_count_drop")
        .and_then(Value::as_u64)
        .filter(|n| *n <= baseline::MAX_SAFE_INT)
        .unwrap_or(0);
    let explicit_baseline =
        baseline_opts.baseline_path.is_some() || !baseline_opts.base_executed.is_empty();
    let mut loaded_baseline = baseline::LoadedBaseline::default();
    if explicit_baseline || require_baseline {
        if let Some(ref bpath) = baseline_opts.baseline_path {
            let full = if bpath.is_absolute() {
                bpath.clone()
            } else {
                root.join(bpath)
            };
            if !full.exists() {
                return store::fail(1, format!("baseline file not found: {}", bpath.display()));
            }
            loaded_baseline = baseline::load_file_with_policy(
                &full,
                baseline_opts.trusted_baseline_key.as_deref(),
                require_pqc,
            )?;
        }
        if !baseline_opts.base_executed.is_empty() {
            for (k, v) in &baseline_opts.base_executed {
                loaded_baseline.checks.insert(k.clone(), *v);
            }
            if loaded_baseline.source == "none" {
                loaded_baseline.source = "inline".to_owned();
            }
        }
        let eval = baseline::evaluate_counts(
            &labels,
            &observed_executed,
            &loaded_baseline,
            max_drop,
            require_baseline,
            baseline_opts.allow_test_reduction,
            None,
        );
        if let Some(first) = eval.findings.first() {
            return store::fail(1, first.detail.clone());
        }
        return Ok(json!({
            "checks_passed": true,
            "checks": checks,
            "baseline_comparison": eval.summary,
            "participating_ci_only": true,
            "provider_billing": "unknown"
        }));
    }

    Ok(
        json!({"checks_passed":true,"checks":checks,"participating_ci_only":true,"provider_billing":"unknown"}),
    )
}
/// Validate stage/spec/security gates on a loaded `.kineti/state.json`.
pub(crate) fn check_state_gates(
    state: &Value,
) -> std::result::Result<(), (&'static str, i32, String)> {
    let stage = state["stage"]
        .as_u64()
        .or_else(|| state["current_stage"].as_u64())
        .ok_or((
            "ci:stage",
            1,
            "project stage missing; preview init for missing fields".into(),
        ))?;
    if stage >= 7 && state["gates"]["spec"] == "fail" {
        return Err(("ci:spec", 1, "spec approval failed".into()));
    }
    if state["gates"]["security"] == "fail" || stage >= 11 && state["gates"]["security"] != "pass" {
        return Err((
            "ci:security",
            1,
            "security gate must pass before ship".into(),
        ));
    }
    Ok(())
}
pub(crate) fn configured_from_config(
    root: &Path,
    config: &Value,
    label: &str,
    test_default: bool,
) -> Result<Option<Value>> {
    if let Some(map) = config.get("commands") {
        let map = map
            .as_object()
            .ok_or_else(|| Error(2, "command mapping must be an object".into()))?;
        if !map.is_empty() {
            let value = map
                .get(label)
                .ok_or_else(|| Error(1, "required command mapping missing".into()))?;
            validate_argv(value)?;
            return Ok(Some(value.clone()));
        }
    }
    legacy_command(root, label, test_default)
}
fn validate_argv(value: &Value) -> Result<()> {
    store::validate_argv_value(value, 2, "required command must be a nonempty argv array")
}
/// Resolve an exact declared command strictly from `.kineti/gate.json` without legacy fallback.
pub fn configured_strict(root: &Path, label: &str) -> Result<Value> {
    let gate = root.join(".kineti/gate.json");
    if !gate.exists() {
        return store::fail(
            3,
            format!("required command mapping missing in .kineti/gate.json for label {label}"),
        );
    }
    let config = store::read(&gate)?;
    let value = config
        .get("commands")
        .and_then(Value::as_object)
        .and_then(|map| map.get(label))
        .ok_or_else(|| {
            Error(
                3,
                format!("required command mapping missing in .kineti/gate.json for label {label}"),
            )
        })?;
    validate_argv(value)?;
    Ok(value.clone())
}
/// Read an optional minimum passing test count for `label` from `.kineti/gate.json`.
/// Accepts a positive scalar integer, a per-label object map of positive integers, or null.
pub fn label_min_passed(root: &Path, label: &str) -> Result<Option<u64>> {
    let gate = root.join(".kineti/gate.json");
    if fs::symlink_metadata(&gate).is_err() {
        return Ok(None);
    }
    let config = store::read(&gate)?;
    parse_min_passed_value(&config, label)
}
/// Parse an optional `min_passed` floor for `label` from an already-loaded gate policy object.
pub fn parse_min_passed_value(config: &Value, label: &str) -> Result<Option<u64>> {
    let Some(raw) = config.get("min_passed") else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    let selected = if let Some(map) = raw.as_object() {
        match map.get(label) {
            Some(v) if !v.is_null() => v,
            _ => return Ok(None),
        }
    } else {
        raw
    };
    let min = selected
        .as_u64()
        .filter(|n| *n > 0 && *n <= 9_007_199_254_740_991)
        .ok_or_else(|| {
            Error(
                2,
                format!("min_passed for label {label} must be 1..=9007199254740991"),
            )
        })?;
    Ok(Some(min))
}
/// Resolve current explicit label maps before historical label/default declarations.
/// Operational evidence never inherits the default test command.
pub fn configured(root: &Path, label: &str, test_default: bool) -> Result<Option<Value>> {
    let gate = root.join(".kineti/gate.json");
    if gate.exists() {
        let config = store::read(&gate)?;
        if let Some(map) = config.get("commands") {
            let map = map
                .as_object()
                .ok_or_else(|| Error(2, "command mapping must be an object".into()))?;
            if !map.is_empty() {
                let value = map
                    .get(label)
                    .ok_or_else(|| Error(1, "required command mapping missing".into()))?;
                validate_argv(value)?;
                return Ok(Some(value.clone()));
            }
        }
    }
    legacy_command(root, label, test_default)
}
fn legacy_command(root: &Path, label: &str, test_default: bool) -> Result<Option<Value>> {
    let legacy = root.join("kineti.config.json");
    if !legacy.exists() {
        return Ok(None);
    }
    let config = store::read(&legacy)?;
    let settings = &config["settings"];
    if let Some(map) = settings.get("verify_commands") {
        let map = map
            .as_object()
            .ok_or_else(|| Error(2, "legacy command mapping must be an object".into()))?;
        if let Some(value) = map.get(label) {
            validate_argv(value)?;
            return Ok(Some(value.clone()));
        }
    }
    if test_default {
        if let Some(value) = settings.get("verify_command_argv") {
            validate_argv(value)?;
            return Ok(Some(value.clone()));
        }
        if let Some(value) = settings.get("verify_command") {
            let value = if let Some(text) = value.as_str() {
                json!(shell_words::split(text).map_err(|e| Error(2, e.to_string()))?)
            } else {
                value.clone()
            };
            validate_argv(&value)?;
            return Ok(Some(value));
        }
    }
    Ok(None)
}
fn declared(root: &Path) -> Result<Vec<String>> {
    let value = legacy_command(root, "verify", true)
        .map_err(|e| if e.0 == 2 { Error(9, e.1) } else { e })?
        .ok_or_else(|| {
            Error(
                9,
                "verify declaration missing; configure settings.verify_command".into(),
            )
        })?;
    serde_json::from_value(value)
        .map_err(|_| Error(9, "verify command missing or malformed".into()))
}
/// Trust is scoped to the project and exact declared argv, not universal interception.
pub fn verify(root: &Path, mode: &str) -> Result<Value> {
    store::state(root)?;
    let argv = declared(root)?;
    let hash = digest(serde_json::to_vec(&argv)?);
    let p = root.join(".kineti/verify-trust.json");
    if mode == "trust" {
        if !io::stdin().is_terminal() {
            return store::fail(
                2,
                "verify --trust requires an interactive terminal and exact hash confirmation",
            );
        }
        eprintln!(
            "Declared argv: {}\nType full hash to confirm: {hash}",
            json!(argv)
        );
        io::stderr().flush()?;
        let mut s = String::new();
        io::stdin().read_line(&mut s)?;
        if s.trim() != hash {
            return store::fail(2, "trust confirmation did not match");
        }
        store::write(
            &p,
            &json!({"argv":argv,"sha256":hash,"at":store::now(),"identity_proven":false}),
        )?;
        return Ok(json!({"trusted":true,"identity_proven":false}));
    }
    let trusted = fs::read(&p)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .is_some_and(|v| v["sha256"] == hash && v["argv"] == json!(argv));
    if mode == "status" {
        return Ok(json!({"declared":argv,"trusted":trusted}));
    }
    if !trusted {
        return store::fail(
            9,
            "verify command not trusted; review and run kineti verify --trust",
        );
    }
    spend::inspect(root, true)?;
    let (code, _, truncated) = receipt::execute(root, &argv, 600)?;
    if code != Some(0) || truncated {
        return store::fail(1, "declared verification command failed");
    }
    Ok(json!({"verify":"passed","argv":argv}))
}
