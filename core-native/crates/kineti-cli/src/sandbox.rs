//! Reproducible, digest-pinned Docker sandbox for isolated PR-head execution.
//!
//! Materializes the exact `head_sha` Git tree via `git ls-tree -r -z` and
//! `git cat-file --batch` (never `git archive`, which honors PR-controlled
//! `.gitattributes` `export-ignore` and `export-subst`), mounts the verified
//! tree read-only into an ephemeral `--network=none` container with bounded
//! writable `/tmp` tmpfs build outputs and zero host credentials, and records
//! durable cleanup intent/completion without relying on `Drop` alone.

use crate::{
    compat::digest,
    store::{self, Error, Result},
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::{
        fs::{symlink, PermissionsExt},
        process::CommandExt,
    },
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Once,
    },
    time::{Duration, Instant},
};

const MAX_SANDBOX_OUTPUT_BYTES: usize = 1024 * 1024;
static SIGNAL_CANCELLED: AtomicBool = AtomicBool::new(false);
static SIGNAL_INSTALL_ONCE: Once = Once::new();

extern "C" fn handle_cancel_signal(_sig: libc::c_int) {
    SIGNAL_CANCELLED.store(true, Ordering::SeqCst);
}

/// Register async-signal-safe `SIGINT`/`SIGTERM` handlers for CLI sandbox sessions
/// so container kill/remove and staging cleanup run explicitly on user interruption.
pub fn install_signal_handlers() {
    SIGNAL_INSTALL_ONCE.call_once(|| unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = handle_cancel_signal as *const () as usize;
        libc::sigemptyset(&mut sa.sa_mask);
        sa.sa_flags = 0;
        let _ = libc::sigaction(libc::SIGINT, &sa, std::ptr::null_mut());
        let _ = libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());
    });
}

/// Configuration for running PR checks inside a digest-pinned Docker container.
#[derive(Debug, Clone)]
pub struct SandboxConfig {
    /// Immutable digest-pinned image reference (`<name>@sha256:<64-hex>`).
    pub image: String,
    /// Docker memory cap (e.g., `"2g"`).
    pub memory: String,
    /// Docker PID limit (e.g., `256`).
    pub pids_limit: u64,
    /// Size of writable `/tmp` tmpfs used for build outputs and caches (e.g., `"1g"`).
    pub tmpfs_size: String,
    /// Per-command wall-clock timeout in seconds.
    pub timeout_seconds: u64,
}

impl SandboxConfig {
    /// Resolve sandbox configuration strictly from base-branch `.kineti/gate.json`
    /// plus an optional CLI image fallback (which cannot override a base-branch pinned image).
    pub fn from_base_policy(base_policy: &Value, cli_image: Option<&str>) -> Result<Self> {
        let sbx = base_policy.get("sandbox");
        if let Some(v) = sbx {
            if !v.is_null() && !v.is_object() {
                return store::fail(1, "base policy 'sandbox' must be an object");
            }
        }
        let policy_image = sbx
            .and_then(|s| s.get("image"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let image = match (
            policy_image,
            cli_image.map(str::trim).filter(|s| !s.is_empty()),
        ) {
            (Some(pol), Some(cli)) if pol != cli => {
                return store::fail(
                    2,
                    "base-branch sandbox.image is pinned and cannot be overridden by --sandbox-image",
                );
            }
            (Some(pol), _) => pol.to_owned(),
            (None, Some(cli)) => cli.to_owned(),
            (None, None) => {
                return store::fail(
                    2,
                    "sandbox requires a digest-pinned image in base-branch .kineti/gate.json (sandbox.image) or --sandbox-image <name@sha256:...>",
                );
            }
        };
        validate_sandbox_image(&image)?;

        let memory = sbx
            .and_then(|s| s.get("memory"))
            .and_then(Value::as_str)
            .unwrap_or("2g")
            .to_owned();
        validate_size_spec(&memory, "sandbox.memory")?;

        let tmpfs_size = sbx
            .and_then(|s| s.get("tmpfs_size"))
            .and_then(Value::as_str)
            .unwrap_or("1g")
            .to_owned();
        validate_size_spec(&tmpfs_size, "sandbox.tmpfs_size")?;

        let pids_limit = match sbx.and_then(|s| s.get("pids_limit")) {
            None | Some(Value::Null) => 256,
            Some(v) => v
                .as_u64()
                .filter(|&n| (16..=65536).contains(&n))
                .ok_or_else(|| Error(1, "sandbox.pids_limit must be 16..=65536".into()))?,
        };

        let timeout_seconds = match sbx.and_then(|s| s.get("timeout_seconds")) {
            None | Some(Value::Null) => 300,
            Some(v) => v
                .as_u64()
                .filter(|&n| (1..=3600).contains(&n))
                .ok_or_else(|| Error(1, "sandbox.timeout_seconds must be 1..=3600".into()))?,
        };

        Ok(Self {
            image,
            memory,
            pids_limit,
            tmpfs_size,
            timeout_seconds,
        })
    }
}

/// Require an immutable digest-pinned image (`<name>@sha256:<64-lowercase-hex>`).
/// Rejects mutable tags like `:latest` or `:3.12`.
pub fn validate_sandbox_image(image: &str) -> Result<()> {
    if image.is_empty()
        || image.len() > 256
        || image.starts_with('-')
        || image.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return store::fail(
            2,
            "sandbox image must be a valid digest-pinned reference (<name>@sha256:<64-hex>)",
        );
    }
    let Some((name, hex)) = image.split_once("@sha256:") else {
        return store::fail(
            2,
            "sandbox image must be pinned by immutable @sha256:<64-hex> digest (mutable tags are rejected)",
        );
    };
    if name.is_empty()
        || name.starts_with('/')
        || name.ends_with('/')
        || name.contains('@')
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/' | b':'))
    {
        return store::fail(2, "invalid sandbox image repository name");
    }
    if hex.len() != 64
        || !hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return store::fail(
            2,
            "sandbox image digest must be exactly 64 lowercase hexadecimal characters",
        );
    }
    Ok(())
}

