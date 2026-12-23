//! Preview-first local Git hook management (`pre-commit` and `pre-push`).
//!
//! Local hooks provide fast developer feedback (`automatic_interception: false`);
//! they can be bypassed with `--no-verify`. Protected CI remains the enforcement boundary.

use crate::{
    compat::digest,
    init::{owned_block_range, read_if_exists},
    platform,
    store::{self, Lock, Result},
};
use serde_json::{json, Value};
use std::{
    fs,
    path::{Component, Path, PathBuf},
};

const HOOK_BEGIN: &str = "# kineti hook owned begin\n";
const HOOK_END: &str = "# kineti hook owned end\n";

const PRE_COMMIT_BLOCK: &str = concat!(
    "# kineti hook owned begin\n",
    "_kineti_bin=\"${KINETI_BIN:-}\"\n",
    "if [ -z \"$_kineti_bin\" ] || [ ! -x \"$_kineti_bin\" ]; then\n",
    "  _kineti_bin=\"$(command -v kineti 2>/dev/null || true)\"\n",
    "fi\n",
    "if [ -z \"$_kineti_bin\" ]; then\n",
    "  echo \"kineti hook: kineti executable not found on PATH (set KINETI_BIN or install kineti)\" >&2\n",
    "  exit 1\n",
    "fi\n",
    "\"$_kineti_bin\" review --diff-only || exit $?\n",
    "# kineti hook owned end\n",
);

const PRE_PUSH_BLOCK: &str = concat!(
    "# kineti hook owned begin\n",
    "_kineti_bin=\"${KINETI_BIN:-}\"\n",
    "if [ -z \"$_kineti_bin\" ] || [ ! -x \"$_kineti_bin\" ]; then\n",
    "  _kineti_bin=\"$(command -v kineti 2>/dev/null || true)\"\n",
    "fi\n",
    "if [ -z \"$_kineti_bin\" ]; then\n",
    "  echo \"kineti hook: kineti executable not found on PATH (set KINETI_BIN or install kineti)\" >&2\n",
    "  exit 1\n",
    "fi\n",
    "\"$_kineti_bin\" review --fail-fast || exit $?\n",
    "# kineti hook owned end\n",
);

/// Options for `kineti hooks install` and `kineti hooks uninstall`.
#[derive(Debug, Default)]
pub struct HooksOpts {
    /// Manage the Git `pre-commit` hook (`kineti review --diff-only`).
    pub pre_commit: bool,
    /// Manage the Git `pre-push` hook (`kineti review --fail-fast`).
    pub pre_push: bool,
    /// Apply previewed hook changes (`false` performs a read-only preview with zero writes).
    pub apply: bool,
    /// Remove only unmodified Kineti-owned hook blocks and Kineti-created hook files.
    pub uninstall: bool,
}

fn hook_block(name: &str) -> &'static str {
    if name == "pre-commit" {
        PRE_COMMIT_BLOCK
    } else {
        PRE_PUSH_BLOCK
    }
}

fn hook_key(name: &str) -> &'static str {
    if name == "pre-commit" {
        "pre_commit"
    } else {
        "pre_push"
    }
}

fn hooks_dir_display(root: &Path, hooks_dir: &Path) -> String {
    hooks_dir
        .strip_prefix(root)
        .map(|p| {
            let s = p.display().to_string();
            if s.is_empty() {
                ".".to_owned()
            } else {
                s
            }
        })
        .unwrap_or_else(|_| "external".to_owned())
}

