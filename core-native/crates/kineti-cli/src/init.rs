//! Previewable state initialization and ownership-aware Codex installation.
use crate::{
    compat::digest,
    store::{self, Error, Lock, Result},
};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};

pub(crate) const CODEX_BEGIN: &str = "# kineti gate owned begin\n";
pub(crate) const CODEX_END: &str = "# kineti gate owned end\n";
pub(crate) const CODEX_SKILL: &str = "---\nname: kineti-gate\ndescription: Record checks and check reported spending before participating release commands.\n---\n\nUse native kineti test run with exact argv and declared tests, then kineti ci.\nReport missing, stale, invalid evidence or spending-policy failures.\nUse registered undo only after inspection and explicit confirmation.\nA signature does not prove honest tests. This is not automatic interception.\n";

pub(crate) type PlannedOp = (PathBuf, Option<String>, Option<String>);

pub(crate) fn read_if_exists(p: &Path) -> Result<Option<String>> {
    store::safe_destination(p)?;
    if fs::symlink_metadata(p).is_ok() {
        Ok(Some(store::read_text_nofollow(p)?))
    } else {
        Ok(None)
    }
}

pub(crate) fn owned_block_range(
    text: &str,
    begin: &str,
    end: &str,
    err_msg: &str,
) -> Result<Option<std::ops::Range<usize>>> {
    let begins = text.match_indices(begin).collect::<Vec<_>>();
    let ends = text.match_indices(end).collect::<Vec<_>>();
    if begins.is_empty() && ends.is_empty() {
        return Ok(None);
    }
    if begins.len() != 1 || ends.len() != 1 || ends[0].0 < begins[0].0 {
        return store::fail(3, err_msg);
    }
    Ok(Some(begins[0].0..ends[0].0 + end.len()))
}

fn build_state_value(root: &Path, goal: Option<&str>, history_event: &str) -> Result<Value> {
    let statepath = root.join(".kineti/state.json");
    if statepath.exists() {
        let mut s = store::state(root)?;
        if let Some(g) = goal {
            let existing = s["root_goal"]
                .as_str()
                .or_else(|| s["root_goal"]["description"].as_str())
                .unwrap();
            if g != existing {
                return store::fail(2, "locked goal cannot be changed");
            }
        }
        let m = s.as_object_mut().unwrap();
        m.entry("version").or_insert(json!(1));
        m.entry("stage").or_insert(json!(1));
        m.entry("gates")
            .or_insert(json!({"spec":"pending","security":"pending"}));
        Ok(s)
    } else {
        let g = goal
            .filter(|g| !g.trim().is_empty())
            .ok_or_else(|| Error(2, "new project requires --goal; no goal is invented".into()))?;
        if root.join(".kineti/evidence.jsonl").exists() || root.join(".kineti/spend.json").exists()
        {
            return store::fail(
                3,
                "missing state alongside historical records; reviewed recovery required",
            );
        }
        Ok(json!({
            "version": 1,
            "project": root.file_name().and_then(|s| s.to_str()).unwrap_or("project"),
            "root_goal": g,
            "root_goal_locked_at": store::now(),
            "stage": 1,
            "gates": {"spec": "pending", "security": "pending"},
            "history": [{"at": store::now(), "event": history_event}]
        }))
    }
}

pub(crate) fn plan_state_operation(
    root: &Path,
    goal: Option<&str>,
    history_event: &str,
) -> Result<Option<PlannedOp>> {
    let statepath = root.join(".kineti/state.json");
    let state = build_state_value(root, goal, history_event)?;
    let original = read_if_exists(&statepath)?;
    if original
        .as_ref()
        .map(|s| serde_json::from_str::<Value>(s))
        .transpose()?
        .as_ref()
        != Some(&state)
    {
        Ok(Some((
            statepath,
            original,
            Some(serde_json::to_string_pretty(&state)? + "\n"),
        )))
    } else {
        Ok(None)
    }
}

/// Bootstrap only `.kineti/state.json` during CI PR verification without reading or creating `.kineti/gate.json`.
pub(crate) fn bootstrap_ci_state_only(root: &Path, goal: &str) -> Result<()> {
    let _lock = Lock::take(&root.join(".kineti/init.lock"))?;
    let statepath = root.join(".kineti/state.json");
    store::safe_destination(&statepath)?;
    if fs::symlink_metadata(&statepath).is_ok() {
        return Ok(());
    }
    if let Some((path, _, Some(after))) = plan_state_operation(
        root,
        Some(goal),
        "native gate initialization; explicit goal",
    )? {
        store::atomic(&path, after.as_bytes())?;
    }
    Ok(())
}

