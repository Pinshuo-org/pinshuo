//! Test rig on the UI helper process side: a fake adapter layer (`TestHost`: timers triggered by hand, the test's own "main thread" queue) and
//! a pair of "fake helper process + the `UiClient` connected to it" (`UiRig`). Corresponds to `FakeHost` and `UiRig` in C++ `voice-core-harness.cpp`.
//!
//! Usage: at the top of the test file
//! ```ignore
//! #[path = "common/fake_helper.rs"] mod fake_helper;
//! #[path = "common/ui_rig.rs"] mod ui_rig;
//! ```
//! (This file refers to the fake helper process through `crate::fake_helper`.)
#![allow(dead_code)]

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use pinshuo_frontend_core::host::{MainPoster, TimerHandle, UiHost};
use pinshuo_frontend_core::ui_client::{UiClient, UiConfig};
use pinshuo_proto::ui::Platform;

use crate::fake_helper::FakeHelper;

struct TimerState {
    delay: Duration,
    callback: RefCell<Option<Box<dyn FnOnce()>>>,
    cancelled: Cell<bool>,
    fired: Cell<bool>,
}

type Task = Box<dyn FnOnce() + Send>;

/// Fake framework adapter layer: timers are triggered by the test, and the "main thread" is the test's own queue (run by `drain` / `pump_until`).
pub struct TestHost {
    timers: RefCell<Vec<Rc<TimerState>>>,
    queue: Arc<(Mutex<VecDeque<Task>>, Condvar)>,
    /// Warnings and info in the log (the check does not include input content).
    pub warnings: RefCell<Vec<String>>,
    pub infos: RefCell<Vec<String>>,
}

impl TestHost {
    pub fn new() -> Rc<TestHost> {
        Rc::new(TestHost {
            timers: RefCell::new(Vec::new()),
            queue: Arc::new((Mutex::new(VecDeque::new()), Condvar::new())),
            warnings: RefCell::new(Vec::new()),
            infos: RefCell::new(Vec::new()),
        })
    }

    /// Triggers every timer that is not yet cancelled and whose delay is at most `up_to` (in creation order), each only once. Returns how many were triggered.
    pub fn fire_timers(&self, up_to: Duration) -> usize {
        let current: Vec<Rc<TimerState>> = self.timers.borrow().clone(); // a callback may create new timers
        let mut fired = 0;
        for timer in current {
            if timer.cancelled.get() || timer.fired.get() || timer.delay > up_to {
                continue;
            }
            timer.fired.set(true);
            fired += 1;
            let callback = timer.callback.borrow_mut().take();
            if let Some(callback) = callback {
                callback();
            }
        }
        fired
    }

    /// Number of timers still waiting to fire.
    pub fn pending_timers(&self) -> usize {
        self.timers.borrow().iter().filter(|t| !t.cancelled.get() && !t.fired.get()).count()
    }

    /// Runs the tasks already in the "main thread" queue. Returns how many were run.
    pub fn drain(&self) -> usize {
        let work: Vec<Task> = {
            let mut queue = self.queue.0.lock().unwrap();
            queue.drain(..).collect()
        };
        let count = work.len();
        for task in work {
            task();
        }
        count
    }

    /// Keeps `drain`ing until `pred` is true or the timeout expires. Returns whether `pred` holds.
    pub fn pump_until(&self, mut pred: impl FnMut() -> bool, timeout: Duration) -> bool {
        let until = Instant::now() + timeout;
        loop {
            self.drain();
            if pred() {
                return true;
            }
            if Instant::now() >= until {
                return false;
            }
            let queue = self.queue.0.lock().unwrap();
            let _ = self.queue.1.wait_timeout(queue, Duration::from_millis(10)).unwrap();
        }
    }

    /// Just pumps for a while (handles arriving messages) without waiting for a condition.
    pub fn pump_for(&self, duration: Duration) {
        self.pump_until(|| false, duration);
    }

    pub fn warning_contains(&self, text: &str) -> bool {
        self.warnings.borrow().iter().any(|w| w.contains(text))
    }

    pub fn info_contains(&self, text: &str) -> bool {
        self.infos.borrow().iter().any(|w| w.contains(text))
    }
}

impl UiHost for TestHost {
    fn start_timer(&self, delay: Duration, f: Box<dyn FnOnce()>) -> TimerHandle {
        let state = Rc::new(TimerState {
            delay,
            callback: RefCell::new(Some(f)),
            cancelled: Cell::new(false),
            fired: Cell::new(false),
        });
        self.timers.borrow_mut().push(state.clone());
        TimerHandle::new(move || state.cancelled.set(true))
    }