pub(crate) fn resolve_hooks_dir(root: &Path) -> Result<(PathBuf, bool)> {
    let inside = store::run_git(root, &["rev-parse", "--is-inside-work-tree"])?;
    if !inside.status.success() || String::from_utf8_lossy(&inside.stdout).trim() != "true" {
        return store::fail(2, "not inside a git repository");
    }

    let cfg = store::run_git(root, &["config", "--get", "core.hooksPath"])?;
    let custom_raw = if cfg.status.success() {
        let s = String::from_utf8_lossy(&cfg.stdout).trim().to_owned();
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    } else {
        None
    };

    let (raw, core_hooks_path_configured) = if let Some(val) = custom_raw {
        (val, true)
    } else {
        let out = store::run_git(root, &["rev-parse", "--git-path", "hooks"])?;
        if !out.status.success() {
            return store::fail(3, "unable to resolve git hooks directory");
        }
        let s = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if s.is_empty() {
            return store::fail(3, "unable to resolve git hooks directory");
        }
        (s, false)
    };

    let raw_path = Path::new(&raw);
    let hooks_dir = if raw_path.is_absolute() {
        let pb = raw_path.to_path_buf();
        if let Ok(meta) = fs::symlink_metadata(&pb) {
            if meta.file_type().is_symlink() {
                return store::fail(3, "symbolic-link git hooks directory refused");
            }
            if !meta.is_dir() {
                return store::fail(3, "git hooks path must be a directory");
            }
        }
        store::safe_destination(&pb)?;
        pb
    } else {
        if core_hooks_path_configured
            && raw_path
                .components()
                .any(|c| matches!(c, Component::ParentDir))
        {
            return store::fail(
                2,
                "core.hooksPath must not contain parent-directory traversal",
            );
        }
        let mut cur = root.to_path_buf();
        for comp in raw_path.components() {
            match comp {
                Component::Normal(seg) => {
                    cur.push(seg);
                    if let Ok(meta) = fs::symlink_metadata(&cur) {
                        if meta.file_type().is_symlink() {
                            return store::fail(3, "symbolic-link git hooks directory refused");
                        }
                    }
                }
                Component::CurDir => {}
                Component::ParentDir => {
                    cur.push(comp);
                    if let Ok(meta) = fs::symlink_metadata(&cur) {
                        if meta.file_type().is_symlink() {
                            return store::fail(3, "symbolic-link git hooks directory refused");
                        }
                    }
                }
                _ => return store::fail(2, "invalid git hooks path component"),
            }
        }
        if let Ok(meta) = fs::symlink_metadata(&cur) {
            if meta.file_type().is_symlink() {
                return store::fail(3, "symbolic-link git hooks directory refused");
            }
            if !meta.is_dir() {
                return store::fail(3, "git hooks path must be a directory");
            }
        }
        cur
    };

    Ok((hooks_dir, core_hooks_path_configured))
}

fn inspect_hook(hooks_dir: &Path, name: &str) -> Value {
    let p = hooks_dir.join(name);
    let Ok(meta) = fs::symlink_metadata(&p) else {
        return json!({
            "present": false,
            "symlink": false,
            "executable": false,
            "kineti_owned": false,
            "managed_current": false,
        });
    };
    if platform::is_symlink_or_reparse(&meta) {
        return json!({
            "present": true,
            "symlink": true,
            "executable": false,
            "kineti_owned": false,
            "managed_current": false,
        });
    }
    let executable = platform::is_executable(&meta);
    let content = if meta.is_file() {
        store::read_text_nofollow(&p).ok()
    } else {
        None
    };
    let expected = hook_block(name);
    let (owned, current) = match content.as_deref() {
        Some(text) => match owned_block_range(text, HOOK_BEGIN, HOOK_END, "damaged") {
            Ok(Some(r)) => (true, &text[r] == expected),
            _ => (false, false),
        },
        None => (false, false),
    };
    json!({
        "present": true,
        "symlink": false,
        "executable": executable,
        "kineti_owned": owned,
        "managed_current": current,
    })
}

