//! The only module of `mitm-fs` that contains `unsafe`: an atomic rename that never
//! replaces an existing target. The standard library has no such call.

#![allow(unsafe_code)]

use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

fn to_c_string(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains a NUL byte"))
}

/// Map an errno to the error kinds of the `FileSystem::rename_no_replace` contract.
fn map_errno(error: io::Error) -> io::Error {
    match error.raw_os_error() {
        Some(libc::EEXIST) => io::ErrorKind::AlreadyExists.into(),
        Some(libc::ENOENT) => io::ErrorKind::NotFound.into(),
        Some(libc::EXDEV) => io::ErrorKind::CrossesDevices.into(),
        _ => error,
    }
}

#[cfg(target_os = "linux")]
fn raw_rename(from: &CString, to: &CString) -> libc::c_int {
    // SAFETY: `from` and `to` are valid NUL-terminated strings that outlive the call, and
    // AT_FDCWD makes both paths resolve against the current directory like `rename(2)`.
    unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    }
}

#[cfg(target_os = "macos")]
fn raw_rename(from: &CString, to: &CString) -> libc::c_int {
    // SAFETY: `from` and `to` are valid NUL-terminated strings that outlive the call.
    unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) }
}

/// Rename `from` to `to` without replacing `to`.
pub(crate) fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    let from = to_c_string(from)?;
    let to = to_c_string(to)?;
    if raw_rename(&from, &to) == 0 {
        Ok(())
    } else {
        Err(map_errno(io::Error::last_os_error()))
    }
}
