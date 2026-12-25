//! Native Windows (Win32 FFI) OS primitives with zero extra Cargo dependencies.
//!
//! Security model (`windows_owner_dacl_and_reparse_refusal`):
//! - CSPRNG: `BCryptGenRandom` with `BCRYPT_USE_SYSTEM_PREFERRED_RNG`.
//! - Symlink / junction refusal: `CreateFileW` with `FILE_FLAG_OPEN_REPARSE_POINT`,
//!   verifying `GetFileType == FILE_TYPE_DISK` and rejecting `FILE_ATTRIBUTE_REPARSE_POINT`.
//! - Private state/keys: owner-only protected DACL (`D:P(A;;FA;;;{user_sid})`),
//!   explicitly documented as DACL-equivalent rather than POSIX `0600`.
//! - Process-tree supervision: Win32 Job Object (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` +
//!   `TerminateJobObject`) with bounded reader threads.

use crate::store::{self, Error, Result};
use std::{
    ffi::{c_void, OsStr},
    fs,
    io::{self, Read, Seek, SeekFrom},
    os::windows::{
        ffi::OsStrExt,
        fs::MetadataExt,
        io::{AsRawHandle, FromRawHandle},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    ptr,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Once,
    },
    thread,
    time::{Duration, Instant},
};

type Handle = *mut c_void;
type Bool = i32;
type Dword = u32;
type NtStatus = i32;

const INVALID_HANDLE_VALUE: Handle = -1isize as Handle;
const BCRYPT_USE_SYSTEM_PREFERRED_RNG: Dword = 0x0000_0002;

const FILE_GENERIC_READ: Dword = 0x0012_0089;
const FILE_GENERIC_WRITE: Dword = 0x0012_0116;
const FILE_READ_ATTRIBUTES: Dword = 0x0000_0080;
const READ_CONTROL: Dword = 0x0002_0000;
const WRITE_DAC: Dword = 0x0004_0000;

const FILE_SHARE_READ: Dword = 0x0000_0001;
const FILE_SHARE_WRITE: Dword = 0x0000_0002;
const FILE_SHARE_DELETE: Dword = 0x0000_0004;

const CREATE_NEW: Dword = 1;
const OPEN_EXISTING: Dword = 3;

const FILE_ATTRIBUTE_DIRECTORY: Dword = 0x0000_0010;
const FILE_ATTRIBUTE_NORMAL: Dword = 0x0000_0080;
const FILE_ATTRIBUTE_REPARSE_POINT: Dword = 0x0000_0400;
const FILE_FLAG_BACKUP_SEMANTICS: Dword = 0x0200_0000;
const FILE_FLAG_OPEN_REPARSE_POINT: Dword = 0x0020_0000;

const FILE_TYPE_DISK: Dword = 1;
const MOVEFILE_REPLACE_EXISTING: Dword = 0x0000_0001;
const MOVEFILE_WRITE_THROUGH: Dword = 0x0000_0008;

const ERROR_ACCESS_DENIED: i32 = 5;
const ERROR_SHARING_VIOLATION: i32 = 32;
const ERROR_FILE_EXISTS: i32 = 80;
const ERROR_ALREADY_EXISTS: i32 = 183;

const TOKEN_QUERY: Dword = 0x0008;
const TOKEN_USER_CLASS: Dword = 1;
const SDDL_REVISION_1: Dword = 1;
const SE_FILE_OBJECT: Dword = 1;
const DACL_SECURITY_INFORMATION: Dword = 0x0000_0004;
const PROTECTED_DACL_SECURITY_INFORMATION: Dword = 0x8000_0000;
#[cfg(test)]
const SE_DACL_PROTECTED: u16 = 0x1000;

const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: Dword = 9;
const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: Dword = 0x0000_2000;

const CTRL_C_EVENT: Dword = 0;
const CTRL_BREAK_EVENT: Dword = 1;
const CTRL_CLOSE_EVENT: Dword = 2;

const MAX_CAPTURE_BYTES: usize = 8_000_000;
const FILETIME_UNIX_EPOCH_TICKS: i128 = 116_444_736_000_000_000;

