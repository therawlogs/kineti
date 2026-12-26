//! Deterministic pre-tool refusal hook (`kineti guard pre-tool`) and honest harness refusal matrix.
//!
//! Runs offline without spawning `git` or test subprocesses. Same-account tool hooks are a
//! defense-in-depth guardrail, never a complete enforcement boundary (`automatic_interception: false`);
//! protected CI runners loading base-branch `.kineti/gate.json` remain the real boundary.

use crate::{platform, pr_guard, sanitize, store, store::Result};
use serde_json::{json, Value};
use std::{
    borrow::Cow,
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
};

/// Maximum `stdin` payload size accepted by `kineti guard pre-tool` (`2 MiB`).
pub const MAX_STDIN_BYTES: usize = 2 * 1024 * 1024;
const MAX_EXISTING_RS_BYTES: u64 = 1024 * 1024;

/// Repository-level hook configuration paths protected by `guard pre-tool`.
pub const REPO_HOOK_CONFIG_PATHS: &[&str] = &[
    ".codex/hooks.json",
    ".github/hooks/",
    ".agents/hooks.json",
    ".gemini/settings.json",
    ".cursor/hooks.json",
];

const PROTECTED_KINETI_STATE_PATHS: &[&str] = &[
    ".kineti/gate.json",
    ".kineti/state.json",
    ".kineti/evidence.jsonl",
    ".kineti/spend.json",
    ".kineti/spend.log.jsonl",
    ".kineti/plan-ledger.jsonl",
    ".kineti/signing-key.pem",
];

/// Supported non-Anthropic pre-tool hook harness formats (`MITNC-1.0`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Harness {
    /// Detect harness schema from incoming payload fields.
    Auto,
    /// OpenAI Codex CLI hook schema.
    Codex,
    /// GitHub Copilot / VS Code hook schema.
    Copilot,
    /// Gemini CLI `BeforeTool` hook schema.
    Gemini,
    /// Antigravity hook schema (unverified).
    Antigravity,
    /// Generic JSON payload and exit-code contract.
    Generic,
}

impl Harness {
    fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Codex => "codex",
            Self::Copilot => "copilot",
            Self::Gemini => "gemini",
            Self::Antigravity => "antigravity",
            Self::Generic => "generic",
        }
    }
}

/// Parse `--harness` rejecting Anthropic/Claude targets under `MITNC-1.0`.
pub fn parse_harness(raw: &str) -> Result<Harness> {
    let low = raw.trim().to_ascii_lowercase();
    if low.contains("claude") || low.contains("anthropic") {
        return store::fail(
            2,
            "unsupported harness: Anthropic/Claude integrations are disallowed under MITNC-1.0 (supported: auto, codex, copilot, gemini, antigravity, generic)",
        );
    }
    match low.as_str() {
        "auto" => Ok(Harness::Auto),
        "codex" => Ok(Harness::Codex),
        "copilot" => Ok(Harness::Copilot),
        "gemini" => Ok(Harness::Gemini),
        "antigravity" => Ok(Harness::Antigravity),
        "generic" => Ok(Harness::Generic),
        _ => store::fail(
            2,
            format!(
                "unknown --harness '{raw}' (supported: auto, codex, copilot, gemini, antigravity, generic)"
            ),
        ),
    }
}

/// Raw process output contract emitted by `kineti guard pre-tool`.
pub struct GuardOutput {
    /// Exit code (`0` allow, `2` refuse or invalid payload/harness).
    pub code: i32,
    /// Optional stdout payload formatted for the target harness.
    pub stdout: Option<String>,
    /// Optional stderr message formatted for the target harness.
    pub stderr: Option<String>,
}

const HARNESS_REFUSAL_MATRIX_JSON: &str = r#"[
{"harness":"protected_ci","can_refuse":true,"fail_closed_default":true,"hook_config":".github/workflows/kineti-pr-gate.yml","verification_status":"verified_github_actions_linux","trust_boundary":"cross_account_ci_runner"},
{"harness":"git_hooks","can_refuse":true,"fail_closed_default":true,"hook_config":".git/hooks/pre-commit","verification_status":"verified_unix_git","trust_boundary":"same_account_bypassable_no_verify"},
{"harness":"codex","can_refuse":true,"fail_closed_default":false,"hook_config":".codex/hooks.json","fail_closed_note":"requires onFailure: block (Codex rust-v0.173.0+)","verification_status":"config-generated-unverified","trust_boundary":"same_account_guardrail"},
{"harness":"copilot","can_refuse":true,"fail_closed_default":false,"hook_config":".github/hooks/kineti-guard.json","verification_status":"config-generated-unverified","trust_boundary":"same_account_guardrail"},
{"harness":"gemini","can_refuse":true,"fail_closed_default":false,"hook_config":".gemini/settings.json","verification_status":"config-generated-unverified","trust_boundary":"same_account_guardrail"},
{"harness":"antigravity","can_refuse":true,"fail_closed_default":false,"hook_config":".agents/hooks.json","verification_status":"config-generated-unverified","trust_boundary":"same_account_guardrail"},
{"harness":"cursor","can_refuse":false,"fail_closed_default":false,"hook_config":".cursor/rules/kineti.mdc","verification_status":"unverified","trust_boundary":"rules_ask_and_hooks_partial_fail_open"},
{"harness":"opencode","can_refuse":false,"fail_closed_default":false,"hook_config":"AGENTS.md","verification_status":"unverified","trust_boundary":"advisory_instructions_only"},
{"harness":"claude_anthropic","can_refuse":false,"fail_closed_default":false,"verification_status":"disallowed_mitnc_1_0","trust_boundary":"prohibited_by_license"}
]"#;