fn validate_size_spec(value: &str, name: &str) -> Result<()> {
    let valid = !value.is_empty()
        && value.len() <= 16
        && !value.starts_with('-')
        && value.bytes().all(|b| b.is_ascii_alphanumeric());
    if !valid {
        return store::fail(2, format!("invalid size specification for {name}"));
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct TreeEntry {
    mode: String,
    oid: String,
    path: String,
}

/// Verified materialized Git tree staged outside `.git/`.
#[derive(Debug)]
pub struct MaterializedTree {
    /// Staging directory containing only verified tree entries (never `.git/`).
    pub dir: PathBuf,
    /// Deterministic SHA-256 over sorted `(mode, path, sha256)` entries of the materialized tree.
    pub tree_sha256: String,
    /// Number of materialized files/symlinks.
    pub file_count: usize,
}

fn run_git_cmd(root: &Path, args: &[&str]) -> Result<std::process::Output> {
    Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| Error(3, format!("failed to invoke git: {e}")))
}

pub(crate) fn validate_tree_rel_path(path: &str) -> Result<PathBuf> {
    if path.is_empty() || path.contains('\0') {
        return store::fail(3, "invalid empty or NUL tree path");
    }
    let rel = Path::new(path);
    if rel.is_absolute() {
        return store::fail(3, "absolute path in Git tree refused");
    }
    let mut clean = PathBuf::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) => {
                if seg == ".git" {
                    return store::fail(3, "embedded .git entry in Git tree refused");
                }
                clean.push(seg);
            }
            _ => return store::fail(3, "non-normal path component in Git tree refused"),
        }
    }
    if clean.as_os_str().is_empty() {
        return store::fail(3, "empty normalized path in Git tree refused");
    }
    Ok(clean)
}

fn validate_symlink_target_within_root(link_rel: &Path, target: &str) -> Result<()> {
    if target.is_empty() || target.contains('\0') {
        return store::fail(3, "invalid symlink target in Git tree");
    }
    let tpath = Path::new(target);
    if tpath.is_absolute() {
        return store::fail(
            3,
            format!("absolute symlink target refused in Git tree: {target}"),
        );
    }
    let mut depth: isize = link_rel
        .parent()
        .map(|p| p.components().count() as isize)
        .unwrap_or(0);
    for comp in tpath.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(_) => depth += 1,
            Component::ParentDir => {
                depth -= 1;
                if depth < 0 {
                    return store::fail(
                        3,
                        format!("escaping symlink target refused in Git tree: {target}"),
                    );
                }
            }
            _ => return store::fail(3, "invalid symlink target component in Git tree"),
        }
    }
    Ok(())
}