pub(crate) fn plan_codex_operations(
    home: &Path,
    manifest: &Value,
    uninstall: bool,
    operations: &mut Vec<PlannedOp>,
) -> Result<Option<String>> {
    if home.exists() && !home.is_dir() {
        return store::fail(3, "Codex home destination must be a directory");
    }
    let cfg = home.join("config.toml");
    let before = read_if_exists(&cfg)?.unwrap_or_default();
    let parsed_toml = if !before.is_empty() {
        Some(
            toml::from_str::<toml::Value>(&before)
                .map_err(|e| Error(3, format!("damaged Codex configuration: {e}")))?,
        )
    } else {
        None
    };
    let block = format!(
        "{CODEX_BEGIN}[mcp_servers.kineti]\ncommand = {}\nargs = [\"mcp\"]\n{CODEX_END}",
        json!(std::env::current_exe()?)
    );
    let range = owned_block_range(
        &before,
        CODEX_BEGIN,
        CODEX_END,
        "damaged installation ownership markers; preserve and inspect",
    )?;
    if let Some(ref r) = range {
        let existing = &before[r.clone()];
        if manifest["block"].as_str() != Some(existing) && existing != block {
            return store::fail(
                3,
                "Codex registration is edited or owned by another installation; preserved",
            );
        }
    } else if parsed_toml
        .as_ref()
        .and_then(|v| v.get("mcp_servers").and_then(|m| m.get("kineti")))
        .is_some()
    {
        return store::fail(
            3,
            "existing unowned kineti registration preserved; review migration explicitly",
        );
    }
    let after = if let Some(r) = range {
        let mut s = before.clone();
        s.replace_range(r, if uninstall { "" } else { &block });
        s
    } else if uninstall {
        before.clone()
    } else {
        format!(
            "{}{}{}",
            before,
            if before.ends_with('\n') || before.is_empty() {
                ""
            } else {
                "\n"
            },
            block
        )
    };
    if after != before {
        operations.push((
            cfg,
            if before.is_empty() {
                None
            } else {
                Some(before)
            },
            Some(after),
        ));
    }
    let skill = home.join("skills/kineti-gate/SKILL.md");
    let before_skill = read_if_exists(&skill)?;
    if let Some(ref b) = before_skill {
        if b != CODEX_SKILL && manifest["skill_sha256"] != digest(b) {
            return store::fail(3, "modified or unowned gate skill preserved");
        }
    }
    let after_skill = if uninstall {
        None
    } else {
        Some(CODEX_SKILL.into())
    };
    if before_skill != after_skill {
        operations.push((skill, before_skill, after_skill));
    }
    Ok((!uninstall).then_some(block))
}

