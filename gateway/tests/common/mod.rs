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

/// A finalizer for tests (decision 0066, plan step 1): it waits on a gate, then returns its input with [`GatedFinalizer::SUFFIX`] appended, so a test can tell that it ran and what it ran on.
/// While the gate is shut a call stays inside `finalize`, which is exactly the time the Gateway must not hold the session lock. It never logs the text.
#[allow(dead_code)]
pub struct GatedFinalizer {
    state: std::sync::Mutex<GateState>,
    changed: std::sync::Condvar,
    panics: bool,
}

#[allow(dead_code)]
#[derive(Default)]
struct GateState {
    open: bool,
    entered: usize,
    left: usize,
    /// The direction and the budget of every call, in order.
    requests: Vec<(String, std::time::Duration)>,
}

#[allow(dead_code)]
impl GatedFinalizer {
    pub const SUFFIX: &'static str = " [fin]";

    /// A finalizer with its gate shut.
    pub fn shut() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self { state: Default::default(), changed: Default::default(), panics: false })
    }

    /// A finalizer with its gate open: it returns at once.
    pub fn open_gate() -> std::sync::Arc<Self> {
        let gate = Self::shut();
        gate.open();
        gate
    }

    /// A finalizer that panics when it is called.
    pub fn panicking() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self { state: Default::default(), changed: Default::default(), panics: true })
    }

    pub fn open(&self) {
        self.state.lock().unwrap().open = true;
        self.changed.notify_all();
    }

    /// Shuts the gate again, for the calls that come next.
    pub fn shut_again(&self) {
        self.state.lock().unwrap().open = false;
    }

    /// How many calls have started.
    pub fn entered(&self) -> usize {
        self.state.lock().unwrap().entered
    }

    /// How many calls have returned.
    pub fn left(&self) -> usize {
        self.state.lock().unwrap().left
    }

    /// The translation direction of every call so far (empty for an utterance that asked for none), in order.
    pub fn directions(&self) -> Vec<String> {
        self.state.lock().unwrap().requests.iter().map(|(direction, _)| direction.clone()).collect()
    }

    /// The budget of every call so far, in order.
    pub fn budgets(&self) -> Vec<std::time::Duration> {
        self.state.lock().unwrap().requests.iter().map(|(_, budget)| *budget).collect()
    }
}

impl pinshuo_gateway::VoiceFinalizer for GatedFinalizer {
    fn finalize(&self, request: pinshuo_gateway::FinalizeRequest) -> pinshuo_gateway::Finalized {
        let text = request.text;
        let mut state = self.state.lock().unwrap();
        state.entered += 1;
        state.requests.push((request.translate, request.budget));
        self.changed.notify_all();
        if self.panics {
            state.left += 1;
            drop(state);
            panic!("test finalizer panics on purpose");
        }
        // Bounded: a test that forgets to open the gate fails instead of hanging.
        let (mut state, timeout) =
            self.changed.wait_timeout_while(state, std::time::Duration::from_secs(20), |state| !state.open).unwrap();
        assert!(!timeout.timed_out(), "the test never opened the gate");
        state.left += 1;
        pinshuo_gateway::Finalized::unchanged(format!("{text}{}", Self::SUFFIX))
    }
}