const WINDOWS_SAFE_ENV_KEYS: &[&str] = &[
    "SYSTEMROOT",
    "WINDIR",
    "COMSPEC",
    "PATHEXT",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "LOCALAPPDATA",
    "APPDATA",
    "PROGRAMDATA",
    "PROGRAMFILES",
    "PROGRAMFILES(X86)",
    "COMMONPROGRAMFILES",
    "COMMONPROGRAMFILES(X86)",
    "PROCESSOR_ARCHITECTURE",
    "NUMBER_OF_PROCESSORS",
    "OS",
    "SYSTEMDRIVE",
    "VCTOOLSINSTALLDIR",
    "VCINSTALLDIR",
    "INCLUDE",
    "LIB",
    "WINDOWSSDKDIR",
    "CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER",
];

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FileTime {
    dw_low_date_time: Dword,
    dw_high_date_time: Dword,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ByHandleFileInformation {
    dw_file_attributes: Dword,
    ft_creation_time: FileTime,
    ft_last_access_time: FileTime,
    ft_last_write_time: FileTime,
    dw_volume_serial_number: Dword,
    n_file_size_high: Dword,
    n_file_size_low: Dword,
    n_number_of_links: Dword,
    n_file_index_high: Dword,
    n_file_index_low: Dword,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct JobObjectBasicLimitInformation {
    per_process_user_time_limit: i64,
    per_job_user_time_limit: i64,
    limit_flags: Dword,
    minimum_working_set_size: usize,
    maximum_working_set_size: usize,
    active_process_limit: Dword,
    affinity: usize,
    priority_class: Dword,
    scheduling_class: Dword,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct IoCounters {
    read_operation_count: u64,
    write_operation_count: u64,
    other_operation_count: u64,
    read_transfer_count: u64,
    write_transfer_count: u64,
    other_transfer_count: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct JobObjectExtendedLimitInformation {
    basic_limit_information: JobObjectBasicLimitInformation,
    io_info: IoCounters,
    process_memory_limit: usize,
    job_memory_limit: usize,
    peak_process_memory_used: usize,
    peak_job_memory_used: usize,
}

#[repr(C)]
struct SidAndAttributes {
    sid: *mut c_void,
    attributes: Dword,
}

#[repr(C)]
struct TokenUser {
    user: SidAndAttributes,
}

#[link(name = "bcrypt")]
extern "system" {
    fn BCryptGenRandom(
        h_algorithm: *mut c_void,
        pb_buffer: *mut u8,
        cb_buffer: u32,
        dw_flags: u32,
    ) -> NtStatus;
}

#[link(name = "kernel32")]
extern "system" {
    fn CloseHandle(h_object: Handle) -> Bool;
    fn LocalFree(h_mem: *mut c_void) -> *mut c_void;
    fn CreateFileW(
        lp_file_name: *const u16,
        dw_desired_access: Dword,
        dw_share_mode: Dword,
        lp_security_attributes: *mut c_void,
        dw_creation_disposition: Dword,
        dw_flags_and_attributes: Dword,
        h_template_file: Handle,
    ) -> Handle;
    fn GetFileType(h_file: Handle) -> Dword;
    fn GetFileInformationByHandle(
        h_file: Handle,
        lp_file_information: *mut ByHandleFileInformation,
    ) -> Bool;
    fn MoveFileExW(
        lp_existing_file_name: *const u16,
        lp_new_file_name: *const u16,
        dw_flags: Dword,
    ) -> Bool;
    fn GetCurrentProcess() -> Handle;
    fn CreateJobObjectW(lp_job_attributes: *mut c_void, lp_name: *const u16) -> Handle;
    fn SetInformationJobObject(
        h_job: Handle,
        job_object_information_class: Dword,
        lp_job_object_information: *const c_void,
        cb_job_object_information_length: Dword,
    ) -> Bool;
    fn AssignProcessToJobObject(h_job: Handle, h_process: Handle) -> Bool;
    fn TerminateJobObject(h_job: Handle, u_exit_code: u32) -> Bool;
    fn SetConsoleCtrlHandler(
        handler_routine: Option<unsafe extern "system" fn(Dword) -> Bool>,
        add: Bool,
    ) -> Bool;
}

#[link(name = "advapi32")]
extern "system" {
    fn OpenProcessToken(
        process_handle: Handle,
        desired_access: Dword,
        token_handle: *mut Handle,
    ) -> Bool;
    fn GetTokenInformation(
        token_handle: Handle,
        token_information_class: Dword,
        token_information: *mut c_void,
        token_information_length: Dword,
        return_length: *mut Dword,
    ) -> Bool;
    fn ConvertSidToStringSidW(sid: *mut c_void, string_sid: *mut *mut u16) -> Bool;
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        string_security_descriptor: *const u16,
        string_sd_revision: Dword,
        security_descriptor: *mut *mut c_void,
        security_descriptor_size: *mut Dword,
    ) -> Bool;
    fn GetSecurityDescriptorDacl(
        p_security_descriptor: *mut c_void,
        lpb_dacl_present: *mut Bool,
        p_dacl: *mut *mut c_void,
        lpb_dacl_defaulted: *mut Bool,
    ) -> Bool;
    fn SetSecurityInfo(
        handle: Handle,
        object_type: Dword,
        security_info: Dword,
        psid_owner: *mut c_void,
        psid_group: *mut c_void,
        p_dacl: *mut c_void,
        p_sacl: *mut c_void,
    ) -> Dword;
    #[cfg(test)]
    fn GetSecurityInfo(
        handle: Handle,
        object_type: Dword,
        security_info: Dword,
        ppsid_owner: *mut *mut c_void,
        ppsid_group: *mut *mut c_void,
        pp_dacl: *mut *mut c_void,
        pp_sacl: *mut *mut c_void,
        pp_security_descriptor: *mut *mut c_void,
    ) -> Dword;
    #[cfg(test)]
    fn GetSecurityDescriptorControl(
        p_security_descriptor: *mut c_void,
        p_control: *mut u16,
        lpdw_revision: *mut Dword,
    ) -> Bool;
}

struct OwnedHandle(Handle);
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct LocalAllocGuard(*mut c_void);
impl Drop for LocalAllocGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = LocalFree(self.0);
            }
        }
    }
}

