//! The fake Gateway and test helpers of `frontends/core` (by path, so there is one copy), and a test [`Surface`] that records what the engine drew.

#![allow(dead_code)]

#[path = "../../../../core/tests/common/fake_gateway.rs"]
pub mod fake_gateway;
#[path = "../../../../core/tests/common/host.rs"]
pub mod host;

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use pinshuo_macos_logic::engine::{AudioSink, Microphone, Recording, Surface};
use pinshuo_macos_logic::main_thread::Dispatcher;
use pinshuo_macos_logic::marked::CandidateList;

/// What the client and the candidate window show, plus every call in order.
#[derive(Default)]
pub struct RecordingSurface {
    pub marked: RefCell<Option<(String, usize)>>,
    pub candidates: RefCell<Option<CandidateList>>,
    pub inserted: RefCell<Vec<String>>,
    pub calls: RefCell<Vec<String>>,
}

impl Surface for RecordingSurface {
    fn set_marked_text(&self, text: &str, caret_utf16: usize) {
        *self.marked.borrow_mut() = Some((text.to_string(), caret_utf16));
        self.calls.borrow_mut().push("set_marked".into());
    }
    fn clear_marked_text(&self) {
        *self.marked.borrow_mut() = None;
        self.calls.borrow_mut().push("clear_marked".into());
    }
    fn insert_text(&self, text: &str) {
        *self.marked.borrow_mut() = None;
        self.inserted.borrow_mut().push(text.to_string());
        self.calls.borrow_mut().push("insert".into());
    }
    fn show_candidates(&self, list: &CandidateList) {
        *self.candidates.borrow_mut() = Some(list.clone());
        self.calls.borrow_mut().push("show_candidates".into());
    }
    fn hide_candidates(&self) {
        *self.candidates.borrow_mut() = None;
        self.calls.borrow_mut().push("hide_candidates".into());
    }
    fn show_mode(&self, ascii: bool, _timer: &dyn pinshuo_frontend_core::host::UiHost) {
        self.calls.borrow_mut().push(if ascii { "mode_english" } else { "mode_chinese" }.into());
    }
}

type Task = Box<dyn FnOnce() + Send>;

/// Stands in for the main dispatch queue: tasks are run by the test thread in `pump`, timers once their delay has passed.
#[derive(Default)]
pub struct TestDispatcher {
    queue: Mutex<VecDeque<(Instant, Task)>>,
    changed: Condvar,
}

impl Dispatcher for TestDispatcher {
    fn post(&self, task: Task) {
        self.queue.lock().unwrap().push_back((Instant::now(), task));
        self.changed.notify_all();
    }
    fn post_after(&self, delay: Duration, task: Task) {
        self.queue
            .lock()
            .unwrap()
            .push_back((Instant::now() + delay, task));
        self.changed.notify_all();
    }
}

impl TestDispatcher {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Runs due tasks until `cond` holds or `timeout` passes. Returns the last value of `cond`.
    pub fn pump_until(&self, timeout: Duration, mut cond: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            loop {
                let now = Instant::now();
                let due = {
                    let mut queue = self.queue.lock().unwrap();
                    queue
                        .iter()
                        .position(|(at, _)| *at <= now)
                        .and_then(|i| queue.remove(i))
                };
                match due {
                    Some((_, task)) => task(),
                    None => break,
                }
            }
            if cond() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            let guard = self.queue.lock().unwrap();
            let _ = self
                .changed
                .wait_timeout(guard, Duration::from_millis(5))
                .unwrap();
        }
    }
}

/// A microphone that delivers 100 ms of silence as soon as it starts.
#[derive(Default)]
pub struct FakeMicrophone;

struct FakeRecording(#[allow(dead_code)] AudioSink);

impl Recording for FakeRecording {}

impl Microphone for FakeMicrophone {
    fn start(&self, mut sink: AudioSink) -> Option<Box<dyn Recording>> {
        sink(&[0u8; 3200]);
        Some(Box::new(FakeRecording(sink)))
    }
}
