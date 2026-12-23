//! Versioned native receipts. Output parsing never proves honest test execution.
use crate::{
    compat::{canonical, canonical_excluding, digest, verify_legacy},
    crypto::{self, VerifyPolicy},
    store::{self, Error, Lock, Result},
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    path::{Component, Path, PathBuf},
    sync::OnceLock,
};
#[cfg(unix)]
use std::{
    io::Read,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// Declared run inputs, parsed before any writes.
#[derive(Default)]
pub struct Run {
    /// Receipt label.
    pub label: String,
    /// Exact argument vector, never reconstructed from a joined string.
    pub argv: Vec<String>,
    /// Declared test files/directories.
    pub tests: Vec<String>,
    /// Environment names whose presence and values are hashed.
    pub env: Vec<String>,
    /// Additional declared files.
    pub artifacts: Vec<String>,
    /// Optional JUnit XML report files, directories, or globs to parse on disk after execution.
    pub junit_reports: Vec<String>,
    /// Timeout in seconds.
    pub timeout: u64,
    /// test/check/package.
    pub kind: String,
    /// Test output parser mode: auto, cargo, bun, junit, maven, or exit-code.
    pub parser: String,
    /// Allow ignored/skipped tests.
    pub allow_ignored: bool,
    /// Optional minimum passed test count floor.
    pub min_passed: Option<u64>,
    /// Optional base-branch .kineti/gate.json SHA-256 digest bound into the receipt.
    pub base_policy_sha256: Option<String>,
    /// Optional git head commit SHA bound into the receipt.
    pub head_sha: Option<String>,
    /// Optional execution profile override ("ci", "sandbox", or "local").
    pub execution_profile: Option<String>,
    /// Refuse signing with a legacy Ed25519 issuer key (`exit 3`).
    pub require_pqc_signatures: bool,
}

/// Supported `--parser` and `.kineti/gate.json` `"parsers"` values.
pub const SUPPORTED_PARSERS: &[&str] = &[
    "auto",
    "cargo",
    "bun",
    "junit",
    "maven",
    "pytest",
    "jest",
    "vitest",
    "go-test",
    "exit-code",
];

/// Return `true` when `mode` is a supported parser name.
pub fn is_supported_parser(mode: &str) -> bool {
    SUPPORTED_PARSERS.contains(&mode)
}

fn unsigned(v: &Value) -> Result<String> {
    if !v.is_object() {
        return store::fail(7, "receipt object required");
    }
    canonical_excluding(v, Some("signature")).map_err(|e| Error(7, e))
}
/// Sign a canonical-v2 JSON object with the project's active issuer key (`ML-DSA-87` default, `ML-DSA-65`, or legacy `Ed25519`).
#[cfg(test)]
pub(crate) fn sign_object(root: &Path, value: &mut Value) -> Result<String> {
    crypto::sign_canonical_v2(root, value)
}
/// Sign a canonical-v2 JSON object, optionally refusing legacy non-PQC issuer keys (`exit 3`).
pub(crate) fn sign_object_with_policy(
    root: &Path,
    value: &mut Value,
    require_pqc: bool,
) -> Result<String> {
    crypto::sign_canonical_v2_with_policy(root, value, require_pqc)
}
/// Verify a canonical-v2 signature (`ML-DSA-87`, `ML-DSA-65`, or legacy `Ed25519`) against a trusted SPKI public key.
pub fn verify_object_signature(value: &Value, trusted: &str) -> bool {
    crypto::verify_canonical_v2(value, trusted, VerifyPolicy::default())
}
/// Verify a canonical-v2 signature with explicit post-quantum enforcement policy.
pub fn verify_object_signature_with_policy(
    value: &Value,
    trusted: &str,
    require_pqc: bool,
) -> bool {
    crypto::verify_canonical_v2(value, trusted, VerifyPolicy { require_pqc })
}
/// Verify signature without treating parsed output as independent observation.
pub fn signature(v: &Value, trusted: &str) -> bool {
    signature_with_policy(v, trusted, false)
}
/// Verify signature with explicit post-quantum policy (`require_pqc` rejects legacy Ed25519).
pub fn signature_with_policy(v: &Value, trusted: &str, require_pqc: bool) -> bool {
    if v.get("encoding").is_none() {
        return !require_pqc && verify_legacy(v, trusted);
    }
    if v["receipt_version"] != 3 || v["encoding"] != "kineti-canonical-v2" {
        return false;
    }
    verify_object_signature_with_policy(v, trusted, require_pqc)
}
fn resolve(root: &Path, command: &str) -> Result<PathBuf> {
    if crate::platform::is_path_like_command(command) {
        let candidate = if Path::new(command).is_absolute() {
            PathBuf::from(command)
        } else {
            root.join(command)
        };
        return Ok(candidate.canonicalize()?);
    }
    if let Some(p) = crate::platform::resolve_in_path(command) {
        return Ok(p);
    }
    store::fail(2, format!("executable missing: {command}"))
}
fn gate_sha256() -> Result<&'static str> {
    static GATE_SHA: OnceLock<String> = OnceLock::new();
    if let Some(s) = GATE_SHA.get() {
        return Ok(s.as_str());
    }
    let exe = std::env::current_exe()?.canonicalize()?;
    let h = store::hash_file_nofollow(&exe)?;
    let _ = GATE_SHA.set(h);
    Ok(GATE_SHA.get().expect("gate sha initialized").as_str())
}
fn runtime(root: &Path, argv: &[String]) -> Result<Value> {
    let p = resolve(root, &argv[0])?;
    Ok(json!({
        "kineti_version": env!("CARGO_PKG_VERSION"),
        "gate_sha256": gate_sha256()?,
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "executable": p,
        "executable_sha256": store::hash_file_nofollow(&p)?,
    }))
}
fn env_digest(name: &str) -> Result<String> {
    let value = std::env::var(name).ok();
    Ok(digest(
        canonical(&json!({"set":value.is_some(),"value":value})).map_err(|e| Error(2, e))?,
    ))
}
fn files_with_cache(
    root: &Path,
    root_canon: &Path,
    declared: &[String],
    cache: Option<&BTreeMap<String, String>>,
) -> Result<Value> {
    let mut out = vec![];
    let mut buf = vec![0u8; 65536];
    fn walk(
        root: &Path,
        root_canon: &Path,
        p: &Path,
        cache: Option<&BTreeMap<String, String>>,
        buf: &mut [u8],
        out: &mut Vec<Value>,
    ) -> Result<()> {
        if fs::symlink_metadata(p)?.file_type().is_symlink() {
            return store::fail(2, "declare a resolved project file instead of a symlink");
        }
        if p.is_dir() {
            let mut es = fs::read_dir(p)?.collect::<std::io::Result<Vec<_>>>()?;
            es.sort_by_key(fs::DirEntry::file_name);
            for e in es {
                let name = e.file_name();
                if name == ".git" || name == ".kineti" {
                    continue;
                }
                walk(root, root_canon, &e.path(), cache, buf, out)?;
            }
        } else {
            if !p.is_file() {
                return store::fail(2, "declared input must be a regular file or directory");
            }
            let resolved = p.canonicalize()?;
            if !resolved.starts_with(root_canon) {
                return store::fail(2, "declared file escapes project");
            }
            let rel_path = p.strip_prefix(root).map_err(|e| Error(2, e.to_string()))?;
            let sha = rel_path
                .to_str()
                .map(|s| s.strip_prefix("./").unwrap_or(s))
                .and_then(|s| cache.and_then(|c| c.get(s)))
                .cloned()
                .map_or_else(|| store::hash_file_nofollow_with_buf(&resolved, buf), Ok)?;
            out.push(json!({
                "path": rel_path,
                "sha256": sha,
            }));
        }
        Ok(())
    }
    for rel in declared {
        store::input_with_canon(root, root_canon, rel)?;
        walk(root, root_canon, &root.join(rel), cache, &mut buf, &mut out)?;
    }
    out.sort_by_key(|v| v["path"].as_str().unwrap_or("").to_owned());
    out.dedup_by(|a, b| a["path"] == b["path"]);
    Ok(json!(out))
}

const MAX_SAFE_INT: u64 = 9_007_199_254_740_991;

fn checked_add_counts(sum: &mut (u64, u64, u64), delta: (u64, u64, u64)) -> Option<()> {
    sum.0 = sum.0.checked_add(delta.0)?;
    sum.1 = sum.1.checked_add(delta.1)?;
    sum.2 = sum.2.checked_add(delta.2)?;
    (sum.0 <= MAX_SAFE_INT && sum.1 <= MAX_SAFE_INT && sum.2 <= MAX_SAFE_INT).then_some(())
}

fn tok_count_re() -> &'static regex_lite::Regex {
    static RE: std::sync::OnceLock<regex_lite::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| regex_lite::Regex::new(r"^(\d+)\s+([a-z]+)$").unwrap())
}