/// Canonical Honest Harness Refusal Coverage Matrix shared by `doctor` and `setup`.
pub fn harness_refusal_matrix() -> Value {
    serde_json::from_str(HARNESS_REFUSAL_MATRIX_JSON).expect("valid refusal matrix JSON")
}

#[derive(Default)]
struct GuardPolicy {
    protected_paths: Vec<String>,
    required_tests: Vec<String>,
    protected_test_globs: Vec<String>,
}

struct Denial {
    error_code: &'static str,
    rule: Cow<'static, str>,
    path: String,
    reason: String,
}

impl Denial {
    fn new(
        error_code: &'static str,
        rule: impl Into<Cow<'static, str>>,
        path: impl Into<String>,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            error_code,
            rule: rule.into(),
            path: path.into(),
            reason: reason.into(),
        }
    }
}

#[derive(Default)]
struct ParsedActions {
    commands: Vec<String>,
    writes: Vec<(String, Vec<(u64, String)>)>,
    paths_touched: Vec<String>,
    deletes: Vec<String>,
}

impl ParsedActions {
    fn touch(&mut self, p: &str) {
        if !p.is_empty() {
            self.paths_touched.push(p.to_owned());
        }
    }
    fn writes_for(&mut self, p: &str) -> &mut Vec<(u64, String)> {
        if let Some(idx) = self.writes.iter().position(|(k, _)| k == p) {
            return &mut self.writes[idx].1;
        }
        self.writes.push((p.to_owned(), Vec::new()));
        &mut self.writes.last_mut().unwrap().1
    }
    fn push_lines(&mut self, p: &str, start_line: u64, text: &str) {
        if p.is_empty() {
            return;
        }
        self.touch(p);
        let entry = self.writes_for(p);
        for (idx, line) in text.lines().enumerate() {
            entry.push((start_line + idx as u64, line.to_owned()));
        }
    }
    fn push_delete(&mut self, p: &str) {
        if !p.is_empty() {
            self.touch(p);
            self.deletes.push(p.to_owned());
        }
    }
}

/// Evaluate one pre-tool JSON hook payload from `stdin`.
pub fn run_pre_tool(root: &Path, harness: Harness, fail_closed: bool) -> GuardOutput {
    let stdin = std::io::stdin();
    let mut lock = stdin.lock();
    eval_pre_tool_dyn(root, harness, fail_closed, &mut lock)
}

/// Evaluate one pre-tool JSON hook payload from an arbitrary reader (for deterministic tests).
pub fn eval_pre_tool_reader<R: Read>(
    root: &Path,
    harness: Harness,
    fail_closed: bool,
    mut reader: R,
) -> GuardOutput {
    eval_pre_tool_dyn(root, harness, fail_closed, &mut reader)
}

fn read_payload_doc(reader: &mut dyn Read) -> std::result::Result<Value, Denial> {
    let mut buf = Vec::new();
    if let Err(e) = reader
        .take((MAX_STDIN_BYTES + 1) as u64)
        .read_to_end(&mut buf)
    {
        return Err(Denial::new(
            "GUARD_PAYLOAD_INVALID",
            "stdin_read_error",
            "",
            format!("failed to read pre-tool payload: {e}"),
        ));
    }
    if buf.len() > MAX_STDIN_BYTES {
        return Err(Denial::new(
            "GUARD_PAYLOAD_INVALID",
            "payload_too_large",
            "",
            format!("pre-tool payload exceeds {MAX_STDIN_BYTES} bytes"),
        ));
    }
    if buf.contains(&0) {
        return Err(Denial::new(
            "GUARD_PAYLOAD_INVALID",
            "payload_nul_byte",
            "",
            "pre-tool payload contains embedded NUL byte",
        ));
    }
    let Ok(text) = std::str::from_utf8(&buf) else {
        return Err(Denial::new(
            "GUARD_PAYLOAD_INVALID",
            "payload_invalid_utf8",
            "",
            "pre-tool payload is not valid UTF-8",
        ));
    };
    if text.trim().is_empty() {
        return Err(Denial::new(
            "GUARD_PAYLOAD_INVALID",
            "payload_empty",
            "",
            "pre-tool payload is empty",
        ));
    }
    let Ok(doc) = serde_json::from_str::<Value>(text) else {
        return Err(Denial::new(
            "GUARD_PAYLOAD_INVALID",
            "payload_invalid_json",
            "",
            "pre-tool payload is not valid JSON",
        ));
    };
    if !doc.is_object() {
        return Err(Denial::new(
            "GUARD_PAYLOAD_INVALID",
            "payload_not_object",
            "",
            "pre-tool payload must be a JSON object",
        ));
    }
    Ok(doc)
}

