//! Project-local files, strict records, and interruption-visible locks.
use crate::compat::{canonical, digest, hex_encode};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{Read, Write},
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Gate failure with stable process exit meaning.
#[derive(Debug)]
pub struct Error(pub i32, pub String);
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.1)
    }
}
impl std::error::Error for Error {}
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self(3, e.to_string())
    }
}
impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Self(3, e.to_string())
    }
}
/// Gate result.
pub type Result<T> = std::result::Result<T, Error>;
/// Explicit failure.
pub fn fail<T>(code: i32, text: impl Into<String>) -> Result<T> {
    Err(Error(code, text.into()))
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (y + i64::from(m <= 2), m as u32, d as u32)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m = u64::from(m);
    let d = u64::from(d);
    let doy = (153 * if m > 2 { m - 3 } else { m + 9 } + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

/// Current UTC Unix timestamp in signed nanoseconds.
pub(crate) fn now_unix_nanos() -> i128 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i128,
        Err(e) => -(e.duration().as_nanos() as i128),
    }
}

/// Strictly parse an ASCII RFC 3339 timestamp into signed Unix epoch nanoseconds.
pub(crate) fn parse_rfc3339_unix_nanos(s: &str) -> Option<i128> {
    let b = s.as_bytes();
    if b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't' | b' ')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let digits = |start: usize, len: usize| -> Option<u32> {
        let mut v = 0u32;
        for &c in b.get(start..start + len)? {
            if !c.is_ascii_digit() {
                return None;
            }
            v = v * 10 + u32::from(c - b'0');
        }
        Some(v)
    };
    let year = digits(0, 4)? as i64;
    let month = digits(5, 2)?;
    let day = digits(8, 2)?;
    let hour = digits(11, 2)? as i64;
    let min = digits(14, 2)? as i64;
    let sec = digits(17, 2)? as i64;
    let leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if leap {
                29
            } else {
                28
            }
        }
        _ => return None,
    };
    if day == 0 || day > max_day || hour > 23 || min > 59 || sec > 60 {
        return None;
    }
    let mut idx = 19;
    let mut nanos = 0i128;
    if b.get(idx) == Some(&b'.') {
        idx += 1;
        let mut frac_len = 0usize;
        let mut scale = 100_000_000i128;
        while let Some(&c) = b.get(idx) {
            if !c.is_ascii_digit() {
                break;
            }
            if frac_len < 9 {
                nanos += i128::from(c - b'0') * scale;
                scale /= 10;
            }
            frac_len += 1;
            idx += 1;
        }
        if frac_len == 0 {
            return None;
        }
    }
    let offset_sec = match b.get(idx) {
        Some(b'Z' | b'z') => {
            idx += 1;
            0i64
        }
        Some(&sign @ (b'+' | b'-')) => {
            let oh = digits(idx + 1, 2)? as i64;
            if b.get(idx + 3) != Some(&b':') {
                return None;
            }
            let om = digits(idx + 4, 2)? as i64;
            if oh > 23 || om > 59 {
                return None;
            }
            idx += 6;
            let mag = oh * 3600 + om * 60;
            if sign == b'+' {
                mag
            } else {
                -mag
            }
        }
        _ => return None,
    };
    if idx != b.len() {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let secs = days * 86_400 + hour * 3600 + min * 60 + sec - offset_sec;
    Some(i128::from(secs) * 1_000_000_000 + nanos)
}

/// UTC timestamp independent of the local timezone.
pub fn now() -> String {
    let total_ns = now_unix_nanos();
    let secs = total_ns.div_euclid(1_000_000_000) as i64;
    let nanos = total_ns.rem_euclid(1_000_000_000) as u32;
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    let hour = tod / 3600;
    let min = (tod % 3600) / 60;
    let sec = tod % 60;
    if nanos == 0 {
        format!("{y:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}Z")
    } else {
        let mut frac = format!("{nanos:09}");
        while frac.ends_with('0') {
            frac.pop();
        }
        format!("{y:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}.{frac}Z")
    }
}
/// Fill `dst` from the OS CSPRNG without opening `/dev/urandom` on Linux/macOS.
pub(crate) fn fill_os_random(dst: &mut [u8]) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        let mut offset = 0usize;
        while offset < dst.len() {
            let chunk = dst.len() - offset;
            // Safety: `dst[offset..]` is valid, writable, and uniquely borrowed for `chunk` bytes.
            let n = unsafe { libc::getrandom(dst[offset..].as_mut_ptr().cast(), chunk, 0) };
            if n < 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                if err.raw_os_error() == Some(libc::ENOSYS) && offset == 0 {
                    return fs::File::open("/dev/urandom")?.read_exact(dst);
                }
                return Err(err);
            }
            if n == 0 {
                return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof));
            }
            offset += n as usize;
        }
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        // Safety: `dst` is valid, writable, and uniquely borrowed for `dst.len()` bytes.
        unsafe { libc::arc4random_buf(dst.as_mut_ptr().cast(), dst.len()) };
        Ok(())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        fs::File::open("/dev/urandom")?.read_exact(dst)
    }
}

/// Random identifier from the supported operating systems.
pub fn nonce() -> Result<String> {
    let mut b = [0u8; 16];
    fill_os_random(&mut b)?;
    Ok(hex_encode(&b))
}