/// Materialize the exact, complete Git tree of `head_sha` into `staging_dir` using
/// `git ls-tree -r -z` and `git cat-file --batch` (ignoring PR `.gitattributes`
/// `export-ignore` and `export-subst` completely) and verify every written byte
/// against the tree listing.
pub fn materialize_verified_tree(
    root: &Path,
    head_sha: &str,
    staging_dir: &Path,
) -> Result<MaterializedTree> {
    if staging_dir.exists() {
        return store::fail(3, "sandbox staging directory already exists");
    }
    fs::create_dir_all(staging_dir)?;

    let ls = run_git_cmd(root, &["ls-tree", "-r", "-z", head_sha])?;
    if !ls.status.success() {
        let _ = fs::remove_dir_all(staging_dir);
        return store::fail(
            3,
            format!(
                "git ls-tree failed for {head_sha}: {}",
                String::from_utf8_lossy(&ls.stderr).trim()
            ),
        );
    }

    let mut entries = Vec::new();
    for rec in ls.stdout.split(|&b| b == 0) {
        if rec.is_empty() {
            continue;
        }
        let Some(tab) = rec.iter().position(|&b| b == b'\t') else {
            let _ = fs::remove_dir_all(staging_dir);
            return store::fail(3, "malformed git ls-tree record");
        };
        let header = std::str::from_utf8(&rec[..tab])
            .map_err(|_| Error(3, "non-UTF-8 git ls-tree header".into()))?;
        let parts: Vec<&str> = header.split(' ').collect();
        if parts.len() != 3 {
            let _ = fs::remove_dir_all(staging_dir);
            return store::fail(3, "unexpected git ls-tree header fields");
        }
        let mode = parts[0].to_owned();
        let kind = parts[1].to_owned();
        let oid = parts[2].to_owned();
        let path = std::str::from_utf8(&rec[tab + 1..])
            .map_err(|_| Error(3, "non-UTF-8 path in git ls-tree".into()))?
            .to_owned();
        if mode == "160000" || kind == "commit" {
            let _ = fs::remove_dir_all(staging_dir);
            return store::fail(
                3,
                format!("gitlink/submodule '{path}' is unsupported in sandbox materialization"),
            );
        }
        if kind != "blob" || !matches!(mode.as_str(), "100644" | "100755" | "120000") {
            let _ = fs::remove_dir_all(staging_dir);
            return store::fail(
                3,
                format!("unsupported git tree entry mode '{mode}' kind '{kind}' for '{path}'"),
            );
        }
        validate_tree_rel_path(&path)?;
        entries.push(TreeEntry { mode, oid, path });
    }

    let mut child = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["cat-file", "--batch"])
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Error(3, format!("failed to spawn git cat-file --batch: {e}")))?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| Error(3, "git cat-file stdin unavailable".into()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| Error(3, "git cat-file stdout unavailable".into()))?;
    let oids_input: Vec<String> = entries.iter().map(|e| e.oid.clone()).collect();
    let writer = std::thread::spawn(move || -> std::io::Result<()> {
        for oid in oids_input {
            writeln!(stdin, "{oid}")?;
        }
        stdin.flush()?;
        Ok(())
    });

    let mut reader = BufReader::new(stdout);
    let mut manifest_map: BTreeMap<String, (String, String)> = BTreeMap::new();

    let materialize_res: Result<()> = (|| {
        for entry in &entries {
            let mut header_line = String::new();
            let n = reader.read_line(&mut header_line)?;
            if n == 0 {
                return store::fail(3, "unexpected EOF from git cat-file --batch");
            }
            let trimmed = header_line.trim_end_matches(['\r', '\n']);
            let cols: Vec<&str> = trimmed.split(' ').collect();
            if cols.len() != 3 || cols[0] != entry.oid || cols[1] != "blob" {
                return store::fail(
                    3,
                    format!(
                        "git cat-file mismatch for '{}': got '{trimmed}'",
                        entry.path
                    ),
                );
            }
            let size: usize = cols[2]
                .parse()
                .map_err(|_| Error(3, "invalid blob size from git cat-file".into()))?;
            let mut buf = vec![0u8; size];
            reader.read_exact(&mut buf)?;
            let mut nl = [0u8; 1];
            reader.read_exact(&mut nl)?;
            if nl[0] != b'\n' {
                return store::fail(3, "missing trailing newline from git cat-file --batch");
            }

            let rel = validate_tree_rel_path(&entry.path)?;
            let dest = staging_dir.join(&rel);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }

            let content_sha = digest(&buf);
            if entry.mode == "120000" {
                let target = std::str::from_utf8(&buf)
                    .map_err(|_| Error(3, format!("non-UTF-8 symlink target at {}", entry.path)))?;
                validate_symlink_target_within_root(&rel, target)?;
                symlink(target, &dest)?;
            } else {
                fs::write(&dest, &buf)?;
                let mode = if entry.mode == "100755" { 0o755 } else { 0o644 };
                fs::set_permissions(&dest, fs::Permissions::from_mode(mode))?;
                // Verify written bytes match the exact streamed blob digest.
                let actual_sha = store::hash_file_nofollow(&dest)?;
                if actual_sha != content_sha {
                    return store::fail(
                        3,
                        format!("materialized file verification failed for '{}'", entry.path),
                    );
                }
            }
            manifest_map.insert(entry.path.clone(), (entry.mode.clone(), content_sha));
        }
        Ok(())
    })();

    let _ = writer.join();
    let status = child.wait()?;
    if let Err(err) = materialize_res {
        let _ = fs::remove_dir_all(staging_dir);
        return Err(err);
    }
    if !status.success() {
        let _ = fs::remove_dir_all(staging_dir);
        return store::fail(3, "git cat-file --batch exited with error");
    }

    if staging_dir.join(".git").exists() {
        let _ = fs::remove_dir_all(staging_dir);
        return store::fail(3, "sandbox staging tree must never contain .git");
    }

    let mut manifest_bytes = Vec::new();
    for (path, (mode, sha)) in &manifest_map {
        manifest_bytes.extend_from_slice(mode.as_bytes());
        manifest_bytes.push(b' ');
        manifest_bytes.extend_from_slice(sha.as_bytes());
        manifest_bytes.push(b' ');
        manifest_bytes.extend_from_slice(path.as_bytes());
        manifest_bytes.push(b'\n');
    }

    Ok(MaterializedTree {
        dir: staging_dir.to_path_buf(),
        tree_sha256: digest(&manifest_bytes),
        file_count: manifest_map.len(),
    })
}

