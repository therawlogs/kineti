//! Native gate command entrypoint.
use kineti_cli::{
    baseline, crypto, diagnostics, gate, governance, guard, hooks, init, mcp, pr_guard, receipt,
    sanitize, self_test, setup, spend,
    store::{self, Error, Result},
    undo,
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    io::IsTerminal,
    path::{Path, PathBuf},
};

enum CliOutput {
    Json(Value),
    AlreadyPrinted(i32),
    BlockedJson {
        code: i32,
        payload: Value,
    },
    Raw {
        code: i32,
        stdout: Option<String>,
        stderr: Option<String>,
    },
}

struct Args {
    values: BTreeMap<String, Vec<String>>,
    position: Vec<String>,
    command: Vec<String>,
    separator: bool,
}
impl Args {
    fn parse(argv: &[String], values: &[&str], flags: &[&str]) -> Result<Self> {
        let mut a = Self {
            values: BTreeMap::new(),
            position: vec![],
            command: vec![],
            separator: false,
        };
        let mut i = 0;
        while i < argv.len() {
            let s = &argv[i];
            if s == "--" {
                a.separator = true;
                a.command = argv[i + 1..].to_vec();
                break;
            }
            if let Some((name, value)) = s.strip_prefix("--").and_then(|_| s.split_once('=')) {
                if !values.contains(&name) || value.is_empty() {
                    return store::fail(2, format!("invalid valued option {name}"));
                }
                a.values.entry(name.into()).or_default().push(value.into());
            } else if values.contains(&s.as_str()) {
                i += 1;
                let v = argv
                    .get(i)
                    .filter(|s| !s.is_empty() && !s.starts_with("--"))
                    .ok_or_else(|| Error(2, format!("missing value for {s}")))?;
                a.values.entry(s.clone()).or_default().push(v.clone());
            } else if flags.contains(&s.as_str()) {
                if a.values.insert(s.clone(), vec!["true".into()]).is_some() {
                    return store::fail(2, format!("duplicate flag {s}"));
                }
            } else if s.starts_with('-') {
                return store::fail(2, format!("unknown option {s}"));
            } else {
                a.position.push(s.clone());
            }
            i += 1;
        }
        Ok(a)
    }
    fn one(&self, k: &str) -> Result<Option<&str>> {
        match self.values.get(k) {
            Some(v) if v.len() == 1 => Ok(Some(&v[0])),
            None => Ok(None),
            _ => store::fail(2, format!("duplicate option {k}")),
        }
    }
    fn text(&self, k: &str, default: &str) -> Result<String> {
        Ok(self.one(k)?.unwrap_or(default).into())
    }
    fn yes(&self, k: &str) -> bool {
        self.values.contains_key(k)
    }
    fn list(&self, k: &str) -> Vec<String> {
        self.values.get(k).cloned().unwrap_or_default()
    }
    fn number(&self, k: &str, default: u64) -> Result<u64> {
        self.one(k)?.map_or(Ok(default), |v| {
            v.parse()
                .map_err(|_| Error(2, format!("invalid integer {k}")))
        })
    }
    fn opt_number(&self, k: &str) -> Result<Option<u64>> {
        self.one(k)?
            .map(|v| {
                v.parse()
                    .map_err(|_| Error(2, format!("invalid integer {k}")))
            })
            .transpose()
    }
    fn clean(&self) -> Result<()> {
        if !self.position.is_empty() || self.separator {
            return store::fail(2, "unexpected positional arguments or command separator");
        }
        Ok(())
    }
}
fn parse_base_executed_map(raw_entries: Vec<String>) -> Result<BTreeMap<String, u64>> {
    let mut map = BTreeMap::new();
    for entry in raw_entries {
        let (label, count) = baseline::parse_inline_arg(&entry)?;
        if map.insert(label.clone(), count).is_some() {
            return store::fail(2, format!("duplicate --base-executed label '{label}'"));
        }
    }
    Ok(map)
}
fn help() -> Value {
    json!({"version":env!("CARGO_PKG_VERSION"),"claim":"Verify PRs against base-branch policy, run supervised checks, gather evidence, and explain what blocks a safe merge. Fixed rules decide pass or fail.","commands":["setup","review","pr-check","audit","report","policy","hooks","guard","doctor","schema","init","key","test run/check/baseline","evidence","verify","ci","spend","undo","saga","status","mcp","self-test"],"status":concat!(env!("CARGO_PKG_VERSION")," source-available (MITNC-1.0) native gate; publication and deployment require separate owner approval")})
}
fn subcommand_help(cmd: &str) -> Option<Value> {
    let usage = match cmd {
        "setup" => "kineti setup [--goal <text>] [--host codex|cursor|antigravity|vscode|gemini|opencode|all|none] [--codex-home <dir> | --no-codex] [--install-guard-hooks] [--no-github-workflow] [--no-skill] [--label <name> --required-test <path> [--parser auto|cargo|bun|junit|maven|pytest|jest|vitest|go-test|exit-code] [--junit-report <path-or-glob>] (--command <json-argv> | -- <argv...>)] [--apply] [--uninstall]",
        "review" => "kineti review [<pr-num|url>] [--diff-only] [--ci-auto] [--base-ref <ref>] [--head-ref <ref>] [--pr <num|url>] [--sandbox docker [--sandbox-image <name@sha256:...>]] [--baseline <path> | --compare-base] [--base-executed <label=n>] [--trusted-baseline-key <pem>] [--override-evidence <path>] [--linear-risk-score] [--no-artifacts] [--allow-policy-change] [--allow-test-reduction] [--require-pqc-signatures] [--max-deleted-tests <n>] [--require-evidence <label>] [--require-ci] [--max-age-min <n>] [--allow-local-reuse] [--trusted-producer-key <pem>] [--execution-profile ci|sandbox|local] [--explainer <cmd>] [--audit-out <path>] [--summary-out <path>] [--packet-out <path>] [--sarif-out <path>] [--max-packet-bytes <n>]",
        "audit" => "kineti audit verify <file-or-dir> [--trusted-key <pem>] [--require-pqc-signatures]",
        "report" => "kineti report --in <audit-dir-or-file> --out <path> [--format html|json|md] [--trusted-key <pem>] [--require-pqc-signatures]",
        "policy" => "kineti policy check [--file <path>] [--template <org-gate.json>] [--strict]",
        "hooks" => "kineti hooks status | kineti hooks install [--pre-commit] [--pre-push] [--apply] [--uninstall] | kineti hooks uninstall [--pre-commit] [--pre-push] [--apply]",
        "guard" => "kineti guard pre-tool [--harness auto|codex|copilot|gemini|antigravity|generic] [--fail-closed]",
        "doctor" => "kineti doctor",
        "schema" => "kineti schema [<command>]",
        "init" => "kineti init --goal <text> [--codex-home <dir>] [--apply] [--uninstall]",
        "key" => "kineti key status | kineti key rotate [--algorithm ml-dsa-87|ml-dsa-65] [--apply]",
        "test" | "evidence" => "kineti test run --label <name> --required-test <path> [--parser auto|cargo|bun|junit|maven|pytest|jest|vitest|go-test|exit-code] [--junit-report <path-or-glob>] [--allow-ignored] [--min-passed <n>] [--timeout <sec>] -- <argv...> | kineti test check --label <name> [--max-age-min <n>] [--expect-argv <json>] [--require-pqc-signatures] | kineti test baseline --out <path> [--label <name>...] [--ref <ref>] [--max-age-min <n>] | kineti test fingerprint",
        "ci" => "kineti ci [--require-evidence <label>] [--evidence-commands <file>] [--max-age-min <n>] [--baseline <path>] [--base-executed <label=n>] [--trusted-baseline-key <pem>] [--allow-test-reduction] [--require-pqc-signatures]",
        "pr-check" => "kineti pr-check (--ci-auto | --base-ref <ref> [--head-ref <ref>] | --pr <num|url>) [--diff-only] [--run] [--sandbox docker [--sandbox-image <name@sha256:...>]] [--baseline <path> | --compare-base] [--base-executed <label=n>] [--trusted-baseline-key <pem>] [--override-evidence <path>] [--linear-risk-score] [--allow-policy-change] [--allow-test-reduction] [--require-pqc-signatures] [--max-deleted-tests <n>] [--require-evidence <label>] [--require-ci] [--max-age-min <n>] [--allow-local-reuse] [--trusted-producer-key <pem>] [--execution-profile ci|sandbox|local] [--explainer <cmd>] [--audit-out <path>] [--summary-out <path>] [--packet-out <path>] [--sarif-out <path>] [--max-packet-bytes <n>]",
        "verify" => "kineti verify [--status | --trust]",
        "status" => "kineti status [--project-only]",
        "spend" => "kineti spend status|check|economics|log|reset|recover",
        "undo" | "saga" => "kineti undo begin|commit|push|register|rollback|inspect|resolve (CLI-only)",
        "mcp" => "kineti mcp [--root <dir>]",
        "self-test" => "kineti self-test",
        _ => return None,
    };
    Some(json!({"version":env!("CARGO_PKG_VERSION"),"command":cmd,"usage":usage}))
}
fn dispatch(root: &Path, args: &[String], force_json: bool) -> Result<CliOutput> {
    let Some(cmd) = args.first().map(String::as_str) else {
        return Ok(CliOutput::Json(help()));
    };
    if ["--help", "-h", "help"].contains(&cmd) {
        return Ok(CliOutput::Json(help()));
    }
    if ["--version", "-v", "version"].contains(&cmd) {
        return Ok(CliOutput::Json(
            json!({"version":env!("CARGO_PKG_VERSION")}),
        ));
    }
    let rest = &args[1..];
    let sep = rest.iter().position(|s| s == "--").unwrap_or(rest.len());
    if rest[..sep].iter().any(|s| s == "--help" || s == "-h") {
        if let Some(doc) = subcommand_help(cmd) {
            return Ok(CliOutput::Json(doc));
        }
    }
    match cmd {
        "schema" => {
            let a = Args::parse(rest, &[], &[])?;
            if a.separator || a.position.len() > 1 {
                return store::fail(2, "usage: kineti schema [<command>]");
            }
            Ok(CliOutput::Json(diagnostics::cli_schema(
                a.position.first().map(String::as_str),
            )?))
        }
        "doctor" => {
            let a = Args::parse(rest, &[], &[])?;
            a.clean()?;
            Ok(CliOutput::Json(diagnostics::doctor(root)?))
        }
        "audit" => {
            let sub = rest.first().map(String::as_str).unwrap_or("");
            if sub != "verify" {
                return store::fail(
                    2,
                    "audit supports: verify <file-or-dir> [--trusted-key <pem>] [--require-pqc-signatures]",
                );
            }
            let a = Args::parse(
                &rest[1..],
                &["--trusted-key"],
                &["--require-pqc-signatures"],
            )?;
            if a.separator || a.position.len() != 1 {
                return store::fail(2, "usage: kineti audit verify <file-or-dir> [--trusted-key <pem>] [--require-pqc-signatures]");
            }
            let target_raw = PathBuf::from(&a.position[0]);
            let target = if target_raw.is_absolute() {
                target_raw
            } else {
                root.join(target_raw)
            };
            let trusted_pem = a
                .one("--trusted-key")?
                .map(|k| {
                    let kp = Path::new(k);
                    let p = if kp.is_absolute() {
                        kp.to_path_buf()
                    } else {
                        root.join(kp)
                    };
                    store::read_text_nofollow(&p)
                })
                .transpose()?;
            let res = governance::verify_audits(
                root,
                &target,
                trusted_pem.as_deref(),
                a.yes("--require-pqc-signatures"),
            )?;
            if res["all_valid"].as_bool() == Some(true) {
                Ok(CliOutput::Json(res))
            } else {
                let err_code = if res["pqc_violation_detected"].as_bool() == Some(true) {
                    "PQC_KEY_REQUIRED"
                } else {
                    "SIGNATURE_INVALID"
                };
                let msg = format!(
                    "audit verification failed: {} invalid out of {} bundle(s)",
                    res["invalid_count"].as_u64().unwrap_or(0),
                    res["total"].as_u64().unwrap_or(0)
                );
                let (_, _, rem) = diagnostics::classify_error(
                    7,
                    if err_code == "PQC_KEY_REQUIRED" {
                        "PQC policy"
                    } else {
                        &msg
                    },
                );
                Ok(CliOutput::BlockedJson {
                    code: 7,
                    payload: json!({
                        "schema": "kineti-cli-v1",
                        "ok": false,
                        "code": 7,
                        "error_code": err_code,
                        "retryable": false,
                        "error": msg,
                        "remediation": rem,
                        "details": res,
                    }),
                })
            }
        }
        "report" => {
            let a = Args::parse(
                rest,
                &["--in", "--out", "--format", "--trusted-key"],
                &["--require-pqc-signatures"],
            )?;
            a.clean()?;
            let input_raw = PathBuf::from(
                a.one("--in")?
                    .ok_or_else(|| Error(2, "report requires --in <audit-dir-or-file>".into()))?,
            );
            let out_raw = PathBuf::from(
                a.one("--out")?
                    .ok_or_else(|| Error(2, "report requires --out <path>".into()))?,
            );
            let input = if input_raw.is_absolute() {
                input_raw
            } else {
                root.join(input_raw)
            };
            let out = if out_raw.is_absolute() {
                out_raw
            } else {
                root.join(out_raw)
            };
            let trusted_pem = a
                .one("--trusted-key")?
                .map(|k| {
                    let kp = Path::new(k);
                    let p = if kp.is_absolute() {
                        kp.to_path_buf()
                    } else {
                        root.join(kp)
                    };
                    store::read_text_nofollow(&p)
                })
                .transpose()?;
            Ok(CliOutput::Json(governance::generate_report(
                root,
                &input,
                &out,
                a.one("--format")?,
                trusted_pem.as_deref(),
                a.yes("--require-pqc-signatures"),
            )?))
        }
        "policy" => {
            let sub = rest.first().map(String::as_str).unwrap_or("check");
            let p_args = if rest.is_empty() { rest } else { &rest[1..] };
            if sub != "check" {
                return store::fail(2, "policy supports: check [--file <path>] [--template <org-gate.json>] [--strict]");
            }
            let a = Args::parse(p_args, &["--file", "--template"], &["--strict"])?;
            a.clean()?;
            let file_path = a.one("--file")?.map(|p| {
                let pb = Path::new(p);
                if pb.is_absolute() {
                    pb.to_path_buf()
                } else {
                    root.join(pb)
                }
            });
            let tpl_path = a.one("--template")?.map(|p| {
                let pb = Path::new(p);
                if pb.is_absolute() {
                    pb.to_path_buf()
                } else {
                    root.join(pb)
                }
            });
            let res = governance::check_policy(
                root,
                file_path.as_deref(),
                tpl_path.as_deref(),
                a.yes("--strict"),
            )?;
            if res["passed"].as_bool() == Some(true) {
                Ok(CliOutput::Json(res))
            } else {
                let msg = format!(
                    "policy check failed: {} error(s), {} warning(s)",
                    res["error_count"].as_u64().unwrap_or(0),
                    res["warning_count"].as_u64().unwrap_or(0)
                );
                Ok(CliOutput::BlockedJson {
                    code: 1,
                    payload: json!({
                        "schema": "kineti-cli-v1",
                        "ok": false,
                        "code": 1,
                        "error_code": "POLICY_LINT_FAILED",
                        "retryable": false,
                        "error": msg,
                        "remediation": json!({
                            "summary": "Static policy lint or org golden-template drift check reported blocking issues in .kineti/gate.json.",
                            "allowed_actions": ["fix_policy_findings", "align_with_org_template"],
                            "forbidden_actions": ["disable_protected_paths", "allow_self_approval_bypass"],
                            "suggested_commands": ["kineti policy check", "kineti doctor"]
                        }),
                        "details": res,
                    }),
                })
            }
        }
        "hooks" => {
            let sub = rest.first().map(String::as_str).unwrap_or("status");
            let h_args = if rest.is_empty() { rest } else { &rest[1..] };
            match sub {
                "status" => {
                    let a = Args::parse(h_args, &[], &[])?;
                    a.clean()?;
                    Ok(CliOutput::Json(hooks::status(root)?))
                }
                "install" => {
                    let a = Args::parse(
                        h_args,
                        &[],
                        &["--pre-commit", "--pre-push", "--apply", "--uninstall"],
                    )?;
                    a.clean()?;
                    Ok(CliOutput::Json(hooks::run(
                        root,
                        hooks::HooksOpts {
                            pre_commit: a.yes("--pre-commit"),
                            pre_push: a.yes("--pre-push"),
                            apply: a.yes("--apply"),
                            uninstall: a.yes("--uninstall"),
                        },
                    )?))
                }
                "uninstall" => {
                    let a = Args::parse(h_args, &[], &["--pre-commit", "--pre-push", "--apply"])?;
                    a.clean()?;
                    Ok(CliOutput::Json(hooks::run(
                        root,
                        hooks::HooksOpts {
                            pre_commit: a.yes("--pre-commit"),
                            pre_push: a.yes("--pre-push"),
                            apply: a.yes("--apply"),
                            uninstall: true,
                        },
                    )?))
                }
                _ => store::fail(2, "hooks supports status, install, or uninstall"),
            }
        }
        "guard" => {
            let sub = rest.first().map(String::as_str).unwrap_or("");
            if sub != "pre-tool" {
                return store::fail(
                    2,
                    "guard supports: pre-tool [--harness auto|codex|copilot|gemini|antigravity|generic] [--fail-closed]",
                );
            }
            let a = Args::parse(&rest[1..], &["--harness"], &["--fail-closed"])?;
            a.clean()?;
            let harness = guard::parse_harness(a.one("--harness")?.unwrap_or("auto"))?;
            let out = guard::run_pre_tool(root, harness, a.yes("--fail-closed"));
            Ok(CliOutput::Raw {
                code: out.code,
                stdout: out.stdout,
                stderr: out.stderr,
            })
        }
        "self-test" => {
            let a = Args::parse(rest, &[], &[])?;
            a.clean()?;
            Ok(CliOutput::Json(self_test::run(root)?))
        }
        "mcp" => {
            let a = Args::parse(rest, &["--root"], &[])?;
            a.clean()?;
            let r = a
                .one("--root")?
                .map(std::path::PathBuf::from)
                .unwrap_or(root.into());
            mcp::serve(&r)?;
            Ok(CliOutput::Json(json!({"server":"stopped"})))
        }
        "setup" => {
            let a = Args::parse(
                rest,
                &[
                    "--goal",
                    "--codex-home",
                    "--host",
                    "--label",
                    "--command",
                    "--parser",
                    "--required-test",
                    "--junit-report",
                ],
                &[
                    "--apply",
                    "--uninstall",
                    "--install-guard-hooks",
                    "--no-codex",
                    "--no-github-workflow",
                    "--no-skill",
                ],
            )?;
            if !a.position.is_empty() {
                return store::fail(2, "unexpected positional arguments");
            }
            if a.yes("--no-codex") && a.one("--codex-home")?.is_some() {
                return store::fail(2, "provide --codex-home or --no-codex, not both");
            }
            let raw_hosts = a.list("--host");
            let parsed_hosts = if raw_hosts.is_empty() {
                None
            } else {
                let mut expanded = Vec::new();
                for item in &raw_hosts {
                    for part in item.split(',') {
                        expanded.push(part.trim().to_ascii_lowercase());
                    }
                }
                let has_none = expanded.iter().any(|h| h == "none");
                let has_codex = expanded.iter().any(|h| h == "codex");
                let has_all = expanded.iter().any(|h| h == "all");
                if has_none && a.one("--codex-home")?.is_some() {
                    return store::fail(2, "cannot combine --host none with --codex-home");
                }
                if has_codex && a.yes("--no-codex") {
                    return store::fail(2, "cannot combine --host codex with --no-codex");
                }
                Some((has_codex || has_all, has_none))
            };
            let home = if a.yes("--no-codex") {
                None
            } else if let Some((wants_codex, is_none)) = parsed_hosts {
                if is_none {
                    None
                } else if wants_codex || a.one("--codex-home")?.is_some() {
                    resolve_codex_home(a.one("--codex-home")?)
                } else {
                    None
                }
            } else {
                resolve_codex_home(a.one("--codex-home")?)
            };
            let opts = setup::SetupOpts {
                goal: a.one("--goal")?,
                codex_home: home.as_deref(),
                github_workflow: !a.yes("--no-github-workflow"),
                skill: !a.yes("--no-skill"),
                label: a.one("--label")?,
                command_json: a.one("--command")?,
                command_argv: a.separator.then(|| a.command.clone()),
                parser: a.one("--parser")?,
                required_tests: a.list("--required-test"),
                junit_reports: a.list("--junit-report"),
                hosts: raw_hosts,
                install_guard_hooks: a.yes("--install-guard-hooks"),
                apply: a.yes("--apply"),
                uninstall: a.yes("--uninstall"),
            };
            let interactive = !force_json
                && std::io::stdin().is_terminal()
                && std::io::stdout().is_terminal()
                && !opts.apply
                && !opts.uninstall;
            if interactive {
                let stdin = std::io::stdin();
                let stdout = std::io::stdout();
                setup::run_interactive_with_io(root, opts, &mut stdin.lock(), &mut stdout.lock())?;
                Ok(CliOutput::AlreadyPrinted(0))
            } else {
                Ok(CliOutput::Json(setup::run(root, opts)?))
            }
        }
        "init" => {
            let a = Args::parse(
                rest,
                &["--goal", "--codex-home"],
                &["--apply", "--uninstall"],
            )?;
            a.clean()?;
            let home = resolve_codex_home(a.one("--codex-home")?);
            Ok(CliOutput::Json(init::run(
                root,
                a.one("--goal")?,
                home.as_deref(),
                a.yes("--apply"),
                a.yes("--uninstall"),
            )?))
        }
        "ci" => {
            let a = Args::parse(
                rest,
                &[
                    "--require-evidence",
                    "--evidence-commands",
                    "--max-age-min",
                    "--baseline",
                    "--base-executed",
                    "--trusted-baseline-key",
                ],
                &["--allow-test-reduction", "--require-pqc-signatures"],
            )?;
            a.clean()?;
            let commands = a
                .one("--evidence-commands")?
                .map(|p| store::read(&root.join(p)))
                .transpose()?;
            let trusted_baseline_key = a
                .one("--trusted-baseline-key")?
                .map(|kpath| store::read_text_nofollow(&root.join(kpath)))
                .transpose()?;
            let base_executed = parse_base_executed_map(a.list("--base-executed"))?;
            Ok(CliOutput::Json(gate::ci_with_baseline(
                root,
                a.list("--require-evidence"),
                commands,
                a.number("--max-age-min", 240)?,
                gate::CiBaselineOpts {
                    baseline_path: a.one("--baseline")?.map(PathBuf::from),
                    base_executed,
                    trusted_baseline_key,
                    allow_test_reduction: a.yes("--allow-test-reduction"),
                    require_pqc_signatures: a.yes("--require-pqc-signatures"),
                },
            )?))
        }
        "review" | "pr-check" => {
            let a = Args::parse(
                rest,
                &[
                    "--base-ref",
                    "--base-sha",
                    "--head-ref",
                    "--head-sha",
                    "--pr",
                    "--max-deleted-tests",
                    "--require-evidence",
                    "--max-age-min",
                    "--audit-out",
                    "--summary-out",
                    "--packet-out",
                    "--sarif-out",
                    "--explainer",
                    "--trusted-producer-key",
                    "--execution-profile",
                    "--sandbox",
                    "--sandbox-image",
                    "--baseline",
                    "--base-executed",
                    "--trusted-baseline-key",
                    "--override-evidence",
                    "--bootstrap-ci-state-goal",
                    "--baseline-out",
                    "--baseline-ref",
                    "--max-packet-bytes",
                ],
                &[
                    "--diff-only",
                    "--ci-auto",
                    "--run",
                    "--no-artifacts",
                    "--allow-policy-change",
                    "--allow-test-reduction",
                    "--require-pqc-signatures",
                    "--require-ci",
                    "--allow-local-reuse",
                    "--compare-base",
                    "--linear-risk-score",
                    "--fail-fast",
                    "--require-explicit-tests",
                    "--allow-ci-merge-checkout",
                ],
            )?;
            if a.separator {
                return store::fail(2, "unexpected command separator");
            }
            if cmd == "pr-check" && !a.position.is_empty() {
                return store::fail(2, "unexpected positional arguments");
            }
            if a.position.len() > 1 {
                return store::fail(2, "provide at most one positional PR number or URL");
            }
            if a.one("--base-ref")?.is_some() && a.one("--base-sha")?.is_some() {
                return store::fail(2, "provide --base-ref or --base-sha, not both");
            }
            if a.one("--head-ref")?.is_some() && a.one("--head-sha")?.is_some() {
                return store::fail(2, "provide --head-ref or --head-sha, not both");
            }
            let bootstrap_ci_state_goal = a.one("--bootstrap-ci-state-goal")?.map(str::to_owned);
            if bootstrap_ci_state_goal
                .as_deref()
                .is_some_and(|g| g.trim().is_empty())
            {
                return store::fail(2, "--bootstrap-ci-state-goal must be nonempty");
            }
            let baseline_out = a.one("--baseline-out")?.map(PathBuf::from);
            let baseline_ref = a.one("--baseline-ref")?.map(str::to_owned);
            if baseline_ref.is_some() && baseline_out.is_none() {
                return store::fail(2, "--baseline-ref requires --baseline-out");
            }
            let ci_auto = if a.yes("--ci-auto") {
                Some(governance::detect_ci_env().ok_or_else(|| {
                    Error(
                        2,
                        "--ci-auto found no recognized CI environment (supported: GitHub Actions, GitLab CI, Buildkite, CircleCI, Bitbucket Pipelines, Azure DevOps)"
                            .into(),
                    )
                })?)
            } else {
                None
            };
            let explicit_base = a.one("--base-ref")?.or(a.one("--base-sha")?);
            let explicit_head = a.one("--head-ref")?.or(a.one("--head-sha")?);
            let base_ref = match explicit_base {
                Some(b) => b.to_owned(),
                None => match ci_auto.as_ref().and_then(|c| c.base_ref.as_deref()) {
                    Some(raw) => governance::resolve_ci_base_ref(root, raw),
                    None => String::new(),
                },
            };
            let head_ref = explicit_head
                .or_else(|| ci_auto.as_ref().and_then(|c| c.head_ref.as_deref()))
                .unwrap_or("HEAD")
                .to_owned();
            let pr_ref = if let Some(pos) = a.position.first() {
                if a.one("--pr")?.is_some() || !base_ref.is_empty() {
                    return store::fail(
                        2,
                        "provide a positional PR target, --pr, or --base-ref (not multiple)",
                    );
                }
                Some(pos.clone())
            } else {
                a.one("--pr")?.map(str::to_owned)
            };
            if a.yes("--diff-only") {
                let incompatible = a.yes("--run")
                    || a.one("--sandbox")?.is_some()
                    || a.one("--sandbox-image")?.is_some()
                    || a.yes("--compare-base")
                    || a.one("--baseline")?.is_some()
                    || baseline_out.is_some()
                    || baseline_ref.is_some()
                    || a.one("--override-evidence")?.is_some()
                    || a.one("--explainer")?.is_some()
                    || a.yes("--require-ci")
                    || a.yes("--allow-ci-merge-checkout")
                    || bootstrap_ci_state_goal.is_some()
                    || a.one("--audit-out")?.is_some()
                    || a.one("--summary-out")?.is_some()
                    || a.one("--packet-out")?.is_some()
                    || a.one("--sarif-out")?.is_some()
                    || a.one("--max-packet-bytes")?.is_some()
                    || a.yes("--linear-risk-score")
                    || a.yes("--fail-fast")
                    || a.yes("--require-explicit-tests")
                    || !a.list("--base-executed").is_empty()
                    || !a.list("--require-evidence").is_empty()
                    || pr_ref.is_some();
                if incompatible {
                    return store::fail(
                        2,
                        "--diff-only cannot be combined with execution, sandbox, PR fetch, baseline, artifact output, or CI override flags",
                    );
                }
                let base_ref_opt = (!base_ref.is_empty()).then_some(base_ref.as_str());
                let head_ref_opt =
                    explicit_head.or_else(|| ci_auto.as_ref().and_then(|c| c.head_ref.as_deref()));
                let scan =
                    pr_guard::diff_scan(root, base_ref_opt, head_ref_opt, head_ref_opt.is_none())?;
                let blocked = scan["blocked"].as_bool() == Some(true);
                if cmd == "review" && !force_json && std::io::stdout().is_terminal() {
                    if blocked {
                        println!("Kineti diff scan — Blocked");
                        if let Some(blockers) = scan["blockers"].as_array() {
                            for b in blockers {
                                println!(
                                    "  - [{}] {}:{} ({})",
                                    b["error_code"].as_str().unwrap_or("GATE_ERROR"),
                                    b["file"].as_str().unwrap_or("*"),
                                    b["line"].as_u64().unwrap_or(0),
                                    b["rule"].as_str().unwrap_or("")
                                );
                            }
                        }
                        if let Some(summary) = scan["remediation"]["summary"].as_str() {
                            println!("Remediation: {summary}");
                        }
                    } else {
                        println!(
                            "Kineti diff scan — Passed (mode: {}, tests executed: false)",
                            scan["diff_mode"].as_str().unwrap_or("working_tree")
                        );
                    }
                    return Ok(CliOutput::AlreadyPrinted(i32::from(blocked)));
                } else if blocked {
                    let findings_len = scan["findings"].as_array().map_or(0, Vec::len);
                    let msg = format!(
                        "PR diff scan blocked: policy_tamper_detected={}, tamper_findings={}, base_sha={}, diff_mode={}",
                        scan["policy_tamper_detected"].as_bool().unwrap_or(false),
                        findings_len,
                        scan["base_sha"].as_str().unwrap_or(""),
                        scan["diff_mode"].as_str().unwrap_or("")
                    );
                    let blockers = scan["blockers"].clone();
                    let error_code = blockers
                        .as_array()
                        .and_then(|arr| arr.first())
                        .and_then(|b| b["error_code"].as_str())
                        .unwrap_or_else(|| diagnostics::classify_error(1, &msg).0);
                    let rem = if scan["remediation"].is_object() {
                        scan["remediation"].clone()
                    } else {
                        diagnostics::classify_error(1, &msg).2
                    };
                    return Ok(CliOutput::BlockedJson {
                        code: 1,
                        payload: json!({
                            "schema": "kineti-cli-v1",
                            "ok": false,
                            "code": 1,
                            "error_code": error_code,
                            "retryable": false,
                            "error": msg,
                            "blockers": blockers,
                            "remediation": rem,
                            "diff_mode": scan["diff_mode"],
                            "tests_executed": false,
                            "automatic_interception": false,
                        }),
                    });
                }
                return Ok(CliOutput::Json(scan));
            }
            let mut trusted_keys = Vec::new();
            for kpath in a.list("--trusted-producer-key") {
                trusted_keys.push(store::read_text_nofollow(&root.join(kpath))?);
            }
            let trusted_baseline_key = a
                .one("--trusted-baseline-key")?
                .map(|kpath| store::read_text_nofollow(&root.join(kpath)))
                .transpose()?;
            let base_executed = parse_base_executed_map(a.list("--base-executed"))?;
            let default_artifacts = cmd == "review" && !a.yes("--no-artifacts");
            let audit_out = a
                .one("--audit-out")?
                .map(PathBuf::from)
                .or_else(|| default_artifacts.then(|| PathBuf::from(".kineti/pr-audit.json")));
            let summary_out = a
                .one("--summary-out")?
                .map(PathBuf::from)
                .or_else(|| default_artifacts.then(|| PathBuf::from(".kineti/pr-summary.md")));
            let packet_out = a.one("--packet-out")?.map(PathBuf::from).or_else(|| {
                default_artifacts.then(|| PathBuf::from(".kineti/pr-investigation.json"))
            });
            let sarif_out = a.one("--sarif-out")?.map(PathBuf::from);
            let execution_profile = a
                .one("--execution-profile")?
                .map(str::to_owned)
                .or_else(|| ci_auto.as_ref().map(|c| c.execution_profile.to_owned()));
            let auto_base_ref =
                (cmd == "review" || ci_auto.is_some()) && base_ref.is_empty() && pr_ref.is_none();
            let sandbox = a.one("--sandbox")?.map(str::to_owned);
            if sandbox.is_some() {
                kineti_cli::sandbox::install_signal_handlers();
            }
            let max_packet_bytes = a.opt_number("--max-packet-bytes")?.map(|n| n as usize);
            if let Some(n) = max_packet_bytes {
                if !(1024..=1_048_576).contains(&n) {
                    return store::fail(2, "--max-packet-bytes must be between 1024 and 1048576");
                }
            }
            let outcome = pr_guard::run_detailed(
                root,
                pr_guard::PrCheckOpts {
                    base_ref,
                    head_ref,
                    pr_ref,
                    allow_policy_change: a.yes("--allow-policy-change"),
                    allow_test_reduction: a.yes("--allow-test-reduction"),
                    max_deleted_tests: a.opt_number("--max-deleted-tests")?,
                    audit_out: audit_out.clone(),
                    summary_out: summary_out.clone(),
                    packet_out: packet_out.clone(),
                    sarif_out: sarif_out.clone(),
                    require_evidence: a.list("--require-evidence"),
                    require_ci: a.yes("--require-ci"),
                    max_age: a.number("--max-age-min", 0)?,
                    run_checks: cmd == "review" || a.yes("--run"),
                    allow_local_reuse: a.yes("--allow-local-reuse"),
                    trusted_producer_keys: trusted_keys,
                    explainer_cmd: a.one("--explainer")?.map(str::to_owned),
                    execution_profile,
                    auto_base_ref,
                    sandbox,
                    sandbox_image: a.one("--sandbox-image")?.map(str::to_owned),
                    baseline_path: a.one("--baseline")?.map(PathBuf::from),
                    base_executed,
                    compare_base: a.yes("--compare-base"),
                    trusted_baseline_key,
                    require_pqc_signatures: a.yes("--require-pqc-signatures"),
                    override_evidence_path: a.one("--override-evidence")?.map(PathBuf::from),
                    linear_risk_score: a.yes("--linear-risk-score"),
                    fail_fast: a.yes("--fail-fast"),
                    require_explicit_tests: a.yes("--require-explicit-tests"),
                    allow_ci_merge_checkout: a.yes("--allow-ci-merge-checkout"),
                    bootstrap_ci_state_goal,
                    baseline_out,
                    baseline_ref,
                    max_packet_bytes,
                },
            )?;
            if cmd == "review" && !force_json && std::io::stdout().is_terminal() {
                print!("{}", outcome.summary_md);
                if let Some(p) = &audit_out {
                    println!("Audit bundle : {}", p.display());
                }
                if let Some(p) = &summary_out {
                    println!("Summary      : {}", p.display());
                }
                if let Some(p) = &packet_out {
                    println!("Packet       : {}", p.display());
                }
                if let Some(p) = &sarif_out {
                    println!("SARIF        : {}", p.display());
                }
                Ok(CliOutput::AlreadyPrinted(i32::from(outcome.blocked)))
            } else if outcome.blocked {
                let msg = outcome
                    .error_message
                    .unwrap_or_else(|| "PR check blocked".to_owned());
                let (blockers, remediation) = diagnostics::build_blockers_and_remediation(
                    &outcome.audit,
                    &sanitize::sensitive_host_env_values(),
                );
                let error_code = blockers
                    .first()
                    .and_then(|b| b["error_code"].as_str())
                    .unwrap_or_else(|| diagnostics::classify_error(1, &msg).0);
                let rem = remediation.unwrap_or_else(|| diagnostics::classify_error(1, &msg).2);
                Ok(CliOutput::BlockedJson {
                    code: 1,
                    payload: json!({
                        "schema": "kineti-cli-v1",
                        "ok": false,
                        "code": 1,
                        "error_code": error_code,
                        "retryable": false,
                        "error": msg,
                        "blockers": blockers,
                        "remediation": rem,
                    }),
                })
            } else {
                Ok(CliOutput::Json(outcome.audit))
            }
        }
        _ => Ok(CliOutput::Json(dispatch_json(root, cmd, rest)?)),
    }
}
fn dispatch_json(root: &Path, cmd: &str, rest: &[String]) -> Result<Value> {
    match cmd {
        "verify" => {
            let a = Args::parse(rest, &[], &["--trust", "--status"])?;
            a.clean()?;
            if a.yes("--trust") && a.yes("--status") {
                return store::fail(2, "choose --trust or --status");
            }
            gate::verify(
                root,
                if a.yes("--trust") {
                    "trust"
                } else if a.yes("--status") {
                    "status"
                } else {
                    "run"
                },
            )
        }
        "key" => {
            let sub = rest.first().map(String::as_str).unwrap_or("status");
            let args = if rest.is_empty() { rest } else { &rest[1..] };
            match sub {
                "status" => {
                    let a = Args::parse(args, &[], &[])?;
                    a.clean()?;
                    crypto::key_status(root)
                }
                "rotate" => {
                    let a = Args::parse(args, &["--algorithm"], &["--apply"])?;
                    a.clean()?;
                    let alg = match a.one("--algorithm")? {
                        Some(raw) => crypto::SigningAlgorithm::parse_pqc(raw)?,
                        None => crypto::SigningAlgorithm::MlDsa87,
                    };
                    crypto::key_rotate(root, alg, a.yes("--apply"))
                }
                _ => store::fail(2, "key supports status or rotate"),
            }
        }
        "status" => {
            let a = Args::parse(rest, &[], &["--project-only"])?;
            a.clean()?;
            if a.yes("--project-only") {
                Ok(json!({"state":store::state(root)?}))
            } else {
                let state = store::state(root)?;
                let spend = spend::inspect(root, false)?;
                let issuer_key = match crypto::key_status(root) {
                    Ok(v) => v,
                    Err(e) => json!({"error": e.1, "code": e.0}),
                };
                Ok(json!({"state":state,"spend":spend,"issuer_key":issuer_key}))
            }
        }
        "test" | "evidence" => {
            let sub = rest.first().map(String::as_str).unwrap_or("check");
            let args = if rest.is_empty() { rest } else { &rest[1..] };
            if sub == "fingerprint" {
                let a = Args::parse(args, &[], &[])?;
                a.clean()?;
                Ok(
                    json!({"fingerprint":store::inventory_digest(&store::inventory(root)?)?,"format":"native-v3-full-byte-inventory"}),
                )
            } else if sub == "baseline" {
                let a = Args::parse(args, &["--out", "--label", "--ref", "--max-age-min"], &[])?;
                a.clean()?;
                let out = a
                    .one("--out")?
                    .ok_or_else(|| Error(2, "test baseline requires --out <path>".into()))?;
                baseline::export_from_receipts(
                    root,
                    a.list("--label"),
                    Path::new(out),
                    a.one("--ref")?,
                    a.number("--max-age-min", 240)?,
                )
            } else if sub == "run" {
                let a = Args::parse(
                    args,
                    &[
                        "--label",
                        "--kind",
                        "--required-test",
                        "--junit-report",
                        "--env-name",
                        "--artifact",
                        "--timeout",
                        "--parser",
                        "--min-passed",
                    ],
                    &["--allow-ignored"],
                )?;
                if !a.position.is_empty() {
                    return store::fail(2, "unexpected positional arguments before command");
                }
                receipt::run(
                    root,
                    receipt::Run {
                        label: a.text("--label", "")?,
                        argv: a.command.clone(),
                        tests: a.list("--required-test"),
                        junit_reports: a.list("--junit-report"),
                        env: a.list("--env-name"),
                        artifacts: a.list("--artifact"),
                        timeout: a.number("--timeout", 60)?,
                        kind: a.text("--kind", "test")?,
                        parser: a.text("--parser", "auto")?,
                        allow_ignored: a.yes("--allow-ignored"),
                        min_passed: a.opt_number("--min-passed")?,
                        ..Default::default()
                    },
                )
            } else if sub == "check" {
                let a = Args::parse(
                    args,
                    &[
                        "--label",
                        "--max-age-min",
                        "--expect-argv",
                        "--receipt",
                        "--history",
                        "--trusted-key",
                    ],
                    &["--signature-only", "--require-pqc-signatures"],
                )?;
                a.clean()?;
                if a.yes("--signature-only") {
                    let require_pqc = a.yes("--require-pqc-signatures")
                        || crypto::configured_require_pqc_signatures(root)?;
                    let trusted = store::read_text_nofollow(
                        &root.join(a.text("--trusted-key", ".kineti/evidence-issuer.pem")?),
                    )?;
                    if let Some(path) = a.one("--history")? {
                        let rows = store::lines(&root.join(path))?;
                        return Ok(
                            json!({"signature_valid":rows.iter().map(|r|receipt::signature_with_policy(r,&trusted,require_pqc)).collect::<Vec<_>>(),"independent_test_execution":false,"gate_authorized":false}),
                        );
                    }
                    let r = store::read(&root.join(a.text("--receipt", "")?))?;
                    if !receipt::signature_with_policy(&r, &trusted, require_pqc) {
                        if require_pqc && receipt::signature(&r, &trusted) {
                            return store::fail(
                                7,
                                "legacy Ed25519 signature rejected by PQC policy; rotate key with 'kineti key rotate --apply'",
                            );
                        }
                        return store::fail(7, "invalid signature or issuer");
                    }
                    return Ok(
                        json!({"signature_valid":true,"independent_test_execution":false,"gate_authorized":false}),
                    );
                }
                let expected = a
                    .one("--expect-argv")?
                    .map(serde_json::from_str::<Value>)
                    .transpose()
                    .map_err(|e| Error(2, e.to_string()))?;
                receipt::check_kind_with_pqc(
                    root,
                    &a.text("--label", "test")?,
                    a.number("--max-age-min", 240)?,
                    expected.as_ref(),
                    cmd == "evidence",
                    a.yes("--require-pqc-signatures"),
                )
            } else {
                store::fail(2, "test supports run, check, baseline, or fingerprint")
            }
        }
        "spend" => {
            let sub = rest.first().map(String::as_str).unwrap_or("status");
            let args = if rest.is_empty() { rest } else { &rest[1..] };
            match sub {
                "status" | "check" | "economics" => {
                    let a = Args::parse(args, &[], &[])?;
                    a.clean()?;
                    spend::inspect(root, sub != "status")
                }
                "log" => {
                    let a = Args::parse(
                        args,
                        &["--stage", "--model", "--tokens-in", "--tokens-out", "--usd"],
                        &[],
                    )?;
                    a.clean()?;
                    let usd = a.one("--usd")?.ok_or_else(|| {
                        Error(
                            2,
                            "explicit reported --usd required; no inferred provider prices".into(),
                        )
                    })?;
                    spend::charge(
                        root,
                        &a.text("--stage", "")?,
                        &a.text("--model", "reported")?,
                        a.number("--tokens-in", 0)?,
                        a.number("--tokens-out", 0)?,
                        usd,
                    )
                }
                "reset" => {
                    let a = Args::parse(args, &["--extend-usd"], &["--i-am-human"])?;
                    a.clean()?;
                    if a.one("--extend-usd")?
                        .is_some_and(|v| spend::money(v).is_ok_and(|n| n == 0))
                    {
                        return store::fail(2, "explicit extension must be positive");
                    }
                    spend::reset(root, a.yes("--i-am-human"), &a.text("--extend-usd", "0")?)
                }
                "recover" => {
                    let a = Args::parse(
                        args,
                        &["--source", "--proposal-sha256", "--evidence"],
                        &["--apply", "--i-am-human"],
                    )?;
                    a.clean()?;
                    if let Some(source) = a.one("--source")? {
                        let source = root.join(source);
                        if a.yes("--apply") {
                            spend::recover_from(
                                root,
                                &source,
                                &a.text("--proposal-sha256", "")?,
                                Path::new(&a.text("--evidence", "")?),
                                a.yes("--i-am-human"),
                            )
                        } else if let Some(e) = a.one("--evidence")? {
                            spend::propose_review(root, &source, Path::new(e))
                        } else {
                            spend::propose_from(root, &source)
                        }
                    } else if a.yes("--apply") {
                        store::fail(
                            2,
                            "recovery apply needs an evidence-backed --source snapshot",
                        )
                    } else {
                        spend::recovery_proposal(root)
                    }
                }
                _ => store::fail(2, "unknown spend subcommand"),
            }
        }
        "undo" | "saga" => {
            let sub = rest.first().map(String::as_str).unwrap_or("rollback");
            let args = if rest.is_empty() { rest } else { &rest[1..] };
            match sub {
                "begin" | "commit" => {
                    let a = Args::parse(args, &["--run-id"], &[])?;
                    a.clean()?;
                    undo::transaction(root, &a.text("--run-id", "")?, sub == "commit")
                }
                "push" | "register" => {
                    let a = Args::parse(
                        args,
                        &["--label", "--run-id", "--inverse-argv", "--inverse"],
                        &[],
                    )?;
                    let modes = usize::from(a.separator)
                        + usize::from(a.one("--inverse-argv")?.is_some())
                        + usize::from(a.one("--inverse")?.is_some())
                        + usize::from(!a.position.is_empty());
                    if modes != 1 || a.position.len() > 1 {
                        return store::fail(2, "provide exactly one inverse command");
                    }
                    let argv = if !a.command.is_empty() {
                        a.command.clone()
                    } else if let Some(v) = a.one("--inverse-argv")? {
                        serde_json::from_str(v).map_err(|e| Error(2, e.to_string()))?
                    } else if let Some(v) = a
                        .one("--inverse")?
                        .or(a.position.last().map(String::as_str))
                    {
                        shell_words::split(v).map_err(|e| Error(2, e.to_string()))?
                    } else {
                        vec![]
                    };
                    undo::push(
                        root,
                        &a.text("--label", &format!("undo-{}", store::nonce()?))?,
                        &a.text("--run-id", "default")?,
                        argv,
                    )
                }
                "rollback" => {
                    let a = Args::parse(args, &["--run-id"], &["--yes"])?;
                    a.clean()?;
                    undo::rollback(root, &a.text("--run-id", "default")?, a.yes("--yes"))
                }
                "inspect" => {
                    let a = Args::parse(args, &["--expected-sha256"], &["--yes"])?;
                    a.clean()?;
                    undo::inspect(root, a.one("--expected-sha256")?, a.yes("--yes"))
                }
                "resolve" => {
                    let a =
                        Args::parse(args, &["--run-id", "--action-id", "--outcome"], &["--yes"])?;
                    a.clean()?;
                    undo::resolve(
                        root,
                        &a.text("--run-id", "default")?,
                        &a.text("--action-id", "")?,
                        &a.text("--outcome", "")?,
                        a.yes("--yes"),
                    )
                }
                _ => store::fail(2, "unknown undo subcommand"),
            }
        }
        _ => store::fail(
            2,
            format!("command '{cmd}' is removed from the native gate; see native gate contract"),
        ),
    }
}
fn resolve_codex_home(explicit: Option<&str>) -> Option<PathBuf> {
    let detected = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .any(|p| p.join("codex").is_file());
    explicit.map(PathBuf::from).or_else(|| {
        if detected {
            std::env::var_os("CODEX_HOME")
                .map(PathBuf::from)
                .or_else(|| {
                    #[cfg(windows)]
                    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
                    #[cfg(not(windows))]
                    let home = std::env::var_os("HOME");
                    home.map(|p| PathBuf::from(p).join(".codex"))
                })
        } else {
            None
        }
    })
}
fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // Only gate-level --json is consumed; command arguments after -- are untouched.
    let stop = args.iter().position(|s| s == "--").unwrap_or(args.len());
    let mut force_json = false;
    let mut n = 0;
    args.retain(|s| {
        let is_json = n < stop && s == "--json";
        if is_json {
            force_json = true;
        }
        n += 1;
        !is_json
    });
    let result = dispatch(&std::env::current_dir().unwrap(), &args, force_json);
    match result {
        Ok(CliOutput::AlreadyPrinted(code)) => {
            if code != 0 {
                std::process::exit(code);
            }
        }
        Ok(CliOutput::Json(v)) => {
            if args.first().is_some_and(|s| s == "mcp") {
                return;
            }
            println!("{}", json!({"schema":"kineti-cli-v1","ok":true,"result":v}));
        }
        Ok(CliOutput::BlockedJson { code, payload }) => {
            println!("{payload}");
            std::process::exit(code);
        }
        Ok(CliOutput::Raw {
            code,
            stdout,
            stderr,
        }) => {
            if let Some(s) = stdout {
                println!("{s}");
            }
            if let Some(s) = stderr {
                eprintln!("{s}");
            }
            if code != 0 {
                std::process::exit(code);
            }
        }
        Err(e) => {
            let tty_human = !force_json
                && std::io::stdout().is_terminal()
                && matches!(args.first().map(String::as_str), Some("review" | "setup"));
            if tty_human {
                eprintln!("Error (exit {}): {}", e.0, e.1);
            } else {
                let (error_code, retryable, remediation) = diagnostics::classify_error(e.0, &e.1);
                println!(
                    "{}",
                    json!({
                        "schema": "kineti-cli-v1",
                        "ok": false,
                        "code": e.0,
                        "error_code": error_code,
                        "retryable": retryable,
                        "error": e.1,
                        "remediation": remediation,
                    })
                );
            }
            std::process::exit(e.0);
        }
    }
}