fn summary_cargo(output: &str) -> Option<(u64, u64, u64)> {
    static RUST: std::sync::OnceLock<regex_lite::Regex> = std::sync::OnceLock::new();
    let rust = RUST.get_or_init(|| {
        regex_lite::Regex::new(
            r"test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored",
        )
        .unwrap()
    });
    let mut matched = false;
    let mut sum = (0u64, 0u64, 0u64);
    for c in rust.captures_iter(output) {
        matched = true;
        checked_add_counts(
            &mut sum,
            (
                c[1].parse::<u64>().ok()?,
                c[2].parse::<u64>().ok()?,
                c[3].parse::<u64>().ok()?,
            ),
        )?;
    }
    matched.then_some(sum)
}
fn summary_bun(output: &str) -> Option<(u64, u64, u64)> {
    static PASS: std::sync::OnceLock<regex_lite::Regex> = std::sync::OnceLock::new();
    static FAIL: std::sync::OnceLock<regex_lite::Regex> = std::sync::OnceLock::new();
    static SKIP: std::sync::OnceLock<regex_lite::Regex> = std::sync::OnceLock::new();
    let pass = PASS.get_or_init(|| regex_lite::Regex::new(r"(?m)^\s*(\d+) pass\s*$").unwrap());
    let fail = FAIL.get_or_init(|| regex_lite::Regex::new(r"(?m)^\s*(\d+) fail\s*$").unwrap());
    let skip = SKIP.get_or_init(|| regex_lite::Regex::new(r"(?m)^\s*(\d+) skip\s*$").unwrap());
    let mut pass_matches = 0usize;
    let mut fail_matches = 0usize;
    let mut sum = (0u64, 0u64, 0u64);
    for c in pass.captures_iter(output) {
        pass_matches += 1;
        checked_add_counts(&mut sum, (c[1].parse::<u64>().ok()?, 0, 0))?;
    }
    for c in fail.captures_iter(output) {
        fail_matches += 1;
        checked_add_counts(&mut sum, (0, c[1].parse::<u64>().ok()?, 0))?;
    }
    for c in skip.captures_iter(output) {
        checked_add_counts(&mut sum, (0, 0, c[1].parse::<u64>().ok()?))?;
    }
    (pass_matches > 0 || fail_matches > 0).then_some(sum)
}
fn xml_attr_u64(attrs: &str, name: &str) -> Option<u64> {
    let bytes = attrs.as_bytes();
    let target = name.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let is_match = bytes[start..i].eq_ignore_ascii_case(target);
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let Some(&quote @ (b'"' | b'\'')) = bytes.get(i) else {
            continue;
        };
        i += 1;
        let val_start = i;
        while i < bytes.len() && bytes[i] != quote {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        let val = &bytes[val_start..i];
        i += 1;
        if is_match && !val.is_empty() && val.iter().all(u8::is_ascii_digit) {
            return std::str::from_utf8(val).ok()?.parse::<u64>().ok();
        }
    }
    None
}
fn parse_junit_attrs(attrs: &str) -> Option<(u64, u64, u64)> {
    let tests = xml_attr_u64(attrs, "tests")?;
    let failures = xml_attr_u64(attrs, "failures").unwrap_or(0);
    let errors = xml_attr_u64(attrs, "errors").unwrap_or(0);
    let skipped = xml_attr_u64(attrs, "skipped")
        .unwrap_or(0)
        .checked_add(xml_attr_u64(attrs, "disabled").unwrap_or(0))?;
    let failed = failures.checked_add(errors)?;
    let non_passed = failed.checked_add(skipped)?;
    let passed = tests.checked_sub(non_passed)?;
    Some((passed, failed, skipped))
}
fn summary_junit(output: &str) -> Option<(u64, u64, u64)> {
    static SUITE_RE: std::sync::OnceLock<regex_lite::Regex> = std::sync::OnceLock::new();
    static SUITES_RE: std::sync::OnceLock<regex_lite::Regex> = std::sync::OnceLock::new();
    let suite_re =
        SUITE_RE.get_or_init(|| regex_lite::Regex::new(r"(?is)<testsuite\b([^>]*)>").unwrap());
    let suites_re =
        SUITES_RE.get_or_init(|| regex_lite::Regex::new(r"(?is)<testsuites\b([^>]*)>").unwrap());
    for re in [suite_re, suites_re] {
        let mut matched = false;
        let mut sum = (0u64, 0u64, 0u64);
        for c in re.captures_iter(output) {
            if xml_attr_u64(&c[1], "tests").is_some() {
                checked_add_counts(&mut sum, parse_junit_attrs(&c[1])?)?;
                matched = true;
            }
        }
        if matched {
            return Some(sum);
        }
    }
    None
}
fn summary_maven(output: &str) -> Option<(u64, u64, u64)> {
    // Match Maven Surefire/Failsafe module summary lines (without per-class `, Time elapsed:` suffix)
    // so multi-module reactors sum accurately without double-counting per-class lines.
    static RE: std::sync::OnceLock<regex_lite::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        regex_lite::Regex::new(
            r"(?m)^(?:\[(?:INFO|ERROR|WARNING)\]\s+)?Tests run:\s*(\d+),\s*Failures:\s*(\d+),\s*Errors:\s*(\d+),\s*Skipped:\s*(\d+)\s*$",
        )
        .unwrap()
    });
    let mut matched = false;
    let mut sum = (0u64, 0u64, 0u64);
    for c in re.captures_iter(output) {
        let total = c[1].parse::<u64>().ok()?;
        let failures = c[2].parse::<u64>().ok()?;
        let errors = c[3].parse::<u64>().ok()?;
        let skipped = c[4].parse::<u64>().ok()?;
        let failed = failures.checked_add(errors)?;
        let non_passed = failed.checked_add(skipped)?;
        let passed = total.checked_sub(non_passed)?;
        checked_add_counts(&mut sum, (passed, failed, skipped))?;
        matched = true;
    }
    matched.then_some(sum)
}
fn strip_ansi(output: &str) -> std::borrow::Cow<'_, str> {
    if !output.contains('\x1b') {
        return std::borrow::Cow::Borrowed(output);
    }
    static ANSI: std::sync::OnceLock<regex_lite::Regex> = std::sync::OnceLock::new();
    let ansi = ANSI.get_or_init(|| {
        regex_lite::Regex::new(r"\x1b(?:\[[0-9;?]*[ -/]*[@-~]|\([A-Z0-9])").unwrap()
    });
    ansi.replace_all(output, "")
}
fn summary_pytest(output: &str) -> Option<(u64, u64, u64)> {
    let clean = strip_ansi(output);
    static LINE_RE: std::sync::OnceLock<regex_lite::Regex> = std::sync::OnceLock::new();
    let line_re = LINE_RE.get_or_init(|| {
        regex_lite::Regex::new(
            r"(?m)^\s*(?:=+\s+)?([^=\r\n]+?)\s+in\s+\d+(?:\.\d+)?s(?:\s+\(\d+:\d+:\d+\))?(?:\s+=+)?\s*$",
        )
        .unwrap()
    });
    let tok_re = tok_count_re();
    let mut matched = false;
    let mut sum = (0u64, 0u64, 0u64);
    for c in line_re.captures_iter(clean.as_ref()) {
        let mut line = (0u64, 0u64, 0u64);
        let mut has_outcome = false;
        let mut valid_line = true;
        for part in c[1].trim().split(',') {
            let tok = part.trim();
            if tok == "no tests ran" {
                has_outcome = true;
                continue;
            }
            let Some(tc) = tok_re.captures(tok) else {
                valid_line = false;
                break;
            };
            let n = tc[1].parse::<u64>().ok()?;
            match &tc[2] {
                "passed" => {
                    has_outcome = true;
                    line.0 = line.0.checked_add(n)?;
                }
                "failed" | "error" | "errors" => {
                    has_outcome = true;
                    line.1 = line.1.checked_add(n)?;
                }
                "skipped" | "xfailed" => {
                    has_outcome = true;
                    line.2 = line.2.checked_add(n)?;
                }
                "xpassed" => {
                    has_outcome = true;
                }
                "deselected" | "warning" | "warnings" | "rerun" | "reruns" => {}
                _ => {
                    valid_line = false;
                    break;
                }
            }
        }
        if !valid_line || !has_outcome {
            continue;
        }
        checked_add_counts(&mut sum, line)?;
        matched = true;
    }
    matched.then_some(sum)
}
fn extract_jest_vitest_json_counts(v: &Value) -> Option<(u64, u64, u64)> {
    let obj = v.as_object()?;
    let total = obj.get("numTotalTests")?.as_u64()?;
    let passed = obj.get("numPassedTests")?.as_u64()?;
    let failed = obj.get("numFailedTests")?.as_u64()?;
    let pending = obj
        .get("numPendingTests")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let todo = obj.get("numTodoTests").and_then(Value::as_u64).unwrap_or(0);
    let skipped = pending.checked_add(todo)?;
    let accounted = passed.checked_add(failed)?.checked_add(skipped)?;
    if accounted > total || total > MAX_SAFE_INT {
        return None;
    }
    Some((passed, failed, skipped))
}
fn summary_jest_or_vitest_json(output: &str) -> Option<(u64, u64, u64)> {
    let clean = strip_ansi(output);
    let trimmed = clean.trim();
    if trimmed.starts_with('{') {
        if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
            if let Some(counts) = extract_jest_vitest_json_counts(&v) {
                return Some(counts);
            }
        }
    }
    let text = clean.as_ref();
    let mut matched = false;
    let mut sum = (0u64, 0u64, 0u64);
    let mut cursor = 0usize;
    while cursor < text.len() {
        let rest = &text[cursor..];
        let line_end = rest.find('\n').map_or(rest.len(), |i| i + 1);
        let line = &rest[..line_end];
        let leading_ws = line.len() - line.trim_start().len();
        if line[leading_ws..].starts_with('{') {
            let start = cursor + leading_ws;
            let mut de = serde_json::Deserializer::from_str(&text[start..]).into_iter::<Value>();
            if let Some(Ok(v)) = de.next() {
                let consumed = de.byte_offset();
                if let Some(delta) = extract_jest_vitest_json_counts(&v) {
                    checked_add_counts(&mut sum, delta)?;
                    matched = true;
                    cursor = start + consumed.max(1);
                    continue;
                }
            }
        }
        cursor += line_end;
    }
    matched.then_some(sum)
}
fn parse_jest_or_vitest_tokens(
    parts: &[&str],
    total: u64,
    allow_pending: bool,
) -> Option<Option<(u64, u64, u64)>> {
    let tok_re = tok_count_re();
    let mut line = (0u64, 0u64, 0u64);
    for part in parts {
        let Some(tc) = tok_re.captures(part) else {
            return Some(None);
        };
        let n = tc[1].parse::<u64>().ok()?;
        match &tc[2] {
            "passed" => line.0 = line.0.checked_add(n)?,
            "failed" => line.1 = line.1.checked_add(n)?,
            "skipped" | "todo" | "disabled" => line.2 = line.2.checked_add(n)?,
            "pending" if allow_pending => line.2 = line.2.checked_add(n)?,
            _ => return Some(None),
        }
    }
    let accounted = line.0.checked_add(line.1)?.checked_add(line.2)?;
    if accounted > total || total > MAX_SAFE_INT {
        return None;
    }
    Some(Some(line))
}
fn summary_jest(output: &str) -> Option<(u64, u64, u64)> {
    let clean = strip_ansi(output);
    if let Some(counts) = summary_jest_or_vitest_json(clean.as_ref()) {
        return Some(counts);
    }
    static LINE_RE: std::sync::OnceLock<regex_lite::Regex> = std::sync::OnceLock::new();
    let line_re =
        LINE_RE.get_or_init(|| regex_lite::Regex::new(r"(?m)^\s*Tests:\s+(.+?)\s*$").unwrap());
    let tok_re = tok_count_re();
    let mut matched = false;
    let mut sum = (0u64, 0u64, 0u64);
    for c in line_re.captures_iter(clean.as_ref()) {
        let parts: Vec<&str> = c[1].split(',').map(str::trim).collect();
        if parts.len() < 2 {
            continue;
        }
        let Some(last_caps) = tok_re.captures(parts[parts.len() - 1]) else {
            continue;
        };
        if &last_caps[2] != "total" {
            continue;
        }
        let total = last_caps[1].parse::<u64>().ok()?;
        let Some(line) = parse_jest_or_vitest_tokens(&parts[..parts.len() - 1], total, true)?
        else {
            continue;
        };
        checked_add_counts(&mut sum, line)?;
        matched = true;
    }
    matched.then_some(sum)
}
fn summary_vitest(output: &str) -> Option<(u64, u64, u64)> {
    let clean = strip_ansi(output);
    if let Some(counts) = summary_jest_or_vitest_json(clean.as_ref()) {
        return Some(counts);
    }
    static LINE_RE: std::sync::OnceLock<regex_lite::Regex> = std::sync::OnceLock::new();
    let line_re = LINE_RE
        .get_or_init(|| regex_lite::Regex::new(r"(?m)^\s*Tests\s+(.+?)\s+\((\d+)\)\s*$").unwrap());
    let mut matched = false;
    let mut sum = (0u64, 0u64, 0u64);
    for c in line_re.captures_iter(clean.as_ref()) {
        let total = c[2].parse::<u64>().ok()?;
        let parts: Vec<&str> = c[1].split('|').map(str::trim).collect();
        if parts.is_empty() {
            continue;
        }
        let Some(line) = parse_jest_or_vitest_tokens(&parts, total, false)? else {
            continue;
        };
        checked_add_counts(&mut sum, line)?;
        matched = true;
    }
    matched.then_some(sum)
}
fn summary_go_test(output: &str) -> Option<(u64, u64, u64)> {
    let clean = strip_ansi(output);
    let mut saw_go_json = false;
    let mut passed = 0u64;
    let mut failed = 0u64;
    let mut skipped = 0u64;
    let mut build_failures = 0u64;
    let mut pkg_test_failures: std::collections::BTreeSet<String> =
        std::collections::BTreeSet::new();
    let mut failed_packages: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();

    for line in clean.as_ref().lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let Some(obj) = v.as_object() else {
            continue;
        };
        let Some(action) = obj.get("Action").and_then(Value::as_str) else {
            continue;
        };
        let valid_action = matches!(
            action,
            "start"
                | "run"
                | "output"
                | "pause"
                | "cont"
                | "pass"
                | "fail"
                | "skip"
                | "bench"
                | "build-output"
                | "build-fail"
        );
        if !valid_action {
            continue;
        }
        if action == "build-fail" {
            if obj
                .get("ImportPath")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
                || obj
                    .get("Package")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty())
            {
                saw_go_json = true;
                build_failures = build_failures.checked_add(1)?;
            }
            continue;
        }
        let Some(pkg) = obj
            .get("Package")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            if action == "build-output"
                && obj
                    .get("ImportPath")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.is_empty())
            {
                saw_go_json = true;
            }
            continue;
        };
        saw_go_json = true;
        let test_name = obj
            .get("Test")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        match (action, test_name) {
            ("pass", Some(_)) => passed = passed.checked_add(1)?,
            ("fail", Some(_)) => {
                failed = failed.checked_add(1)?;
                pkg_test_failures.insert(pkg.to_owned());
            }
            ("skip", Some(_)) => skipped = skipped.checked_add(1)?,
            ("fail", None) => {
                failed_packages.insert(pkg.to_owned());
            }
            _ => {}
        }
    }

    if saw_go_json {
        for pkg in failed_packages {
            if !pkg_test_failures.contains(&pkg) {
                failed = failed.checked_add(1)?;
            }
        }
        failed = failed.checked_add(build_failures)?;
        if passed > MAX_SAFE_INT || failed > MAX_SAFE_INT || skipped > MAX_SAFE_INT {
            return None;
        }
        return (passed > 0 || failed > 0 || skipped > 0).then_some((passed, failed, skipped));
    }

    static PKG_RE: std::sync::OnceLock<regex_lite::Regex> = std::sync::OnceLock::new();
    static TEST_RE: std::sync::OnceLock<regex_lite::Regex> = std::sync::OnceLock::new();
    let pkg_re = PKG_RE.get_or_init(|| {
        regex_lite::Regex::new(
            r"(?m)^(ok|FAIL|\?)\s+\S+\s+(?:\d+(?:\.\d+)?s|\(cached\)|\[no test files\]|\[build failed\]|\[setup failed\])",
        )
        .unwrap()
    });
    let test_re = TEST_RE
        .get_or_init(|| regex_lite::Regex::new(r"(?m)^\s*---\s+(PASS|FAIL|SKIP):\s+\S+").unwrap());
    let mut saw_pkg = false;
    let mut pkg_failed = false;
    for c in pkg_re.captures_iter(clean.as_ref()) {
        saw_pkg = true;
        if &c[1] == "FAIL" {
            pkg_failed = true;
        }
    }
    if !saw_pkg {
        return None;
    }
    let mut saw_test = false;
    for c in test_re.captures_iter(clean.as_ref()) {
        saw_test = true;
        match &c[1] {
            "PASS" => passed = passed.checked_add(1)?,
            "FAIL" => failed = failed.checked_add(1)?,
            "SKIP" => skipped = skipped.checked_add(1)?,
            _ => {}
        }
    }
    if !saw_test {
        return None;
    }
    if pkg_failed && failed == 0 {
        failed = failed.checked_add(1)?;
    }
    if passed > MAX_SAFE_INT || failed > MAX_SAFE_INT || skipped > MAX_SAFE_INT {
        return None;
    }
    Some((passed, failed, skipped))
}
fn summary(output: &str, parser: &str) -> Option<(u64, u64, u64)> {
    match parser {
        "cargo" => summary_cargo(output),
        "bun" => summary_bun(output),
        "junit" => summary_junit(output),
        "maven" => summary_maven(output),
        "pytest" => summary_pytest(output),
        "jest" => summary_jest(output),
        "vitest" => summary_vitest(output),
        "go-test" => summary_go_test(output),
        "auto" => {
            if let Some(c) = summary_cargo(output)
                .or_else(|| summary_bun(output))
                .or_else(|| summary_junit(output))
                .or_else(|| summary_maven(output))
            {
                return Some(c);
            }
            let clean = strip_ansi(output);
            let s = clean.as_ref();
            summary_go_test(s)
                .or_else(|| summary_pytest(s))
                .or_else(|| summary_jest(s))
                .or_else(|| summary_vitest(s))
        }
        _ => None,
    }
}
/// Validate a relative JUnit XML report file, directory, or glob specification.
pub(crate) fn validate_junit_report_spec(spec: &str) -> Result<String> {
    let trimmed = spec.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return store::fail(2, "junit report path must be nonempty without NUL bytes");
    }
    let cleaned = trimmed.trim_start_matches("./").trim_end_matches('/');
    if cleaned.is_empty() {
        return store::fail(
            2,
            "junit report path must name a relative file, dir, or glob",
        );
    }
    let p = Path::new(cleaned);
    if p.is_absolute()
        || p.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return store::fail(2, "junit report path must be relative inside project root");
    }
    Ok(cleaned.to_owned())
}
/// Read optional `junit_reports` entries for `label` from an already-loaded gate policy object.
/// Supports null, a single string, a string array, or a per-label map of string / string array.
pub(crate) fn parse_policy_junit_reports(policy: &Value, label: &str) -> Result<Vec<String>> {
    let Some(raw) = policy.get("junit_reports") else {
        return Ok(vec![]);
    };
    if raw.is_null() {
        return Ok(vec![]);
    }
    let selected = if let Some(map) = raw.as_object() {
        match map.get(label) {
            Some(v) if !v.is_null() => v,
            _ => return Ok(vec![]),
        }
    } else {
        raw
    };
    let mut out = Vec::new();
    if let Some(single) = selected.as_str() {
        out.push(validate_junit_report_spec(single)?);
    } else if let Some(arr) = selected.as_array() {
        for item in arr {
            let s = item.as_str().ok_or_else(|| {
                Error(2, "gate.json junit_reports entries must be strings".into())
            })?;
            out.push(validate_junit_report_spec(s)?);
        }
    } else {
        return store::fail(
            2,
            "gate.json junit_reports must be a string, string array, or per-label map",
        );
    }
    Ok(out)
}
fn configured_junit_reports(root: &Path, label: &str) -> Result<Vec<String>> {
    let gate = root.join(".kineti/gate.json");
    if fs::symlink_metadata(&gate).is_err() {
        return Ok(vec![]);
    }
    let config = store::read(&gate)?;
    parse_policy_junit_reports(&config, label)
}
/// Pre-run file identity stamp used to exclude stale JUnit XML reports left on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct JunitFileStamp {
    ino: u64,
    len: u64,
    mtime_secs: i64,
    mtime_nanos: i64,
    ctime_secs: i64,
    ctime_nanos: i64,
    sha256: String,
}
/// Aggregated result from evaluating fresh JUnit XML report files after test execution.
pub(crate) struct JunitReportEval {
    pub(crate) counts: Option<(u64, u64, u64)>,
    pub(crate) parsed_reports: Vec<Value>,
    pub(crate) stale_reports_skipped: u64,
}
const MAX_JUNIT_WALK_DEPTH: usize = 64;
const MAX_JUNIT_XML_BYTES: u64 = 16 * 1024 * 1024;
fn stamp_junit_file(path: &Path) -> Result<JunitFileStamp> {
    let meta = fs::symlink_metadata(path)?;
    if crate::platform::is_symlink_or_reparse(&meta) {
        return store::fail(3, "symbolic-link JUnit report path refused");
    }
    if !meta.file_type().is_file() {
        return store::fail(3, "non-regular JUnit report file refused");
    }
    if meta.len() > MAX_JUNIT_XML_BYTES {
        return store::fail(3, "JUnit XML report exceeds 16 MiB safety limit");
    }
    let (ino, mtime_secs, mtime_nanos, ctime_secs, ctime_nanos) =
        crate::platform::file_stamp_meta(path, &meta)?;
    let sha256 = store::hash_file_nofollow(path)?;
    Ok(JunitFileStamp {
        ino,
        len: meta.len(),
        mtime_secs,
        mtime_nanos,
        ctime_secs,
        ctime_nanos,
        sha256,
    })
}
fn check_no_symlink_components(root: &Path, rel: &str) -> Result<PathBuf> {
    let mut cur = root.to_path_buf();
    for comp in Path::new(rel).components() {
        if let Component::Normal(seg) = comp {
            cur.push(seg);
            if let Ok(meta) = fs::symlink_metadata(&cur) {
                if crate::platform::is_symlink_or_reparse(&meta) {
                    return store::fail(3, "symbolic-link JUnit report path refused");
                }
            }
        } else {
            return store::fail(2, "invalid JUnit report path component");
        }
    }
    Ok(cur)
}
fn walk_junit_glob(
    root: &Path,
    dir: &Path,
    depth: usize,
    pattern: &str,
    allow_kineti: bool,
    out: &mut BTreeMap<String, PathBuf>,
) -> Result<()> {
    if depth >= MAX_JUNIT_WALK_DEPTH {
        return Ok(());
    }
    let mut entries = match fs::read_dir(dir) {
        Ok(iter) => iter.collect::<std::io::Result<Vec<_>>>()?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    entries.sort_by_key(fs::DirEntry::file_name);
    for e in entries {
        let name = e.file_name();
        let name_str = name.to_string_lossy();
        if matches!(
            name_str.as_ref(),
            ".git" | ".agents" | "node_modules" | ".venv"
        ) || (name_str == ".kineti" && !allow_kineti)
        {
            continue;
        }
        let p = e.path();
        let Ok(rel_path) = p.strip_prefix(root) else {
            continue;
        };
        let Some(rel) = rel_path.to_str() else {
            continue;
        };
        let ft = e.file_type()?;
        if ft.is_symlink() {
            if store::glob_match(pattern, rel) {
                return store::fail(3, "symbolic-link JUnit report path refused");
            }
            continue;
        }
        if ft.is_dir() {
            walk_junit_glob(root, &p, depth + 1, pattern, allow_kineti, out)?;
        } else if ft.is_file() && store::glob_match(pattern, rel) {
            out.insert(rel.to_owned(), p);
        }
    }
    Ok(())
}
fn discover_junit_report_files(root: &Path, specs: &[String]) -> Result<BTreeMap<String, PathBuf>> {
    let mut found = BTreeMap::new();
    for raw in specs {
        let spec = validate_junit_report_spec(raw)?;
        if spec.contains('*') || spec.contains('?') {
            let allow_kineti = spec == ".kineti" || spec.starts_with(".kineti/");
            walk_junit_glob(root, root, 0, &spec, allow_kineti, &mut found)?;
        } else {
            let full = check_no_symlink_components(root, &spec)?;
            let meta = match fs::symlink_metadata(&full) {
                Ok(m) => m,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            if meta.file_type().is_symlink() {
                return store::fail(3, "symbolic-link JUnit report path refused");
            }
            if meta.file_type().is_dir() {
                let mut entries = fs::read_dir(&full)?.collect::<std::io::Result<Vec<_>>>()?;
                entries.sort_by_key(fs::DirEntry::file_name);
                for e in entries {
                    let p = e.path();
                    let name = e.file_name();
                    let name_str = name.to_string_lossy();
                    if !name_str.to_ascii_lowercase().ends_with(".xml") {
                        continue;
                    }
                    let ft = e.file_type()?;
                    if ft.is_symlink() {
                        return store::fail(3, "symbolic-link JUnit report path refused");
                    }
                    if ft.is_file() {
                        if let Some(rel) = p.strip_prefix(root).ok().and_then(Path::to_str) {
                            found.insert(rel.to_owned(), p);
                        }
                    }
                }
            } else if meta.file_type().is_file() {
                found.insert(spec, full);
            } else {
                return store::fail(3, "non-regular JUnit report path refused");
            }
        }
    }
    Ok(found)
}
/// Snapshot pre-run JUnit XML report files so untouched leftovers from earlier runs are excluded.
pub(crate) fn snapshot_junit_reports(
    root: &Path,
    specs: &[String],
) -> Result<BTreeMap<String, JunitFileStamp>> {
    let files = discover_junit_report_files(root, specs)?;
    let mut stamps = BTreeMap::new();
    for (rel, path) in files {
        stamps.insert(rel, stamp_junit_file(&path)?);
    }
    Ok(stamps)
}
/// Parse only JUnit XML reports newly created or updated during the run.
pub(crate) fn evaluate_junit_reports_after_run(
    root: &Path,
    specs: &[String],
    before: &BTreeMap<String, JunitFileStamp>,
) -> Result<JunitReportEval> {
    let files = discover_junit_report_files(root, specs)?;
    let mut sum = (0u64, 0u64, 0u64);
    let mut parsed_reports = Vec::new();
    let mut stale_reports_skipped = 0u64;
    let mut invalid_report = false;
    for (rel, path) in files {
        let stamp = stamp_junit_file(&path)?;
        if before.get(&rel) == Some(&stamp) {
            stale_reports_skipped += 1;
            continue;
        }
        let text = store::read_text_nofollow(&path)?;
        let Some((p, f, s)) = summary_junit(&text) else {
            invalid_report = true;
            continue;
        };
        let Some(next_p) = sum.0.checked_add(p) else {
            invalid_report = true;
            continue;
        };
        let Some(next_f) = sum.1.checked_add(f) else {
            invalid_report = true;
            continue;
        };
        let Some(next_s) = sum.2.checked_add(s) else {
            invalid_report = true;
            continue;
        };
        if next_p > MAX_SAFE_INT || next_f > MAX_SAFE_INT || next_s > MAX_SAFE_INT {
            invalid_report = true;
            continue;
        }
        sum = (next_p, next_f, next_s);
        let executed = p.saturating_add(f);
        parsed_reports.push(json!({
            "path": rel,
            "sha256": stamp.sha256,
            "executed": executed,
            "passed": p,
            "failed": f,
            "skipped": s,
        }));
    }
    let counts = if invalid_report || parsed_reports.is_empty() {
        None
    } else {
        Some(sum)
    };
    Ok(JunitReportEval {
        counts,
        parsed_reports,
        stale_reports_skipped,
    })
}
/// Extract the observed executed test count (`passed + failed`, excluding skipped) from a receipt,
/// with backwards-compatible fallback for older v3 receipts written before `executed` was persisted.
pub fn receipt_executed_count(receipt: &Value) -> Option<u64> {
    let ver = receipt.get("verification")?;
    let count_observed = ver
        .get("count_observed")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| {
            ver.get("parser").and_then(Value::as_str) != Some("kineti-exit-code-v1")
        });
    if !count_observed {
        return None;
    }
    if let Some(executed) = ver.get("executed").and_then(Value::as_u64) {
        return Some(executed);
    }
    let passed = ver.get("passed").and_then(Value::as_u64)?;
    let failed = ver.get("failed").and_then(Value::as_u64)?;
    passed.checked_add(failed)
}
fn configured_min_passed(root: &Path, label: &str) -> Result<Option<u64>> {
    let gate = root.join(".kineti/gate.json");
    if fs::symlink_metadata(&gate).is_err() {
        return Ok(None);
    }
    let config = store::read(&gate)?;
    crate::gate::parse_min_passed_value(&config, label)
}
fn configured_parser(root: &Path, label: &str) -> Result<Option<String>> {
    let gate = root.join(".kineti/gate.json");
    if fs::symlink_metadata(&gate).is_err() {
        return Ok(None);
    }
    let config = store::read(&gate)?;
    parse_policy_parser(&config, label)
}
// Keep the direct child waitable until capture is complete. Reaping earlier would
// release its numeric identity while descendants can still hold the output pipes.
#[cfg(unix)]
struct Execution {
    child: std::process::Child,
    out: Option<std::process::ChildStdout>,
    err: Option<std::process::ChildStderr>,
    owned: bool,
    deadline: Instant,
}
#[cfg(unix)]
impl Execution {
    fn status_ready(&mut self) -> std::io::Result<bool> {
        let mut info = unsafe { std::mem::zeroed::<libc::siginfo_t>() };
        let options = libc::WEXITED | libc::WNOHANG | libc::WNOWAIT;
        #[cfg(test)]
        let options = fault_proof::wait_options(options);
        let rc = unsafe {
            libc::waitid(
                libc::P_PID,
                self.child.id() as libc::id_t,
                &mut info,
                options,
            )
        };
        if rc == 0 {
            return Ok(unsafe { info.si_pid() } != 0);
        }
        let error = std::io::Error::last_os_error();
        #[cfg(test)]
        fault_proof::observe_error("waitid", &error);
        if error.raw_os_error() == Some(libc::ECHILD) {
            // Another waiter or automatic reaping lost our identity pin. Never
            // signal this number again, even if a later lookup finds a process.
            self.owned = false;
        }
        Err(error)
    }
    fn signal_group(&mut self) -> std::io::Result<()> {
        if !self.owned {
            return Err(std::io::Error::other("child ownership was lost"));
        }
        // Revalidate wait ownership immediately before using the numeric PGID.
        self.status_ready()?;
        if unsafe { libc::kill(-(self.child.id() as i32), libc::SIGKILL) } == 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        #[cfg(test)]
        fault_proof::observe_error("killpg", &error);
        if error.raw_os_error() == Some(libc::ESRCH) {
            Ok(())
        } else {
            Err(error)
        }
    }
    fn cleanup(&mut self, require_group_signal: bool) -> Result<std::process::ExitStatus> {
        #[cfg(test)]
        fault_proof::cleanup_started(self.deadline);
        let until =
            (Instant::now() + Duration::from_secs(1)).min(self.deadline + Duration::from_secs(1));
        let mut diagnostic = String::new();
        loop {
            if !self.owned {
                break;
            }
            match self.signal_group() {
                Ok(()) => break,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted && Instant::now() < until => {
                }
                Err(e) => {
                    if require_group_signal {
                        diagnostic = format!("group signal/control failed: {e}");
                    }
                    // After definite status and both EOFs, preserve the old
                    // best-effort descendant signal behavior. An EPERM for a
                    // zombie-only macOS group cannot change the observed exit.
                    // Incomplete work instead reports unconfirmed group control.
                    break;
                }
            }
        }
        self.out.take();
        self.err.take();
        while self.owned {
            match self.child.try_wait() {
                Ok(Some(status)) => {
                    self.owned = false;
                    if diagnostic.is_empty() {
                        return Ok(status);
                    }
                    return Err(Error(3, format!("cleanup unconfirmed for execution group {}; direct child reaped; {diagnostic}", self.child.id())));
                }
                Ok(None) => {
                    #[cfg(test)]
                    fault_proof::cleanup_pending();
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => {
                    diagnostic = format!("child reap failed: {e}; {diagnostic}");
                    break;
                }
            }
            let now = Instant::now();
            if now >= until {
                break;
            }
            std::thread::sleep((until - now).min(Duration::from_millis(5)));
        }
        // No later destructor may signal a number whose ownership is uncertain.
        self.owned = false;
        Err(Error(3, format!(
            "cleanup unconfirmed for direct child {} / execution group {} within one-second bound; {diagnostic}",
            self.child.id(), self.child.id()
        )))
    }
}
#[cfg(unix)]
impl Drop for Execution {
    fn drop(&mut self) {
        if self.owned {
            let _ = self.cleanup(true);
        }
    }
}
#[cfg(unix)]
#[derive(Default)]
struct Capture {
    bytes: Vec<u8>,
    truncated: bool,
    eof: bool,
}
#[cfg(unix)]
fn drain(stream: &mut impl Read, capture: &mut Capture) -> std::io::Result<()> {
    // Both descriptors get bounded service before status/deadline checks. Keep
    // draining after retention is full so a noisy child cannot block on a pipe.
    let mut chunk = [0u8; 8192];
    for _ in 0..8 {
        match stream.read(&mut chunk) {
            Ok(0) => {
                capture.eof = true;
                break;
            }
            Ok(n) => {
                let keep = n.min(8_000_000usize.saturating_sub(capture.bytes.len()));
                capture.bytes.extend_from_slice(&chunk[..keep]);
                capture.truncated |= keep < n;
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
            Err(e) => {
                #[cfg(test)]
                fault_proof::observe_error("read", &e);
                return Err(e);
            }
        }
    }
    Ok(())
}
#[cfg(unix)]
fn nonblocking(fd: std::os::fd::RawFd, deadline: Instant) -> std::io::Result<()> {
    #[cfg(test)]
    let fd = fault_proof::setup_fd(fd);
    loop {
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags >= 0 && unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } >= 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        #[cfg(test)]
        fault_proof::observe_error("fcntl", &error);
        if error.kind() != std::io::ErrorKind::Interrupted || Instant::now() >= deadline {
            return Err(error);
        }
    }
}
#[cfg(unix)]
fn poll_outputs(
    out: i32,
    err: i32,
    stdout: &Capture,
    stderr: &Capture,
    millis: i32,
) -> std::io::Result<()> {
    let mut fds = [
        libc::pollfd {
            fd: if stdout.eof { -1 } else { out },
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: if stderr.eof { -1 } else { err },
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    #[cfg(test)]
    fault_proof::poll_fds(&mut fds);
    let pointer = fds.as_mut_ptr();
    #[cfg(test)]
    let pointer = fault_proof::poll_pointer(pointer);
    #[cfg(test)]
    fault_proof::enter_poll();
    #[cfg(test)]
    if fault_proof::poll_again() {
        return Err(std::io::Error::from_raw_os_error(libc::EAGAIN));
    }
    if unsafe { libc::poll(pointer, 2, millis) } < 0 {
        let error = std::io::Error::last_os_error();
        #[cfg(test)]
        fault_proof::observe_error("poll", &error);
        return Err(error);
    }
    if fds.iter().any(|fd| fd.revents & libc::POLLNVAL != 0) {
        #[cfg(test)]
        fault_proof::observe_poll_invalid();
        return Err(std::io::Error::other(
            "invalid output descriptor during poll",
        ));
    }
    if fds.iter().any(|fd| fd.revents & libc::POLLERR != 0) {
        return Err(std::io::Error::other("output descriptor poll failure"));
    }
    Ok(())
}
#[cfg(unix)]
fn wait_control_supported() -> Result<()> {
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    return store::fail(
        3,
        "execution lifecycle control is unsupported on this operating system",
    );
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let mut action = unsafe { std::mem::zeroed::<libc::sigaction>() };
        if unsafe { libc::sigaction(libc::SIGCHLD, std::ptr::null(), &mut action) } < 0 {
            return Err(Error(
                3,
                format!(
                    "cannot inspect SIGCHLD wait ownership: {}",
                    std::io::Error::last_os_error()
                ),
            ));
        }
        if action.sa_sigaction != libc::SIG_DFL || action.sa_flags & libc::SA_NOCLDWAIT != 0 {
            return store::fail(3, "execution requires default SIGCHLD disposition without SA_NOCLDWAIT; external child reapers are unsupported");
        }
        Ok(())
    }
}
/// Detect the active execution profile ("ci", "sandbox", or "local").
pub fn detect_execution_profile() -> String {
    if std::env::var("KINETI_SANDBOX").ok().as_deref() == Some("1") {
        "sandbox".to_owned()
    } else if std::env::var("GITHUB_ACTIONS").ok().as_deref() == Some("true")
        || std::env::var("CI").ok().as_deref() == Some("true")
    {
        "ci".to_owned()
    } else {
        "local".to_owned()
    }
}

/// Report the active network isolation policy for subprocess execution.
pub fn network_policy() -> &'static str {
    if std::env::var("KINETI_NETWORK_ISOLATED").ok().as_deref() == Some("1") {
        "isolated"
    } else {
        "unrestricted"
    }
}

const SAFE_CHILD_ENV_KEYS: &[&str] = &[
    "PATH",
    "HOME",
    "TMPDIR",
    "TEMP",
    "TMP",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TZ",
    "USER",
    "LOGNAME",
    "TERM",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "CARGO_TARGET_DIR",
    "VIRTUAL_ENV",
    "PYTHONPATH",
    "NODE_ENV",
    "NODE_PATH",
    "GOPATH",
    "GOMODCACHE",
    "GOCACHE",
    "JAVA_HOME",
    "M2_HOME",
    "MAVEN_HOME",
    "MAVEN_OPTS",
    "GRADLE_HOME",
    "GRADLE_USER_HOME",
    "GRADLE_OPTS",
    "JAVA_TOOL_OPTIONS",
    "RUST_BACKTRACE",
    "LLVM_PROFILE_FILE",
    "NO_COLOR",
    "CI",
];

/// Execute exact argv with one deadline for child status and both output EOFs.
/// Cleanup has a separate one-second bound; escaped descendants are not contained.
pub fn execute(root: &Path, argv: &[String], timeout: u64) -> Result<(Option<i32>, String, bool)> {
    execute_scrubbed(root, argv, timeout, &[])
}

/// Execute exact argv with credential scrubbing (`env_clear` + allowlist) and OS resource/process-tree controls.
pub fn execute_scrubbed(
    root: &Path,
    argv: &[String],
    timeout: u64,
    extra_env_keys: &[String],
) -> Result<(Option<i32>, String, bool)> {
    #[cfg(windows)]
    {
        return crate::platform::execute_scrubbed_windows(
            root,
            argv,
            timeout,
            SAFE_CHILD_ENV_KEYS,
            extra_env_keys,
        );
    }
    #[cfg(unix)]
    {
        execute_scrubbed_unix(root, argv, timeout, extra_env_keys)
    }
}

#[cfg(unix)]
fn execute_scrubbed_unix(
    root: &Path,
    argv: &[String],
    timeout: u64,
    extra_env_keys: &[String],
) -> Result<(Option<i32>, String, bool)> {
    use std::os::{fd::AsRawFd, unix::process::CommandExt};
    wait_control_supported()?;
    let program = if argv[0].contains('/') && !Path::new(&argv[0]).is_absolute() {
        let base = if root.is_absolute() {
            root.to_path_buf()
        } else {
            std::env::current_dir()?.join(root)
        };
        base.join(&argv[0])
    } else {
        PathBuf::from(&argv[0])
    };
    let mut cmd = Command::new(&program);
    cmd.arg0(&argv[0])
        .args(&argv[1..])
        .current_dir(root)
        .env_clear()
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    for key in SAFE_CHILD_ENV_KEYS {
        if let Some(val) = std::env::var_os(key) {
            cmd.env(key, val);
        }
    }
    for key in extra_env_keys {
        if !crate::sanitize::is_secret_env_name(key) {
            if let Some(val) = std::env::var_os(key) {
                cmd.env(key, val);
            }
        }
    }

    unsafe {
        cmd.pre_exec(|| {
            // Prevent core dumps that could leak process memory.
            let zero_core = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            let _ = libc::setrlimit(libc::RLIMIT_CORE, &zero_core);

            // Cap open file descriptors at 4096 when the soft limit is higher.
            let mut nofile = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            if libc::getrlimit(libc::RLIMIT_NOFILE, &mut nofile) == 0 && nofile.rlim_cur > 4096 {
                nofile.rlim_cur = 4096;
                let _ = libc::setrlimit(libc::RLIMIT_NOFILE, &nofile);
            }
            Ok(())
        });
    }

    let child = cmd.spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(error) => return Ok((Some(127), format!("command did not start: {error}"), false)),
    };
    let mut execution = Execution {
        out: child.stdout.take(),
        err: child.stderr.take(),
        child,
        owned: true,
        deadline: Instant::now() + Duration::from_secs(timeout),
    };
    let mut stdout = Capture::default();
    let mut stderr = Capture::default();
    let supervision = (|| -> std::io::Result<bool> {
        #[cfg(test)]
        fault_proof::after_spawn(&execution)?;
        let out = execution
            .out
            .as_ref()
            .ok_or_else(|| std::io::Error::other("stdout pipe missing"))?
            .as_raw_fd();
        let err = execution
            .err
            .as_ref()
            .ok_or_else(|| std::io::Error::other("stderr pipe missing"))?
            .as_raw_fd();
        nonblocking(out, execution.deadline)?;
        nonblocking(err, execution.deadline)?;
        #[cfg(test)]
        fault_proof::before_read(&execution)?;
        loop {
            if Instant::now() >= execution.deadline {
                return Ok(false);
            }
            if !stdout.eof {
                drain(execution.out.as_mut().unwrap(), &mut stdout)?;
            }
            if !stderr.eof {
                drain(execution.err.as_mut().unwrap(), &mut stderr)?;
            }
            let ready = match execution.status_ready() {
                Ok(ready) => ready,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => false,
                Err(e) => return Err(e),
            };
            let now = Instant::now();
            if now >= execution.deadline {
                return Ok(false);
            }
            if ready && stdout.eof && stderr.eof {
                return Ok(true);
            }
            let remaining = execution.deadline - now;
            let millis = remaining.as_millis().min(10) as i32;
            if millis == 0 {
                std::thread::sleep(remaining);
                continue;
            }
            if let Err(error) = poll_outputs(out, err, &stdout, &stderr, millis) {
                match error.kind() {
                    std::io::ErrorKind::Interrupted => {}
                    std::io::ErrorKind::WouldBlock => {
                        // POSIX poll may temporarily lack internal resources.
                        // Retry without resetting the deadline or spinning.
                        let now = Instant::now();
                        if now < execution.deadline {
                            std::thread::sleep(
                                (execution.deadline - now).min(Duration::from_millis(1)),
                            );
                        }
                    }
                    _ => return Err(error),
                }
            }
        }
    })();
    // Every post-spawn outcome, including setup/read/status/poll errors, goes
    // through bounded cleanup. The waitable leader pins identity until signaling.
    let status = execution.cleanup(!matches!(supervision, Ok(true)))?;
    let mut output = match String::from_utf8(stdout.bytes) {
        Ok(mut s) => {
            s.reserve(stderr.bytes.len() + 1);
            s
        }
        Err(e) => {
            let lossy = String::from_utf8_lossy(e.as_bytes());
            let mut s = String::with_capacity(lossy.len() + stderr.bytes.len() + 1);
            s.push_str(&lossy);
            s
        }
    };
    output.push('\n');
    output.push_str(&String::from_utf8_lossy(&stderr.bytes));
    let complete = matches!(supervision, Ok(true));
    if !complete {
        output.push_str(&match supervision {
            Err(e) => format!("\nexecution/capture failed: {e}"),
            _ => "\nexecution/capture deadline expired".into(),
        });
    }
    Ok((
        if complete { status.code() } else { None },
        output,
        stdout.truncated || stderr.truncated,
    ))
}
/// Record an observed command and bind it to exact declared/native inputs.
pub fn run(root: &Path, opts: Run) -> Result<Value> {
    run_core(root, opts, false, false).0
}

/// Run a supervised command and return `(Result<Value>, captured_output)` so callers can inspect logs on failure.
pub fn run_with_output(root: &Path, opts: Run) -> (Result<Value>, String) {
    run_core(root, opts, true, false)
}

/// Run a supervised command, return captured output, and build the verified check JSON
/// directly from the freshly written passing receipt without re-reading `evidence.jsonl`
/// or re-verifying its signature.
pub(crate) fn run_with_output_and_verify(root: &Path, opts: Run) -> (Result<Value>, String) {
    run_core(root, opts, true, true)
}

fn verify_declared_files(
    root: &Path,
    root_canon: &Path,
    lists: &[&Value],
    cache: Option<&BTreeMap<String, String>>,
    buf: &mut [u8],
) -> Result<()> {
    for list in lists {
        for item in list
            .as_array()
            .ok_or_else(|| Error(7, "file inventory missing".into()))?
        {
            let rel = item["path"]
                .as_str()
                .ok_or_else(|| Error(7, "file path missing".into()))?;
            match fs::symlink_metadata(root.join(rel)) {
                Ok(meta) if !meta.file_type().is_symlink() => {}
                _ => return store::fail(4, "declared file missing or replaced with symlink"),
            }
            let p = store::input_with_canon(root, root_canon, rel)
                .map_err(|_| Error(4, "declared file missing".into()))?;
            let norm = rel.strip_prefix("./").unwrap_or(rel);
            let actual = match cache.and_then(|c| c.get(norm)) {
                Some(h) => h.clone(),
                None => store::hash_file_nofollow_with_buf(&p, buf)
                    .map_err(|_| Error(4, "declared file missing".into()))?,
            };
            if actual != item["sha256"].as_str().unwrap_or("") {
                return store::fail(4, "declared file changed");
            }
        }
    }
    Ok(())
}

fn run_core(
    root: &Path,
    opts: Run,
    capture_output: bool,
    verify_return: bool,
) -> (Result<Value>, String) {
    let mut captured_output = String::new();
    let res = (|| -> Result<Value> {
        let parser_mode = if opts.parser.is_empty() {
            "auto"
        } else {
            opts.parser.as_str()
        };
        if !is_supported_parser(parser_mode) {
            return store::fail(2, format!("invalid parser: {parser_mode}"));
        }
        if opts.min_passed.is_some_and(|n| n == 0 || n > MAX_SAFE_INT) {
            return store::fail(2, "min_passed must be 1..=9007199254740991");
        }
        if opts.label.is_empty()
            || opts.timeout == 0
            || opts.timeout > 86400
            || !["test", "check", "package"].contains(&opts.kind.as_str())
        {
            return store::fail(2, "invalid run options");
        }
        store::validate_argv_slice(&opts.argv, 2, "invalid run options")?;
        if opts.kind == "test" && opts.tests.is_empty() {
            return store::fail(2, "test receipt requires --required-test");
        }
        let configured_min = if opts.kind == "test" {
            configured_min_passed(root, &opts.label)?
        } else {
            None
        };
        let effective_min_opt = match (opts.min_passed, configured_min) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        let effective_junit_reports: Vec<String> = if !opts.junit_reports.is_empty() {
            opts.junit_reports
                .iter()
                .map(|s| validate_junit_report_spec(s))
                .collect::<Result<Vec<_>>>()?
        } else if opts.kind == "test" {
            configured_junit_reports(root, &opts.label)?
        } else {
            vec![]
        };
        if opts.kind == "test" && parser_mode == "exit-code" && effective_min_opt.is_some() {
            return store::fail(2, "min_passed is unsupported with exit-code parser");
        }
        if opts.kind == "test"
            && !effective_junit_reports.is_empty()
            && !matches!(parser_mode, "auto" | "junit")
        {
            return store::fail(2, "junit_reports requires --parser junit or --parser auto");
        }
        let root_canon = root.canonicalize()?;
        let before_snap = store::inventory_detailed(root)?;
        let tests = files_with_cache(
            root,
            &root_canon,
            &opts.tests,
            Some(&before_snap.regular_files),
        )?;
        if opts.kind == "test" && tests.as_array().unwrap().is_empty() {
            return store::fail(2, "test inventory is empty");
        }
        let artifacts = files_with_cache(
            root,
            &root_canon,
            &opts.artifacts,
            Some(&before_snap.regular_files),
        )?;
        let runtime_before = runtime(root, &opts.argv)?;
        let mut environment = json!({});
        for name in opts.env.iter().chain(["PATH".to_string()].iter()) {
            let valid_env_name = name
                .as_bytes()
                .first()
                .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
            if !valid_env_name
                || ["TOKEN", "SECRET", "PASSWORD", "KEY", "CREDENTIAL"]
                    .iter()
                    .any(|s| name.to_uppercase().contains(s))
            {
                return store::fail(2, "invalid or secret-like environment input");
            }
            environment[name] = json!(env_digest(name)?);
        }
        store::state(root)?;
        let require_pqc =
            opts.require_pqc_signatures || crypto::configured_require_pqc_signatures(root)?;
        let (key, public) = crypto::load_or_create_issuer(root)?;
        if require_pqc && !key.algorithm().is_pqc() {
            return store::fail(
                3,
                "legacy Ed25519 issuer key rejected by PQC policy; run 'kineti key rotate --apply' to migrate to ml-dsa-87",
            );
        }
        let execution_profile = opts
            .execution_profile
            .clone()
            .unwrap_or_else(detect_execution_profile);
        let net_policy = network_policy();
        let junit_before = if opts.kind == "test" && !effective_junit_reports.is_empty() {
            Some(snapshot_junit_reports(root, &effective_junit_reports)?)
        } else {
            None
        };
        let (exit, output, truncated) =
            execute_scrubbed(root, &opts.argv, opts.timeout, &opts.env)?;
        let after_snap = store::inventory_detailed(root)?;
        let stable = after_snap.value == before_snap.value
            && runtime(root, &opts.argv)? == runtime_before
            && environment
                .as_object()
                .unwrap()
                .iter()
                .all(|(k, v)| env_digest(k).ok().as_deref() == v.as_str());
        let (observed, verification) = if let Some(ref before_stamps) = junit_before {
            let eval =
                evaluate_junit_reports_after_run(root, &effective_junit_reports, before_stamps)?;
            evaluate_junit_disk_output(
                eval,
                &output,
                truncated,
                effective_min_opt,
                opts.allow_ignored,
                tests,
            )
        } else {
            evaluate_test_output(
                parser_mode,
                &output,
                truncated,
                &opts.kind,
                effective_min_opt,
                opts.allow_ignored,
                tests,
            )
        };
        if capture_output {
            captured_output = output;
        }
        let passed = exit == Some(0) && stable && observed && !truncated;
        let dep_paths: Vec<String> = [
            "Cargo.lock",
            "core-native/Cargo.lock",
            "package-lock.json",
            "bun.lock",
            "gradle.lockfile",
        ]
        .iter()
        .filter(|p| root.join(p).is_file())
        .map(ToString::to_string)
        .collect();
        let dependencies = files_with_cache(
            root,
            &root_canon,
            &dep_paths,
            Some(&after_snap.regular_files),
        )?;
        let mut manifest = json!({
            "command": opts.argv,
            "inventory_sha256": before_snap.digest.as_str(),
            "inventory_count": before_snap.count,
            "dependencies": dependencies,
            "environment": environment,
            "runtime": runtime_before,
            "artifacts": artifacts,
            "session_ref": std::env::var("KINETI_SESSION_ID").ok(),
            "execution_profile": execution_profile,
            "credential_scrubbing": true,
            "network_policy": net_policy,
            "parser_mode": parser_mode,
            "base_policy_sha256": opts.base_policy_sha256,
            "head_sha": opts.head_sha,
        });
        if !effective_junit_reports.is_empty() {
            manifest["junit_reports"] = json!(effective_junit_reports);
        }
        let alg = key.algorithm();
        let mut receipt = json!({
            "receipt_version": 3,
            "encoding": "kineti-canonical-v2",
            "signature_algorithm": alg.as_str(),
            "run_id": store::nonce()?,
            "at": store::now(),
            "label": opts.label,
            "cmd": opts.argv.join(" "),
            "exit_code": exit,
            "result_kind": opts.kind,
            "outcome": if passed { "passed" } else { "failed" },
            "fingerprint": before_snap.digest.as_str(),
            "manifest": manifest,
            "verification": verification,
            "mutated_during_run": !stable,
            "issuer_key": public,
        });
        let sig_bytes = key.sign(unsigned(&receipt)?.as_bytes())?;
        receipt["signature"] = json!(STANDARD.encode(sig_bytes));
        let _lock = Lock::take(&root.join(".kineti/evidence.lock"))?;
        store::lines(&root.join(".kineti/evidence.jsonl"))?;
        store::append(&root.join(".kineti/evidence.jsonl"), &receipt)?;
        if !passed {
            return Err(Error(
                1,
                format!(
                    "command evidence recorded but failed: exit={exit:?}, stable={stable}, output_supported={observed}"
                ),
            ));
        }
        if verify_return {
            let mut verify_buf = vec![0u8; 65536];
            verify_declared_files(
                root,
                &root_canon,
                &[
                    &receipt["manifest"]["dependencies"],
                    &receipt["manifest"]["artifacts"],
                    &receipt["verification"]["inventory"],
                ],
                Some(&after_snap.regular_files),
                &mut verify_buf,
            )?;
            let is_test = opts.kind == "test";
            return Ok(json!({
                "status": if is_test { "fresh" } else { "operational" },
                "signature_valid": true,
                "signature_algorithm": alg.as_str(),
                "pqc_signature": alg.is_pqc(),
                "independent_test_execution": false,
                "gate_authorized": is_test,
                "receipt": receipt,
            }));
        }
        Ok(receipt)
    })();
    (res, captured_output)
}

#[allow(clippy::too_many_arguments)]
fn build_verification_json(
    parser: &str,
    count_observed: bool,
    status: &str,
    allow_ignored: Option<bool>,
    min_passed: Option<u64>,
    parsed: Option<(u64, u64, u64)>,
    junit_extra: Option<(&[Value], u64)>,
    tests: Value,
    output: &str,
    truncated: bool,
) -> Value {
    let mut obj = json!({
        "parser": parser,
        "count_observed": count_observed,
        "status": status,
        "executed": parsed.and_then(|(p, f, _)| p.checked_add(f)),
        "passed": parsed.map(|v| v.0),
        "failed": parsed.map(|v| v.1),
        "skipped": parsed.map(|v| v.2),
        "inventory": tests,
        "output_sha256": digest(output.as_bytes()),
        "truncated": truncated,
    });
    if let Some(ai) = allow_ignored {
        obj["allow_ignored"] = json!(ai);
        obj["min_passed"] = json!(min_passed);
    }
    if let Some((reports, stale)) = junit_extra {
        obj["junit_reports"] = json!(reports);
        obj["stale_reports_skipped"] = json!(stale);
    }
    obj
}

/// Evaluate fresh JUnit XML report files read from disk after execution.
pub(crate) fn evaluate_junit_disk_output(
    eval: JunitReportEval,
    output: &str,
    truncated: bool,
    effective_min_opt: Option<u64>,
    allow_ignored: bool,
    tests: Value,
) -> (bool, Value) {
    let parsed = eval.counts;
    let min_passed = effective_min_opt.unwrap_or(1);
    let observed =
        parsed.is_some_and(|(p, f, s)| p >= min_passed && f == 0 && (s == 0 || allow_ignored));
    (
        observed,
        build_verification_json(
            "kineti-native-summary-v1",
            parsed.is_some(),
            if observed { "valid" } else { "unsupported" },
            Some(allow_ignored),
            effective_min_opt,
            parsed,
            Some((&eval.parsed_reports, eval.stale_reports_skipped)),
            tests,
            output,
            truncated,
        ),
    )
}

/// Shared two-tier output verification used by both host `receipt::run` and `sandbox` execution.
pub(crate) fn evaluate_test_output(
    parser_mode: &str,
    output: &str,
    truncated: bool,
    kind: &str,
    effective_min_opt: Option<u64>,
    allow_ignored: bool,
    tests: Value,
) -> (bool, Value) {
    if kind == "test" && parser_mode == "exit-code" {
        (
            true,
            build_verification_json(
                "kineti-exit-code-v1",
                false,
                "valid",
                None,
                None,
                None,
                None,
                tests,
                output,
                truncated,
            ),
        )
    } else {
        let parsed = summary(output, parser_mode);
        let min_passed = effective_min_opt.unwrap_or(1);
        let observed = kind != "test"
            || parsed
                .is_some_and(|(p, f, s)| p >= min_passed && f == 0 && (s == 0 || allow_ignored));
        (
            observed,
            build_verification_json(
                "kineti-native-summary-v1",
                kind == "test" && parsed.is_some(),
                if observed { "valid" } else { "unsupported" },
                Some(allow_ignored),
                effective_min_opt,
                parsed,
                None,
                tests,
                output,
                truncated,
            ),
        )
    }
}

/// Reusable single-load context for read-only receipt verification across multiple labels.
/// Must be dropped before any command execution or workspace mutation.
pub(crate) struct CheckContext {
    root: PathBuf,
    root_canon: PathBuf,
    policy_override: Option<Value>,
    require_pqc: bool,
    trusted: Option<(String, Option<crypto::PublicKey>)>,
    records: Vec<Value>,
    inventory: Option<store::InventorySnapshot>,
    env_cache: BTreeMap<String, String>,
    runtime_cache: BTreeMap<Vec<String>, Value>,
    configured_cache: BTreeMap<(String, bool), Option<Value>>,
    hash_buf: Vec<u8>,
}

impl CheckContext {
    /// Load state, PQC requirement, and `evidence.jsonl` once for read-only verification.
    pub(crate) fn load(
        root: &Path,
        policy_override: Option<&Value>,
        require_pqc_flag: bool,
    ) -> Result<Self> {
        store::state(root)?;
        let require_pqc = require_pqc_flag
            || match policy_override {
                Some(policy) => crypto::policy_require_pqc_signatures(policy)?,
                None => crypto::configured_require_pqc_signatures(root)?,
            };
        let records = {
            let _lock = Lock::take(&root.join(".kineti/evidence.lock"))?;
            store::lines(&root.join(".kineti/evidence.jsonl"))?
        };
        Ok(Self {
            root: root.to_path_buf(),
            root_canon: root.canonicalize()?,
            policy_override: policy_override.cloned(),
            require_pqc,
            trusted: None,
            records,
            inventory: None,
            env_cache: BTreeMap::new(),
            runtime_cache: BTreeMap::new(),
            configured_cache: BTreeMap::new(),
            hash_buf: vec![0u8; 65536],
        })
    }

    fn load_trusted(&mut self) -> Result<(&str, Option<&crypto::PublicKey>)> {
        if self.trusted.is_none() {
            let trusted_path = self.root.join(".kineti/evidence-issuer.pem");
            store::safe_destination(&trusted_path)?;
            let pem = store::read_text_nofollow(&trusted_path).map_err(|e| {
                if e.0 == 3 {
                    e
                } else {
                    Error(7, "trusted issuer missing".into())
                }
            })?;
            let pk = crypto::PublicKey::parse_spki_pem(&pem).ok();
            self.trusted = Some((pem, pk));
        }
        let (pem, pk) = self.trusted.as_ref().expect("trusted issuer loaded");
        Ok((pem.as_str(), pk.as_ref()))
    }

    fn ensure_inventory(&mut self) -> Result<&store::InventorySnapshot> {
        if self.inventory.is_none() {
            self.inventory = Some(store::inventory_detailed(&self.root)?);
        }
        Ok(self.inventory.as_ref().expect("inventory loaded"))
    }

    fn cached_runtime(&mut self, argv: &[String]) -> Result<&Value> {
        if !self.runtime_cache.contains_key(argv) {
            let v = runtime(&self.root, argv)?;
            self.runtime_cache.insert(argv.to_vec(), v);
        }
        Ok(&self.runtime_cache[argv])
    }

    fn cached_env_digest(&mut self, key: &str) -> Result<&str> {
        if !self.env_cache.contains_key(key) {
            let d = env_digest(key)?;
            self.env_cache.insert(key.to_owned(), d);
        }
        Ok(self.env_cache[key].as_str())
    }

    fn cached_configured(&mut self, label: &str, is_test: bool) -> Result<Option<&Value>> {
        let key = (label.to_owned(), is_test);
        if !self.configured_cache.contains_key(&key) {
            let v = match self.policy_override {
                Some(ref policy) => {
                    crate::gate::configured_from_config(&self.root, policy, label, is_test)?
                }
                None => crate::gate::configured(&self.root, label, is_test)?,
            };
            self.configured_cache.insert(key.clone(), v);
        }
        Ok(self.configured_cache[&key].as_ref())
    }
}

/// Signature and freshness are separate. Legacy evidence remains readable without upgraded authority.
pub fn check(root: &Path, label: &str, max_age: u64, expected: Option<&Value>) -> Result<Value> {
    check_kind(root, label, max_age, expected, false)
}

/// Enforce 5-part receipt reuse binding:
/// 1. Exact code (`inventory_sha256` + `head_sha`)
/// 2. Exact base policy (`base_policy_sha256` + `parser_mode` + `junit_reports` + `min_passed` + `allow_ignored`)
/// 3. Exact command (`manifest.command`)
/// 4. Exact environment & execution boundary (`manifest.environment` + `execution_profile`)
/// 5. Trusted producer (`issuer_key` in `trusted_producer_keys`, or local issuer only when `allow_local_reuse && expected_profile == "local"`)
///
/// Returns `Ok(Some(check_result))` only if all 5 bindings verify; otherwise `Ok(None)` so caller re-runs.
#[allow(clippy::too_many_arguments)]
pub fn can_reuse_receipt(
    root: &Path,
    label: &str,
    expected_argv: &Value,
    max_age: u64,
    base_policy: &Value,
    base_policy_sha256: &str,
    head_sha: Option<&str>,
    expected_profile: &str,
    trusted_producer_keys: &[String],
    allow_local_reuse: bool,
) -> Result<Option<Value>> {
    can_reuse_receipt_with_pqc(
        root,
        label,
        expected_argv,
        max_age,
        base_policy,
        base_policy_sha256,
        head_sha,
        expected_profile,
        trusted_producer_keys,
        allow_local_reuse,
        false,
    )
}

/// Enforce 5-part receipt reuse binding with optional strict PQC signature enforcement.
#[allow(clippy::too_many_arguments)]
pub(crate) fn can_reuse_receipt_with_pqc(
    root: &Path,
    label: &str,
    expected_argv: &Value,
    max_age: u64,
    base_policy: &Value,
    base_policy_sha256: &str,
    head_sha: Option<&str>,
    expected_profile: &str,
    trusted_producer_keys: &[String],
    allow_local_reuse: bool,
    require_pqc: bool,
) -> Result<Option<Value>> {
    let mut ctx = CheckContext::load(root, Some(base_policy), require_pqc)?;
    can_reuse_receipt_with_context(
        &mut ctx,
        label,
        expected_argv,
        max_age,
        base_policy,
        base_policy_sha256,
        head_sha,
        expected_profile,
        trusted_producer_keys,
        allow_local_reuse,
    )
}

/// Enforce 5-part receipt reuse binding reusing an already-loaded `CheckContext`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn can_reuse_receipt_with_context(
    ctx: &mut CheckContext,
    label: &str,
    expected_argv: &Value,
    max_age: u64,
    base_policy: &Value,
    base_policy_sha256: &str,
    head_sha: Option<&str>,
    expected_profile: &str,
    trusted_producer_keys: &[String],
    allow_local_reuse: bool,
) -> Result<Option<Value>> {
    let checked = match check_with_context(ctx, label, max_age, Some(expected_argv), false) {
        Ok(v) => v,
        Err(_) => return Ok(None),
    };
    let receipt = &checked["receipt"];
    let manifest = &receipt["manifest"];

    // 1. Exact code binding (`head_sha` when known; `inventory_sha256` already checked by `check_with_context`).
    if let Some(expected_head) = head_sha {
        if manifest["head_sha"].as_str() != Some(expected_head) {
            return Ok(None);
        }
    }

    // 2. Exact base policy binding (`base_policy_sha256` + `parser_mode` + `junit_reports`).
    if manifest["base_policy_sha256"].as_str() != Some(base_policy_sha256) {
        return Ok(None);
    }
    let expected_parser = parse_policy_parser(base_policy, label)?.unwrap_or_else(|| "auto".into());
    if manifest["parser_mode"].as_str() != Some(expected_parser.as_str()) {
        return Ok(None);
    }
    let expected_junit_reports = parse_policy_junit_reports(base_policy, label)?;
    let recorded_junit_reports: Vec<String> = manifest
        .get("junit_reports")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    if recorded_junit_reports != expected_junit_reports {
        return Ok(None);
    }

    // 3. Exact command binding (`manifest.command == expected_argv`, already verified by `check_with_context`).
    if &manifest["command"] != expected_argv {
        return Ok(None);
    }

    // 4. Exact environment & execution profile binding.
    if manifest["execution_profile"].as_str() != Some(expected_profile) {
        return Ok(None);
    }
    if manifest["credential_scrubbing"].as_bool() != Some(true) {
        return Ok(None);
    }

    // 5. Trusted producer binding (`issuer_key`).
    let Some(issuer_key) = receipt["issuer_key"].as_str() else {
        return Ok(None);
    };
    let producer_trusted = if !trusted_producer_keys.is_empty() {
        trusted_producer_keys.iter().any(|k| k == issuer_key)
    } else {
        // Without explicit external producer keys, only allow reuse in local profile when explicitly requested.
        allow_local_reuse && expected_profile == "local"
    };
    if !producer_trusted {
        return Ok(None);
    }

    Ok(Some(checked))
}
/// Evidence may describe successful operational commands without test authority.
pub fn check_kind(
    root: &Path,
    label: &str,
    max_age: u64,
    expected: Option<&Value>,
    operational: bool,
) -> Result<Value> {
    check_kind_with_pqc(root, label, max_age, expected, operational, false)
}
/// Check test or operational evidence with optional CLI `--require-pqc-signatures`.
pub fn check_kind_with_pqc(
    root: &Path,
    label: &str,
    max_age: u64,
    expected: Option<&Value>,
    operational: bool,
    require_pqc: bool,
) -> Result<Value> {
    check_internal(
        root,
        label,
        max_age,
        expected,
        operational,
        None,
        require_pqc,
    )
}
fn parse_policy_parser(policy: &Value, label: &str) -> Result<Option<String>> {
    let Some(raw) = policy.get("parsers") else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    let map = raw
        .as_object()
        .ok_or_else(|| Error(2, "gate.json parsers must be an object".into()))?;
    let Some(v) = map.get(label) else {
        return Ok(None);
    };
    let mode = v
        .as_str()
        .ok_or_else(|| Error(2, "gate.json parser entry must be a string".into()))?;
    if !is_supported_parser(mode) {
        return store::fail(2, format!("invalid configured parser: {mode}"));
    }
    Ok(Some(mode.to_owned()))
}
fn check_internal(
    root: &Path,
    label: &str,
    max_age: u64,
    expected: Option<&Value>,
    operational: bool,
    policy_override: Option<&Value>,
    require_pqc_flag: bool,
) -> Result<Value> {
    if max_age == 0 || max_age > 5_256_000 {
        return store::fail(2, "receipt age must be 1..5256000 minutes");
    }
    let mut ctx = CheckContext::load(root, policy_override, require_pqc_flag)?;
    check_with_context(&mut ctx, label, max_age, expected, operational)
}

