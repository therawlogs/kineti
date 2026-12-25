//! Unix (Linux/macOS) OS primitives preserving existing POSIX behavior exactly.

use crate::store::{self, Error, Result};
#[cfg(not(target_os = "macos"))]
use std::io::Read;
use std::{
    ffi::OsStr,
    fs::{self, OpenOptions},
    io,
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Once,
    },
};

static CANCEL_SIGNAL_FLAG: std::sync::atomic::AtomicPtr<AtomicBool> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
static CANCEL_SIGNAL_ONCE: Once = Once::new();

extern "C" fn handle_cancel_signal(_sig: libc::c_int) {
    let ptr = CANCEL_SIGNAL_FLAG.load(Ordering::Acquire);
    if !ptr.is_null() {
        // Safety: `ptr` is registered from a `&'static AtomicBool`.
        unsafe { (*ptr).store(true, Ordering::SeqCst) };
    }
}

/// Fill `dst` from the OS CSPRNG without opening `/dev/urandom` on Linux/macOS.
pub(crate) fn fill_os_random(dst: &mut [u8]) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        let mut offset = 0usize;
        while offset < dst.len() {
            let chunk = dst.len() - offset;
            // Safety: `dst[offset..]` is valid, writable, and uniquely borrowed for `chunk` bytes.
            let n = unsafe { libc::getrandom(dst[offset..].as_mut_ptr().cast(), chunk, 0) };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                if err.raw_os_error() == Some(libc::ENOSYS) && offset == 0 {
                    return fs::File::open("/dev/urandom")?.read_exact(dst);
                }
                return Err(err);
            }
            if n == 0 {
                return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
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

/// Return true if an OS string contains an embedded NUL byte.
pub(crate) fn os_str_contains_nul(s: &OsStr) -> bool {
    s.as_bytes().contains(&0)
}

/// Return true if metadata represents a symlink or reparse point.
pub(crate) fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

/// Open an existing regular file for reading without following symlinks or blocking on FIFOs.
pub(crate) fn open_regular_nofollow_read(path: &Path) -> Result<fs::File> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| {
            if e.raw_os_error() == Some(libc::ELOOP) {
                Error(3, "symbolic-link state/config destination refused".into())
            } else {
                Error::from(e)
            }
        })?;
    if !f.metadata()?.is_file() {
        return store::fail(3, format!("non-regular file refused: {}", path.display()));
    }
    Ok(f)
}

/// Create a new writable file without following symlinks, applying the explicit Unix mode.
pub(crate) fn create_new_nofollow_io(path: &Path, mode: u32) -> io::Result<fs::File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
}

/// Open or create a private append-only file without following symlinks.
pub(crate) fn open_append_nofollow_private(path: &Path) -> Result<fs::File> {
    Ok(OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?)
}

/// Set Unix mode, sync, re-check destination is not a symlink, atomically rename, and sync parent dir.
pub(crate) fn finalize_atomic_file(
    file: fs::File,
    tmp: &Path,
    dest: &Path,
    mode: u32,
) -> Result<()> {
    if let Err(e) = file
        .set_permissions(fs::Permissions::from_mode(mode))
        .and_then(|()| file.sync_all())
    {
        drop(file);
        let _ = fs::remove_file(tmp);
        return Err(e.into());
    }
    drop(file);
    if let Ok(meta) = fs::symlink_metadata(dest) {
        if is_symlink_or_reparse(&meta) {
            let _ = fs::remove_file(tmp);
            return store::fail(3, "symbolic-link state/config destination refused");
        }
    }
    fs::rename(tmp, dest)?;
    let parent = dest.parent().unwrap_or_else(|| Path::new("."));
    let sync_dir = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    fs::File::open(sync_dir)?.sync_all()?;
    Ok(())
}

/// Apply POSIX file permissions on Unix; no-op on Windows.
pub(crate) fn set_file_mode_if_unix(path: &Path, mode: u32) -> io::Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

/// Return true if metadata represents an executable regular file.
pub(crate) fn is_executable(meta: &fs::Metadata) -> bool {
    meta.is_file() && (meta.permissions().mode() & 0o111) != 0
}

/// Return POSIX permission bits (`0o777`) when available.
pub(crate) fn file_mode_opt(meta: &fs::Metadata) -> Option<u32> {
    Some(meta.permissions().mode() & 0o777)
}

/// Extract `(ino, mtime_secs, mtime_nanos, ctime_secs, ctime_nanos)` for JUnit freshness stamping.
pub(crate) fn file_stamp_meta(
    _path: &Path,
    meta: &fs::Metadata,
) -> Result<(u64, i64, i64, i64, i64)> {
    Ok((
        meta.ino(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec(),
    ))
}

/// Return the user's home directory from `HOME`.
pub(crate) fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// Resolve a bare executable name using `PATH`.
pub(crate) fn resolve_in_path(command: &str) -> Option<PathBuf> {
    for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        let p = dir.join(command);
        if p.is_file() {
            return p.canonicalize().ok();
        }
    }
    None
}

/// Register async-signal-safe `SIGINT`/`SIGTERM` handlers updating `flag`.
pub(crate) fn install_cancel_signal_handler(flag: &'static AtomicBool) {
    CANCEL_SIGNAL_FLAG.store(
        flag as *const AtomicBool as *mut AtomicBool,
        Ordering::Release,
    );
    CANCEL_SIGNAL_ONCE.call_once(|| unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = handle_cancel_signal as *const () as usize;
        libc::sigemptyset(&mut sa.sa_mask);
        sa.sa_flags = 0;
        let _ = libc::sigaction(libc::SIGINT, &sa, std::ptr::null_mut());
        let _ = libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());
    });
}

/// Machine-readable description of the active file-security model.
pub(crate) fn security_model() -> &'static str {
    "posix_0600_and_nofollow"
}

/// Git config flag neutralizing user-global excludes files.
pub(crate) fn git_null_excludes_arg() -> &'static str {
    "core.excludesFile=/dev/null"
}