/// Read raw bytes of a regular file without following leaf or Kineti-owned symlinks.
pub fn read_bytes_nofollow(path: &Path) -> Result<Vec<u8>> {
    safe_destination(path)?;
    #[cfg(unix)]
    let mut f = {
        use std::os::unix::fs::OpenOptionsExt;
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(path)
            .map_err(|e| {
                if e.raw_os_error() == Some(libc::ELOOP) {
                    Error(3, "symbolic-link state/config destination refused".into())
                } else {
                    Error::from(e)
                }
            })?
    };
    #[cfg(not(unix))]
    let mut f = OpenOptions::new().read(true).open(path)?;
    if !f.metadata()?.is_file() {
        return fail(3, format!("non-regular file refused: {}", path.display()));
    }
    let mut bytes = Vec::new();
    f.read_to_end(&mut bytes)?;
    Ok(bytes)
}
/// Read raw bytes and compute SHA-256 in a single pass.
pub(crate) fn read_bytes_with_sha256(path: &Path) -> Result<(Vec<u8>, String)> {
    let bytes = read_bytes_nofollow(path)?;
    let sha = digest(&bytes);
    Ok((bytes, sha))
}
/// Read UTF-8 text of a regular file without following leaf or Kineti-owned symlinks.
pub fn read_text_nofollow(path: &Path) -> Result<String> {
    let bytes = read_bytes_nofollow(path)?;
    String::from_utf8(bytes).map_err(|e| Error(3, e.to_string()))
}
/// Read a JSON value; missing and corruption remain distinct errors.
pub fn read(path: &Path) -> Result<Value> {
    Ok(serde_json::from_slice(&read_bytes_nofollow(path)?)?)
}
/// Parse strict JSONL rows from already-read bytes; never skips malformed or incomplete lines.
pub(crate) fn parse_lines_bytes(path: &Path, bytes: &[u8]) -> Result<Vec<Value>> {
    if !bytes.is_empty() && !bytes.ends_with(b"\n") {
        return fail(
            3,
            format!(
                "incomplete history: {}; inspect before recovery",
                path.display()
            ),
        );
    }
    let text = std::str::from_utf8(bytes).map_err(|e| Error(3, e.to_string()))?;
    text.lines()
        .map(|line| serde_json::from_str(line).map_err(Error::from))
        .collect()
}
/// Strict JSONL reader with single-pass SHA-256 digest and byte length.
pub(crate) fn lines_with_sha256(path: &Path) -> Result<(Vec<Value>, String, usize)> {
    safe_destination(path)?;
    if fs::symlink_metadata(path).is_err() {
        return Ok((vec![], digest([]), 0));
    }
    let (bytes, sha) = read_bytes_with_sha256(path)?;
    let len = bytes.len();
    let rows = parse_lines_bytes(path, &bytes)?;
    Ok((rows, sha, len))
}
/// Strict JSONL reader; never skip malformed or incomplete lines.
pub fn lines(path: &Path) -> Result<Vec<Value>> {
    safe_destination(path)?;
    if fs::symlink_metadata(path).is_err() {
        return Ok(vec![]);
    }
    let bytes = read_bytes_nofollow(path)?;
    parse_lines_bytes(path, &bytes)
}
/// Atomic pretty-printed JSON replacement with trailing newline, synced before rename.
pub(crate) fn write_pretty_atomic(path: &Path, value: &Value) -> Result<()> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    atomic(path, &bytes)
}
/// Atomic replacement, synced before rename, with private permissions.
pub fn write(path: &Path, value: &Value) -> Result<()> {
    write_pretty_atomic(path, value)
}
/// Execute `git -C <root> <args...>` with `GIT_DIR` / `GIT_WORK_TREE` cleared.
pub(crate) fn run_git(root: &Path, args: &[&str]) -> Result<std::process::Output> {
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
/// Return `true` for lowercase hexadecimal Git SHA-256 (or SHA-1 when `allow_sha1`).
pub(crate) fn is_hex_sha(text: &str, allow_sha1: bool) -> bool {
    (text.len() == 64 || (allow_sha1 && text.len() == 40))
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
/// Validate a non-empty command argv slice without empty executable or NUL bytes.
pub(crate) fn validate_argv_slice(argv: &[String], code: i32, msg: &str) -> Result<()> {
    if argv.is_empty() || argv[0].is_empty() || argv.iter().any(|s| s.contains('\0')) {
        return fail(code, msg);
    }
    Ok(())
}
/// Validate a JSON value is a non-empty array of strings without empty executable or NUL bytes.
pub(crate) fn validate_argv_value(value: &Value, code: i32, msg: &str) -> Result<()> {
    if value.as_array().is_none_or(|a| {
        a.is_empty()
            || a[0].as_str().is_none_or(str::is_empty)
            || a.iter()
                .any(|v| v.as_str().is_none_or(|s| s.contains('\0')))
    }) {
        return fail(code, msg);
    }
    Ok(())
}
/// Stream-hash a regular file using a caller-supplied scratch buffer without following a trailing symlink.
pub(crate) fn hash_file_nofollow_with_buf(path: &Path, buf: &mut [u8]) -> Result<String> {
    #[cfg(unix)]
    let mut f = {
        use std::os::unix::fs::OpenOptionsExt;
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(path)?
    };
    #[cfg(not(unix))]
    let mut f = OpenOptions::new().read(true).open(path)?;
    if !f.metadata()?.is_file() {
        return fail(3, format!("non-regular file refused: {}", path.display()));
    }
    let mut hasher = Sha256::new();
    loop {
        match f.read(buf) {
            Ok(0) => break,
            Ok(n) => hasher.update(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(hex_encode(&hasher.finalize()))
}
/// Stream-hash a regular file in 64 KiB chunks without following a trailing symlink.
/// Refuses symlinks, directories, FIFOs, sockets, and device nodes with exit code 3.
pub fn hash_file_nofollow(path: &Path) -> Result<String> {
    let mut buf = vec![0u8; 65536];
    hash_file_nofollow_with_buf(path, &mut buf)
}
/// Refuse symbolic links at the destination leaf and within Kineti-owned subtrees,
/// while allowing canonical OS or user-root ancestor symlinks (such as `/tmp` or a
/// symlinked project root or Codex home).
pub fn safe_destination(path: &Path) -> Result<()> {
    fn reject_symlink(p: &Path) -> Result<()> {
        if let Ok(meta) = fs::symlink_metadata(p) {
            if meta.file_type().is_symlink() {
                return fail(3, "symbolic-link state/config destination refused");
            }
        }
        Ok(())
    }
    reject_symlink(path)?;
    let comps: Vec<Component<'_>> = path.components().collect();
    let len = comps.len();
    let mut boundary: Option<usize> = None;
    for i in (0..len.saturating_sub(1)).rev() {
        if let Component::Normal(name) = comps[i] {
            if name == ".kineti-backups" {
                boundary = Some(i);
                break;
            }
            if name == "kineti-gate"
                && i > 0
                && matches!(comps[i - 1], Component::Normal(prev) if prev == "skills")
            {
                boundary = Some(i);
                break;
            }
            if name == ".kineti" {
                let outer_harness = i + 1 < len
                    && matches!(
                        comps[i + 1],
                        Component::Normal(next)
                            if next == "native-gate-tests"
                                || next == "runner-tests"
                                || next == "self-test"
                    )
                    && (len - 1 - i) > 2;
                if !outer_harness {
                    boundary = Some(i);
                }
                break;
            }
        }
    }
    if let Some(start) = boundary {
        let mut prefix = PathBuf::new();
        for (idx, comp) in comps.iter().enumerate() {
            if idx >= start && matches!(comp, Component::ParentDir) {
                return fail(3, "parent escape in state/config destination refused");
            }
            prefix.push(comp.as_os_str());
            if idx >= start {
                reject_symlink(&prefix)?;
            }
        }
    }
    Ok(())
}
/// Atomic bytes with explicit Unix file mode for config, hooks, backups, and JSON.
pub(crate) fn atomic_with_mode(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    safe_destination(path)?;
    let parent = path
        .parent()
        .ok_or_else(|| Error(2, "missing parent".into()))?;
    if !parent.as_os_str().is_empty() {
        fs::create_dir_all(parent)?;
    }
    safe_destination(path)?;
    let tmp = parent.join(format!(".kineti-{}.tmp", nonce()?));
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&tmp)?;
    if let Err(e) = f
        .write_all(bytes)
        .and_then(|()| f.set_permissions(fs::Permissions::from_mode(mode)))
        .and_then(|()| f.sync_all())
    {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    drop(f);
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            let _ = fs::remove_file(&tmp);
            return fail(3, "symbolic-link state/config destination refused");
        }
    }
    fs::rename(&tmp, path)?;
    let sync_dir = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    fs::File::open(sync_dir)?.sync_all()?;
    Ok(())
}
/// Atomic bytes for config/backups as well as JSON.
pub fn atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    atomic_with_mode(path, bytes, 0o600)
}
/// Durable append. Caller holds the appropriate shared operation lock.
pub fn append(path: &Path, value: &Value) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    safe_destination(path)?;
    let parent = path
        .parent()
        .ok_or_else(|| Error(2, "missing parent".into()))?;
    if !parent.as_os_str().is_empty() {
        fs::create_dir_all(parent)?;
    }
    let mut line = serde_json::to_string(value)?;
    line.push('\n');
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    f.write_all(line.as_bytes())?;
    f.sync_all()?;
    Ok(())
}
/// A crashed owner leaves the lock for explicit inspection, never timeout reclamation.
pub struct Lock(PathBuf);
impl Lock {
    /// Acquire an exclusive operation lock without touching protected payload files.
    pub fn take(path: &Path) -> Result<Self> {
        use std::os::unix::fs::OpenOptionsExt;
        safe_destination(path)?;
        let parent = path
            .parent()
            .ok_or_else(|| Error(2, "missing parent".into()))?;
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(path)
            {
                Ok(mut f) => {
                    f.write_all(
                        json!({"pid":std::process::id(),"at":now()})
                            .to_string()
                            .as_bytes(),
                    )?;
                    f.sync_all()?;
                    return Ok(Self(path.into()));
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
                        return fail(3, "symbolic-link state/config destination refused");
                    }
                    if Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(10));
                    } else {
                        return fail(
                            3,
                            "operation locked; inspect interrupted work before explicit recovery",
                        );
                    }
                }
                Err(e) => return Err(e.into()),
            }
        }
    }
}
impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
/// Require initialized state; never invent a locked goal.
pub fn state(root: &Path) -> Result<Value> {
    let p = root.join(".kineti/state.json");
    safe_destination(&p)?;
    if fs::symlink_metadata(&p).is_err() {
        return fail(3,"project state missing: preview kineti init --goal <explicit-goal>, then apply it; damaged records require recovery");
    }
    let v = read(&p)?;
    if !v.is_object() || !(v["root_goal"].is_string() || v["root_goal"]["description"].is_string())
    {
        return fail(
            3,
            "damaged project state: inspect and use reviewed recovery; init cannot repair records",
        );
    }
    Ok(v)
}
/// A declared project input must resolve inside the already-canonicalized project root.
pub(crate) fn input_with_canon(root: &Path, root_canon: &Path, rel: &str) -> Result<PathBuf> {
    let p = Path::new(rel);
    if rel.is_empty()
        || p.is_absolute()
        || p.components().any(|c| matches!(c, Component::ParentDir))
    {
        return fail(2, "input must be a relative project path");
    }
    let full = root.join(p).canonicalize()?;
    if !full.starts_with(root_canon) {
        return fail(2, "input resolves outside project");
    }
    Ok(full)
}
/// A declared project input must resolve inside the project.
pub fn input(root: &Path, rel: &str) -> Result<PathBuf> {
    let root_canon = root.canonicalize()?;
    input_with_canon(root, &root_canon, rel)
}
/// Validate and resolve a symlink-free output path strictly inside `root`.
pub(crate) fn resolve_project_path(
    root: &Path,
    path: &Path,
    label: &str,
    check_ancestor_canon: bool,
) -> Result<PathBuf> {
    let raw = path.as_os_str();
    if raw.is_empty() || raw.as_bytes().contains(&0) {
        return fail(2, format!("{label} must be nonempty without NUL bytes"));
    }
    let canon_root = root.canonicalize()?;
    let rel: PathBuf = if path.is_absolute() {
        if path.components().any(|c| matches!(c, Component::ParentDir)) {
            return fail(2, format!("{label} must not traverse parent directories"));
        }
        if let Ok(stripped) = path.strip_prefix(&canon_root) {
            stripped.to_path_buf()
        } else if let Ok(stripped) = path.strip_prefix(root) {
            stripped.to_path_buf()
        } else {
            return fail(2, format!("{label} must remain inside the project root"));
        }
    } else {
        if path.components().any(|c| matches!(c, Component::ParentDir)) {
            return fail(
                2,
                format!("relative {label} must not traverse parent directories"),
            );
        }
        path.to_path_buf()
    };
    if rel.as_os_str().is_empty() {
        return fail(
            2,
            format!("{label} must name a file inside the project root"),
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
                        return fail(3, format!("symbolic-link {label} destination refused"));
                    }
                }
            }
            _ => return fail(2, format!("invalid {label} component")),
        }
    }
    if check_ancestor_canon {
        if let Some(parent) = cur.parent() {
            let mut probe = parent.to_path_buf();
            while !probe.exists() {
                let Some(next) = probe.parent() else { break };
                probe = next.to_path_buf();
            }
            if probe.exists() && !probe.canonicalize()?.starts_with(&canon_root) {
                return fail(3, format!("{label} resolves outside the project root"));
            }
        }
    }
    safe_destination(&cur)?;
    Ok(cur)
}
const MAX_INVENTORY_DEPTH: usize = 64;