/// Verify a receipt label using a pre-loaded read-only `CheckContext`.
pub(crate) fn check_with_context(
    ctx: &mut CheckContext,
    label: &str,
    max_age: u64,
    expected: Option<&Value>,
    operational: bool,
) -> Result<Value> {
    if max_age == 0 || max_age > 5_256_000 {
        return store::fail(2, "receipt age must be 1..5256000 minutes");
    }
    let r = ctx
        .records
        .iter()
        .rev()
        .find(|v| v["label"] == label)
        .cloned()
        .ok_or_else(|| Error(5, format!("missing evidence: {label}")))?;
    let require_pqc = ctx.require_pqc;
    let verified_alg = {
        let (trusted, trusted_key) = ctx.load_trusted()?;
        if r.get("encoding").is_none() {
            if !verify_legacy(&r, trusted) {
                return store::fail(7, "altered or untrusted receipt");
            }
            if require_pqc {
                return store::fail(
                    7,
                    "legacy Ed25519 signature rejected by PQC policy; rotate key with 'kineti key rotate --apply'",
                );
            }
            return store::fail(6,"legacy signature is valid; exact legacy runtime/parser freshness is unsupported by this native installation, so it cannot authorize CI");
        } else {
            if r["receipt_version"] != 3 || r["encoding"] != "kineti-canonical-v2" {
                return store::fail(7, "altered or untrusted receipt");
            }
            let Some(pk) = trusted_key else {
                return store::fail(7, "altered or untrusted receipt");
            };
            match crypto::verify_canonical_v2_with_key(
                &r,
                pk,
                trusted,
                VerifyPolicy { require_pqc },
            ) {
                Ok(alg) => alg,
                Err("pqc_required") => {
                    return store::fail(
                        7,
                        "legacy Ed25519 signature rejected by PQC policy; rotate key with 'kineti key rotate --apply'",
                    );
                }
                Err(_) => return store::fail(7, "altered or untrusted receipt"),
            }
        }
    };
    let at_ns = store::parse_rfc3339_unix_nanos(
        r["at"]
            .as_str()
            .ok_or_else(|| Error(7, "missing timestamp".into()))?,
    )
    .ok_or_else(|| Error(7, "invalid timestamp".into()))?;
    let age = ((store::now_unix_nanos() - at_ns) / 1_000_000_000) as i64;
    if age < -60 || age > max_age as i64 * 60 {
        return store::fail(4, "receipt expired or future-dated");
    }
    let is_test = r["result_kind"] == "test";
    let base_ok = (is_test
        || operational && ["check", "package"].iter().any(|k| r["result_kind"] == *k))
        && r["outcome"] == "passed"
        && r["exit_code"] == 0
        && r["mutated_during_run"] == false
        && r["verification"]["status"] == "valid"
        && r["verification"]["truncated"] == false;
    if !base_ok {
        return store::fail(7, "receipt does not record supported passing test evidence");
    }
    if is_test {
        let has_inventory = r["verification"]["inventory"]
            .as_array()
            .is_some_and(|a| !a.is_empty());
        if !has_inventory {
            return store::fail(7, "receipt does not record supported passing test evidence");
        }
        let parser_name = r["verification"]["parser"].as_str().unwrap_or("");
        let (gate_min, gate_parser, gate_junit_reports) =
            if let Some(ref policy) = ctx.policy_override {
                (
                    crate::gate::parse_min_passed_value(policy, label)?,
                    parse_policy_parser(policy, label)?,
                    parse_policy_junit_reports(policy, label)?,
                )
            } else {
                (
                    configured_min_passed(&ctx.root, label)?,
                    configured_parser(&ctx.root, label)?,
                    configured_junit_reports(&ctx.root, label)?,
                )
            };
        match parser_name {
            "kineti-native-summary-v1" => {
                let allow_ignored = r["verification"]
                    .get("allow_ignored")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let receipt_min = r["verification"]
                    .get("min_passed")
                    .and_then(Value::as_u64)
                    .unwrap_or(1)
                    .max(1);
                let min_passed = receipt_min.max(gate_min.unwrap_or(1));
                let passed_ok = r["verification"]["passed"]
                    .as_u64()
                    .is_some_and(|p| p >= min_passed);
                let failed_ok = r["verification"]["failed"].as_u64() == Some(0);
                let skipped_ok = r["verification"]["skipped"]
                    .as_u64()
                    .is_some_and(|s| s == 0 || allow_ignored);
                if !(passed_ok && failed_ok && skipped_ok) {
                    return store::fail(
                        7,
                        "receipt does not record supported passing test evidence",
                    );
                }
            }
            "kineti-exit-code-v1" => {
                if r["verification"]["count_observed"] != false
                    || gate_min.is_some()
                    || !gate_junit_reports.is_empty()
                    || gate_parser.as_deref().is_some_and(|p| p != "exit-code")
                {
                    return store::fail(
                        7,
                        "receipt does not record supported passing test evidence",
                    );
                }
            }
            _ => {
                return store::fail(7, "receipt does not record supported passing test evidence");
            }
        }
    }
    let m = &r["manifest"];
    let argv = m["command"]
        .as_array()
        .ok_or_else(|| Error(7, "command array missing".into()))?
        .iter()
        .map(|v| {
            v.as_str()
                .map(String::from)
                .ok_or_else(|| Error(7, "command argument invalid".into()))
        })
        .collect::<Result<Vec<_>>>()?;
    let configured_owned = if expected.is_none() {
        ctx.cached_configured(label, is_test)?.cloned()
    } else {
        None
    };
    let expected = expected.or(configured_owned.as_ref());
    if argv.is_empty()
        || argv[0].is_empty()
        || argv.iter().any(|s| s.contains('\0'))
        || expected.is_some_and(|e| e != &m["command"])
    {
        return store::fail(7, "command does not match required exact argv");
    }
    let inventory_matches = {
        let snap = ctx.ensure_inventory()?;
        if let Some(expected_digest) = m.get("inventory_sha256") {
            let expected_digest = expected_digest
                .as_str()
                .ok_or_else(|| Error(7, "inventory_sha256 invalid".into()))?;
            if r["fingerprint"].as_str() != Some(expected_digest) {
                return store::fail(7, "receipt fingerprint mismatch");
            }
            let count_matches = match m.get("inventory_count") {
                Some(c) => c.as_u64() == Some(snap.count as u64),
                None => true,
            };
            snap.digest == expected_digest && count_matches
        } else if let Some(expected_inputs) = m.get("inputs") {
            &snap.value == expected_inputs
        } else {
            return store::fail(7, "manifest inventory missing");
        }
    };
    if !inventory_matches || ctx.cached_runtime(&argv)? != &m["runtime"] {
        return store::fail(4, "inputs or runtime changed");
    }
    for (k, v) in m["environment"]
        .as_object()
        .ok_or_else(|| Error(7, "environment missing".into()))?
    {
        if ctx.cached_env_digest(k)? != v.as_str().unwrap_or("") {
            return store::fail(4, format!("environment changed: {k}"));
        }
    }
    let regular_files = ctx.inventory.as_ref().map(|s| &s.regular_files);
    verify_declared_files(
        &ctx.root,
        &ctx.root_canon,
        &[
            &m["dependencies"],
            &m["artifacts"],
            &r["verification"]["inventory"],
        ],
        regular_files,
        &mut ctx.hash_buf,
    )?;
    Ok(json!({
        "status": if is_test { "fresh" } else { "operational" },
        "signature_valid": true,
        "signature_algorithm": verified_alg.as_str(),
        "pqc_signature": verified_alg.is_pqc(),
        "independent_test_execution": false,
        "gate_authorized": is_test,
        "receipt": r
    }))
}

