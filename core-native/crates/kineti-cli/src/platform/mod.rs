//! Cross-platform OS primitives (Unix POSIX and native Windows Win32 FFI).

use crate::store::{Error, Result};
use std::path::Path;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub(crate) use unix::*;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::*;

/// Convert a UTF-8 relative path into a forward-slash-normalized string.
pub(crate) fn normalize_rel_path(path: &Path) -> Result<String> {
    let s = path
        .to_str()
        .ok_or_else(|| Error(2, "non-UTF8 input path".into()))?;
    #[cfg(windows)]
    {
        Ok(s.replace('\\', "/"))
    }
    #[cfg(not(windows))]
    {
        Ok(s.to_owned())
    }
}

/// Return true if `cmd` includes a platform path separator rather than being a bare executable name.
pub(crate) fn is_path_like_command(cmd: &str) -> bool {
    cmd.contains('/') || (cfg!(windows) && cmd.contains('\\'))
}