fn to_wide_nul(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

fn wide_ptr_to_string(ptr: *const u16) -> String {
    let mut len = 0usize;
    unsafe {
        while *ptr.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
    }
}

fn filetime_to_unix_secs_nanos(ft: FileTime) -> (i64, i64) {
    let ticks = ((ft.dw_high_date_time as u64) << 32) | (ft.dw_low_date_time as u64);
    let unix_100ns = ticks as i128 - FILETIME_UNIX_EPOCH_TICKS;
    let secs = unix_100ns.div_euclid(10_000_000) as i64;
    let nanos = (unix_100ns.rem_euclid(10_000_000) * 100) as i64;
    (secs, nanos)
}

fn query_file_info(handle: Handle) -> io::Result<ByHandleFileInformation> {
    let mut info = ByHandleFileInformation::default();
    if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info)
}

fn verify_disk_regular_handle(path: &Path, handle: Handle) -> Result<ByHandleFileInformation> {
    if unsafe { GetFileType(handle) } != FILE_TYPE_DISK {
        return store::fail(3, format!("non-regular file refused: {}", path.display()));
    }
    let info = query_file_info(handle)?;
    if (info.dw_file_attributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return store::fail(3, "symbolic-link state/config destination refused");
    }
    if (info.dw_file_attributes & FILE_ATTRIBUTE_DIRECTORY) != 0 {
        return store::fail(3, format!("non-regular file refused: {}", path.display()));
    }
    Ok(info)
}