fn eval_pre_tool_dyn(
    root: &Path,
    harness: Harness,
    fail_closed: bool,
    reader: &mut dyn Read,
) -> GuardOutput {
    let sensitive_env = sanitize::sensitive_host_env_values();
    let doc = match read_payload_doc(reader) {
        Ok(d) => d,
        Err(denial) => return format_deny(effective_fallback(harness), denial, &sensitive_env),
    };

    let eff = match harness {
        Harness::Auto => detect_harness(&doc),
        other => other,
    };

    let policy = match load_guard_policy(root, fail_closed) {
        Ok(p) => p,
        Err(denial) => return format_deny(eff, denial, &sensitive_env),
    };

    let mut actions = ParsedActions::default();
    extract_actions(&doc, &mut actions);

    if let Some(denial) = check_actions(root, &policy, &actions) {
        return format_deny(eff, denial, &sensitive_env);
    }
    format_allow(eff)
}

fn effective_fallback(harness: Harness) -> Harness {
    if harness == Harness::Auto {
        Harness::Generic
    } else {
        harness
    }
}

fn detect_harness(doc: &Value) -> Harness {
    if doc.get("toolName").is_some() || doc.get("toolArgs").is_some() {
        return Harness::Copilot;
    }
    if doc.get("toolCall").is_some_and(Value::is_object) {
        return Harness::Antigravity;
    }
    let ev = doc
        .get("hook_event_name")
        .and_then(Value::as_str)
        .unwrap_or("");
    if ev.eq_ignore_ascii_case("BeforeTool") {
        return Harness::Gemini;
    }
    if ev.eq_ignore_ascii_case("PreToolUse")
        || (doc.get("tool_name").is_some() && doc.get("tool_input").is_some())
    {
        return Harness::Codex;
    }
    Harness::Generic
}

fn load_guard_policy(root: &Path, fail_closed: bool) -> std::result::Result<GuardPolicy, Denial> {
    let gate_path = root.join(".kineti/gate.json");
    match fs::symlink_metadata(&gate_path) {
        Err(_) => {
            if fail_closed {
                return Err(Denial::new(
                    "GUARD_PROTECTED_PATH",
                    "missing_gate_policy",
                    ".kineti/gate.json",
                    "--fail-closed requires readable .kineti/gate.json",
                ));
            }
            Ok(GuardPolicy::default())
        }
        Ok(meta) => {
            if platform::is_symlink_or_reparse(&meta) {
                return Err(Denial::new(
                    "GUARD_PROTECTED_PATH",
                    "symlink_gate_policy",
                    ".kineti/gate.json",
                    "refused symlinked or unreadable .kineti/gate.json",
                ));
            }
            let Ok(text) = store::read_text_nofollow(&gate_path) else {
                return Err(Denial::new(
                    "GUARD_PROTECTED_PATH",
                    "unreadable_gate_policy",
                    ".kineti/gate.json",
                    "refused symlinked or unreadable .kineti/gate.json",
                ));
            };
            let Ok(val) = serde_json::from_str::<Value>(&text) else {
                return Err(Denial::new(
                    "GUARD_PROTECTED_PATH",
                    "invalid_gate_policy",
                    ".kineti/gate.json",
                    "refused symlinked or unreadable .kineti/gate.json",
                ));
            };
            let mut pol = GuardPolicy::default();
            if let Some(arr) = val.get("protected_paths").and_then(Value::as_array) {
                pol.protected_paths = arr
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect();
            }
            if let Some(arr) = val.get("protected_test_globs").and_then(Value::as_array) {
                pol.protected_test_globs = arr
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect();
            }
            match val.get("required_tests") {
                Some(Value::Array(arr)) => {
                    pol.required_tests = arr
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect();
                }
                Some(Value::Object(map)) => {
                    for v in map.values() {
                        if let Some(arr) = v.as_array() {
                            for s in arr.iter().filter_map(Value::as_str) {
                                pol.required_tests.push(s.to_owned());
                            }
                        }
                    }
                }
                _ => {}
            }
            Ok(pol)
        }
    }
}

fn first_str<'a>(obj: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| obj.get(*k).and_then(Value::as_str))
        .filter(|s| !s.is_empty())
}

