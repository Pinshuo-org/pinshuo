//! Shared test helper: reserves loopback ports (shared by backends and client_pinyin).
//!
//! "Take a free port, release it, then bind" can lose the port to another connection or service in the same process between the release and the bind, and the bind then returns AddrInUse.
//! The reservation only binds and does not listen. Other programs cannot bind this port again; connecting to it is refused, the same as when nobody is listening.
//! To really start a service, first call [`ReservedPort::release`] to drop the reservation and bind at once; the caller retries AddrInUse on the same port only up to a limit.

use std::mem::size_of;
use std::os::fd::{FromRawFd, OwnedFd};

/// A reserved loopback port: only bound, not listening, while held. Dropping it releases the port.
pub struct ReservedPort {
    _fd: OwnedFd,
    port: u16,
}

impl ReservedPort {
    /// The reserved port number.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Releases the reservation and returns the port number. The caller should start the service on that port immediately.
    pub fn release(self) -> u16 {
        let port = self.port;
        drop(self);
        port
    }
}

/// Reserves a port on 127.0.0.1 (bound, not listening).
pub fn reserve_port() -> ReservedPort {
    // SAFETY: only libc socket functions are called, and every argument is a valid value built inside this function;
    // the returned descriptor is handed straight to OwnedFd, and its only owner is the return value.
    unsafe {
        let raw = libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0);
        assert!(raw >= 0, "failed to create socket");
        let fd = OwnedFd::from_raw_fd(raw);
        let mut addr: libc::sockaddr_in = std::mem::zeroed();
        addr.sin_family = libc::AF_INET as libc::sa_family_t;
        addr.sin_addr.s_addr = u32::from_be_bytes([127, 0, 0, 1]).to_be();
        let bound = libc::bind(
            raw,
            &addr as *const libc::sockaddr_in as *const libc::sockaddr,
            size_of::<libc::sockaddr_in>() as libc::socklen_t,
        );
        assert_eq!(bound, 0, "failed to reserve loopback port");
        let mut out: libc::sockaddr_in = std::mem::zeroed();
        let mut len = size_of::<libc::sockaddr_in>() as libc::socklen_t;
        let got = libc::getsockname(
            raw,
            &mut out as *mut libc::sockaddr_in as *mut libc::sockaddr,
            &mut len,
        );
        assert_eq!(got, 0, "failed to read reserved port");
        ReservedPort {
            _fd: fd,
            port: u16::from_be(out.sin_port),
        }
    }
}