fn current_user_sid_string() -> io::Result<String> {
    let mut raw_token: Handle = ptr::null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = OwnedHandle(raw_token);
    let mut needed: Dword = 0;
    unsafe {
        let _ = GetTokenInformation(token.0, TOKEN_USER_CLASS, ptr::null_mut(), 0, &mut needed);
    }
    if needed == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
    if unsafe {
        GetTokenInformation(
            token.0,
            TOKEN_USER_CLASS,
            buf.as_mut_ptr().cast(),
            (buf.len() * 8) as Dword,
            &mut needed,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let user = unsafe { &*(buf.as_ptr().cast::<TokenUser>()) };
    let mut sid_ptr: *mut u16 = ptr::null_mut();
    if unsafe { ConvertSidToStringSidW(user.user.sid, &mut sid_ptr) } == 0 || sid_ptr.is_null() {
        return Err(io::Error::last_os_error());
    }
    let _sid_guard = LocalAllocGuard(sid_ptr.cast());
    Ok(wide_ptr_to_string(sid_ptr))
}

fn harden_handle_owner_only(handle: Handle) -> io::Result<()> {
    let sid = current_user_sid_string()?;
    let sddl = format!("D:P(A;;FA;;;{sid})");
    let sddl_wide = to_wide_nul(OsStr::new(&sddl));
    let mut sd: *mut c_void = ptr::null_mut();
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl_wide.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            ptr::null_mut(),
        )
    } == 0
        || sd.is_null()
    {
        return Err(io::Error::last_os_error());
    }
    let _sd_guard = LocalAllocGuard(sd);
    let mut present: Bool = 0;
    let mut defaulted: Bool = 0;
    let mut dacl: *mut c_void = ptr::null_mut();
    if unsafe { GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted) } == 0
        || present == 0
    {
        return Err(io::Error::other(
            "failed to extract owner-only DACL from security descriptor",
        ));
    }
    let status = unsafe {
        SetSecurityInfo(
            handle,
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            ptr::null_mut(),
            ptr::null_mut(),
            dacl,
            ptr::null_mut(),
        )
    };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    Ok(())
}

static CANCEL_SIGNAL_FLAG: std::sync::atomic::AtomicPtr<AtomicBool> =
    std::sync::atomic::AtomicPtr::new(ptr::null_mut());
static CANCEL_SIGNAL_ONCE: Once = Once::new();

unsafe extern "system" fn handle_console_ctrl(ctrl_type: Dword) -> Bool {
    if matches!(
        ctrl_type,
        CTRL_C_EVENT | CTRL_BREAK_EVENT | CTRL_CLOSE_EVENT
    ) {
        let ptr = CANCEL_SIGNAL_FLAG.load(Ordering::Acquire);
        if !ptr.is_null() {
            (*ptr).store(true, Ordering::SeqCst);
        }
        return 1;
    }
    0
}

/// Fill `dst` from the OS CSPRNG (`BCryptGenRandom`).
pub(crate) fn fill_os_random(dst: &mut [u8]) -> io::Result<()> {
    let mut offset = 0usize;
    while offset < dst.len() {
        let chunk = (dst.len() - offset).min(u32::MAX as usize) as u32;
        let status = unsafe {
            BCryptGenRandom(
                ptr::null_mut(),
                dst[offset..].as_mut_ptr(),
                chunk,
                BCRYPT_USE_SYSTEM_PREFERRED_RNG,
            )
        };
        if status < 0 {
            return Err(io::Error::other(format!(
                "BCryptGenRandom failed with NTSTATUS 0x{:08x}",
                status as u32
            )));
        }
        offset += chunk as usize;
    }
    Ok(())
}

/// Return true if an OS string contains an embedded UTF-16 NUL code unit.
pub(crate) fn os_str_contains_nul(s: &OsStr) -> bool {
    s.encode_wide().any(|u| u == 0)
}

/// Return true if metadata represents a symlink or NTFS reparse point (including junctions).
pub(crate) fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

/// Open an existing regular disk file without following symlinks or junctions.
pub(crate) fn open_regular_nofollow_read(path: &Path) -> Result<fs::File> {
    let wide = to_wide_nul(path.as_os_str());
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            ptr::null_mut(),
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
            ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(Error::from(io::Error::last_os_error()));
    }
    // Safety: `CreateFileW` returned a fresh valid handle owned exclusively here.
    let file = unsafe { fs::File::from_raw_handle(handle) };
    verify_disk_regular_handle(path, file.as_raw_handle())?;
    Ok(file)
}

/// Create a new writable file without following reparse points, hardening private files with an owner-only DACL.
pub(crate) fn create_new_nofollow_io(path: &Path, mode: u32) -> io::Result<fs::File> {
    let wide = to_wide_nul(path.as_os_str());
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_GENERIC_WRITE | WRITE_DAC | READ_CONTROL,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            ptr::null_mut(),
            CREATE_NEW,
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_ATTRIBUTE_NORMAL,
            ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // Safety: `CreateFileW` returned a fresh valid handle owned exclusively here.
    let file = unsafe { fs::File::from_raw_handle(handle) };
    if (mode & 0o077) == 0 {
        harden_handle_owner_only(file.as_raw_handle())?;
    }
    Ok(file)
}