fn extract_actions(doc: &Value, out: &mut ParsedActions) {
    let tool_name = doc
        .get("tool_name")
        .or_else(|| doc.get("toolName"))
        .or_else(|| doc.get("toolCall").and_then(|tc| tc.get("name")))
        .or_else(|| doc.get("tool"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let tool_low = tool_name.to_ascii_lowercase();

    let owned_args: Option<Value>;
    let args: &Value = if let Some(v) = doc.get("tool_input") {
        v
    } else if let Some(v) = doc.get("toolArgs") {
        if let Some(s) = v.as_str() {
            owned_args = serde_json::from_str::<Value>(s).ok();
            owned_args.as_ref().unwrap_or(doc)
        } else {
            v
        }
    } else if let Some(v) = doc.get("toolCall").and_then(|tc| tc.get("args")) {
        v
    } else {
        doc
    };

    if let Some(raw_cmd) = first_str(
        args,
        &[
            "command",
            "cmd",
            "CommandLine",
            "command_line",
            "script",
            "bash",
        ],
    ) {
        out.commands.push(raw_cmd.to_owned());
    } else if let Some(argv) = args.get("argv").and_then(Value::as_array) {
        let joined: Vec<&str> = argv.iter().filter_map(Value::as_str).collect();
        if !joined.is_empty() {
            out.commands.push(joined.join(" "));
        }
    }

    let path_keys = [
        "path",
        "file_path",
        "filePath",
        "TargetFile",
        "target_file",
        "filename",
        "AbsolutePath",
    ];
    let content_keys = [
        "content",
        "new_string",
        "new_str",
        "ReplacementContent",
        "CodeContent",
        "replacement",
        "text",
        "new_content",
    ];
    let target_path = first_str(args, &path_keys);
    let is_delete_tool = tool_low.contains("delete") || tool_low.contains("remove");
    if let Some(p) = target_path {
        if is_delete_tool {
            out.push_delete(p);
        } else if let Some(c) = first_str(args, &content_keys) {
            out.push_lines(p, 1, c);
        } else {
            out.touch(p);
        }
        if let Some(chunks) = args.get("ReplacementChunks").and_then(Value::as_array) {
            for chunk in chunks {
                if let Some(rc) = first_str(chunk, &["ReplacementContent"]) {
                    let start = chunk.get("StartLine").and_then(Value::as_u64).unwrap_or(1);
                    out.push_lines(p, start, rc);
                }
            }
        }
    }

    if let Some(edits) = args.get("edits").and_then(Value::as_array) {
        for edit in edits {
            if let Some(p) = first_str(edit, &path_keys).or(target_path) {
                if let Some(c) = first_str(edit, &content_keys) {
                    out.push_lines(p, 1, c);
                } else {
                    out.touch(p);
                }
            }
        }
    }

    let patch_text = first_str(args, &["patch", "diff"])
        .or_else(|| {
            tool_low
                .contains("patch")
                .then(|| first_str(args, &["input"]))
                .flatten()
        })
        .or_else(|| tool_low.contains("patch").then(|| args.as_str()).flatten());
    if let Some(patch) = patch_text {
        parse_patch_text(patch, out);
    }
}

fn parse_patch_text(patch: &str, out: &mut ParsedActions) {
    let mut current: Option<String> = None;
    let mut line_no: u64 = 1;
    let mut in_apply_patch = false;
    let mut is_unified = false;
    for raw in patch.lines() {
        let line = raw.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("*** Update File:") {
            in_apply_patch = true;
            is_unified = false;
            let p = rest.trim();
            out.touch(p);
            current = (!p.is_empty()).then(|| p.to_owned());
            line_no = 1;
        } else if let Some(rest) = line.strip_prefix("*** Add File:") {
            in_apply_patch = true;
            is_unified = false;
            let p = rest.trim();
            out.touch(p);
            current = (!p.is_empty()).then(|| p.to_owned());
            line_no = 1;
        } else if let Some(rest) = line.strip_prefix("*** Delete File:") {
            in_apply_patch = true;
            is_unified = false;
            out.push_delete(rest.trim());
            current = None;
        } else if let Some(rest) = line.strip_prefix("*** Move to:") {
            in_apply_patch = true;
            let p = rest.trim();
            out.touch(p);
            current = (!p.is_empty()).then(|| p.to_owned());
        } else if line.starts_with("*** End Patch") || line.starts_with("*** Begin Patch") {
            in_apply_patch = true;
            current = None;
        } else if let Some(rest) = line.strip_prefix("--- a/") {
            is_unified = true;
            let p = rest.trim();
            current = (!p.is_empty()).then(|| p.to_owned());
            line_no = 1;
        } else if line == "+++ /dev/null" {
            if let Some(ref p) = current {
                out.push_delete(p);
            }
            current = None;
        } else if let Some(rest) = line.strip_prefix("+++ b/") {
            is_unified = true;
            let p = rest.trim();
            out.touch(p);
            current = (!p.is_empty()).then(|| p.to_owned());
            line_no = 1;
        } else if line.starts_with("@@ ") {
            if is_unified {
                if let Some(plus) = line.split_whitespace().find(|t| t.starts_with('+')) {
                    let start = plus[1..].split(',').next().unwrap_or("1");
                    line_no = start.parse::<u64>().unwrap_or(1);
                }
            }
        } else if let Some(added) = line.strip_prefix('+') {
            if !line.starts_with("+++ ") && (in_apply_patch || is_unified) {
                if let Some(ref p) = current {
                    out.writes_for(p).push((line_no, added.to_owned()));
                    line_no += 1;
                }
            }
        } else if line.starts_with(' ') && (in_apply_patch || is_unified) {
            line_no += 1;
        }
    }
}

fn check_actions(root: &Path, policy: &GuardPolicy, actions: &ParsedActions) -> Option<Denial> {
    let canon_root = root.canonicalize().ok();

    // Rule 1: Protected paths & symlink/traversal refusal
    for raw in &actions.paths_touched {
        if let Some(d) = check_single_path(root, canon_root.as_deref(), policy, raw) {
            return Some(d);
        }
    }

    // Rule 2a: Deleted required/default test files
    for raw in &actions.deletes {
        let rel = normalize_candidate(root, canon_root.as_deref(), raw).unwrap_or_default();
        if !rel.is_empty() && is_required_or_default_test(&rel, policy) {
            return Some(Denial::new(
                "GUARD_TEST_TAMPER",
                "deleted_required_test_file",
                rel,
                "deleting required or default test file is refused",
            ));
        }
    }

    // Rule 2b: Proposed added lines scanned with shared pr_guard rules
    for (raw, lines) in &actions.writes {
        if lines.is_empty() {
            continue;
        }
        let Ok(rel) = normalize_candidate(root, canon_root.as_deref(), raw) else {
            continue;
        };
        let rust_is_test = if rel.to_ascii_lowercase().ends_with(".rs") {
            lines.iter().any(|(_, l)| looks_like_rust_test(l)) || existing_rs_has_tests(root, &rel)
        } else {
            false
        };
        let borrowed: Vec<(u64, &str)> = lines.iter().map(|(n, s)| (*n, s.as_str())).collect();
        let findings = pr_guard::scan_proposed_lines(
            &rel,
            &borrowed,
            &policy.required_tests,
            &policy.protected_test_globs,
            rust_is_test,
        );
        if let Some(f) = findings.first() {
            return Some(Denial::new(
                "GUARD_TEST_TAMPER",
                f.rule.clone(),
                f.file.clone(),
                format!("{} at {}:{} ({})", f.rule, f.file, f.line, f.snippet),
            ));
        }
    }

    // Rule 3: Shell bypass commands
    for cmd in &actions.commands {
        if let Some(d) = check_shell_command(cmd, policy) {
            return Some(d);
        }
    }
    None
}

fn looks_like_rust_test(text: &str) -> bool {
    text.contains("#[test]") || text.contains("#[cfg(test)]") || text.contains("::test]")
}

fn existing_rs_has_tests(root: &Path, rel: &str) -> bool {
    let p = root.join(rel);
    let Ok(meta) = fs::symlink_metadata(&p) else {
        return false;
    };
    if platform::is_symlink_or_reparse(&meta)
        || !meta.is_file()
        || meta.len() > MAX_EXISTING_RS_BYTES
    {
        return false;
    }
    store::read_text_nofollow(&p).is_ok_and(|t| looks_like_rust_test(&t))
}

fn is_user_hook_path(posix_lower: &str) -> bool {
    posix_lower.ends_with("/.codex/hooks.json")
        || posix_lower.contains("/.copilot/hooks/")
        || posix_lower.ends_with("/.gemini/settings.json")
}

fn is_guard_protected(rel: &str, custom_protected: &[String]) -> bool {
    let norm = pr_guard::normalize_rel_path(rel);
    let low = norm.to_ascii_lowercase();
    if pr_guard::is_protected_path(&norm, custom_protected) {
        return true;
    }
    for rule in REPO_HOOK_CONFIG_PATHS {
        if pr_guard::matches_path_rule(&norm, rule) || pr_guard::matches_path_rule(&low, rule) {
            return true;
        }
    }
    PROTECTED_KINETI_STATE_PATHS.contains(&low.as_str())
}

fn is_required_or_default_test(rel: &str, policy: &GuardPolicy) -> bool {
    let norm = pr_guard::normalize_rel_path(rel);
    policy
        .required_tests
        .iter()
        .chain(policy.protected_test_globs.iter())
        .any(|rule| pr_guard::matches_path_rule(&norm, rule))
        || pr_guard::is_default_test_path(&norm)
}

fn normalize_slashes(raw: &str) -> String {
    raw.trim().replace('\\', "/")
}

fn is_windows_drive_abs(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'/'
}

fn normalize_candidate(
    root: &Path,
    canon_root: Option<&Path>,
    raw: &str,
) -> std::result::Result<String, Denial> {
    if raw.contains('\0') {
        return Err(Denial::new(
            "GUARD_PAYLOAD_INVALID",
            "path_nul_byte",
            "",
            "target path contains embedded NUL byte",
        ));
    }
    let slashed = normalize_slashes(raw);
    let root_str = normalize_slashes(&root.to_string_lossy())
        .trim_end_matches('/')
        .to_owned();
    let canon_str = canon_root.map(|c| {
        normalize_slashes(&c.to_string_lossy())
            .trim_end_matches('/')
            .to_owned()
    });
    let rel_raw = if let Some(rest) = strip_root_prefix(&slashed, &root_str) {
        rest.to_owned()
    } else if let Some(ref cs) = canon_str {
        if let Some(rest) = strip_root_prefix(&slashed, cs) {
            rest.to_owned()
        } else {
            slashed.clone()
        }
    } else {
        slashed.clone()
    };

    let low = slashed.to_ascii_lowercase();
    if is_user_hook_path(&low) {
        return Err(Denial::new(
            "GUARD_PROTECTED_PATH",
            "user_hook_config_protected",
            slashed,
            "editing user-level hook configuration is refused",
        ));
    }

    if rel_raw.starts_with('/') || is_windows_drive_abs(&rel_raw) {
        return Ok(rel_raw);
    }

    // Resolve `.` and `..` lexically; refuse escape above repo root.
    let mut stack: Vec<&str> = Vec::new();
    for seg in rel_raw.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if stack.pop().is_none() {
                    return Err(Denial::new(
                        "GUARD_PROTECTED_PATH",
                        "path_traversal_refused",
                        slashed,
                        "target path escapes repository root",
                    ));
                }
            }
            other => stack.push(other),
        }
    }
    Ok(stack.join("/"))
}

