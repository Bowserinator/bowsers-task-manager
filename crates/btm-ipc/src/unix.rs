//! Linux identity and Unix socket peer credentials.
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;

pub fn effective_uid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Peer {
    pub pid: u32,
    pub uid: u32,
}

pub fn peer_of(stream: &UnixStream) -> io::Result<Peer> {
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let mut len = size;
    // SAFETY: cred and len are writable, and the buffer length matches cred.
    let result = unsafe {
        libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(), &mut len)
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    if len != size {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Incorrect peer credential size"));
    }
    Ok(Peer { pid: cred.pid as u32, uid: cred.uid })
}

#[cfg(test)]
#[test]
fn socket_pair_has_local_credentials() {
    let (a, _b) = UnixStream::pair().unwrap();
    assert_eq!(peer_of(&a).unwrap(), Peer { pid: std::process::id(), uid: effective_uid() });
}