const TIER2_SKIP_DIRS: &[&str] = &[
    ".git",
    ".kineti",
    ".agents",
    "node_modules",
    ".next",
    "coverage",
    ".cache",
    ".DS_Store",
    ".pytest_cache",
    "__pycache__",
    ".mypy_cache",
    ".ruff_cache",
    ".venv",
    ".turbo",
    ".tsbuildinfo",
    ".gradle",
];

fn is_known_build_target(root: &Path, depth: usize, name: &str, rel: &str) -> bool {
    if name != "target" {
        return false;
    }
    (depth == 0
        && (root.join("Cargo.toml").is_file()
            || root.join("core-native/Cargo.toml").is_file()
            || root.join("pom.xml").is_file()))
        || (depth == 1
            && rel == "core-native/target"
            && root.join("core-native/Cargo.toml").is_file())
}

/// Resolve worktree root status and `info/exclude` path in one `git rev-parse` subprocess.
fn git_worktree_exclude(root: &Path) -> Option<PathBuf> {
    let out = run_git(
        root,
        &[
            "rev-parse",
            "--is-inside-work-tree",
            "--show-toplevel",
            "--git-path",
            "info/exclude",
        ],
    )
    .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = std::str::from_utf8(&out.stdout).ok()?;
    let mut lines = text.lines();
    let inside = lines.next()?.trim();
    let top = lines.next()?.trim();
    let excl = lines.next()?.trim();
    if inside != "true" || top.is_empty() || excl.is_empty() {
        return None;
    }
    let top_canon = Path::new(top).canonicalize().ok()?;
    let root_canon = root.canonicalize().ok()?;
    if top_canon != root_canon {
        return None;
    }
    let p = Path::new(excl);
    Some(if p.is_absolute() {
        p.to_path_buf()
    } else {
        root.join(p)
    })
}