pub(crate) fn build_operation_changes(
    root: &Path,
    home: Option<&Path>,
    operations: &[PlannedOp],
) -> (Vec<Value>, Vec<Value>) {
    let mut changes = Vec::with_capacity(operations.len());
    let mut audit_changes = Vec::with_capacity(operations.len());
    for (p, b, a) in operations {
        let in_home = home.is_some_and(|h| p.starts_with(h));
        let backup_root = match home {
            Some(h) if in_home => h.join(".kineti-backups"),
            _ => root.join(".kineti/backups"),
        };
        let backup = backup_root.join(digest(format!(
            "{}:{}",
            p.display(),
            b.as_deref().unwrap_or("missing")
        )));
        changes.push(json!({
            "destination": p,
            "before": b,
            "after": a,
            "backup": backup
        }));
        if in_home {
            audit_changes.push(json!({
                "destination": p,
                "before_sha256": b.as_deref().map(digest),
                "after_sha256": a.as_deref().map(digest),
                "backup": backup,
                "redacted": true
            }));
        } else {
            audit_changes.push(json!({
                "destination": p,
                "before": b,
                "after": a,
                "backup": backup
            }));
        }
    }
    (changes, audit_changes)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_planned_operations(
    root: &Path,
    operations: Vec<PlannedOp>,
    changes: &[Value],
    audit_preview: &Value,
    command_tag: Option<&str>,
    uninstall: bool,
    codex_home: Option<&Path>,
    owned_block: Option<String>,
    remove_manifest_when_codex_none: bool,
    extra_manifest: Option<(&Path, Option<&Value>)>,
) -> Result<()> {
    let _lock = Lock::take(&root.join(".kineti/init.lock"))?;
    for (p, b, _) in &operations {
        if read_if_exists(p)? != *b {
            return store::fail(3, "configuration changed since preview; retry inspection");
        }
    }
    for ((_, b, _), change) in operations.iter().zip(changes) {
        if let Some(b) = b {
            let backup = PathBuf::from(change["backup"].as_str().unwrap());
            if !backup.exists() {
                store::atomic(&backup, b.as_bytes())?;
            } else if fs::read(&backup)? != b.as_bytes() {
                return store::fail(3, "backup collision; original preserved");
            }
        }
    }
    let mut intent = json!({"at": store::now(), "kind": "intent", "uninstall": uninstall, "preview": audit_preview});
    let mut completion = json!({"at": store::now(), "kind": "completion", "uninstall": uninstall});
    if let Some(cmd) = command_tag {
        intent["command"] = json!(cmd);
        completion["command"] = json!(cmd);
    }
    store::append(&root.join(".kineti/install-audit.jsonl"), &intent)?;
    for (p, _, after) in operations {
        if let Some(s) = after {
            store::atomic(&p, s.as_bytes())?;
        } else if p.exists() {
            fs::remove_file(p)?;
        }
    }
    let manifestpath = root.join(".kineti/install.json");
    if let Some(block) = owned_block {
        store::write(
            &manifestpath,
            &json!({"version": 1, "block": block, "skill_sha256": digest(CODEX_SKILL), "codex_home": codex_home}),
        )?;
    } else if uninstall
        && (remove_manifest_when_codex_none || codex_home.is_some())
        && manifestpath.exists()
    {
        fs::remove_file(manifestpath)?;
    }
    if let Some((path, maybe_val)) = extra_manifest {
        if let Some(val) = maybe_val {
            store::write(path, val)?;
        } else if path.exists() {
            fs::remove_file(path)?;
        }
    }
    store::append(&root.join(".kineti/install-audit.jsonl"), &completion)?;
    Ok(())
}

/// Preview by default. Applying makes backups first and never repairs damaged records.
pub fn run(
    root: &Path,
    goal: Option<&str>,
    home: Option<&Path>,
    apply: bool,
    uninstall: bool,
) -> Result<Value> {
    let manifestpath = root.join(".kineti/install.json");
    let manifest = if manifestpath.exists() {
        store::read(&manifestpath)?
    } else {
        json!({})
    };
    let mut operations: Vec<PlannedOp> = vec![];
    if !uninstall {
        if let Some(op) =
            plan_state_operation(root, goal, "native gate initialization; explicit goal")?
        {
            operations.push(op);
        }
        let cfg = root.join(".kineti/gate.json");
        if !cfg.exists() {
            operations.push((
                cfg,
                None,
                Some(
                    json!({
                        "version": 1,
                        "required_checks": [],
                        "commands": {},
                        "max_age_minutes": 240,
                        "note": "Declare required checks and exact command argv in commands before CI can pass."
                    })
                    .to_string()
                        + "\n",
                ),
            ));
        } else {
            store::read(&cfg)?;
        }
        // Inspect accounting without creating or rewriting its state.
        if root.join(".kineti/spend.json").exists() {
            store::read(&root.join(".kineti/spend.json"))?;
            store::lines(&root.join(".kineti/spend.log.jsonl"))?;
        }
    }
    let owned_block = match home {
        Some(h) => plan_codex_operations(h, &manifest, uninstall, &mut operations)?,
        None => None,
    };
    let (changes, audit_changes) = build_operation_changes(root, home, &operations);
    let preview = json!({
        "changes": changes,
        "applied": false,
        "codex_detected": home.is_some(),
        "restart_required": home.is_some() && !operations.is_empty(),
        "automatic_interception": false,
        "historical_records_rewritten": false
    });
    if !apply {
        return Ok(preview);
    }
    let audit_preview = json!({
        "changes": audit_changes,
        "applied": false,
        "codex_detected": home.is_some(),
        "restart_required": home.is_some() && !operations.is_empty(),
        "automatic_interception": false,
        "historical_records_rewritten": false
    });
    apply_planned_operations(
        root,
        operations,
        &changes,
        &audit_preview,
        None,
        uninstall,
        home,
        owned_block,
        true,
        None,
    )?;
    let mut result = preview;
    result["applied"] = json!(true);
    Ok(result)
}