/// Open or create a private append-only file without following symlinks or junctions.
pub(crate) fn open_append_nofollow_private(path: &Path) -> Result<fs::File> {
    let wide = to_wide_nul(path.as_os_str());
    for attempt in 0..10 {
        let created = unsafe {
            CreateFileW(
                wide.as_ptr(),
                FILE_GENERIC_WRITE | FILE_READ_ATTRIBUTES | WRITE_DAC | READ_CONTROL,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                ptr::null_mut(),
                CREATE_NEW,
                FILE_FLAG_OPEN_REPARSE_POINT | FILE_ATTRIBUTE_NORMAL,
                ptr::null_mut(),
            )
        };
        if created != INVALID_HANDLE_VALUE {
            let file = unsafe { fs::File::from_raw_handle(created) };
            harden_handle_owner_only(file.as_raw_handle())?;
            return Ok(file);
        }
        let err = io::Error::last_os_error();
        if matches!(
            err.raw_os_error(),
            Some(ERROR_SHARING_VIOLATION | ERROR_ACCESS_DENIED)
        ) && attempt < 9
        {
            thread::sleep(Duration::from_millis(10));
            continue;
        }
        if !matches!(
            err.raw_os_error(),
            Some(ERROR_FILE_EXISTS | ERROR_ALREADY_EXISTS)
        ) {
            return Err(Error::from(err));
        }
        let existing = unsafe {
            CreateFileW(
                wide.as_ptr(),
                FILE_GENERIC_WRITE | FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                ptr::null_mut(),
                OPEN_EXISTING,
                FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
                ptr::null_mut(),
            )
        };
        if existing == INVALID_HANDLE_VALUE {
            let open_err = io::Error::last_os_error();
            if open_err.raw_os_error() == Some(ERROR_SHARING_VIOLATION) && attempt < 9 {
                thread::sleep(Duration::from_millis(10));
                continue;
            }
            return Err(Error::from(open_err));
        }
        let mut file = unsafe { fs::File::from_raw_handle(existing) };
        verify_disk_regular_handle(path, file.as_raw_handle())?;
        file.seek(SeekFrom::End(0))?;
        return Ok(file);
    }
    Err(Error::from(io::Error::other(
        "failed to open private append file after retries",
    )))
}

/// Flush, re-check destination is not a reparse point, and atomically replace via `MoveFileExW`.
pub(crate) fn finalize_atomic_file(
    file: fs::File,
    tmp: &Path,
    dest: &Path,
    _mode: u32,
) -> Result<()> {
    if let Err(e) = file.sync_all() {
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
    let tmp_wide = to_wide_nul(tmp.as_os_str());
    let dest_wide = to_wide_nul(dest.as_os_str());
    let mut last_err = None;
    for attempt in 0..20 {
        if unsafe {
            MoveFileExW(
                tmp_wide.as_ptr(),
                dest_wide.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        } != 0
        {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if matches!(
            err.raw_os_error(),
            Some(ERROR_SHARING_VIOLATION | ERROR_ACCESS_DENIED)
        ) && attempt < 19
        {
            thread::sleep(Duration::from_millis(10));
            last_err = Some(err);
            continue;
        }
        let _ = fs::remove_file(tmp);
        return Err(Error::from(err));
    }
    let _ = fs::remove_file(tmp);
    Err(Error::from(
        last_err.unwrap_or_else(|| io::Error::other("MoveFileExW failed")),
    ))
}

/// No-op on Windows; DACLs are applied during private file creation.
pub(crate) fn set_file_mode_if_unix(_path: &Path, _mode: u32) -> io::Result<()> {
    Ok(())
}

/// Treat regular files as executable on Windows (Git hooks are executed by Git's shell).
pub(crate) fn is_executable(meta: &fs::Metadata) -> bool {
    meta.is_file()
}

/// POSIX mode bits are unavailable on Windows.
pub(crate) fn file_mode_opt(_meta: &fs::Metadata) -> Option<u32> {
    None
}

/// Extract Windows file index and FILETIME timestamps converted to Unix seconds/nanoseconds.
pub(crate) fn file_stamp_meta(
    path: &Path,
    _meta: &fs::Metadata,
) -> Result<(u64, i64, i64, i64, i64)> {
    let file = open_regular_nofollow_read(path)?;
    let info = query_file_info(file.as_raw_handle())?;
    let ino = ((info.n_file_index_high as u64) << 32) | (info.n_file_index_low as u64);
    let (mtime_secs, mtime_nanos) = filetime_to_unix_secs_nanos(info.ft_last_write_time);
    let (ctime_secs, ctime_nanos) = filetime_to_unix_secs_nanos(info.ft_creation_time);
    Ok((ino, mtime_secs, mtime_nanos, ctime_secs, ctime_nanos))
}

/// Return the user's home directory from `HOME` or `USERPROFILE`.
pub(crate) fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

/// Resolve a bare executable name using `PATH` and `PATHEXT`.
pub(crate) fn resolve_in_path(command: &str) -> Option<PathBuf> {
    let has_ext = Path::new(command).extension().is_some();
    let pathext = std::env::var("PATHEXT")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".to_owned());
    let exts: Vec<&str> = pathext
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        let exact = dir.join(command);
        if exact.is_file() {
            return exact.canonicalize().ok();
        }
        if !has_ext {
            for ext in &exts {
                let candidate = dir.join(format!("{command}{ext}"));
                if candidate.is_file() {
                    return candidate.canonicalize().ok();
                }
            }
        }
    }
    None
}

/// Register a Windows console control handler updating `flag`.
pub(crate) fn install_cancel_signal_handler(flag: &'static AtomicBool) {
    CANCEL_SIGNAL_FLAG.store(
        flag as *const AtomicBool as *mut AtomicBool,
        Ordering::Release,
    );
    CANCEL_SIGNAL_ONCE.call_once(|| unsafe {
        let _ = SetConsoleCtrlHandler(Some(handle_console_ctrl), 1);
    });
}

/// Machine-readable description of the active file-security model.
pub(crate) fn security_model() -> &'static str {
    "windows_owner_dacl_and_reparse_refusal"
}

/// Git config flag neutralizing user-global excludes files on Windows.
pub(crate) fn git_null_excludes_arg() -> &'static str {
    "core.excludesFile=NUL"
}