fn collect_gitignores(
    root: &Path,
    dir: &Path,
    depth: usize,
    buf: &mut [u8],
    out: &mut Vec<(String, String, bool)>,
) -> Result<()> {
    if depth >= MAX_INVENTORY_DEPTH {
        return Ok(());
    }
    let mut entries = fs::read_dir(dir)?.collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(fs::DirEntry::file_name);
    for e in entries {
        let name = e.file_name();
        let name_str = name.to_string_lossy();
        let ft = e.file_type()?;
        if name_str == ".gitignore" {
            let p = e.path();
            let rel = p
                .strip_prefix(root)
                .map_err(|err| Error(3, err.to_string()))?
                .to_str()
                .ok_or_else(|| Error(2, "non-UTF8 input path".into()))?
                .to_string();
            if ft.is_symlink() {
                out.push((
                    rel,
                    digest(format!("symlink:{}", fs::read_link(&p)?.display())),
                    false,
                ));
            } else if ft.is_file() {
                out.push((rel, hash_file_nofollow_with_buf(&p, buf)?, true));
            }
            continue;
        }
        if !ft.is_dir()
            || [
                ".git",
                ".kineti",
                ".agents",
                "node_modules",
                ".venv",
                ".pytest_cache",
                "__pycache__",
                ".mypy_cache",
                ".ruff_cache",
            ]
            .contains(&name_str.as_ref())
        {
            continue;
        }
        let p = e.path();
        if let Some(rel) = p.strip_prefix(root).ok().and_then(Path::to_str) {
            if is_known_build_target(root, depth, &name_str, rel) {
                continue;
            }
        }
        collect_gitignores(root, &p, depth + 1, buf, out)?;
    }
    Ok(())
}