/// Result of running one check command inside a Docker sandbox.
#[derive(Debug, Clone)]
pub struct SandboxExecResult {
    /// Process exit code (`None` when killed on timeout or cancellation).
    pub exit_code: Option<i32>,
    /// Bounded combined stdout/stderr capture.
    pub output: String,
    /// Whether output hit the capture size ceiling.
    pub truncated: bool,
    /// Whether the command exceeded `timeout_seconds`.
    pub timed_out: bool,
    /// Whether the command was aborted via cancellation signal.
    pub cancelled: bool,
    /// Container name used for this run.
    pub container_name: String,
    /// Whether explicit post-run container cleanup succeeded.
    pub container_cleaned: bool,
}

fn docker_rm_container(docker_bin: &str, container_name: &str) -> Result<()> {
    let mut cmd = Command::new(docker_bin);
    cmd.args(["rm", "-f", container_name])
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for key in [
        "PATH",
        "HOME",
        "DOCKER_HOST",
        "DOCKER_CONFIG",
        "XDG_RUNTIME_DIR",
    ] {
        if let Some(v) = std::env::var_os(key) {
            cmd.env(key, v);
        }
    }
    let out = cmd.output().map_err(|e| {
        Error(
            3,
            format!("failed to run docker rm -f {container_name}: {e}"),
        )
    })?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("no such container") || lower.contains("is already in progress") {
        return Ok(());
    }
    store::fail(
        3,
        format!("docker rm -f {container_name} failed: {}", stderr.trim()),
    )
}

fn docker_kill_container(docker_bin: &str, container_name: &str) {
    let mut cmd = Command::new(docker_bin);
    cmd.args(["kill", container_name])
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for key in [
        "PATH",
        "HOME",
        "DOCKER_HOST",
        "DOCKER_CONFIG",
        "XDG_RUNTIME_DIR",
    ] {
        if let Some(v) = std::env::var_os(key) {
            cmd.env(key, v);
        }
    }
    let _ = cmd.status();
}

fn append_cleanup_log(root: &Path, record: &Value) {
    let path = root.join(".kineti/sandbox-cleanup.jsonl");
    if store::safe_destination(&path).is_ok() {
        let _ = store::append(&path, record);
    }
}