struct JobGuard(Handle);
impl Drop for JobGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn create_kill_on_close_job() -> io::Result<JobGuard> {
    let job = unsafe { CreateJobObjectW(ptr::null_mut(), ptr::null()) };
    if job.is_null() {
        return Err(io::Error::last_os_error());
    }
    let guard = JobGuard(job);
    let mut limits = JobObjectExtendedLimitInformation::default();
    limits.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    if unsafe {
        SetInformationJobObject(
            guard.0,
            JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
            (&limits as *const JobObjectExtendedLimitInformation).cast(),
            std::mem::size_of::<JobObjectExtendedLimitInformation>() as Dword,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(guard)
}

fn spawn_bounded_reader<R: Read + Send + 'static>(
    stream: Option<R>,
) -> mpsc::Receiver<(Vec<u8>, bool, Option<io::Error>)> {
    let (tx, rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut out = Vec::new();
        let mut truncated = false;
        let mut err = None;
        if let Some(mut reader) = stream {
            let mut chunk = [0u8; 8192];
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        let keep = n.min(MAX_CAPTURE_BYTES.saturating_sub(out.len()));
                        out.extend_from_slice(&chunk[..keep]);
                        truncated |= keep < n;
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => {
                        err = Some(e);
                        break;
                    }
                }
            }
        }
        let _ = tx.send((out, truncated, err));
    });
    rx
}

fn env_key_allowed(key: &str, safe_keys: &[&str], extra_env_keys: &[String]) -> bool {
    safe_keys.iter().any(|k| key.eq_ignore_ascii_case(k))
        || WINDOWS_SAFE_ENV_KEYS
            .iter()
            .any(|k| key.eq_ignore_ascii_case(k))
        || extra_env_keys
            .iter()
            .any(|k| !crate::sanitize::is_secret_env_name(k) && key.eq_ignore_ascii_case(k))
}

