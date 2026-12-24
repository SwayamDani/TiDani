//! Owner-only files and directories, on every platform.
//!
//! - Unix: directories 0700, files 0600 (files are created with that mode, so there is no
//!   window in which they are readable by others).
//! - Windows: a protected DACL (no inheritance from the parent) with two entries: `OWNER
//!   RIGHTS` (whoever owns the object, the user who created it) and `SYSTEM`, full control
//!   each. Administrators can still take ownership, as on Unix root can read anything.
//!   Applied after creation; the user profile's own ACL covers the moment between.
//!   **Compiled for Windows, not run on it.**

use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;

/// Unix: sets this process's umask to 077, so every file and directory it (or a library in it:
/// SQLite, DuckDB, their WAL and temporary files) creates from now on is owner-only from the
/// start. Process-wide; the node calls it before it opens anything. Elsewhere: nothing (Windows
/// files inherit the protected DACL of the node's directories).
pub fn private_umask() {
    #[cfg(unix)]
    #[allow(unsafe_code)]
    // SAFETY: umask(2) takes a mode and cannot fail.
    unsafe {
        libc::umask(0o077);
    };
}

/// Restricts an existing directory to its owner.
pub fn private_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
    }
    #[cfg(windows)]
    {
        win::restrict(path, true)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        Ok(())
    }
}

/// Restricts an existing file to its owner.
pub fn private_file(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
    }
    #[cfg(windows)]
    {
        win::restrict(path, false)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        Ok(())
    }
}

/// Creates the directory and its missing parents; the last component is made owner-only.
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    std::fs::create_dir_all(path)?;
    private_dir(path)
}

/// Opens `path` with `opts`, creating it owner-only (0600 from the start on Unix).
pub fn open_private(path: &Path, opts: &mut OpenOptions) -> io::Result<File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let f = opts.open(path)?;
    private_file(path)?;
    Ok(f)
}

/// Writes `data` to `path` owner-only, atomically (a private temporary file beside it, then a
/// rename).
pub fn write_private(path: &Path, data: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let tmp = std::path::PathBuf::from(tmp);
    {
        let mut f = open_private(&tmp, OpenOptions::new().write(true).create(true).truncate(true))?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

/// Whether `path` is owner-only (Unix: no group or other bits; elsewhere: true, untested).
pub fn is_private(path: &Path) -> io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        Ok(std::fs::metadata(path)?.permissions().mode() & 0o077 == 0)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(true)
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod win {
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{LocalFree, HLOCAL};
    use windows::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
    };
    use windows::Win32::Security::{
        GetSecurityDescriptorDacl, ACL, DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
        PSECURITY_DESCRIPTOR,
    };

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    pub(super) fn restrict(path: &Path, dir: bool) -> io::Result<()> {
        // OW = OWNER RIGHTS, SY = SYSTEM, FA = full access; P = protected (no inheritance).
        let sddl = if dir { "D:P(A;OICI;FA;;;OW)(A;OICI;FA;;;SY)" } else { "D:P(A;;FA;;;OW)(A;;FA;;;SY)" };
        let sddl = wide(std::ffi::OsStr::new(sddl));
        let name = wide(path.as_os_str());
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: valid NUL-terminated wide strings; `sd` receives a LocalAlloc'd descriptor
        // that is freed below on every path.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(PCWSTR(sddl.as_ptr()), SDDL_REVISION_1, &mut sd, None)
                .map_err(|e| io::Error::other(e.to_string()))?;
            let mut present = windows::core::BOOL(0);
            let mut defaulted = windows::core::BOOL(0);
            let mut dacl: *mut ACL = std::ptr::null_mut();
            let r = GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted)
                .map_err(|e| io::Error::other(e.to_string()))
                .and_then(|()| {
                    let err = SetNamedSecurityInfoW(
                        PCWSTR(name.as_ptr()),
                        SE_FILE_OBJECT,
                        DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                        None,
                        None,
                        Some(dacl),
                        None,
                    );
                    if err.is_ok() {
                        Ok(())
                    } else {
                        Err(io::Error::from_raw_os_error(err.0 as i32))
                    }
                });
            let _ = LocalFree(Some(HLOCAL(sd.0)));
            r
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[cfg(unix)]
    #[test]
    fn files_and_dirs_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("a/b");
        create_private_dir(&d).unwrap();
        assert_eq!(std::fs::metadata(&d).unwrap().permissions().mode() & 0o777, 0o700);
        let f = d.join("x");
        write_private(&f, b"hello").unwrap();
        assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(is_private(&f).unwrap());
        assert_eq!(std::fs::read(&f).unwrap(), b"hello");
        let g = d.join("y");
        drop(open_private(&g, OpenOptions::new().append(true).create(true)).unwrap());
        assert_eq!(std::fs::metadata(&g).unwrap().permissions().mode() & 0o777, 0o600);
    }
}