// Test-only, thread-local syscall argument seams. None of this module or its
// call sites exist in the installed native executable. Tests label these as
// controlled altered-argument faults with real kernel returns, not natural faults.
#[cfg(all(test, unix))]
mod fault_proof {
    use super::*;
    use std::{cell::RefCell, os::fd::AsRawFd, sync::mpsc::SyncSender};
    pub(super) struct Plan {
        pub mode: String,
        pub ready: fs::File,
        pub pid: u32,
        pub descriptors: [i32; 2],
        pub injected: bool,
        pub observations: Vec<Value>,
        pub poll_calls: usize,
        pub interrupted_polls: usize,
        pub poll_enter: Option<SyncSender<()>>,
        pub cleanup_start: Option<Instant>,
        pub cleanup_pending_count: usize,
        pub cleanup_available: Option<Duration>,
    }
    thread_local! { static PLAN: RefCell<Option<Plan>> = const { RefCell::new(None) }; }
    pub(super) fn install(plan: Plan) {
        PLAN.with(|p| {
            assert!(p.borrow().is_none());
            *p.borrow_mut() = Some(plan);
        });
    }
    pub(super) fn take() -> Plan {
        PLAN.with(|p| p.borrow_mut().take().unwrap())
    }
    fn change(mode: &str) -> bool {
        PLAN.with(|p| {
            let mut p = p.borrow_mut();
            if let Some(plan) = p.as_mut() {
                if plan.mode == mode && !plan.injected {
                    plan.injected = true;
                    return true;
                }
            }
            false
        })
    }
    pub(super) fn after_spawn(execution: &Execution) -> std::io::Result<()> {
        PLAN.with(|p| {
            let mut p = p.borrow_mut();
            let Some(plan) = p.as_mut() else {
                return Ok(());
            };
            plan.pid = execution.child.id();
            plan.descriptors = [
                execution.out.as_ref().unwrap().as_raw_fd(),
                execution.err.as_ref().unwrap().as_raw_fd(),
            ];
            let mut event = libc::pollfd {
                fd: plan.ready.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            if unsafe { libc::poll(&mut event, 1, 2000) } != 1 {
                return Err(std::io::Error::other("live fixture readiness watchdog"));
            }
            let mut byte = [0u8];
            plan.ready.read_exact(&mut byte)?;
            if byte != *b"R" {
                return Err(std::io::Error::other("invalid live fixture readiness"));
            }
            let mut info = unsafe { std::mem::zeroed::<libc::siginfo_t>() };
            let rc = unsafe {
                libc::waitid(
                    libc::P_PID,
                    plan.pid as libc::id_t,
                    &mut info,
                    libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                )
            };
            if rc != 0 || unsafe { info.si_pid() } != 0 {
                return Err(std::io::Error::other(
                    "fault fixture was not live after readiness",
                ));
            }
            plan.observations
                .push(json!({"event":"live-child-ready","pid":plan.pid,"observed_group":unsafe { libc::getpgid(plan.pid as i32) },"supervisor_group":unsafe { libc::getpgrp() }}));
            Ok(())
        })
    }
    pub(super) fn setup_fd(fd: i32) -> i32 {
        if change("setup") {
            -1
        } else {
            fd
        }
    }
    pub(super) fn before_read(execution: &Execution) -> std::io::Result<()> {
        if change("read") {
            let directory = fs::File::open(std::env::current_dir()?)?;
            if unsafe {
                libc::dup2(
                    directory.as_raw_fd(),
                    execution.out.as_ref().unwrap().as_raw_fd(),
                )
            } < 0
            {
                return Err(std::io::Error::last_os_error());
            }
        }
        Ok(())
    }
    pub(super) fn wait_options(options: i32) -> i32 {
        if change("status") {
            -1
        } else {
            options
        }
    }
    pub(super) fn poll_fds(fds: &mut [libc::pollfd; 2]) {
        if change("poll-invalid") {
            fds[0].fd = i32::MAX;
        }
    }
    pub(super) fn poll_pointer(pointer: *mut libc::pollfd) -> *mut libc::pollfd {
        if change("poll-syscall") {
            std::ptr::null_mut()
        } else {
            pointer
        }
    }
    pub(super) fn enter_poll() {
        PLAN.with(|p| {
            if let Some(plan) = p.borrow_mut().as_mut() {
                plan.poll_calls += 1;
                if let Some(sender) = &plan.poll_enter {
                    let _ = sender.try_send(());
                }
            }
        });
    }
    pub(super) fn cleanup_started(deadline: Instant) {
        PLAN.with(|p| {
            if let Some(plan) = p.borrow_mut().as_mut() {
                let now = Instant::now();
                plan.cleanup_start = Some(now);
                plan.cleanup_available = Some(
                    Duration::from_secs(1)
                        .min((deadline + Duration::from_secs(1)).saturating_duration_since(now)),
                );
            }
        });
    }
    pub(super) fn cleanup_pending() {
        PLAN.with(|p| {
            if let Some(plan) = p.borrow_mut().as_mut() {
                plan.cleanup_pending_count += 1;
            }
        });
    }
    pub(super) fn poll_again() -> bool {
        let repeated = PLAN.with(|p| {
            p.borrow()
                .as_ref()
                .is_some_and(|plan| plan.mode == "poll-again-deadline")
        });
        if repeated || change("poll-again") {
            PLAN.with(|p| {
                let mut p = p.borrow_mut(); let plan = p.as_mut().unwrap(); plan.injected = true;
                if plan.observations.len() < 32 { plan.observations.push(json!({"syscall":"poll","errno":libc::EAGAIN,"origin":"injected return, not kernel allocation pressure"})); }
            });
            true
        } else {
            false
        }
    }
    pub(super) fn observe_poll_invalid() {
        PLAN.with(|p| {
            if let Some(plan) = p.borrow_mut().as_mut() {
                plan.observations
                    .push(json!({"syscall":"poll","revents":"POLLNVAL"}));
            }
        });
    }
    pub(super) fn observe_error(syscall: &str, error: &std::io::Error) {
        PLAN.with(|p| { if let Some(plan) = p.borrow_mut().as_mut() {
            if plan.observations.len() < 32 { plan.observations.push(json!({"syscall":syscall,"errno":error.raw_os_error(),"diagnostic":error.to_string()})); }
            if syscall == "poll" && error.kind() == std::io::ErrorKind::Interrupted { plan.interrupted_polls += 1; }
        } });
    }
}

#[cfg(all(test, unix))]
mod supervision_tests {
    use super::*;
    use std::{io::Write, os::fd::AsRawFd, sync::mpsc};