/// Best-effort RAII guard for unexpected unwinds ONLY.
/// Normal execution always runs explicit, fallible cleanup and never relies on `Drop` alone.
struct StagingFallbackGuard {
    dir: PathBuf,
    armed: bool,
}
impl Drop for StagingFallbackGuard {
    fn drop(&mut self) {
        if self.armed && self.dir.exists() {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

/// Execute one base-branch command inside an ephemeral digest-pinned Docker container
/// mounting `tree.dir` read-only at `/workspace` with `--network=none`, dropped
/// capabilities, bounded writable `/tmp` tmpfs, and zero host credentials.
///
/// Cleanup intent/completion is recorded in `.kineti/sandbox-cleanup.jsonl`.
/// Cleanup failures are surfaced explicitly (`exit 3`) rather than swallowed.
#[allow(clippy::too_many_arguments)]
pub fn run_command_in_docker(
    root: &Path,
    docker_bin: &str,
    cfg: &SandboxConfig,
    tree: &MaterializedTree,
    argv: &[String],
    cancel: Option<Arc<AtomicBool>>,
) -> Result<SandboxExecResult> {
    if argv.is_empty() || argv[0].is_empty() || argv.iter().any(|s| s.contains('\0')) {
        return store::fail(
            2,
            "sandbox command must be a nonempty argv without NUL bytes",
        );
    }
    validate_sandbox_image(&cfg.image)?;

    let run_id = store::nonce()?;
    let container_name = format!("kineti-sbx-{run_id}");
    let uid = unsafe { libc::geteuid() };
    let gid = unsafe { libc::getegid() };
    let user_spec = format!("{uid}:{gid}");
    let staging_str = tree.dir.to_string_lossy();
    if staging_str.contains(':') {
        return store::fail(
            3,
            "sandbox staging directory path contains ':' which cannot be safely bind-mounted with --volume",
        );
    }
    let mount_spec = format!("{staging_str}:/workspace:ro");
    let tmpfs_spec = format!("/tmp:rw,exec,nosuid,nodev,size={}", cfg.tmpfs_size);

    append_cleanup_log(
        root,
        &json!({
            "at": store::now(),
            "kind": "intent",
            "run_id": run_id,
            "container_name": container_name,
            "staging_dir": tree.dir,
            "image": cfg.image,
        }),
    );

    let mut cmd = Command::new(docker_bin);
    cmd.args([
        "run",
        "--rm",
        "--name",
        &container_name,
        "--label",
        &format!("kineti.run_id={run_id}"),
        "--network=none",
        "--read-only",
        "--cap-drop=ALL",
        "--security-opt=no-new-privileges:true",
        "--pids-limit",
        &cfg.pids_limit.to_string(),
        "--memory",
        &cfg.memory,
        "--user",
        &user_spec,
        "--volume",
        &mount_spec,
        "--workdir",
        "/workspace",
        "--tmpfs",
        &tmpfs_spec,
        "-e",
        "HOME=/tmp/kineti-home",
        "-e",
        "TMPDIR=/tmp/kineti-tmp",
        "-e",
        "CARGO_TARGET_DIR=/tmp/kineti-build",
        "-e",
        "PYTHONDONTWRITEBYTECODE=1",
        "-e",
        "GOCACHE=/tmp/kineti-gocache",
        "-e",
        "XDG_CACHE_HOME=/tmp/kineti-cache",
        &cfg.image,
    ])
    .args(argv)
    .current_dir(root)
    .env_clear()
    .process_group(0)
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    // Pass only minimal docker-client host variables (never GITHUB_TOKEN / AWS_* / API keys).
    for key in [
        "PATH",
        "HOME",
        "DOCKER_HOST",
        "DOCKER_CONFIG",
        "XDG_RUNTIME_DIR",
    ] {
        if let Some(v) = std::env::var_os(key) {
            cmd.env(key, v);
        }
    }

    let mut child = cmd.spawn().map_err(|e| {
        Error(
            3,
            format!("failed to invoke docker for --sandbox docker (ensure Docker is installed and running): {e}"),
        )
    })?;

    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();

    let out_reader = std::thread::spawn(move || -> (Vec<u8>, bool) {
        let mut buf = Vec::new();
        let mut truncated = false;
        if let Some(ref mut pipe) = stdout_pipe {
            let mut chunk = [0u8; 8192];
            while let Ok(n) = pipe.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                let rem = MAX_SANDBOX_OUTPUT_BYTES.saturating_sub(buf.len());
                if rem > 0 {
                    buf.extend_from_slice(&chunk[..n.min(rem)]);
                }
                if n > rem {
                    truncated = true;
                }
            }
        }
        (buf, truncated)
    });
    let err_reader = std::thread::spawn(move || -> (Vec<u8>, bool) {
        let mut buf = Vec::new();
        let mut truncated = false;
        if let Some(ref mut pipe) = stderr_pipe {
            let mut chunk = [0u8; 8192];
            while let Ok(n) = pipe.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                let rem = MAX_SANDBOX_OUTPUT_BYTES.saturating_sub(buf.len());
                if rem > 0 {
                    buf.extend_from_slice(&chunk[..n.min(rem)]);
                }
                if n > rem {
                    truncated = true;
                }
            }
        }
        (buf, truncated)
    });

    let deadline = Instant::now() + Duration::from_secs(cfg.timeout_seconds);
    let mut timed_out = false;
    let mut cancelled = false;
    let exit_code: Option<i32> = loop {
        if SIGNAL_CANCELLED.load(Ordering::SeqCst)
            || cancel
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::SeqCst))
        {
            cancelled = true;
            docker_kill_container(docker_bin, &container_name);
            let _ = unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
            let _ = child.wait();
            break None;
        }
        match child.try_wait()? {
            Some(status) => break status.code(),
            None => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    docker_kill_container(docker_bin, &container_name);
                    let _ = unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    };