fn inventory_git(
    root: &Path,
    exclude_path: &Path,
    buf: &mut [u8],
) -> Result<Vec<(String, String, bool)>> {
    let out = run_git(
        root,
        &[
            "-c",
            "core.excludesFile=/dev/null",
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
    )?;
    if !out.status.success() {
        return fail(
            3,
            format!(
                "git inventory failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        );
    }
    let mut entries = Vec::new();
    for raw in out.stdout.split(|b| *b == 0) {
        if raw.is_empty() {
            continue;
        }
        let rel = std::str::from_utf8(raw).map_err(|_| Error(2, "non-UTF8 input path".into()))?;
        if rel.split('/').any(|seg| {
            matches!(
                seg,
                ".kineti"
                    | ".agents"
                    | ".git"
                    | ".pytest_cache"
                    | "__pycache__"
                    | ".mypy_cache"
                    | ".ruff_cache"
            )
        }) {
            continue;
        }
        let full = root.join(rel);
        let meta = match fs::symlink_metadata(&full) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        if meta.file_type().is_symlink() {
            entries.push((
                rel.to_string(),
                digest(format!("symlink:{}", fs::read_link(&full)?.display())),
                false,
            ));
        } else if meta.file_type().is_file() {
            entries.push((
                rel.to_string(),
                hash_file_nofollow_with_buf(&full, buf)?,
                true,
            ));
        } else if meta.file_type().is_dir() {
            // Submodule/gitlink directory entry.
            continue;
        } else {
            return fail(3, format!("non-regular file in inventory refused: {rel}"));
        }
    }
    collect_gitignores(root, root, 0, buf, &mut entries)?;
    match fs::symlink_metadata(exclude_path) {
        Ok(meta) if meta.file_type().is_file() => {
            entries.push((
                ".git/info/exclude".to_string(),
                hash_file_nofollow_with_buf(exclude_path, buf)?,
                true,
            ));
        }
        Ok(meta) if meta.file_type().is_symlink() => {
            entries.push((
                ".git/info/exclude".to_string(),
                digest(format!(
                    "symlink:{}",
                    fs::read_link(exclude_path)?.display()
                )),
                false,
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    Ok(entries)
}

fn configured_excludes(root: &Path) -> Vec<String> {
    let path = root.join(".kineti/gate.json");
    let Ok(bytes) = fs::read(path) else {
        return vec![];
    };
    let Ok(val) = serde_json::from_slice::<Value>(&bytes) else {
        return vec![];
    };
    val.get("exclude")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim_start_matches("./").trim_matches('/').to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn excluded_by_config(name: &str, rel: &str, excludes: &[String]) -> bool {
    excludes.iter().any(|excl| {
        let prefix_match = rel
            .strip_prefix(excl.as_str())
            .is_some_and(|r| r.starts_with('/'));
        if excl.contains('/') {
            rel == excl || prefix_match
        } else {
            name == excl || rel == excl || prefix_match
        }
    })
}

fn inventory_walk(
    root: &Path,
    dir: &Path,
    depth: usize,
    excludes: &[String],
    buf: &mut [u8],
    out: &mut Vec<(String, String, bool)>,
) -> Result<()> {
    if depth >= MAX_INVENTORY_DEPTH {
        return fail(3, "inventory directory depth limit exceeded");
    }
    let mut entries = fs::read_dir(dir)?.collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(fs::DirEntry::file_name);
    for e in entries {
        let name = e.file_name();
        let name_str = name.to_string_lossy();
        if TIER2_SKIP_DIRS.contains(&name_str.as_ref()) {
            continue;
        }
        let p = e.path();
        let rel = p
            .strip_prefix(root)
            .map_err(|err| Error(3, err.to_string()))?
            .to_str()
            .ok_or_else(|| Error(2, "non-UTF8 input path".into()))?;
        if is_known_build_target(root, depth, &name_str, rel)
            || excluded_by_config(&name_str, rel, excludes)
        {
            continue;
        }
        let ft = e.file_type()?;
        if ft.is_symlink() {
            out.push((
                rel.to_string(),
                digest(format!("symlink:{}", fs::read_link(&p)?.display())),
                false,
            ));
        } else if ft.is_dir() {
            inventory_walk(root, &p, depth + 1, excludes, buf, out)?;
        } else if ft.is_file() {
            out.push((rel.to_string(), hash_file_nofollow_with_buf(&p, buf)?, true));
        } else {
            return fail(3, format!("non-regular file in inventory refused: {rel}"));
        }
    }
    Ok(())
}

/// Snapshot of workspace inventory with a lookup map containing non-symlink regular files only.
pub(crate) struct InventorySnapshot {
    pub value: Value,
    pub regular_files: BTreeMap<String, String>,
    pub digest: String,
    pub count: usize,
}

/// Native two-tier streaming inventory returning canonical JSON, digest, count, and regular-file cache.
pub(crate) fn inventory_detailed(root: &Path) -> Result<InventorySnapshot> {
    let mut buf = vec![0u8; 65536];
    let mut entries = if let Some(exclude_path) = git_worktree_exclude(root) {
        inventory_git(root, &exclude_path, &mut buf)?
    } else {
        let excludes = configured_excludes(root);
        let mut out = Vec::new();
        inventory_walk(root, root, 0, &excludes, &mut buf, &mut out)?;
        out
    };
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    entries.dedup_by(|a, b| a.0 == b.0);
    let count = entries.len();
    let mut regular_files = BTreeMap::new();
    let mut items = Vec::with_capacity(count);
    for (path, sha256, is_regular) in entries {
        if is_regular {
            regular_files.insert(path.clone(), sha256.clone());
        }
        items.push(json!({"path": path, "sha256": sha256}));
    }
    let value = Value::Array(items);
    let digest = inventory_digest(&value)?;
    Ok(InventorySnapshot {
        value,
        regular_files,
        digest,
        count,
    })
}

/// Native two-tier streaming inventory: Git-aware when `root` is a Git worktree root with
/// `git` available on `PATH`, falling back to a bounded pure-Rust `O_NOFOLLOW` walker.
pub fn inventory(root: &Path) -> Result<Value> {
    inventory_detailed(root).map(|snap| snap.value)
}
/// Content digest of an inventory.
pub fn inventory_digest(v: &Value) -> Result<String> {
    Ok(digest(canonical(v).map_err(|e| Error(3, e))?))
}

#[derive(Clone, Copy)]
enum GlobTok<T> {
    DoubleStarSlash,
    DoubleStar,
    Star,
    Question,
    Literal(T),
}

fn glob_match_slice<T: Copy + Eq>(pat: &[T], text: &[T], star: T, qmark: T, slash: T) -> bool {
    let mut tokens = Vec::with_capacity(pat.len());
    let mut i = 0;
    while i < pat.len() {
        if pat[i] == star && i + 1 < pat.len() && pat[i + 1] == star {
            i += 2;
            while i < pat.len() && pat[i] == star {
                i += 1;
            }
            if i < pat.len() && pat[i] == slash {
                i += 1;
                tokens.push(GlobTok::DoubleStarSlash);
            } else {
                tokens.push(GlobTok::DoubleStar);
            }
        } else if pat[i] == star {
            i += 1;
            tokens.push(GlobTok::Star);
        } else if pat[i] == qmark {
            i += 1;
            tokens.push(GlobTok::Question);
        } else {
            tokens.push(GlobTok::Literal(pat[i]));
            i += 1;
        }
    }

    let n = text.len();
    let mut prev = vec![false; n + 1];
    let mut cur = vec![false; n + 1];
    prev[0] = true;

    for tok in tokens {
        cur.fill(false);
        match tok {
            GlobTok::Literal(c) => {
                for (j, &ch) in text.iter().enumerate() {
                    cur[j + 1] = prev[j] && ch == c;
                }
            }
            GlobTok::Question => {
                for (j, &ch) in text.iter().enumerate() {
                    cur[j + 1] = prev[j] && ch != slash;
                }
            }
            GlobTok::Star => {
                cur[0] = prev[0];
                for (j, &ch) in text.iter().enumerate() {
                    cur[j + 1] = prev[j + 1] || (ch != slash && cur[j]);
                }
            }
            GlobTok::DoubleStar => {
                let mut seen = prev[0];
                cur[0] = seen;
                for (c, &p) in cur[1..].iter_mut().zip(&prev[1..]) {
                    seen |= p;
                    *c = seen;
                }
            }
            GlobTok::DoubleStarSlash => {
                let mut seen_prev = prev[0];
                cur[0] = prev[0];
                for (j, &ch) in text.iter().enumerate() {
                    cur[j + 1] = prev[j + 1] || (ch == slash && seen_prev);
                    seen_prev |= prev[j + 1];
                }
            }
        }
        std::mem::swap(&mut prev, &mut cur);
    }

    prev[n]
}

/// Match relative POSIX-style paths against `*`, `?`, `**/`, and `**` glob patterns.
pub(crate) fn glob_match(pattern: &str, text: &str) -> bool {
    if pattern.is_ascii() && text.is_ascii() {
        glob_match_slice(pattern.as_bytes(), text.as_bytes(), b'*', b'?', b'/')
    } else {
        let pchars: Vec<char> = pattern.chars().collect();
        let tchars: Vec<char> = text.chars().collect();
        glob_match_slice(&pchars, &tchars, '*', '?', '/')
    }
}

#[cfg(test)]
mod permission_tests {
    use super::*;
    use std::{
        os::unix::{fs::PermissionsExt, process::CommandExt},
        process::{Child, Command, Stdio},
    };

    use crate::test_util::TestFixture as Fixture;
    struct ChildGuard(Child);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn owner_only_creation_under_child_umask() {
        const CHILD_ROOT: &str = "KINETI_PRIVATE_PERMISSION_FIXTURE";
        if let Some(root) = std::env::var_os(CHILD_ROOT) {
            let root = PathBuf::from(root);
            let state = root.join(".kineti/state.json");
            write(&state, &json!({"root_goal":"Disposable permission test"})).unwrap();
            let append_path = root.join(".kineti/new-append.jsonl");
            append(&append_path, &json!({"private":true})).unwrap();
            let _held = Lock::take(&root.join(".kineti/held.lock")).unwrap();
            atomic(&root.join(".kineti/atomic.bin"), b"atomic fixture").unwrap();
            fs::write(root.join("test.txt"), b"declared test input").unwrap();
            crate::receipt::run(
                &root,
                crate::receipt::Run {
                    label: "permission-fixture".into(),
                    argv: vec![
                        "/bin/sh".into(),
                        "-c".into(),
                        "printf '1 pass\\n0 fail\\n'".into(),
                    ],
                    tests: vec!["test.txt".into()],
                    timeout: 5,
                    kind: "test".into(),
                    ..Default::default()
                },
            )
            .unwrap();
            // Publish readiness only after all writes; keep the real lock alive
            // until the observing parent releases this subprocess over stdin.
            atomic(&root.join(".kineti/ready"), b"ready").unwrap();
            let mut release = [0];
            std::io::stdin().read_exact(&mut release).unwrap();
            assert_eq!(release, [1]);
            return;
        }

        let fixture = Fixture::new();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "store::permission_tests::owner_only_creation_under_child_umask",
                "--nocapture",
            ])
            .env(CHILD_ROOT, &fixture.0)
            .env("HOME", fixture.0.join("home"))
            .env("CODEX_HOME", fixture.0.join("codex-home"))
            .stdin(Stdio::piped());
        // umask is process-global: change it only after fork in this child,
        // never in the concurrent Cargo test harness.
        unsafe {
            command.pre_exec(|| {
                libc::umask(0);
                Ok(())
            });
        }
        let mut child = ChildGuard(command.spawn().unwrap());
        let watchdog = Instant::now() + Duration::from_secs(20);
        while !fixture.0.join(".kineti/ready").exists() {
            assert!(
                Instant::now() < watchdog,
                "permission fixture readiness timed out"
            );
            assert!(
                child.0.try_wait().unwrap().is_none(),
                "permission fixture exited before readiness"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        for relative in [
            ".kineti/state.json",
            ".kineti/new-append.jsonl",
            ".kineti/held.lock",
            ".kineti/atomic.bin",
            ".kineti/evidence-issuer.pem.private",
            ".kineti/evidence-issuer.pem",
            ".kineti/evidence.jsonl",
        ] {
            assert_eq!(mode(&fixture.0.join(relative)), 0o600, "{relative}");
        }
        assert_eq!(
            read(&fixture.0.join(".kineti/held.lock")).unwrap()["pid"],
            child.0.id()
        );
        assert_eq!(
            lines(&fixture.0.join(".kineti/new-append.jsonl")).unwrap(),
            vec![json!({"private":true})]
        );
        child.0.stdin.take().unwrap().write_all(&[1]).unwrap();
        loop {
            if let Some(status) = child.0.try_wait().unwrap() {
                assert!(status.success());
                break;
            }
            assert!(
                Instant::now() < watchdog,
                "permission fixture release timed out"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!fixture.0.join(".kineti/held.lock").exists());
    }

    #[test]
    fn historical_modes_bytes_and_interrupted_lock_are_preserved() {
        let fixture = Fixture::new();
        let history = fixture.0.join("history.jsonl");
        let before = b"{\"historical\":\"original bytes\"}\n";
        fs::write(&history, before).unwrap();
        fs::set_permissions(&history, fs::Permissions::from_mode(0o644)).unwrap();
        append(&history, &json!({"new":"normal requested append"})).unwrap();
        let after = fs::read(&history).unwrap();
        assert!(after.starts_with(before));
        assert_eq!(lines(&history).unwrap().len(), 2);
        assert_eq!(mode(&history), 0o644);

        let interrupted = fixture.0.join("interrupted.lock");
        let lock_bytes = b"{\"pid\":424242,\"at\":\"historical interrupted fixture\"}";
        fs::write(&interrupted, lock_bytes).unwrap();
        fs::set_permissions(&interrupted, fs::Permissions::from_mode(0o644)).unwrap();
        let error = Lock::take(&interrupted)
            .err()
            .expect("existing lock must deny");
        assert_eq!(error.0, 3);
        assert!(error.1.contains("inspect interrupted work"));
        assert_eq!(fs::read(&interrupted).unwrap(), lock_bytes);
        assert_eq!(mode(&interrupted), 0o644);
        assert_eq!(fs::read(&history).unwrap(), after);
        assert_eq!(mode(&history), 0o644);

        // New-file creation modes cannot weaken existing symlink denial or
        // replace the target's historical data and permissions.
        let link = fixture.0.join("linked-state");
        std::os::unix::fs::symlink(&history, &link).unwrap();
        assert_eq!(append(&link, &json!({"denied":true})).unwrap_err().0, 3);
        assert_eq!(Lock::take(&link).err().unwrap().0, 3);
        assert_eq!(atomic(&link, b"denied").unwrap_err().0, 3);
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read(&history).unwrap(), after);
        assert_eq!(mode(&history), 0o644);
    }
}

#[cfg(test)]
mod freshness_tests {
    use super::*;
    use std::os::unix::{ffi::OsStrExt, fs::symlink};

    use crate::test_util::TestFixture as Fixture;

    #[test]
    fn hash_file_nofollow_streams_regular_and_refuses_specials() {
        let f = Fixture::new();
        let big = f.0.join("big.bin");
        let payload: Vec<u8> = (0..131_089usize).map(|i| (i % 251) as u8).collect();
        fs::write(&big, &payload).unwrap();
        assert_eq!(hash_file_nofollow(&big).unwrap(), digest(&payload));

        let link = f.0.join("link.bin");
        symlink(&big, &link).unwrap();
        assert_eq!(hash_file_nofollow(&link).unwrap_err().0, 3);

        let dir = f.0.join("subdir");
        fs::create_dir(&dir).unwrap();
        assert_eq!(hash_file_nofollow(&dir).unwrap_err().0, 3);

        let fifo = f.0.join("pipe");
        let cstr = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(cstr.as_ptr(), 0o600) }, 0);
        assert_eq!(hash_file_nofollow(&fifo).unwrap_err().0, 3);
    }

    #[test]
    fn safe_destination_allows_ancestor_symlinks_and_refuses_owned_links() {
        let f = Fixture::new();
        let real_root = f.0.join("real-root");
        let link_root = f.0.join("link-root");
        fs::create_dir_all(&real_root).unwrap();
        symlink(&real_root, &link_root).unwrap();
        write(
            &link_root.join(".kineti/state.json"),
            &json!({"root_goal": "Ancestor symlink allowed"}),
        )
        .unwrap();
        assert!(real_root.join(".kineti/state.json").is_file());

        let bad_proj = f.0.join("bad-proj");
        let external = f.0.join("external");
        fs::create_dir_all(&bad_proj).unwrap();
        fs::create_dir_all(&external).unwrap();
        symlink(&external, bad_proj.join(".kineti")).unwrap();
        assert_eq!(
            write(
                &bad_proj.join(".kineti/state.json"),
                &json!({"root_goal": "denied"})
            )
            .unwrap_err()
            .0,
            3
        );

        let real_codex = f.0.join("real-codex");
        let link_codex = f.0.join("link-codex");
        fs::create_dir_all(&real_codex).unwrap();
        symlink(&real_codex, &link_codex).unwrap();
        atomic(&link_codex.join("config.toml"), b"model = \"x\"\n").unwrap();
        atomic(&link_codex.join(".kineti-backups/b1"), b"backup").unwrap();
        atomic(&link_codex.join("skills/kineti-gate/SKILL.md"), b"skill").unwrap();

        let bad_codex = f.0.join("bad-codex");
        fs::create_dir_all(bad_codex.join("skills")).unwrap();
        symlink(&external, bad_codex.join(".kineti-backups")).unwrap();
        symlink(&external, bad_codex.join("skills/kineti-gate")).unwrap();
        assert_eq!(
            atomic(&bad_codex.join(".kineti-backups/b1"), b"denied")
                .unwrap_err()
                .0,
            3
        );
        assert_eq!(
            atomic(&bad_codex.join("skills/kineti-gate/SKILL.md"), b"denied")
                .unwrap_err()
                .0,
            3
        );
    }

    #[test]
    fn tier2_inventory_covers_legacy_build_target_and_skips_caches() {
        let f = Fixture::new();
        for rel in [
            "src/legacy/auth.py",
            "src/build/gen.py",
            "src/target/backdoor.rs",
            "dist/out.js",
            "tmp/scratch.txt",
            ".pytest_cache/v/cache/nodeids",
            "__pycache__/mod.cpython-312.pyc",
            "custom_skip/ignored.txt",
        ] {
            let p = f.0.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, rel).unwrap();
        }
        write(
            &f.0.join(".kineti/gate.json"),
            &json!({"exclude": ["custom_skip"]}),
        )
        .unwrap();
        let inv = inventory(&f.0).unwrap();
        let paths: Vec<&str> = inv
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v["path"].as_str())
            .collect();
        for expected in [
            "src/legacy/auth.py",
            "src/build/gen.py",
            "src/target/backdoor.rs",
            "dist/out.js",
            "tmp/scratch.txt",
        ] {
            assert!(paths.contains(&expected), "missing {expected} in {paths:?}");
        }
        for skipped in [
            ".pytest_cache/v/cache/nodeids",
            "__pycache__/mod.cpython-312.pyc",
            "custom_skip/ignored.txt",
        ] {
            assert!(
                !paths.contains(&skipped),
                "unexpected {skipped} in {paths:?}"
            );
        }

        // Root Cargo `target/` is skipped only when Cargo.toml exists; nested `src/target/` stays tracked.
        fs::write(f.0.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
        fs::create_dir_all(f.0.join("target/debug")).unwrap();
        fs::write(f.0.join("target/debug/bin"), "artifact").unwrap();
        let inv2 = inventory(&f.0).unwrap();
        let paths2: Vec<&str> = inv2
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v["path"].as_str())
            .collect();
        assert!(!paths2.contains(&"target/debug/bin"));
        assert!(paths2.contains(&"src/target/backdoor.rs"));
    }

    #[test]
    fn tier1_git_inventory_hashes_nested_gitignore_and_info_exclude() {
        let f = Fixture::new();
        let init = Command::new("git")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .arg("-C")
            .arg(&f.0)
            .arg("init")
            .output();
        let Ok(init) = init else {
            return;
        };
        assert!(init.status.success());

        fs::create_dir_all(f.0.join("src")).unwrap();
        fs::write(f.0.join("src/app.rs"), "fn main() {}\n").unwrap();
        fs::write(f.0.join("tracked.txt"), "will be deleted\n").unwrap();
        fs::write(f.0.join("src/.gitignore"), "*.tmp\n").unwrap();
        fs::write(f.0.join(".git/info/exclude"), "# initial\n").unwrap();

        let add = Command::new("git")
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .arg("-C")
            .arg(&f.0)
            .args(["add", "tracked.txt"])
            .output()
            .unwrap();
        assert!(add.status.success());
        fs::remove_file(f.0.join("tracked.txt")).unwrap();

        let before = inventory(&f.0).unwrap();
        let paths: Vec<&str> = before
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|v| v["path"].as_str())
            .collect();
        assert!(paths.contains(&"src/app.rs"));
        assert!(paths.contains(&"src/.gitignore"));
        assert!(paths.contains(&".git/info/exclude"));
        assert!(!paths.contains(&"tracked.txt"));

        fs::write(f.0.join("src/.gitignore"), "*.tmp\napp.rs\n").unwrap();
        let after_gitignore = inventory(&f.0).unwrap();
        assert_ne!(
            inventory_digest(&before).unwrap(),
            inventory_digest(&after_gitignore).unwrap()
        );

        fs::write(f.0.join(".git/info/exclude"), "# tampered\n").unwrap();
        let after_exclude = inventory(&f.0).unwrap();
        assert_ne!(
            inventory_digest(&after_gitignore).unwrap(),
            inventory_digest(&after_exclude).unwrap()
        );
    }

    #[test]
    fn rfc3339_parser_and_formatter_edge_cases() {
        let formatted = now();
        let parsed = parse_rfc3339_unix_nanos(&formatted).expect("now() must parse");
        assert!(parsed > 0);
        // Epoch & 1970-2099 round-trip checks
        assert_eq!(parse_rfc3339_unix_nanos("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339_unix_nanos("1970-01-01t00:00:00z"), Some(0));
        assert_eq!(
            parse_rfc3339_unix_nanos("1970-01-01 00:00:00-00:00"),
            Some(0)
        );
        assert_eq!(
            parse_rfc3339_unix_nanos("1970-01-01T01:00:00+01:00"),
            Some(0)
        );
        assert_eq!(
            parse_rfc3339_unix_nanos("1969-12-31T23:59:00Z"),
            Some(-60_000_000_000)
        );
        // Fractional nanos & extra digits
        assert_eq!(
            parse_rfc3339_unix_nanos("1970-01-01T00:00:00.5Z"),
            Some(500_000_000)
        );
        assert_eq!(
            parse_rfc3339_unix_nanos("1970-01-01T00:00:00.123456789999Z"),
            Some(123_456_789)
        );
        // Leap years & leap second
        assert!(parse_rfc3339_unix_nanos("2000-02-29T12:00:00Z").is_some());
        assert!(parse_rfc3339_unix_nanos("2024-02-29T12:00:00Z").is_some());
        assert!(parse_rfc3339_unix_nanos("2026-12-31T23:59:60Z").is_some());
        assert!(parse_rfc3339_unix_nanos("2099-12-31T23:59:59Z").is_some());
        // Truncate-toward-zero parity for -60s boundary
        let future_60_9 = parse_rfc3339_unix_nanos("1970-01-01T00:01:00.900000000Z").unwrap();
        assert_eq!((0 - future_60_9) / 1_000_000_000, -60);
        // Reject invalid inputs
        for bad in [
            "",
            "1900-02-29T00:00:00Z",
            "2026-02-29T00:00:00Z",
            "2026-01-01T24:00:00Z",
            "2026-01-01T00:60:00Z",
            "2026-01-01T00:00:61Z",
            "2026-01-01T00:00:00.Z",
            "2026-01-01T00:00:00+24:00",
            "2026-01-01T00:00:00+00:60",
            "2026-01-01T00:00:00",
            "2026-01-01T00:00:00Z ",
            "2026-13-01T00:00:00Z",
            "2026-00-01T00:00:00Z",
            "2026-01-00T00:00:00Z",
        ] {
            assert_eq!(parse_rfc3339_unix_nanos(bad), None, "should reject {bad}");
        }
    }

    #[test]
    fn fill_os_random_produces_nonzero_distinct_outputs() {
        fill_os_random(&mut []).unwrap();
        let mut a = [0u8; 32];
        let mut b = [0u8; 32];
        fill_os_random(&mut a).unwrap();
        fill_os_random(&mut b).unwrap();
        assert_ne!(a, [0u8; 32]);
        assert_ne!(b, [0u8; 32]);
        assert_ne!(a, b);
    }
}