    use crate::test_util::TestFixture;

    struct Fixture(TestFixture);
    impl Fixture {
        fn new() -> Self {
            Self(TestFixture::with_runner_dir())
        }
    }
    impl std::ops::Deref for Fixture {
        type Target = Path;
        fn deref(&self) -> &Self::Target {
            &self.0 .0
        }
    }
    fn shell(root: &Path, text: &str, timeout: u64) -> (Option<i32>, String, bool) {
        execute(root, &["/bin/sh".into(), "-c".into(), text.into()], timeout).unwrap()
    }
    // This is a test executable fixture, never a production CLI flag. Two
    // project-local FIFOs supply readiness/release and an independent watchdog.
    #[cfg(unix)]
    #[test]
    fn controlled_holder_fixture() {
        let root = std::env::current_dir().unwrap();
        let Ok(mode) = fs::read_to_string(root.join(".kineti/holder-mode")) else {
            return;
        };
        let ready = fs::OpenOptions::new()
            .write(true)
            .open(root.join(".kineti/ready"))
            .unwrap();
        let release = fs::OpenOptions::new()
            .read(true)
            .open(root.join(".kineti/release"))
            .unwrap();
        if mode == "eof-first" {
            unsafe {
                libc::close(1);
                libc::close(2);
                libc::write(ready.as_raw_fd(), b"R".as_ptr().cast(), 1);
                let mut poll = libc::pollfd {
                    fd: release.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                libc::poll(&mut poll, 1, 4000);
                libc::_exit(0);
            }
        }
        let mut handshake = [0; 2];
        assert_eq!(unsafe { libc::pipe(handshake.as_mut_ptr()) }, 0);
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0);
        if pid == 0 {
            // Only async-signal-safe libc operations after fork in this threaded
            // test executable. No allocator, std destructor, or test harness exit.
            unsafe {
                libc::close(handshake[0]);
                if mode.starts_with("escaped") && libc::setsid() < 0 {
                    libc::_exit(91);
                }
                if mode == "escaped-out" {
                    libc::close(2);
                }
                libc::write(handshake[1], b"R".as_ptr().cast(), 1);
                libc::close(handshake[1]);
                libc::write(ready.as_raw_fd(), b"R".as_ptr().cast(), 1);
                let mut poll = libc::pollfd {
                    fd: release.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                libc::poll(&mut poll, 1, 4000);
                libc::_exit(0);
            }
        }
        let mut byte = [0u8];
        unsafe {
            libc::close(handshake[1]);
            assert_eq!(libc::read(handshake[0], byte.as_mut_ptr().cast(), 1), 1);
            libc::close(handshake[0]);
        }
        assert_eq!(&byte, b"R");
        std::process::exit(0);
    }
    fn controlled(
        mode: &str,
        release_after: Option<Duration>,
    ) -> (Result<(Option<i32>, String, bool)>, Duration) {
        use std::os::unix::{ffi::OsStrExt, fs::OpenOptionsExt};
        let p = Fixture::new();
        fs::write(p.0.join(".kineti/holder-mode"), mode).unwrap();
        for name in ["ready", "release"] {
            let name =
                std::ffi::CString::new(p.0.join(".kineti").join(name).as_os_str().as_bytes())
                    .unwrap();
            assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        }
        let mut ready = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(p.0.join(".kineti/ready"))
            .unwrap();
        let mut release_fifo = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(p.0.join(".kineti/release"))
            .unwrap();
        let (release, wait_release) = mpsc::channel();
        let controller = std::thread::spawn(move || {
            let mut poll = libc::pollfd {
                fd: ready.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            assert_eq!(
                unsafe { libc::poll(&mut poll, 1, 5000) },
                1,
                "fixture readiness watchdog"
            );
            let mut byte = [0];
            ready.read_exact(&mut byte).unwrap();
            assert_eq!(&byte, b"R");
            let _ = wait_release.recv_timeout(release_after.unwrap_or(Duration::from_secs(3)));
            release_fifo.write_all(b"Q").unwrap();
        });
        let start = Instant::now();
        let result = execute(
            &p.0,
            &[
                std::env::current_exe()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
                "--exact".into(),
                "receipt::supervision_tests::controlled_holder_fixture".into(),
                "--nocapture".into(),
            ],
            1,
        );
        let elapsed = start.elapsed();
        let _ = release.send(());
        controller.join().unwrap();
        (result, elapsed)
    }
    #[test]
    fn leader_exit_and_eof_are_both_required_before_deadline() {
        for mode in ["escaped-both", "escaped-out", "same-group", "eof-first"] {
            let (result, elapsed) = controlled(mode, None);
            match result {
                Ok((exit, output, _)) => {
                    assert_eq!(exit, None, "{mode}: {output}");
                    assert!(output.contains("deadline expired"), "{mode}: {output}");
                }
                Err(error) => {
                    assert_eq!(error.0, 3, "{mode}: {error}");
                    assert!(error.1.contains("cleanup unconfirmed"), "{mode}: {error}");
                }
            }
            assert!(elapsed >= Duration::from_secs(1), "{mode}: {elapsed:?}");
            assert!(elapsed < Duration::from_millis(2300), "{mode}: {elapsed:?}");
        }
        let (result, elapsed) = controlled("escaped-both", Some(Duration::from_millis(80)));
        let (exit, _, truncated) = result.unwrap();
        assert_eq!(exit, Some(0));
        assert!(!truncated);
        assert!(elapsed < Duration::from_secs(1));
    }
    #[test]
    fn completed_output_preserves_exit_utf8_assembly_and_caps() {
        let p = Fixture::new();
        assert_eq!(shell(&p.0, "exit 17", 2), (Some(17), "\n".into(), false));
        assert_eq!(shell(&p.0, "kill -TERM $$", 2).0, None);
        assert_eq!(
            shell(&p.0, "printf '\\377'; printf err >&2", 2),
            (Some(0), "\u{fffd}\nerr".into(), false)
        );
        assert_eq!(
            execute(&p.0, &["./definitely-missing".into()], 1)
                .unwrap()
                .0,
            Some(127)
        );
        for bytes in [8_000_000usize, 8_000_001] {
            let command = format!("dd if=/dev/zero bs={bytes} count=1 2>/dev/null & dd if=/dev/zero bs={bytes} count=1 1>&2 2>/dev/null; wait");
            let (exit, output, truncated) = shell(&p.0, &command, 10);
            assert_eq!(exit, Some(0));
            assert_eq!(output.len(), 16_000_001);
            assert_eq!(truncated, bytes > 8_000_000);
            assert!(output.as_bytes()[..8_000_000].iter().all(|b| *b == 0));
            assert_eq!(output.as_bytes()[8_000_000], b'\n');
            assert!(output.as_bytes()[8_000_001..].iter().all(|b| *b == 0));
        }
    }
    #[test]
    fn noisy_streams_cannot_starve_deadline() {
        let p = Fixture::new();
        let start = Instant::now();
        let (exit, output, _) = shell(&p.0, "while :; do printf out; printf err >&2; done", 1);
        assert_eq!(exit, None);
        assert!(output.contains("out"));
        assert!(output.contains("err"));
        assert!(start.elapsed() < Duration::from_millis(2300));
    }
    #[cfg(unix)]
    #[test]
    fn cleanup_reaps_direct_child_and_lost_ownership_never_signals() {
        use std::os::unix::process::CommandExt;
        let p = Fixture::new();
        let mut child = Command::new("/bin/sh")
            .args(["-c", "exec sleep 5"])
            .current_dir(&p.0)
            .process_group(0)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut execution = Execution {
            out: child.stdout.take(),
            err: child.stderr.take(),
            child,
            owned: true,
            deadline: Instant::now() + Duration::from_secs(2),
        };
        let pid = execution.child.id() as i32;
        execution.cleanup(true).unwrap();
        assert!(!execution.owned);
        assert_eq!(
            unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) },
            -1
        );
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ECHILD)
        );
        assert!(execution.signal_group().is_err());
        let mut child = Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .process_group(0)
            .spawn()
            .unwrap();
        child.wait().unwrap();
        let mut lost = Execution {
            child,
            out: None,
            err: None,
            owned: true,
            deadline: Instant::now() + Duration::from_secs(2),
        };
        assert_eq!(
            lost.status_ready().unwrap_err().raw_os_error(),
            Some(libc::ECHILD)
        );
        assert!(!lost.owned);
        assert!(lost.signal_group().is_err());
        let error = lost.cleanup(true).unwrap_err();
        assert_eq!(error.0, 3);
        assert!(error.1.contains("cleanup unconfirmed"));
    }
    #[cfg(unix)]
    #[test]
    fn pending_interrupted_and_failed_reads_are_not_eof() {
        struct Reads(Vec<std::io::Result<usize>>);
        impl Read for Reads {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                self.0.remove(0)
            }
        }
        for error in [libc::EAGAIN, libc::EINTR] {
            let mut capture = Capture::default();
            let mut reads = Reads(vec![
                Err(std::io::Error::from_raw_os_error(error)),
                Err(std::io::Error::from_raw_os_error(libc::EAGAIN)),
            ]);
            drain(&mut reads, &mut capture).unwrap();
            assert!(!capture.eof);
        }
        let mut capture = Capture::default();
        assert!(drain(
            &mut Reads(vec![Err(std::io::Error::from_raw_os_error(libc::EBADF))]),
            &mut capture
        )
        .is_err());
        assert!(!capture.eof);
        assert!(nonblocking(-1, Instant::now() + Duration::from_secs(1)).is_err());
        let (mut reader, _writer) = std::os::unix::net::UnixStream::pair().unwrap();
        nonblocking(reader.as_raw_fd(), Instant::now() + Duration::from_secs(1)).unwrap();
        drain(&mut reader, &mut capture).unwrap();
        assert!(!capture.eof);
    }
    #[cfg(unix)]
    #[test]
    fn invalid_poll_descriptor_is_a_capture_error() {
        let mut limit = unsafe { std::mem::zeroed::<libc::rlimit>() };
        assert_eq!(
            unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) },
            0
        );
        let fd = i32::MAX;
        assert!(
            limit.rlim_cur < fd as libc::rlim_t,
            "test requires a provably out-of-range descriptor"
        );
        let error = poll_outputs(fd, -1, &Capture::default(), &Capture::default(), 0).unwrap_err();
        assert!(error.to_string().contains("invalid output descriptor"));
    }
    extern "C" fn interrupt_handler(_: i32) {}
    #[cfg(unix)]
    #[test]
    fn live_fault_supervision_fixture() {
        use std::{
            os::unix::{ffi::OsStrExt, fs::OpenOptionsExt},
            sync::{
                atomic::{AtomicBool, Ordering},
                Arc,
            },
        };
        let root = std::env::current_dir().unwrap();
        let Ok(mode) = fs::read_to_string(root.join(".kineti/live-fault-mode")) else {
            return;
        };
        let fifo =
            std::ffi::CString::new(root.join(".kineti/live-ready").as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let ready = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(root.join(".kineti/live-ready"))
            .unwrap();
        let (sender, receiver) = mpsc::sync_channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let signaler = if mode == "eintr" {
            let mut action = unsafe { std::mem::zeroed::<libc::sigaction>() };
            action.sa_sigaction = interrupt_handler as *const () as usize;
            unsafe {
                libc::sigemptyset(&mut action.sa_mask);
                assert_eq!(
                    libc::sigaction(libc::SIGUSR1, &action, std::ptr::null_mut()),
                    0
                );
            }
            // POSIX thread IDs can target another live thread. Carry the opaque
            // ID as an address-sized value across this test sender; musl uses a
            // raw pointer typedef. The target stays alive until the sender joins.
            let target = unsafe { libc::pthread_self() } as usize;
            let stopped = stop.clone();
            Some(std::thread::spawn(move || {
                receiver.recv_timeout(Duration::from_secs(3)).unwrap();
                let until = Instant::now() + Duration::from_secs(3);
                let mut count = 0;
                while !stopped.load(Ordering::Relaxed) && Instant::now() < until {
                    assert_eq!(
                        unsafe { libc::pthread_kill(target as libc::pthread_t, libc::SIGUSR1) },
                        0
                    );
                    count += 1;
                    std::thread::sleep(Duration::from_micros(300));
                }
                count
            }))
        } else {
            drop(receiver);
            None
        };
        fault_proof::install(fault_proof::Plan {
            mode: mode.clone(),
            ready,
            pid: 0,
            descriptors: [-1; 2],
            injected: false,
            observations: vec![],
            poll_calls: 0,
            interrupted_polls: 0,
            poll_enter: if mode == "eintr" { Some(sender) } else { None },
            cleanup_start: None,
            cleanup_pending_count: 0,
            cleanup_available: None,
        });
        let script = if mode == "poll-again" {
            "printf R > .kineti/live-ready; /bin/sleep 0.1"
        } else {
            "printf R > .kineti/live-ready; exec /bin/sleep 20"
        };
        let start = Instant::now();
        let result = execute(&root, &["/bin/sh".into(), "-c".into(), script.into()], 1);
        let elapsed = start.elapsed();
        stop.store(true, Ordering::Relaxed);
        let sent = signaler.map(|thread| thread.join().unwrap()).unwrap_or(0);
        let plan = fault_proof::take();
        let mut status = 0;
        let reaped = unsafe { libc::waitpid(plan.pid as i32, &mut status, libc::WNOHANG) } == -1
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ECHILD);
        let closed = plan.descriptors.iter().all(|fd| unsafe { libc::fcntl(*fd, libc::F_GETFD) } == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EBADF));
        let result_json = match &result {
            Ok((code, output, truncated)) => {
                json!({"exit":code,"output":output,"truncated":truncated})
            }
            Err(error) => json!({"error_code":error.0,"diagnostic":error.1}),
        };
        let observation = json!({"mode":mode,"result":result_json,"elapsed_seconds":elapsed.as_secs_f64(),"pid":plan.pid,"direct_child_reaped":reaped,"owned_descriptors_closed":closed,"poll_calls":plan.poll_calls,"kernel_interrupted_polls":plan.interrupted_polls,"directed_signals_sent":sent,"observations":plan.observations,"scope":"real live child; deliberate test-only syscall arguments except genuine directed-signal poll EINTR"});
        fs::write(
            root.join(".kineti/fault-observation.json"),
            observation.to_string(),
        )
        .unwrap();
        println!("live-fault-observation: {observation}");
        assert!(reaped && closed, "{observation}");
        assert!(elapsed < Duration::from_millis(2300), "{observation}");
        if mode == "poll-again" {
            assert_eq!(
                result.unwrap().0,
                Some(0),
                "pending poll EAGAIN must allow subsequent genuine completion"
            );
        } else {
            let (exit, output, _) = result.unwrap();
            assert_eq!(exit, None, "{observation}");
            if mode == "eintr" {
                assert!(
                    plan.interrupted_polls > 0,
                    "no kernel EINTR observed: {observation}"
                );
                assert!(elapsed >= Duration::from_secs(1));
                assert!(output.contains("deadline expired"));
            } else if mode == "poll-again-deadline" {
                assert!(
                    plan.injected && plan.poll_calls > 1 && plan.poll_calls < 2000,
                    "{observation}"
                );
                assert!(elapsed >= Duration::from_secs(1) && output.contains("deadline expired"));
            } else {
                assert!(plan.injected);
                assert!(output.contains("capture failed"));
                let (syscall, errno) = match mode.as_str() {
                    "setup" => ("fcntl", libc::EBADF),
                    "read" => ("read", libc::EISDIR),
                    "status" => ("waitid", libc::EINVAL),
                    "poll-syscall" => ("poll", libc::EFAULT),
                    "poll-invalid" => ("poll", 0),
                    _ => panic!("unknown fault mode"),
                };
                assert!(
                    plan.observations.iter().any(|v| v["syscall"] == syscall
                        && if mode == "poll-invalid" {
                            v["revents"] == "POLLNVAL"
                        } else {
                            v["errno"] == errno
                        }),
                    "{observation}"
                );
            }
        }
    }
    fn isolated_proof(mode: &str) -> Value {
        use std::os::unix::process::CommandExt;
        let p = Fixture::new();
        fs::write(p.0.join(".kineti/live-fault-mode"), mode).unwrap();
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                if mode == "cleanup-unconfirmed" {
                    "receipt::supervision_tests::real_group_loss_cleanup_fixture"
                } else {
                    "receipt::supervision_tests::live_fault_supervision_fixture"
                },
                "--nocapture",
            ])
            .current_dir(&p.0)
            .process_group(0)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            if child.try_wait().unwrap().is_some() {
                break;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("independent live-fault watchdog: {mode}");
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let output = child.wait_with_output().unwrap();
        let record =
            fs::read_to_string(p.0.join(".kineti/fault-observation.json")).unwrap_or_default();
        println!("isolated-{mode}: {record}");
        assert!(
            output.status.success(),
            "{mode}: {} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_str(&record).unwrap()
    }
    #[test]
    fn live_syscall_faults_fail_closed_and_reap_owned_child() {
        for mode in ["setup", "read", "poll-invalid", "poll-syscall", "status"] {
            isolated_proof(mode);
        }
    }
    #[test]
    fn genuine_directed_signal_interrupts_live_poll_without_extending_deadline() {
        isolated_proof("eintr");
    }
    #[test]
    fn transient_poll_eagain_remains_pending_for_live_completion() {
        isolated_proof("poll-again");
    }

    #[test]
    fn repeated_poll_eagain_cannot_reset_deadline_or_busy_loop() {
        isolated_proof("poll-again-deadline");
    }

    #[cfg(unix)]
    #[test]
    fn group_loss_leader_fixture() {
        let root = std::env::current_dir().unwrap();
        if !root.join(".kineti/group-loss-mode").exists() {
            return;
        }
        let ready = fs::OpenOptions::new()
            .write(true)
            .open(root.join(".kineti/live-ready"))
            .unwrap();
        let release = fs::File::open(root.join(".kineti/group-release")).unwrap();
        unsafe {
            assert_eq!(libc::getpgrp(), libc::getpid());
            let supervisor_group = libc::getpgid(libc::getppid());
            assert!(supervisor_group > 0 && supervisor_group != libc::getpid());
            assert_eq!(libc::setpgid(0, supervisor_group), 0);
            assert_eq!(libc::getpgrp(), supervisor_group);
            assert_eq!(libc::write(ready.as_raw_fd(), b"R".as_ptr().cast(), 1), 1);
            let mut event = libc::pollfd {
                fd: release.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // Independent lifetime if supervisor/regression test malfunctions.
            libc::poll(&mut event, 1, 5000);
        }
        std::process::exit(0);
    }
    #[cfg(unix)]
    #[test]
    fn real_group_loss_cleanup_fixture() {
        use std::os::unix::{ffi::OsStrExt, fs::OpenOptionsExt};
        let root = std::env::current_dir().unwrap();
        let Ok(mode) = fs::read_to_string(root.join(".kineti/live-fault-mode")) else {
            return;
        };
        if mode != "cleanup-unconfirmed" {
            return;
        }
        fs::write(root.join(".kineti/group-loss-mode"), b"fixture only").unwrap();
        for name in ["live-ready", "group-release"] {
            let name =
                std::ffi::CString::new(root.join(".kineti").join(name).as_os_str().as_bytes())
                    .unwrap();
            assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        }
        let ready = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(root.join(".kineti/live-ready"))
            .unwrap();
        let mut release = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(root.join(".kineti/group-release"))
            .unwrap();
        fault_proof::install(fault_proof::Plan {
            mode: mode.clone(),
            ready,
            pid: 0,
            descriptors: [-1; 2],
            injected: false,
            observations: vec![],
            poll_calls: 0,
            interrupted_polls: 0,
            poll_enter: None,
            cleanup_start: None,
            cleanup_pending_count: 0,
            cleanup_available: None,
        });
        let start = Instant::now();
        let result = execute(
            &root,
            &[
                std::env::current_exe()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned(),
                "--exact".into(),
                "receipt::supervision_tests::group_loss_leader_fixture".into(),
                "--nocapture".into(),
            ],
            1,
        );
        let elapsed = start.elapsed();
        let plan = fault_proof::take();
        let cleanup_elapsed = plan.cleanup_start.unwrap().elapsed();
        let mut status = 0;
        let pending = unsafe { libc::waitpid(plan.pid as i32, &mut status, libc::WNOHANG) } == 0;
        let closed = plan.descriptors.iter().all(|fd| unsafe { libc::fcntl(*fd, libc::F_GETFD) } == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EBADF));
        // The known direct child is still waitable: release it through the FIFO,
        // then reap this exact owned PID. Never signal the supervisor's group.
        release.write_all(b"Q").unwrap();
        let until = Instant::now() + Duration::from_secs(2);
        let mut reaped = false;
        while Instant::now() < until {
            let waited = unsafe { libc::waitpid(plan.pid as i32, &mut status, libc::WNOHANG) };
            if waited == plan.pid as i32 {
                reaped = true;
                break;
            }
            assert_eq!(waited, 0);
            std::thread::sleep(Duration::from_millis(5));
        }
        let error = result.unwrap_err();
        let observation = json!({"mode":mode,"error_code":error.0,"diagnostic":error.1,"elapsed_seconds":elapsed.as_secs_f64(),"cleanup_elapsed_seconds":cleanup_elapsed.as_secs_f64(),"cleanup_available_seconds":plan.cleanup_available.unwrap().as_secs_f64(),"pending_after_helper":pending,"independently_released_and_reaped":reaped,"owned_descriptors_closed":closed,"cleanup_pending_count":plan.cleanup_pending_count,"observations":plan.observations,"fault_origin":"actual child changed its own group; actual waitpid remained pending; no injected syscall result","scope":"not kernel refusal after successful SIGKILL; not escaped-process containment"});
        fs::write(
            root.join(".kineti/fault-observation.json"),
            observation.to_string(),
        )
        .unwrap();
        println!("group-loss-observation: {observation}");
        assert_eq!(error.0, 3);
        assert!(error.1.contains("cleanup unconfirmed") && error.1.contains(&plan.pid.to_string()));
        assert!(
            pending && reaped && closed && plan.cleanup_pending_count > 1,
            "{observation}"
        );
        assert!(
            elapsed >= Duration::from_millis(1900) && elapsed < Duration::from_millis(2400),
            "{observation}"
        );
        assert!(
            cleanup_elapsed + Duration::from_millis(10) >= plan.cleanup_available.unwrap()
                && cleanup_elapsed < Duration::from_millis(1300),
            "{observation}"
        );
        assert!(!plan.injected);
        assert!(plan
            .observations
            .iter()
            .any(|v| v["event"] == "live-child-ready"
                && v["observed_group"] == v["supervisor_group"]
                && v["observed_group"] != plan.pid));
        assert!(plan.observations.iter().any(|v| v["syscall"] == "killpg"
            && (v["errno"] == libc::ESRCH || v["errno"] == libc::EPERM)));
    }
    #[test]
    fn actual_group_loss_keeps_child_pending_for_full_cleanup_bound() {
        isolated_proof("cleanup-unconfirmed");
    }

    extern "C" fn child_signal_handler(_: i32) {}
    #[cfg(unix)]
    #[test]
    fn unsupported_sigchld_fixture() {
        let root = std::env::current_dir().unwrap();
        let Ok(mode) = fs::read_to_string(root.join(".kineti/sigchld-mode")) else {
            return;
        };
        let mut action = unsafe { std::mem::zeroed::<libc::sigaction>() };
        action.sa_sigaction = match mode.as_str() {
            "ignore" => libc::SIG_IGN,
            "handler" => child_signal_handler as *const () as usize,
            "no-wait" => libc::SIG_DFL,
            _ => panic!("unknown fixture mode"),
        };
        if mode == "no-wait" {
            action.sa_flags = libc::SA_NOCLDWAIT;
        }
        unsafe {
            libc::sigemptyset(&mut action.sa_mask);
            assert_eq!(
                libc::sigaction(libc::SIGCHLD, &action, std::ptr::null_mut()),
                0
            );
        }
        let error = execute(
            &root,
            &[
                "/bin/sh".into(),
                "-c".into(),
                "printf forbidden > .kineti/forbidden".into(),
            ],
            1,
        )
        .unwrap_err();
        assert_eq!(error.0, 3);
        assert!(error.1.contains("SIGCHLD"));
        assert!(!root.join(".kineti/forbidden").exists());
    }
    #[test]
    fn non_waitable_and_custom_sigchld_dispositions_deny_before_spawn() {
        for mode in ["ignore", "no-wait", "handler"] {
            let p = Fixture::new();
            fs::write(p.0.join(".kineti/sigchld-mode"), mode).unwrap();
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "receipt::supervision_tests::unsupported_sigchld_fixture",
                    "--nocapture",
                ])
                .current_dir(&p.0)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{mode}: {} {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(!p.0.join(".kineti/forbidden").exists());
        }
    }
}