    fn main_thread_poster(&self) -> MainPoster {
        let queue = self.queue.clone();
        Arc::new(move |task| {
            queue.0.lock().unwrap().push_back(task);
            queue.1.notify_all();
        })
    }

    fn log_info(&self, message: &str) {
        self.infos.borrow_mut().push(message.to_string());
    }

    fn log_warn(&self, message: &str) {
        self.warnings.borrow_mut().push(message.to_string());
    }
}

/// In tests that do not use the adapter layer, waits for a condition to hold (polling, with a cap).
pub fn wait_for(mut condition: impl FnMut() -> bool, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if condition() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    condition()
}

pub const SECOND: Duration = Duration::from_secs(1);
pub const WAIT: Duration = Duration::from_secs(5);

pub fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// Fake UI helper process plus the `UiClient` connected to it. The temp directory holds the socket.
pub struct UiRig {
    pub dir: tempfile::TempDir,
    pub socket: PathBuf,
    pub helper: Option<FakeHelper>,
    pub client: Option<Arc<UiClient>>,
}

/// Construction options for `UiRig`.
pub struct RigOptions {
    /// When false, only the client is configured (no one is on the socket), to test the helper process being absent.
    pub start_helper: bool,
    pub preview: bool,
    /// Empty: do not launch; only connect to an existing one.
    pub helper_path: String,
    pub platform: Platform,
}

impl Default for RigOptions {
    fn default() -> Self {
        Self { start_helper: true, preview: false, helper_path: String::new(), platform: Platform::LinuxX11 }
    }
}

impl UiRig {
    pub fn new() -> UiRig {
        Self::with(RigOptions::default())
    }

    pub fn absent() -> UiRig {
        Self::with(RigOptions { start_helper: false, ..Default::default() })
    }

    pub fn on(platform: Platform) -> UiRig {
        Self::with(RigOptions { platform, ..Default::default() })
    }

    pub fn with(options: RigOptions) -> UiRig {
        let dir = tempfile::Builder::new().prefix("pinshuo-ui-").tempdir().expect("temp dir");
        let socket = dir.path().join("ui.sock");
        let helper = options.start_helper.then(|| FakeHelper::start(&socket).expect("fake helper starts"));
        let client = Arc::new(UiClient::new(UiConfig {
            socket_path: socket.to_string_lossy().into_owned(),
            helper_path: options.helper_path,
            frontend_id: "test".to_string(),
            platform: options.platform,
            preview: options.preview,
        }));
        UiRig { dir, socket, helper: Some(helper).flatten(), client: Some(client) }
    }

    pub fn client(&self) -> &Arc<UiClient> {
        self.client.as_ref().unwrap()
    }

    pub fn helper(&self) -> &FakeHelper {
        self.helper.as_ref().expect("helper is running")
    }

    pub fn pid_file(&self) -> PathBuf {
        PathBuf::from(format!("{}.pid", self.socket.display()))
    }

    pub fn info_file(&self) -> PathBuf {
        PathBuf::from(format!("{}.info", self.socket.display()))
    }
}

impl Drop for UiRig {
    fn drop(&mut self) {
        self.client = None;
        // The launched helper process (ui-launch) leaves a pid file behind: clean it up.
        if let Ok(text) = std::fs::read_to_string(self.pid_file()) {
            if let Ok(pid) = text.trim().parse::<i32>() {
                if pid > 1 {
                    // SAFETY: sends SIGTERM to the process the test itself launched.
                    unsafe { libc::kill(pid, libc::SIGTERM) };
                }
            }
        }
        let _ = std::fs::remove_file(self.pid_file());
        let _ = std::fs::remove_file(self.info_file());
        self.helper = None;
        let _ = std::fs::remove_file(&self.socket);
    }
}

/// Number of zombie child processes of the current process (reads /proc).
pub fn zombie_children() -> usize {
    let me = std::process::id();
    let mut count = 0;
    if let Ok(entries) = std::fs::read_dir("/proc") {
        for entry in entries.flatten() {
            let name = entry.file_name();
            if !name.to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else { continue };
            // Format: pid (comm) state ppid ...; comm may contain spaces and parentheses, so count from the last ')'.
            let Some(rest) = stat.rsplit_once(')').map(|(_, r)| r.trim_start().to_string()) else { continue };
            let mut fields = rest.split_whitespace();
            let (state, ppid) = (fields.next(), fields.next().and_then(|p| p.parse::<u32>().ok()));
            if state == Some("Z") && ppid == Some(me) {
                count += 1;
            }
        }
    }
    count
}

pub fn path_str(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}