    let (out_bytes, out_trunc) = out_reader.join().unwrap_or_default();
    let (err_bytes, err_trunc) = err_reader.join().unwrap_or_default();
    let mut combined = String::from_utf8_lossy(&out_bytes).into_owned();
    if !err_bytes.is_empty() {
        if !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str(&String::from_utf8_lossy(&err_bytes));
    }

    // Explicit container cleanup — never rely solely on `--rm` or `Drop`.
    let rm_res = docker_rm_container(docker_bin, &container_name);
    let container_cleaned = rm_res.is_ok();
    append_cleanup_log(
        root,
        &json!({
            "at": store::now(),
            "kind": "container_cleanup",
            "run_id": run_id,
            "container_name": container_name,
            "cleaned": container_cleaned,
            "timed_out": timed_out,
            "cancelled": cancelled,
            "error": rm_res.as_ref().err().map(|e| e.1.clone()),
        }),
    );
    if let Err(err) = rm_res {
        return store::fail(
            3,
            format!(
                "sandbox cleanup failed ({}); manual cleanup required: docker rm -f {container_name}",
                err.1
            ),
        );
    }

    Ok(SandboxExecResult {
        exit_code,
        output: combined,
        truncated: out_trunc || err_trunc,
        timed_out,
        cancelled,
        container_name,
        container_cleaned,
    })
}

/// Clean up a materialized sandbox staging directory explicitly and record outcome.
/// Fails with exit 3 and manual cleanup instructions if removal fails.
pub fn cleanup_staging_dir(root: &Path, staging_dir: &Path) -> Result<()> {
    let res = if staging_dir.exists() {
        fs::remove_dir_all(staging_dir)
    } else {
        Ok(())
    };
    append_cleanup_log(
        root,
        &json!({
            "at": store::now(),
            "kind": "staging_cleanup",
            "staging_dir": staging_dir,
            "cleaned": res.is_ok(),
            "error": res.as_ref().err().map(ToString::to_string),
        }),
    );
    if let Err(e) = res {
        return store::fail(
            3,
            format!(
                "sandbox staging cleanup failed ({e}); manual cleanup required: rm -rf {}",
                staging_dir.display()
            ),
        );
    }
    Ok(())
}