#[cfg(test)]
mod parser_and_signing_tests {
    use super::*;

    use crate::test_util::TestFixture;

    struct Fixture(TestFixture);
    impl Fixture {
        fn new() -> Self {
            let fx = TestFixture::with_runner_dir();
            store::write(
                &fx.0.join(".kineti/state.json"),
                &json!({"root_goal": "Receipt parser and signing test"}),
            )
            .unwrap();
            fx.write("test.txt", "fixture");
            Self(fx)
        }
    }
    impl std::ops::Deref for Fixture {
        type Target = Path;
        fn deref(&self) -> &Self::Target {
            &self.0 .0
        }
    }

    #[test]
    fn summary_parses_multi_suite_bun_and_cargo_with_strict_modes() {
        assert_eq!(
            summary("2 pass\n0 fail\n\n1 pass\n1 fail\n", "bun"),
            Some((3, 1, 0))
        );
        assert_eq!(
            summary("2 pass\n0 fail\n1 skip\n1 pass\n0 fail\n2 skip\n", "auto"),
            Some((3, 0, 3))
        );
        assert_eq!(summary("2 fail\n", "bun"), Some((0, 2, 0)));
        assert_eq!(summary("all good\n", "auto"), None);
        assert_eq!(summary("1 pass\n0 fail\n", "cargo"), None);
        assert_eq!(
            summary(
                "test result: ok. 2 passed; 0 failed; 1 ignored\ntest result: ok. 3 passed; 0 failed; 0 ignored\n",
                "cargo"
            ),
            Some((5, 0, 1))
        );
        assert_eq!(
            summary("test result: ok. 2 passed; 0 failed; 0 ignored\n", "bun"),
            None
        );
    }