/// Strictly read-only inspection of local Git hook installation status.
pub fn status(root: &Path) -> Result<Value> {
    let (hooks_dir, core_hooks_path_configured) = resolve_hooks_dir(root)?;
    Ok(json!({
        "schema": "kineti-hooks-v1",
        "hooks_dir": hooks_dir_display(root, &hooks_dir),
        "core_hooks_path_configured": core_hooks_path_configured,
        "pre_commit": inspect_hook(&hooks_dir, "pre-commit"),
        "pre_push": inspect_hook(&hooks_dir, "pre-push"),
        "automatic_interception": false,
        "ci_runner_trust_boundary": true,
    }))
}

fn manifest_has_entries(manifest: &Value) -> bool {
    manifest
        .as_object()
        .is_some_and(|m| m.keys().any(|k| k != "version"))
}

/// Preview or apply ownership-marked local Git hooks (`pre-commit` and/or `pre-push`).
///
/// Preview (`apply = false`) writes zero files and never creates `.kineti/`.
/// Existing user hook logic outside Kineti ownership markers is preserved byte-for-byte.
pub fn run(root: &Path, opts: HooksOpts) -> Result<Value> {
    let (hooks_dir, core_hooks_path_configured) = resolve_hooks_dir(root)?;
    let selected: Vec<&str> = if !opts.pre_commit && !opts.pre_push {
        vec!["pre-commit", "pre-push"]
    } else {
        let mut v = Vec::new();
        if opts.pre_commit {
            v.push("pre-commit");
        }
        if opts.pre_push {
            v.push("pre-push");
        }
        v
    };

    let manifest_path = root.join(".kineti/hooks-manifest.json");
    let manifest = if fs::symlink_metadata(&manifest_path).is_ok() {
        store::read(&manifest_path)?
    } else {
        json!({})
    };
    let mut next_manifest = manifest.clone();
    if next_manifest.get("version").is_none() {
        next_manifest["version"] = json!(1);
    }

    struct PlannedHookOp {
        path: PathBuf,
        before: Option<String>,
        after: Option<String>,
        mode: u32,
    }
    let mut ops: Vec<PlannedHookOp> = Vec::new();

    for name in &selected {
        let hook_path = hooks_dir.join(name);
        let existing_meta = fs::symlink_metadata(&hook_path).ok();
        if let Some(ref meta) = existing_meta {
            if meta.file_type().is_symlink() {
                return store::fail(3, "symbolic-link git hook destination refused");
            }
            if !meta.is_file() {
                return store::fail(3, "git hook destination must be a regular file");
            }
        }
        store::safe_destination(&hook_path)?;

        let before = read_if_exists(&hook_path)?;
        let before_str = before.as_deref().unwrap_or("");
        let expected_block = hook_block(name);
        let key = hook_key(name);
        let block_key = format!("{key}_block");
        let created_key = format!("{key}_created");
        let added_nl_key = format!("{key}_added_newline");

        let range = owned_block_range(
            before_str,
            HOOK_BEGIN,
            HOOK_END,
            "damaged git hook ownership markers; preserve and inspect",
        )?;
        if let Some(ref r) = range {
            let existing = &before_str[r.clone()];
            if manifest[&block_key].as_str() != Some(existing) && existing != expected_block {
                return store::fail(3, format!("modified kineti {name} hook block preserved"));
            }
        }

        let mode = match existing_meta {
            Some(ref m) => match platform::file_mode_opt(m) {
                Some(raw_mode) if opts.uninstall => raw_mode,
                Some(raw_mode) => raw_mode | 0o100,
                None => 0o755,
            },
            None => 0o755,
        };

        let after: Option<String> = if opts.uninstall {
            let res = if let Some(r) = range {
                let mut s = before_str.to_owned();
                s.replace_range(r, "");
                if manifest[&added_nl_key].as_bool() == Some(true) && s.ends_with('\n') {
                    s.pop();
                }
                let trimmed = s.trim();
                if (trimmed.is_empty() || trimmed == "#!/bin/sh")
                    && manifest[&created_key].as_bool() == Some(true)
                {
                    None
                } else {
                    Some(s)
                }
            } else {
                before.clone()
            };
            if let Some(obj) = next_manifest.as_object_mut() {
                obj.remove(&block_key);
                obj.remove(&created_key);
                obj.remove(&added_nl_key);
            }
            res
        } else if let Some(r) = range {
            let mut s = before_str.to_owned();
            s.replace_range(r, expected_block);
            next_manifest[&block_key] = json!(expected_block);
            Some(s)
        } else if before.is_none() {
            next_manifest[&created_key] = json!(true);
            next_manifest[&block_key] = json!(expected_block);
            next_manifest[&added_nl_key] = json!(false);
            Some(format!("#!/bin/sh\n{expected_block}"))
        } else {
            let added_nl = !before_str.is_empty() && !before_str.ends_with('\n');
            let sep = if added_nl { "\n" } else { "" };
            next_manifest[&block_key] = json!(expected_block);
            next_manifest[&added_nl_key] = json!(added_nl);
            Some(format!("{before_str}{sep}{expected_block}"))
        };

        let mode_changed = existing_meta
            .as_ref()
            .and_then(platform::file_mode_opt)
            .is_some_and(|raw| raw != mode);
        if after != before || (!opts.uninstall && mode_changed && after.is_some()) {
            ops.push(PlannedHookOp {
                path: hook_path,
                before,
                after,
                mode,
            });
        }
    }

    let backup_root = root.join(".kineti/backups");
    let changes: Vec<Value> = ops
        .iter()
        .map(|op| {
            let backup = backup_root.join(digest(format!(
                "{}:{}",
                op.path.display(),
                op.before.as_deref().unwrap_or("missing")
            )));
            json!({
                "destination": op.path,
                "before": op.before,
                "after": op.after,
                "backup": backup,
                "mode": format!("{:04o}", op.mode),
            })
        })
        .collect();

    let preview = json!({
        "schema": "kineti-hooks-v1",
        "applied": false,
        "uninstall": opts.uninstall,
        "hooks_dir": hooks_dir_display(root, &hooks_dir),
        "core_hooks_path_configured": core_hooks_path_configured,
        "selected_hooks": selected,
        "changes": changes,
        "automatic_interception": false,
        "ci_runner_trust_boundary": true,
        "note": "Local Git hooks provide fast developer feedback and can be bypassed with --no-verify; protected CI remains the enforcement boundary.",
    });

    if !opts.apply {
        return Ok(preview);
    }

    let _lock = Lock::take(&root.join(".kineti/init.lock"))?;
    // Re-validate hooks dir and destinations under lock to avoid TOCTOU races.
    let (locked_hooks_dir, _) = resolve_hooks_dir(root)?;
    if locked_hooks_dir != hooks_dir {
        return store::fail(3, "git hooks directory changed since preview; retry");
    }
    for op in &ops {
        if fs::symlink_metadata(&op.path).is_ok_and(|m| m.file_type().is_symlink()) {
            return store::fail(3, "symbolic-link git hook destination refused");
        }
        if read_if_exists(&op.path)? != op.before {
            return store::fail(3, "git hook changed since preview; retry inspection");
        }
    }
    for (op, change) in ops.iter().zip(&changes) {
        if let Some(ref b) = op.before {
            let backup = PathBuf::from(change["backup"].as_str().unwrap());
            if !backup.exists() {
                store::atomic(&backup, b.as_bytes())?;
            } else if fs::read(&backup)? != b.as_bytes() {
                return store::fail(3, "backup collision; original preserved");
            }
        }
    }

    let audit_preview = json!({
        "command": "hooks",
        "uninstall": opts.uninstall,
        "hooks_dir": hooks_dir_display(root, &hooks_dir),
        "selected_hooks": selected,
        "changes_count": ops.len(),
        "automatic_interception": false,
    });
    store::append(
        &root.join(".kineti/install-audit.jsonl"),
        &json!({"at": store::now(), "kind": "intent", "command": "hooks", "uninstall": opts.uninstall, "preview": audit_preview}),
    )?;

    for op in ops {
        if let Some(s) = op.after {
            store::atomic_with_mode(&op.path, s.as_bytes(), op.mode)?;
        } else if op.path.exists() {
            fs::remove_file(&op.path)?;
        }
    }

    if manifest_has_entries(&next_manifest) {
        store::write(&manifest_path, &next_manifest)?;
    } else if manifest_path.exists() {
        fs::remove_file(&manifest_path)?;
    }

    store::append(
        &root.join(".kineti/install-audit.jsonl"),
        &json!({"at": store::now(), "kind": "completion", "command": "hooks", "uninstall": opts.uninstall}),
    )?;

    let mut result = preview;
    result["applied"] = json!(true);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::TestFixture;
    use std::process::Command;

    fn init_git_repo(dir: &Path) {
        for args in [
            vec!["init", "-b", "main"],
            vec!["config", "user.email", "dev@example.com"],
            vec!["config", "user.name", "Dev"],
        ] {
            let out = Command::new("git")
                .args(&args)
                .current_dir(dir)
                .output()
                .unwrap();
            assert!(out.status.success(), "{:?}", out);
        }
    }

    #[test]
    fn resolves_core_hooks_path_refuses_symlinks_and_preserves_owned_block_guards() {
        let dir = TestFixture::new();
        init_git_repo(&dir);

        // Default resolution
        let (default_dir, configured) = resolve_hooks_dir(&dir).unwrap();
        assert!(!configured);
        assert!(default_dir.ends_with(".git/hooks"));

        // Custom core.hooksPath
        let custom = dir.join(".githooks");
        fs::create_dir_all(&custom).unwrap();
        let out = Command::new("git")
            .args(["config", "core.hooksPath", ".githooks"])
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(out.status.success());
        let (resolved, configured) = resolve_hooks_dir(&dir).unwrap();
        assert!(configured);
        assert_eq!(resolved, custom);

        // Preview writes zero files and does not create .kineti
        let pv = run(
            &dir,
            HooksOpts {
                pre_commit: true,
                apply: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(pv["applied"], false);
        assert_eq!(pv["automatic_interception"], false);
        assert!(!dir.join(".kineti").exists());
        assert!(!custom.join("pre-commit").exists());

        // Symlinked hook file refused with exit 3
        #[cfg(unix)]
        {
            let target = dir.join("outside.sh");
            fs::write(&target, "#!/bin/sh\necho hi\n").unwrap();
            std::os::unix::fs::symlink(&target, custom.join("pre-commit")).unwrap();
            let err = run(
                &dir,
                HooksOpts {
                    pre_commit: true,
                    apply: false,
                    ..Default::default()
                },
            )
            .unwrap_err();
            assert_eq!(err.0, 3);
            fs::remove_file(custom.join("pre-commit")).unwrap();
        }

        // Modified owned block preserved (exit 3)
        fs::write(
            custom.join("pre-commit"),
            "#!/bin/sh\n# kineti hook owned begin\necho tampered\n# kineti hook owned end\n",
        )
        .unwrap();
        let err2 = run(
            &dir,
            HooksOpts {
                pre_commit: true,
                apply: false,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(err2.0, 3);
        fs::remove_file(custom.join("pre-commit")).unwrap();

        // Symlinked/junction hooks directory refused with exit 3
        #[cfg(unix)]
        {
            let real_hooks = dir.join("real-hooks");
            fs::create_dir_all(&real_hooks).unwrap();
            let sym_hooks = dir.join("sym-hooks");
            std::os::unix::fs::symlink(&real_hooks, &sym_hooks).unwrap();
            Command::new("git")
                .args(["config", "core.hooksPath", "sym-hooks"])
                .current_dir(&dir)
                .output()
                .unwrap();
            let err3 = resolve_hooks_dir(&dir).unwrap_err();
            assert_eq!(err3.0, 3);
        }
    }
}