/// Execute exact argv on Windows inside a Job Object with credential scrubbing and bounded pipe capture.
pub(crate) fn execute_scrubbed_windows(
    root: &Path,
    argv: &[String],
    timeout: u64,
    safe_keys: &[&str],
    extra_env_keys: &[String],
) -> Result<(Option<i32>, String, bool)> {
    let cwd = super::child_path(root);
    let program = if super::is_path_like_command(&argv[0]) {
        if Path::new(&argv[0]).is_absolute() {
            PathBuf::from(&argv[0])
        } else {
            let base = if cwd.is_absolute() {
                cwd.to_path_buf()
            } else {
                std::env::current_dir()?.join(&*cwd)
            };
            base.join(&argv[0])
        }
    } else {
        resolve_in_path(&argv[0]).unwrap_or_else(|| PathBuf::from(&argv[0]))
    };
    let program = super::child_path(&program);

    let job = create_kill_on_close_job().map_err(|e| {
        Error(
            3,
            format!("failed to create Windows Job Object for execution supervision: {e}"),
        )
    })?;

    let mut cmd = Command::new(&*program);
    cmd.args(&argv[1..])
        .current_dir(&*cwd)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in std::env::vars_os() {
        if let Some(name) = k.to_str() {
            if env_key_allowed(name, safe_keys, extra_env_keys) {
                cmd.env(k, v);
            }
        }
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(error) => return Ok((Some(127), format!("command did not start: {error}"), false)),
    };

    if unsafe { AssignProcessToJobObject(job.0, child.as_raw_handle()) } == 0 {
        let assign_err = io::Error::last_os_error();
        if matches!(child.try_wait(), Ok(None)) {
            let _ = child.kill();
            let _ = child.wait();
            return store::fail(
                3,
                format!("failed to assign child process to Windows Job Object: {assign_err}"),
            );
        }
    }

    let out_rx = spawn_bounded_reader(child.stdout.take());
    let err_rx = spawn_bounded_reader(child.stderr.take());
    let deadline = Instant::now() + Duration::from_secs(timeout);
    let mut exit_status = None;
    let mut out_res = None;
    let mut err_res = None;
    let mut capture_err = None;

    let complete = loop {
        if exit_status.is_none() {
            match child.try_wait() {
                Ok(Some(st)) => exit_status = Some(st),
                Ok(None) => {}
                Err(e) => {
                    capture_err = Some(e);
                    break false;
                }
            }
        }
        if out_res.is_none() {
            if let Ok(r) = out_rx.try_recv() {
                out_res = Some(r);
            }
        }
        if err_res.is_none() {
            if let Ok(r) = err_rx.try_recv() {
                err_res = Some(r);
            }
        }
        if exit_status.is_some() && out_res.is_some() && err_res.is_some() {
            break true;
        }
        if Instant::now() >= deadline {
            break false;
        }
        thread::sleep(Duration::from_millis(5));
    };

    if !complete {
        unsafe {
            let _ = TerminateJobObject(job.0, 1);
        }
        drop(job);
        let reap_until = Instant::now() + Duration::from_secs(1);
        while exit_status.is_none() && Instant::now() < reap_until {
            match child.try_wait() {
                Ok(Some(st)) => exit_status = Some(st),
                Ok(None) => thread::sleep(Duration::from_millis(5)),
                Err(_) => break,
            }
        }
        let drain_until = Instant::now() + Duration::from_secs(1);
        if out_res.is_none() {
            let rem = drain_until.saturating_duration_since(Instant::now());
            out_res = out_rx.recv_timeout(rem).ok();
        }
        if err_res.is_none() {
            let rem = drain_until.saturating_duration_since(Instant::now());
            err_res = err_rx.recv_timeout(rem).ok();
        }
    }

    let (out_bytes, out_trunc, out_err) = out_res.unwrap_or_default();
    let (err_bytes, err_trunc, err_err) = err_res.unwrap_or_default();
    let mut output = String::from_utf8_lossy(&out_bytes).into_owned();
    output.push('\n');
    output.push_str(&String::from_utf8_lossy(&err_bytes));

    let effective_err = capture_err.or(out_err).or(err_err);
    let ok = complete && effective_err.is_none();
    if !ok {
        if let Some(e) = effective_err {
            output.push_str(&format!("\nexecution/capture failed: {e}"));
        } else {
            output.push_str("\nexecution/capture deadline expired");
        }
    }

    Ok((
        if ok {
            exit_status.and_then(|s| s.code())
        } else {
            None
        },
        output,
        out_trunc || err_trunc,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::TestFixture;

    #[test]
    fn windows_ffi_struct_sizes_match_win64_abi() {
        #[cfg(target_pointer_width = "64")]
        assert_eq!(
            std::mem::size_of::<JobObjectExtendedLimitInformation>(),
            144
        );
        assert_eq!(std::mem::size_of::<ByHandleFileInformation>(), 52);
    }

    #[test]
    fn windows_bcrypt_csprng_produces_distinct_nonzero_bytes() {
        let mut a = [0u8; 32];
        let mut b = [0u8; 32];
        fill_os_random(&mut a).unwrap();
        fill_os_random(&mut b).unwrap();
        assert!(a.iter().any(|&x| x != 0));
        assert!(b.iter().any(|&x| x != 0));
        assert_ne!(a, b);
    }

    fn strip_verbatim(p: &Path) -> String {
        let s = p.to_string_lossy();
        s.strip_prefix(r"\\?\").unwrap_or(&s).to_owned()
    }

    #[test]
    fn windows_createfile_refuses_directory_junction_reparse_point() {
        let tmp = TestFixture::new();
        let real_dir = tmp.0.join("real");
        let junc_dir = tmp.0.join("junc");
        fs::create_dir_all(&real_dir).unwrap();
        fs::write(real_dir.join("state.json"), "{}").unwrap();
        let real_arg = strip_verbatim(&real_dir);
        let junc_arg = strip_verbatim(&junc_dir);
        let st = Command::new("cmd")
            .args(["/C", "mklink", "/J", &junc_arg, &real_arg])
            .status()
            .unwrap();
        assert!(st.success(), "mklink /J failed");

        let direct = open_regular_nofollow_read(&junc_dir);
        assert_eq!(direct.unwrap_err().0, 3);

        let nested = tmp.0.join(".kineti").join("junc");
        fs::create_dir_all(tmp.0.join(".kineti")).unwrap();
        let nested_arg = strip_verbatim(&nested);
        let st2 = Command::new("cmd")
            .args(["/C", "mklink", "/J", &nested_arg, &real_arg])
            .status()
            .unwrap();
        assert!(st2.success(), "nested mklink /J failed");
        let safe = store::safe_destination(&nested.join("state.json"));
        assert_eq!(safe.unwrap_err().0, 3);
    }

    #[test]
    fn windows_job_object_terminates_process_tree_on_timeout() {
        let tmp = TestFixture::new();
        let start = Instant::now();
        let (code, output, _trunc) = execute_scrubbed_windows(
            &tmp.0,
            &[
                "cmd".to_owned(),
                "/C".to_owned(),
                "echo started & ping -n 30 127.0.0.1 > NUL".to_owned(),
            ],
            1,
            &["PATH", "TEMP", "TMP"],
            &[],
        )
        .unwrap();
        assert_eq!(code, None);
        assert!(output.contains("deadline expired"), "output={output}");
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "job object timeout took too long: {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn windows_owner_only_dacl_sets_protected_dacl() {
        let tmp = TestFixture::new();
        let target = tmp.0.join(".kineti/dacl-test.json");
        store::atomic(&target, br#"{"ok":true}"#).unwrap();
        assert_eq!(
            store::read_bytes_nofollow(&target).unwrap(),
            br#"{"ok":true}"#
        );

        let file = open_regular_nofollow_read(&target).unwrap();
        let mut sd: *mut c_void = ptr::null_mut();
        let status = unsafe {
            GetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut sd,
            )
        };
        assert_eq!(status, 0);
        let _guard = LocalAllocGuard(sd);
        let mut control: u16 = 0;
        let mut rev: Dword = 0;
        assert_ne!(
            unsafe { GetSecurityDescriptorControl(sd, &mut control, &mut rev) },
            0
        );
        assert_ne!(
            control & SE_DACL_PROTECTED,
            0,
            "expected SE_DACL_PROTECTED bit set on owner-only state file"
        );
    }

    #[test]
    fn windows_append_creates_hardens_appends_and_flushes_multiple_rows() {
        let tmp = TestFixture::new();
        let log = tmp.0.join(".kineti/append-test.jsonl");
        store::append(&log, &serde_json::json!({"seq": 1})).unwrap();
        store::append(&log, &serde_json::json!({"seq": 2})).unwrap();
        let rows = store::lines(&log).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["seq"], 1);
        assert_eq!(rows[1]["seq"], 2);
    }
}