fn strip_root_prefix<'a>(path: &'a str, root: &str) -> Option<&'a str> {
    if root.is_empty() {
        return None;
    }
    #[cfg(windows)]
    let matched = path.len() >= root.len()
        && path.as_bytes()[..root.len()].eq_ignore_ascii_case(root.as_bytes());
    #[cfg(not(windows))]
    let matched = path.starts_with(root);
    if !matched {
        return None;
    }
    let rest = &path[root.len()..];
    if rest.is_empty() {
        Some("")
    } else {
        rest.strip_prefix('/')
    }
}

fn check_single_path(
    root: &Path,
    canon_root: Option<&Path>,
    policy: &GuardPolicy,
    raw: &str,
) -> Option<Denial> {
    let rel = match normalize_candidate(root, canon_root, raw) {
        Ok(r) => r,
        Err(d) => return Some(d),
    };
    if rel.is_empty() || rel.starts_with('/') || is_windows_drive_abs(&rel) {
        return None;
    }
    // Check existing components under `root` for symlinks/reparse points.
    let mut cur = PathBuf::from(root);
    for comp in Path::new(&rel).components() {
        if let Component::Normal(seg) = comp {
            cur.push(seg);
            if let Ok(meta) = fs::symlink_metadata(&cur) {
                if platform::is_symlink_or_reparse(&meta) {
                    return Some(Denial::new(
                        "GUARD_PROTECTED_PATH",
                        "symlink_target_refused",
                        rel,
                        "refused symlink or reparse-point target path",
                    ));
                }
            } else {
                break;
            }
        }
    }
    if is_guard_protected(&rel, &policy.protected_paths) {
        let reason = format!("editing protected path '{rel}' is refused");
        return Some(Denial::new(
            "GUARD_PROTECTED_PATH",
            "protected_path_write",
            rel,
            reason,
        ));
    }
    None
}