/// Run a scoped sandbox session with a materialized verified `head_sha` tree,
/// explicit staging cleanup, and a secondary unwind fallback guard.
pub fn with_verified_staging<T, F>(root: &Path, head_sha: &str, f: F) -> Result<T>
where
    F: FnOnce(&MaterializedTree) -> Result<T>,
{
    let staging_dir = root
        .join(".kineti")
        .join(format!("sandbox-staging-{}", store::nonce()?));
    store::safe_destination(&staging_dir)?;
    let tree = materialize_verified_tree(root, head_sha, &staging_dir)?;
    let mut guard = StagingFallbackGuard {
        dir: staging_dir.clone(),
        armed: true,
    };
    let work_res = f(&tree);
    let cleanup_res = cleanup_staging_dir(root, &staging_dir);
    guard.armed = false;
    match (work_res, cleanup_res) {
        (Ok(val), Ok(())) => Ok(val),
        (Err(work_err), Ok(())) => Err(work_err),
        (Ok(_), Err(clean_err)) => Err(clean_err),
        (Err(work_err), Err(clean_err)) => {
            store::fail(3, format!("{}; additionally {}", work_err.1, clean_err.1))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_repo() -> PathBuf {
        let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.kineti/native-gate-tests")
            .join(store::nonce().unwrap());
        fs::create_dir_all(&p).unwrap();
        p.canonicalize().unwrap()
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    #[test]
    fn sandbox_image_requires_immutable_sha256_digest() {
        let valid = "ghcr.io/example/ci-base@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        assert!(validate_sandbox_image(valid).is_ok());

        for bad in [
            "",
            "python:3.12",
            "rust:latest",
            "ubuntu@sha256:short",
            "ubuntu@sha256:0123456789ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef",
            "--privileged@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        ] {
            assert_eq!(validate_sandbox_image(bad).unwrap_err().0, 2, "{bad}");
        }

        // Base-branch pinned image cannot be overridden by --sandbox-image
        let policy = json!({"sandbox": {"image": valid}});
        let other = "ghcr.io/evil/img@sha256:fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
        assert_eq!(
            SandboxConfig::from_base_policy(&policy, Some(other))
                .unwrap_err()
                .0,
            2
        );
        assert!(SandboxConfig::from_base_policy(&policy, Some(valid)).is_ok());
    }

    #[test]
    fn materialize_verified_tree_ignores_export_ignore_and_export_subst_and_excludes_dot_git() {
        let dir = temp_repo();
        git(&dir, &["init", "-b", "main"]);
        git(&dir, &["config", "user.name", "Kineti Test"]);
        git(&dir, &["config", "user.email", "test@kineti.invalid"]);

        // Malicious PR tries to strip `tests/` via export-ignore and mutate `app.txt` via export-subst.
        fs::create_dir_all(dir.join("tests")).unwrap();
        fs::write(
            dir.join(".gitattributes"),
            "tests/ export-ignore\ntests/** export-ignore\napp.txt export-subst\n",
        )
        .unwrap();
        fs::write(
            dir.join("tests/test_secret.py"),
            "def test_must_exist(): pass\n",
        )
        .unwrap();
        fs::write(dir.join("app.txt"), "rev=$Format:%H$\n").unwrap();
        git(
            &dir,
            &["add", ".gitattributes", "tests/test_secret.py", "app.txt"],
        );
        git(&dir, &["commit", "-m", "pr with export-ignore"]);
        let head_sha = git(&dir, &["rev-parse", "HEAD"]);

        let staging = dir.join(".kineti/test-staging");
        let tree = materialize_verified_tree(&dir, &head_sha, &staging).unwrap();
        assert!(tree.dir.join("tests/test_secret.py").is_file());
        assert_eq!(
            fs::read_to_string(tree.dir.join("app.txt")).unwrap(),
            "rev=$Format:%H$\n"
        );
        assert!(!tree.dir.join(".git").exists());
        assert_eq!(tree.file_count, 3);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sandbox_timeout_cancellation_and_cleanup_failure_are_handled_explicitly() {
        let dir = temp_repo();
        fs::create_dir_all(dir.join(".kineti")).unwrap();
        let staging = dir.join(".kineti/fake-tree");
        fs::create_dir_all(&staging).unwrap();
        let tree = MaterializedTree {
            dir: staging.clone(),
            tree_sha256: "a".repeat(64),
            file_count: 0,
        };
        let image = "ghcr.io/example/ci@sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_owned();

        // 1. Timeout test: fake docker sleeps 10s, timeout is 1s -> timed_out=true and cleaned up.
        let docker_timeout = dir.join("fake-docker-timeout");
        fs::write(
            &docker_timeout,
            "#!/bin/sh\nif [ \"$1\" = \"run\" ]; then sleep 10; exit 0; fi\nexit 0\n",
        )
        .unwrap();
        fs::set_permissions(&docker_timeout, fs::Permissions::from_mode(0o755)).unwrap();
        let cfg_timeout = SandboxConfig {
            image: image.clone(),
            memory: "512m".into(),
            pids_limit: 64,
            tmpfs_size: "128m".into(),
            timeout_seconds: 1,
        };
        let res_timeout = run_command_in_docker(
            &dir,
            docker_timeout.to_str().unwrap(),
            &cfg_timeout,
            &tree,
            &["true".into()],
            None,
        )
        .unwrap();
        assert!(res_timeout.timed_out);
        assert!(!res_timeout.cancelled);
        assert!(res_timeout.exit_code.is_none());
        assert!(res_timeout.container_cleaned);

        // 2. Cancellation test: cancel flag flips true after 100ms -> cancelled=true and cleaned up.
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = Arc::clone(&cancel);
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            cancel_bg.store(true, Ordering::SeqCst);
        });
        let cfg_cancel = SandboxConfig {
            timeout_seconds: 10,
            ..cfg_timeout.clone()
        };
        let res_cancel = run_command_in_docker(
            &dir,
            docker_timeout.to_str().unwrap(),
            &cfg_cancel,
            &tree,
            &["true".into()],
            Some(cancel),
        )
        .unwrap();
        t.join().unwrap();
        assert!(res_cancel.cancelled);
        assert!(!res_cancel.timed_out);
        assert!(res_cancel.exit_code.is_none());
        assert!(res_cancel.container_cleaned);

        // 3. Cleanup failure test: fake docker `rm -f` fails -> exit 3 with explicit manual cleanup command.
        let docker_rm_fail = dir.join("fake-docker-rm-fail");
        fs::write(
            &docker_rm_fail,
            "#!/bin/sh\nif [ \"$1\" = \"rm\" ]; then echo 'permission denied removing container' >&2; exit 1; fi\nexit 0\n",
        )
        .unwrap();
        fs::set_permissions(&docker_rm_fail, fs::Permissions::from_mode(0o755)).unwrap();
        let err = run_command_in_docker(
            &dir,
            docker_rm_fail.to_str().unwrap(),
            &cfg_cancel,
            &tree,
            &["true".into()],
            None,
        )
        .unwrap_err();
        assert_eq!(err.0, 3);
        assert!(err.1.contains("sandbox cleanup failed"));
        assert!(err.1.contains("docker rm -f kineti-sbx-"));
        let log_raw = fs::read_to_string(dir.join(".kineti/sandbox-cleanup.jsonl")).unwrap();
        assert!(log_raw.contains("\"cleaned\":false"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn materialize_refuses_escaping_and_absolute_symlinks_and_reports_staging_cleanup_failure() {
        let dir = temp_repo();
        git(&dir, &["init", "-b", "main"]);
        git(&dir, &["config", "user.name", "Kineti Test"]);
        git(&dir, &["config", "user.email", "test@kineti.invalid"]);

        // 1. Escaping relative symlink in Git tree is refused.
        symlink("../outside-secret", dir.join("escape-link")).unwrap();
        git(&dir, &["add", "escape-link"]);
        git(&dir, &["commit", "-m", "escaping symlink"]);
        let escape_sha = git(&dir, &["rev-parse", "HEAD"]);
        let escape_err =
            materialize_verified_tree(&dir, &escape_sha, &dir.join(".kineti/sbx-escape"))
                .unwrap_err();
        assert_eq!(escape_err.0, 3);
        assert!(escape_err.1.contains("escaping symlink target refused"));
        assert!(!dir.join(".kineti/sbx-escape").exists());

        // 2. Absolute symlink in Git tree is refused.
        fs::remove_file(dir.join("escape-link")).unwrap();
        symlink("/etc/passwd", dir.join("abs-link")).unwrap();
        git(&dir, &["add", "-A"]);
        git(&dir, &["commit", "-m", "absolute symlink"]);
        let abs_sha = git(&dir, &["rev-parse", "HEAD"]);
        let abs_err =
            materialize_verified_tree(&dir, &abs_sha, &dir.join(".kineti/sbx-abs")).unwrap_err();
        assert_eq!(abs_err.0, 3);
        assert!(abs_err.1.contains("absolute symlink target refused"));
        assert!(!dir.join(".kineti/sbx-abs").exists());

        // 3. Staging cleanup failure on read-only parent dir surfaces exit 3 + manual rm -rf command.
        if unsafe { libc::geteuid() } != 0 {
            let locked_parent = dir.join(".kineti/locked-parent");
            let stuck_staging = locked_parent.join("staging-child");
            fs::create_dir_all(&stuck_staging).unwrap();
            fs::write(stuck_staging.join("file.txt"), "x").unwrap();
            fs::set_permissions(&locked_parent, fs::Permissions::from_mode(0o555)).unwrap();
            let clean_err = cleanup_staging_dir(&dir, &stuck_staging).unwrap_err();
            fs::set_permissions(&locked_parent, fs::Permissions::from_mode(0o755)).unwrap();
            assert_eq!(clean_err.0, 3);
            assert!(clean_err.1.contains("sandbox staging cleanup failed"));
            assert!(clean_err.1.contains("rm -rf"));
            let log_raw = fs::read_to_string(dir.join(".kineti/sandbox-cleanup.jsonl")).unwrap();
            assert!(log_raw.contains("\"kind\":\"staging_cleanup\""));
            assert!(log_raw.contains("\"cleaned\":false"));
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
