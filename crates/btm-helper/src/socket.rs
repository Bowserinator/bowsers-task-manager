//! Creation of the listening socket inside the invoking user's runtime directory.
use std::ffi::CString;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixListener;
use std::path::Path;

pub struct SocketFile {
    dir: OwnedFd,
    name: CString,
}

impl Drop for SocketFile {
    fn drop(&mut self) {
        // SAFETY: The descriptor stays open even if the directory is renamed.
        unsafe { libc::unlinkat(self.dir.as_raw_fd(), self.name.as_ptr(), 0) };
    }
}

fn errno() -> std::io::Error {
    std::io::Error::last_os_error()
}

fn open_dir(parent: Option<&OwnedFd>, name: &Path) -> std::io::Result<OwnedFd> {
    let c = CString::new(name.as_os_str().as_bytes()).map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: `c` is a valid NUL-terminated path and the descriptor is owned from here on.
    let fd = unsafe {
        match parent {
            Some(p) => libc::openat(p.as_raw_fd(), c.as_ptr(), flags),
            None => libc::open(c.as_ptr(), flags),
        }
    };
    if fd < 0 {
        return Err(errno());
    }
    // SAFETY: `fd` is a freshly opened descriptor that nothing else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn stat(fd: &OwnedFd) -> std::io::Result<libc::stat> {
    // SAFETY: `st` is a valid, writable stat buffer.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } != 0 {
        return Err(errno());
    }
    Ok(st)
}

fn denied(msg: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::PermissionDenied, msg.to_string())
}

/// Binds inside a user-owned runtime directory and its user-owned socket directory.
pub fn bind(uid: u32, gui_pid: u32, runtime: &Path) -> std::io::Result<(UnixListener, SocketFile)> {
    if !runtime.is_absolute() {
        return Err(denied("the runtime directory must be absolute"));
    }
    let runtime = open_dir(None, runtime)?;
    let st = stat(&runtime)?;
    if st.st_uid != uid || st.st_mode & 0o022 != 0 {
        return Err(denied("the runtime directory is not private to the user"));
    }
    let dir = open_dir(Some(&runtime), Path::new("btm"))?;
    let dst = stat(&dir)?;
    if dst.st_uid != uid || dst.st_mode & 0o022 != 0 {
        return Err(denied("the socket directory is not private to the user"));
    }
    let file = btm_ipc::helper_socket_name(gui_pid);
    let cfile = CString::new(file.clone()).map_err(|_| denied("bad name"))?;
    // SAFETY: valid descriptor and name; a missing old socket is fine.
    unsafe { libc::unlinkat(dir.as_raw_fd(), cfile.as_ptr(), 0) };
    // SAFETY: `umask` cannot fail; restored right after the bind.
    let old = unsafe { libc::umask(0o177) };
    let listener = UnixListener::bind(format!("/proc/self/fd/{}/{file}", dir.as_raw_fd()));
    // SAFETY: restoring the previous mask.
    unsafe { libc::umask(old) };
    let listener = listener?;
    let file = SocketFile { dir, name: cfile };
    // SAFETY: valid descriptor and name; the link itself is changed, never its target.
    if unsafe { libc::fchownat(file.dir.as_raw_fd(), file.name.as_ptr(), uid, dst.st_gid, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
        return Err(errno());
    }
    Ok((listener, file))
}

#[cfg(test)]
#[test]
fn rejects_untrusted_runtime_directories() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let runtime = tempfile::tempdir().unwrap();
    let uid = btm_ipc::unix::effective_uid();
    assert!(bind(uid, 42, Path::new("relative")).is_err());
    let alias = runtime.path().join("alias");
    symlink(runtime.path(), &alias).unwrap();
    assert!(bind(uid, 42, &alias).is_err());
    std::fs::set_permissions(runtime.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
    let Err(error) = bind(uid, 42, runtime.path()) else { panic!("Accepted a writable runtime") };
    assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
}