    #[test]
    fn sign_object_and_verify_object_signature_round_trip() {
        let f = Fixture::new();
        let mut audit = json!({
            "schema": "kineti-pr-audit-v1",
            "verdict": "passed",
            "findings": [],
        });
        let sig = sign_object(&f.0, &mut audit).unwrap();
        assert!(!sig.is_empty());
        assert_eq!(audit["encoding"], "kineti-canonical-v2");
        let trusted = fs::read_to_string(f.0.join(".kineti/evidence-issuer.pem")).unwrap();
        assert!(verify_object_signature(&audit, &trusted));

        let mut tampered = audit.clone();
        tampered["verdict"] = json!("blocked");
        assert!(!verify_object_signature(&tampered, &trusted));
        assert!(!verify_object_signature(&audit, "untrusted-key"));
    }

    #[cfg(unix)]
    #[test]
    fn resolve_uses_project_root_for_relative_executable() {
        let f = Fixture::new();
        let script_dir = f.0.join("scripts");
        fs::create_dir_all(&script_dir).unwrap();
        let script = script_dir.join("check.sh");
        fs::write(&script, "#!/bin/sh\nexit 0\n").unwrap();
        let resolved = resolve(&f.0, "./scripts/check.sh").unwrap();
        assert_eq!(resolved, script.canonicalize().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn two_tier_parsers_and_constant_size_receipts_enforce_policy() {
        let f = Fixture::new();

        // Invalid parser is rejected before execution with exit 2.
        let err = run(
            &f.0,
            Run {
                label: "bad-parser".into(),
                argv: vec!["/bin/sh".into(), "-c".into(), "exit 0".into()],
                tests: vec!["test.txt".into()],
                timeout: 5,
                kind: "test".into(),
                parser: "nope".into(),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(err.0, 2);

        // Multi-suite bun failure in suite 2 must fail even with exit 0.
        let err = run(
            &f.0,
            Run {
                label: "bun-multi".into(),
                argv: vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    "printf '2 pass\\n0 fail\\n1 pass\\n1 fail\\n'".into(),
                ],
                tests: vec!["test.txt".into()],
                timeout: 5,
                kind: "test".into(),
                parser: "bun".into(),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(err.0, 1);

        // Ignored rust tests fail by default, pass with allow_ignored, and respect min_passed.
        let err = run(
            &f.0,
            Run {
                label: "cargo-ign".into(),
                argv: vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    "printf 'test result: ok. 2 passed; 0 failed; 1 ignored\\n'".into(),
                ],
                tests: vec!["test.txt".into()],
                timeout: 5,
                kind: "test".into(),
                parser: "cargo".into(),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(err.0, 1);

        let err = run(
            &f.0,
            Run {
                label: "cargo-min".into(),
                argv: vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    "printf 'test result: ok. 2 passed; 0 failed; 1 ignored\\n'".into(),
                ],
                tests: vec!["test.txt".into()],
                timeout: 5,
                kind: "test".into(),
                parser: "cargo".into(),
                allow_ignored: true,
                min_passed: Some(3),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(err.0, 1);

        let r = run(
            &f.0,
            Run {
                label: "cargo-ok".into(),
                argv: vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    "printf 'test result: ok. 2 passed; 0 failed; 1 ignored\\n'".into(),
                ],
                tests: vec!["test.txt".into()],
                timeout: 5,
                kind: "test".into(),
                parser: "cargo".into(),
                allow_ignored: true,
                min_passed: Some(2),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(r["manifest"].get("inputs").is_none());
        assert!(r["manifest"]["inventory_sha256"].is_string());
        assert!(r["manifest"]["inventory_count"].is_u64());
        assert_eq!(r["verification"]["parser"], "kineti-native-summary-v1");
        assert_eq!(r["verification"]["count_observed"], true);
        assert!(check(&f.0, "cargo-ok", 60, None).is_ok());

        // Exit-code mode succeeds on exit 0 with no test counts and records count_observed: false.
        let r = run(
            &f.0,
            Run {
                label: "pytest-exit".into(),
                argv: vec!["/bin/sh".into(), "-c".into(), "printf 'ok\\n'".into()],
                tests: vec!["test.txt".into()],
                timeout: 5,
                kind: "test".into(),
                parser: "exit-code".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(r["verification"]["parser"], "kineti-exit-code-v1");
        assert_eq!(r["verification"]["count_observed"], false);
        assert_eq!(r["verification"]["passed"], Value::Null);
        assert!(check(&f.0, "pytest-exit", 60, None).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn summary_parses_junit_xml_suites_and_rejects_malformed() {
        let single = r#"<testsuite name="pytest" tests="5" errors="0" failures="0" skipped="0"></testsuite>"#;
        assert_eq!(summary(single, "junit"), Some((5, 0, 0)));
        assert_eq!(summary(single, "auto"), Some((5, 0, 0)));

        let multi = r#"
<testsuites tests="10" failures="2" errors="1" skipped="1">
  <testsuite name="a" tests="4" failures="0" errors="0" skipped="0"/>
  <testsuite name="b" tests="6" failures="1" errors="1" skipped="1"/>
</testsuites>"#;
        assert_eq!(summary(multi, "junit"), Some((7, 2, 1)));

        let root_only = r#"<testsuites tests="3" failures="0" errors="0" disabled="1"/>"#;
        assert_eq!(summary(root_only, "junit"), Some((2, 0, 1)));

        // Malformed: failures + skipped > tests
        let invalid = r#"<testsuite tests="1" failures="2" errors="0" skipped="0"/>"#;
        assert_eq!(summary(invalid, "junit"), None);
        assert_eq!(summary("plain text", "junit"), None);

        let f = Fixture::new();
        let r = run(
            &f.0,
            Run {
                label: "junit-ok".into(),
                argv: vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    "printf '<testsuite name=\"py\" tests=\"3\" failures=\"0\" errors=\"0\" skipped=\"0\"/>\\n'".into(),
                ],
                tests: vec!["test.txt".into()],
                timeout: 5,
                kind: "test".into(),
                parser: "junit".into(),
                min_passed: Some(3),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(r["verification"]["parser"], "kineti-native-summary-v1");
        assert_eq!(r["verification"]["count_observed"], true);
        assert_eq!(r["verification"]["passed"], 3);
        assert!(check(&f.0, "junit-ok", 60, None).is_ok());

        // Zero tests in JUnit XML fails min_passed >= 1.
        let err = run(
            &f.0,
            Run {
                label: "junit-zero".into(),
                argv: vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    "printf '<testsuite tests=\"0\" failures=\"0\" errors=\"0\" skipped=\"0\"/>\\n'".into(),
                ],
                tests: vec!["test.txt".into()],
                timeout: 5,
                kind: "test".into(),
                parser: "junit".into(),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(err.0, 1);
    }

    #[test]
    fn summary_parses_maven_surefire_without_double_counting_per_class() {
        let single_module = "\
[INFO] Running com.example.AuthTest
[INFO] Tests run: 3, Failures: 0, Errors: 0, Skipped: 0, Time elapsed: 0.012 s -- in com.example.AuthTest
[INFO] Running com.example.UserTest
[INFO] Tests run: 2, Failures: 0, Errors: 0, Skipped: 1, Time elapsed: 0.005 s -- in com.example.UserTest
[INFO]
[INFO] Results:
[INFO]
[INFO] Tests run: 5, Failures: 0, Errors: 0, Skipped: 1
";
        assert_eq!(summary(single_module, "maven"), Some((4, 0, 1)));
        assert_eq!(summary(single_module, "auto"), Some((4, 0, 1)));

        let multi_module = "\
[INFO] Tests run: 9, Failures: 0, Errors: 0, Skipped: 0
[ERROR] Tests run: 5, Failures: 1, Errors: 1, Skipped: 1
";
        assert_eq!(summary(multi_module, "maven"), Some((11, 2, 1)));

        let invalid = "[INFO] Tests run: 2, Failures: 3, Errors: 0, Skipped: 0\n";
        assert_eq!(summary(invalid, "maven"), None);

        // Per-class lines alone without a module summary line must not match.
        let per_class_only = "[INFO] Tests run: 3, Failures: 0, Errors: 0, Skipped: 0, Time elapsed: 0.01 s -- in FooTest\n";
        assert_eq!(summary(per_class_only, "maven"), None);
    }

    #[cfg(unix)]
    #[test]
    fn junit_disk_reports_parse_fresh_exclude_stale_and_refuse_symlinks() {
        use std::os::unix::fs::symlink;
        let f = Fixture::new();
        fs::write(f.0.join("pom.xml"), "<project/>").unwrap();
        let reports_dir = f.0.join("target/surefire-reports");
        fs::create_dir_all(&reports_dir).unwrap();
        // Pre-existing stale report from a deleted test left without `mvn clean`.
        fs::write(
            reports_dir.join("TEST-DeletedTest.xml"),
            r#"<testsuite name="DeletedTest" tests="4" failures="0" errors="0" skipped="0"/>"#,
        )
        .unwrap();

        let r = run(
            &f.0,
            Run {
                label: "java-unit".into(),
                argv: vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    "printf '<testsuite name=\"AuthTest\" tests=\"6\" failures=\"0\" errors=\"0\" skipped=\"0\"/>\n' > target/surefire-reports/TEST-AuthTest.xml".into(),
                ],
                tests: vec!["test.txt".into()],
                junit_reports: vec!["target/surefire-reports/TEST-*.xml".into()],
                timeout: 5,
                kind: "test".into(),
                parser: "junit".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(r["verification"]["count_observed"], true);
        assert_eq!(r["verification"]["executed"], 6);
        assert_eq!(r["verification"]["passed"], 6);
        assert_eq!(r["verification"]["stale_reports_skipped"], 1);
        assert_eq!(
            r["verification"]["junit_reports"].as_array().unwrap().len(),
            1
        );
        assert_eq!(receipt_executed_count(&r), Some(6));
        assert!(check(&f.0, "java-unit", 60, None).is_ok());

        // No-op run (like Gradle UP-TO-DATE) where zero XML files are newly written must fail closed.
        let stale_err = run(
            &f.0,
            Run {
                label: "java-stale".into(),
                argv: vec!["/bin/sh".into(), "-c".into(), "true".into()],
                tests: vec!["test.txt".into()],
                junit_reports: vec!["target/surefire-reports/TEST-*.xml".into()],
                timeout: 5,
                kind: "test".into(),
                parser: "junit".into(),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(stale_err.0, 1);

        // Symlinked JUnit XML report must be refused with exit 3.
        let outside = Fixture::new();
        fs::write(
            outside.0.join("evil.xml"),
            r#"<testsuite tests="99" failures="0" errors="0" skipped="0"/>"#,
        )
        .unwrap();
        symlink(
            outside.0.join("evil.xml"),
            reports_dir.join("TEST-Link.xml"),
        )
        .unwrap();
        let link_err = run(
            &f.0,
            Run {
                label: "java-link".into(),
                argv: vec!["/bin/sh".into(), "-c".into(), "true".into()],
                tests: vec!["test.txt".into()],
                junit_reports: vec!["target/surefire-reports/TEST-*.xml".into()],
                timeout: 5,
                kind: "test".into(),
                parser: "junit".into(),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(link_err.0, 3);

        // Legacy v3 receipt without `executed` falls back cleanly to passed + failed.
        let legacy_v3 = json!({
            "verification": {
                "parser": "kineti-native-summary-v1",
                "count_observed": true,
                "passed": 8,
                "failed": 2,
                "skipped": 1
            }
        });
        assert_eq!(receipt_executed_count(&legacy_v3), Some(10));
        let exit_only = json!({
            "verification": {
                "parser": "kineti-exit-code-v1",
                "count_observed": false,
                "passed": Value::Null
            }
        });
        assert_eq!(receipt_executed_count(&exit_only), None);
    }

    #[cfg(unix)]
    #[test]
    fn summary_parses_pytest_jest_vitest_and_go_test_with_strict_guards() {
        // pytest: standard, decorated banner, mixed outcomes, ANSI colors, multi-run, no-tests-ran, invalid prose.
        assert_eq!(summary("12 passed in 0.42s\n", "pytest"), Some((12, 0, 0)));
        assert_eq!(
            summary("==== 12 passed in 0.42s (0:00:01) ====\n", "pytest"),
            Some((12, 0, 0))
        );
        assert_eq!(
            summary(
                "=== 3 passed, 1 failed, 2 errors, 1 skipped, 1 xfailed, 1 xpassed, 4 deselected, 2 warnings, 1 rerun in 1.25s ===\n",
                "pytest"
            ),
            Some((3, 3, 2))
        );
        assert_eq!(
            summary(
                "\x1b[32m=== 5 passed, 1 warning in 0.12s ===\x1b[0m\n",
                "pytest"
            ),
            Some((5, 0, 0))
        );
        assert_eq!(
            summary(
                "====== 3 passed in 0.10s ======\n====== 4 passed, 1 failed in 0.20s ======\n",
                "pytest"
            ),
            Some((7, 1, 0))
        );
        assert_eq!(
            summary("=== no tests ran in 0.01s ===\n", "pytest"),
            Some((0, 0, 0))
        );
        assert_eq!(summary("finished 3 tasks in 1.0s\n", "pytest"), None);

        // jest: text, mixed outcomes, ANSI colors, pure JSON, banner + JSON, count mismatch rejection.
        assert_eq!(
            summary("Tests:       12 passed, 12 total\n", "jest"),
            Some((12, 0, 0))
        );
        assert_eq!(
            summary(
                "\x1b[1mTests:\x1b[22m 1 failed, 2 skipped, 1 pending, 1 todo, 8 passed, 13 total\n",
                "jest"
            ),
            Some((8, 1, 4))
        );
        assert_eq!(
            summary(
                r#"{"numTotalTests":10,"numPassedTests":7,"numFailedTests":1,"numPendingTests":1,"numTodoTests":1}"#,
                "jest"
            ),
            Some((7, 1, 2))
        );
        assert_eq!(
            summary(
                "PASS src/app.test.ts\n{\"numTotalTests\":4,\"numPassedTests\":4,\"numFailedTests\":0}\n",
                "jest"
            ),
            Some((4, 0, 0))
        );
        assert_eq!(
            summary("Tests: 3 passed, 1 failed, 2 total\n", "jest"),
            None
        );
        assert_eq!(
            summary(
                r#"{"numTotalTests":3,"numPassedTests":3,"numFailedTests":1}"#,
                "jest"
            ),
            None
        );

        // vitest: pipe-delimited text, ANSI colors, JSON reporter, mismatch rejection.
        assert_eq!(
            summary("      Tests  14 passed (14)\n", "vitest"),
            Some((14, 0, 0))
        );
        assert_eq!(
            summary(
                "\x1b[32m Tests \x1b[39m 1 failed | 2 passed | 3 skipped | 1 todo (7)\n",
                "vitest"
            ),
            Some((2, 1, 4))
        );
        assert_eq!(
            summary(
                "RUN v2.1.0\n{\"numTotalTests\":6,\"numPassedTests\":5,\"numFailedTests\":0,\"numPendingTests\":1}\n",
                "vitest"
            ),
            Some((5, 0, 1))
        );
        assert_eq!(summary("Tests  4 passed (2)\n", "vitest"), None);

        // go-test: -json NDJSON (including package fail without Test field & build-fail) + -v text fallback.
        let go_json = "\
{\"Action\":\"run\",\"Package\":\"example.com/a\",\"Test\":\"TestAlpha\"}\n\
{\"Action\":\"pass\",\"Package\":\"example.com/a\",\"Test\":\"TestAlpha\"}\n\
{\"Action\":\"run\",\"Package\":\"example.com/a\",\"Test\":\"TestSkip\"}\n\
{\"Action\":\"skip\",\"Package\":\"example.com/a\",\"Test\":\"TestSkip\"}\n\
{\"Action\":\"pass\",\"Package\":\"example.com/a\"}\n\
{\"Action\":\"fail\",\"Package\":\"example.com/b\"}\n\
{\"ImportPath\":\"example.com/c\",\"Action\":\"build-fail\"}\n";
        assert_eq!(summary(go_json, "go-test"), Some((1, 2, 1)));

        let go_verbose = "\
=== RUN   TestOne\n\
--- PASS: TestOne (0.00s)\n\
=== RUN   TestTwo\n\
--- FAIL: TestTwo (0.01s)\n\
=== RUN   TestThree\n\
--- SKIP: TestThree (0.00s)\n\
FAIL\texample.com/pkg\t0.02s\n";
        assert_eq!(summary(go_verbose, "go-test"), Some((1, 1, 1)));

        // Verbose Go output missing package summary line (`ok`/`FAIL ...`) must not match.
        assert_eq!(
            summary("=== RUN   TestOne\n--- PASS: TestOne (0.00s)\n", "go-test"),
            None
        );

        // `auto` dispatch handles all four new formats without matching random prose.
        assert_eq!(summary("6 passed in 0.11s\n", "auto"), Some((6, 0, 0)));
        assert_eq!(
            summary("Tests: 9 passed, 9 total\n", "auto"),
            Some((9, 0, 0))
        );
        assert_eq!(summary("Tests  7 passed (7)\n", "auto"), Some((7, 0, 0)));
        assert_eq!(summary(go_json, "auto"), Some((1, 2, 1)));
        assert_eq!(summary("all checks ok in 0.5s\n", "auto"), None);

        // End-to-end receipt::run with explicit pytest parser records executed counts cleanly.
        let f = Fixture::new();
        let rec = run(
            &f.0,
            Run {
                label: "py-unit".into(),
                argv: vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    "printf '==== 3 passed in 0.02s ====\\n'".into(),
                ],
                tests: vec!["test.txt".into()],
                timeout: 10,
                kind: "test".into(),
                parser: "pytest".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(rec["verification"]["count_observed"], true);
        assert_eq!(rec["verification"]["passed"], 3);
        assert_eq!(rec["verification"]["executed"], 3);
        check(&f.0, "py-unit", 60, None).unwrap();
    }

    #[test]
    fn xml_attr_u64_scanner_matches_case_insensitively_without_regex() {
        assert_eq!(
            xml_attr_u64(
                r#"name="suite" tests="12" failures='1' ERRORS = "2" disabled="0""#,
                "tests"
            ),
            Some(12)
        );
        assert_eq!(
            xml_attr_u64(
                r#"name="suite" tests="12" failures='1' ERRORS = "2" disabled="0""#,
                "failures"
            ),
            Some(1)
        );
        assert_eq!(
            xml_attr_u64(
                r#"name="suite" tests="12" failures='1' ERRORS = "2" disabled="0""#,
                "errors"
            ),
            Some(2)
        );
        assert_eq!(xml_attr_u64(r#"mytests="99" tests="4""#, "tests"), Some(4));
        assert_eq!(xml_attr_u64(r#"tests="abc""#, "tests"), None);
        assert_eq!(xml_attr_u64(r#"tests="12"#, "tests"), None);
        assert_eq!(xml_attr_u64(r#"name="x""#, "tests"), None);
    }

    #[cfg(unix)]
    #[test]
    fn check_context_detects_symlink_gitignored_fallback_and_mutation_after_reload() {
        let f = Fixture::new();
        f.0.write(".gitignore", ".kineti/\nignored.txt\n");
        f.0.write("ignored.txt", "v1\n");
        f.0.git(&["init", "-b", "main"]);
        f.0.commit("init");

        run(
            &f.0,
            Run {
                label: "ctx".into(),
                argv: vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    "printf '1 pass\\n0 fail\\n'".into(),
                ],
                tests: vec!["test.txt".into(), "ignored.txt".into()],
                timeout: 10,
                kind: "test".into(),
                ..Default::default()
            },
        )
        .unwrap();

        let mut ctx = CheckContext::load(&f.0, None, false).unwrap();
        let ok = check_with_context(&mut ctx, "ctx", 60, None, false).unwrap();
        assert_eq!(ok["status"], "fresh");
        assert!(ctx
            .inventory
            .as_ref()
            .unwrap()
            .regular_files
            .contains_key("test.txt"));
        assert!(!ctx
            .inventory
            .as_ref()
            .unwrap()
            .regular_files
            .contains_key("ignored.txt"));

        // Mutating a gitignored declared file is caught once CheckContext is reloaded.
        f.0.write("ignored.txt", "v2\n");
        let mut reloaded = CheckContext::load(&f.0, None, false).unwrap();
        let err = check_with_context(&mut reloaded, "ctx", 60, None, false).unwrap_err();
        assert_eq!(err.0, 4);

        // Replacing a tracked declared file with a symlink pointing to identical bytes is rejected.
        f.0.write("ignored.txt", "v1\n");
        f.0.write("real_copy.txt", "fixture");
        fs::remove_file(f.0.join("test.txt")).unwrap();
        std::os::unix::fs::symlink(f.0.join("real_copy.txt"), f.0.join("test.txt")).unwrap();
        let mut after_link = CheckContext::load(&f.0, None, false).unwrap();
        assert!(check_with_context(&mut after_link, "ctx", 60, None, false).is_err());
    }
}