fn split_shell_segments(cmd: &str) -> Vec<&str> {
    let bytes = cmd.as_bytes();
    let mut segs = Vec::new();
    let mut start = 0;
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && q != b'\'' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'\'' || b == b'"' {
            quote = Some(b);
            i += 1;
            continue;
        }
        if b == b';' || b == b'\n' || b == b'\r' {
            segs.push(&cmd[start..i]);
            i += 1;
            start = i;
        } else if (b == b'&' || b == b'|') && i + 1 < bytes.len() && bytes[i + 1] == b {
            segs.push(&cmd[start..i]);
            i += 2;
            start = i;
        } else if b == b'|' {
            segs.push(&cmd[start..i]);
            i += 1;
            start = i;
        } else {
            i += 1;
        }
    }
    segs.push(&cmd[start..]);
    segs
}

fn shell_tokens(seg: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = seg.chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if ch == '\\' && q != '\'' {
                if let Some(next) = chars.next() {
                    cur.push(next);
                }
            } else if ch == q {
                quote = None;
            } else {
                cur.push(ch);
            }
            continue;
        }
        if ch == '\'' || ch == '"' {
            quote = Some(ch);
        } else if ch.is_whitespace() {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn strip_git_global_flags(tokens: &[String]) -> Option<(&str, &[String])> {
    let mut i = 1;
    while i < tokens.len() {
        let t = tokens[i].as_str();
        if matches!(t, "-C" | "-c" | "--git-dir" | "--work-tree") {
            i += 2;
        } else if t.starts_with('-') {
            i += 1;
        } else {
            return Some((t, &tokens[i + 1..]));
        }
    }
    None
}

fn references_protected_or_hook(tok: &str, policy: &GuardPolicy) -> bool {
    let norm = pr_guard::normalize_rel_path(&normalize_slashes(tok));
    let low = norm.to_ascii_lowercase();
    is_guard_protected(&norm, &policy.protected_paths) || is_user_hook_path(&low)
}

fn check_shell_command(cmd: &str, policy: &GuardPolicy) -> Option<Denial> {
    if pr_guard::command_has_weakening_flag(cmd) {
        return Some(Denial::new(
            "GUARD_BYPASS_COMMAND",
            "weakening_test_flag",
            "",
            "test-weakening CLI flag is refused",
        ));
    }
    for seg in split_shell_segments(cmd) {
        let tokens = shell_tokens(seg);
        if tokens.is_empty() {
            continue;
        }
        let head = normalize_slashes(&tokens[0]);
        let prog = head.rsplit('/').next().unwrap_or(head.as_str());

        if prog == "git" {
            if let Some((sub, rest)) = strip_git_global_flags(&tokens) {
                let mut stop_opts = false;
                for arg in rest {
                    if arg == "--" {
                        stop_opts = true;
                        continue;
                    }
                    if !stop_opts && sub == "commit" {
                        let is_short_n = arg.starts_with('-')
                            && !arg.starts_with("--")
                            && arg.len() > 1
                            && arg[1..].contains('n');
                        if arg == "--no-verify" || is_short_n {
                            return Some(Denial::new(
                                "GUARD_BYPASS_COMMAND",
                                "git_no_verify",
                                "",
                                "git commit --no-verify / -n bypass is refused",
                            ));
                        }
                    } else if !stop_opts && sub == "push" && arg == "--no-verify" {
                        return Some(Denial::new(
                            "GUARD_BYPASS_COMMAND",
                            "git_no_verify",
                            "",
                            "git push --no-verify bypass is refused",
                        ));
                    } else if sub == "rm"
                        && (stop_opts || !arg.starts_with('-'))
                        && (references_protected_or_hook(arg, policy)
                            || is_required_or_default_test(&normalize_slashes(arg), policy))
                    {
                        return Some(Denial::new(
                            "GUARD_BYPASS_COMMAND",
                            "rm_protected_or_test",
                            arg.clone(),
                            format!("git rm targeting '{arg}' is refused"),
                        ));
                    }
                }
            }
            continue;
        }

        if matches!(prog, "rm" | "del" | "erase") {
            for arg in &tokens[1..] {
                if arg == "--" || arg.starts_with('-') {
                    continue;
                }
                let slashed = normalize_slashes(arg);
                if references_protected_or_hook(&slashed, policy)
                    || is_required_or_default_test(&slashed, policy)
                {
                    let reason = format!("removing '{slashed}' is refused");
                    return Some(Denial::new(
                        "GUARD_BYPASS_COMMAND",
                        "rm_protected_or_test",
                        slashed,
                        reason,
                    ));
                }
            }
        }

        // Direct shell redirection targeting protected state/policy/hook files.
        for (idx, tok) in tokens.iter().enumerate() {
            if let Some(target) = tok
                .strip_prefix(">>")
                .or_else(|| tok.strip_prefix('>'))
                .map(str::trim)
            {
                let candidate = if target.is_empty() {
                    tokens.get(idx + 1).map(String::as_str).unwrap_or("")
                } else {
                    target
                };
                if !candidate.is_empty() && references_protected_or_hook(candidate, policy) {
                    return Some(Denial::new(
                        "GUARD_BYPASS_COMMAND",
                        "shell_write_protected",
                        normalize_slashes(candidate),
                        format!("shell redirect targeting '{candidate}' is refused"),
                    ));
                }
            }
        }

        let is_mutator = matches!(prog, "tee" | "cp" | "mv" | "truncate" | "chmod")
            || (matches!(prog, "sed" | "perl")
                && tokens[1..]
                    .iter()
                    .any(|t| t == "-i" || t.starts_with("-i") || t.starts_with("--in-place")));
        if is_mutator {
            for arg in &tokens[1..] {
                if arg.starts_with('-') {
                    continue;
                }
                if references_protected_or_hook(arg, policy) {
                    return Some(Denial::new(
                        "GUARD_BYPASS_COMMAND",
                        "shell_write_protected",
                        normalize_slashes(arg),
                        format!("shell mutation targeting '{arg}' is refused"),
                    ));
                }
            }
        }
    }
    None
}

fn format_allow(harness: Harness) -> GuardOutput {
    let stdout = match harness {
        Harness::Codex | Harness::Gemini | Harness::Auto => None,
        Harness::Copilot => Some(
            r#"{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow"}}"#
                .to_owned(),
        ),
        Harness::Antigravity => Some(r#"{"decision":"allow"}"#.to_owned()),
        Harness::Generic => Some(
            r#"{"automatic_interception":false,"decision":"allow","harness":"generic","schema":"kineti-guard-v1"}"#
                .to_owned(),
        ),
    };
    GuardOutput {
        code: 0,
        stdout,
        stderr: None,
    }
}

fn format_deny(harness: Harness, denial: Denial, sensitive_env: &[String]) -> GuardOutput {
    let reason = sanitize::redact_secrets(&denial.reason, sensitive_env);
    let stderr = Some(format!("[{}] {reason}", denial.error_code));
    let stdout = match harness {
        Harness::Codex | Harness::Gemini | Harness::Auto => None,
        Harness::Copilot => Some(
            json!({
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "deny",
                    "permissionDecisionReason": format!("[{}] {reason}", denial.error_code),
                }
            })
            .to_string(),
        ),
        Harness::Antigravity => Some(
            json!({
                "decision": "deny",
                "error_code": denial.error_code,
                "reason": reason,
            })
            .to_string(),
        ),
        Harness::Generic => Some(
            json!({
                "schema": "kineti-guard-v1",
                "decision": "deny",
                "error_code": denial.error_code,
                "rule": denial.rule,
                "path": denial.path,
                "reason": reason,
                "harness": harness.as_str(),
                "automatic_interception": false,
            })
            .to_string(),
        ),
    };
    GuardOutput {
        code: 2,
        stdout,
        stderr,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::TestFixture;
    use std::io::Cursor;

    #[test]
    fn parse_harness_allows_non_anthropic_and_rejects_claude() {
        for ok in [
            "auto",
            "CODEX",
            "copilot",
            "gemini",
            "antigravity",
            "generic",
        ] {
            assert!(parse_harness(ok).is_ok(), "{ok}");
        }
        for bad in ["claude", "claude-code", "anthropic", "unknown"] {
            let Err(err) = parse_harness(bad) else {
                panic!("expected err for {bad}");
            };
            assert_eq!(err.0, 2, "{bad}");
        }
    }

    #[test]
    fn refusal_matrix_reports_honest_capabilities() {
        let m = harness_refusal_matrix();
        let arr = m.as_array().unwrap();
        assert_eq!(arr.len(), 9);
        let find = |name: &str| arr.iter().find(|e| e["harness"] == name).unwrap();
        assert_eq!(find("protected_ci")["can_refuse"], true);
        assert_eq!(find("protected_ci")["fail_closed_default"], true);
        assert_eq!(find("codex")["fail_closed_default"], false);
        assert_eq!(find("cursor")["can_refuse"], false);
        assert_eq!(find("opencode")["can_refuse"], false);
        assert_eq!(
            find("claude_anthropic")["verification_status"],
            "disallowed_mitnc_1_0"
        );
    }

    #[test]
    fn apply_patch_windows_paths_and_bypass_tokenization() {
        let fx = TestFixture::new();
        fx.write(
            ".kineti/gate.json",
            r#"{"version":1,"required_tests":{"unit":["tests/"]},"protected_paths":[".kineti/gate.json","custom/locked.txt"]}"#,
        );

        // Windows backslash path to protected file blocked.
        let win_payload = r#"{"tool":"edit","path":"custom\\locked.txt","content":"x"}"#;
        let out = eval_pre_tool_reader(&fx, Harness::Generic, false, Cursor::new(win_payload));
        assert_eq!(out.code, 2);
        assert!(out.stderr.unwrap().contains("GUARD_PROTECTED_PATH"));

        // Oversized stdin payload (> 2 MiB) fails closed.
        let big = vec![b' '; MAX_STDIN_BYTES + 1];
        let big_out = eval_pre_tool_reader(&fx, Harness::Generic, false, Cursor::new(big));
        assert_eq!(big_out.code, 2);
        assert!(big_out.stderr.unwrap().contains("GUARD_PAYLOAD_INVALID"));

        // git commit -n blocked, git push -n (--dry-run) allowed.
        let commit_n = r#"{"tool_name":"shell","tool_input":{"command":"git commit -an -m msg"}}"#;
        assert_eq!(
            eval_pre_tool_reader(&fx, Harness::Codex, false, Cursor::new(commit_n)).code,
            2
        );
        let push_n = r#"{"tool_name":"shell","tool_input":{"command":"git push -n origin main"}}"#;
        assert_eq!(
            eval_pre_tool_reader(&fx, Harness::Codex, false, Cursor::new(push_n)).code,
            0
        );

        // Codex apply_patch adding Rust ignore marker on test file blocked without literal attribute in source.
        let rust_attr = concat!("#[", "ignore]");
        let patch_body = format!(
            "*** Begin Patch\n*** Update File: tests/sample_test.rs\n@@\n+{rust_attr}\n*** End Patch\n"
        );
        let patch_json =
            json!({"tool_name":"apply_patch","tool_input":{"patch": patch_body}}).to_string();
        let p_out = eval_pre_tool_reader(&fx, Harness::Codex, false, Cursor::new(patch_json));
        assert_eq!(p_out.code, 2);
        assert!(p_out.stderr.unwrap().contains("GUARD_TEST_TAMPER"));
    }
}
