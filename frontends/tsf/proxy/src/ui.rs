//! Integration of the UI helper process (candidate card, floating toolbar, tray) into the proxy: `UiHost` on the main loop thread.
//!
//! The frontend core's `CardView` needs three things: a one-shot timer, "hand a closure back to the main thread", and logging. The proxy's main loop thread is
//! the only thread touching connections and the controller (see `server`), so all three live on it: timers are run by the main loop in gaps between tasks,
//! and posting goes through the main loop's task queue (`Job::Call`).

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pinshuo_frontend_core::host::{MainPoster, TimerHandle, UiHost};

use crate::log;
use crate::server::Job;

#[derive(Default)]
struct Timers {
    next_id: u64,
    entries: Vec<(Instant, u64, Box<dyn FnOnce()>)>,
}

/// Host on the main loop thread. Only created and used on the main loop thread (it contains `Rc`).
pub struct LoopHost {
    jobs: Mutex<Sender<Job>>,
    timers: Rc<RefCell<Timers>>,
}

impl LoopHost {
    pub fn new(jobs: Sender<Job>) -> Rc<LoopHost> {
        Rc::new(LoopHost { jobs: Mutex::new(jobs), timers: Rc::new(RefCell::new(Timers::default())) })
    }

    /// Time until the nearest timer; `None` if there is no timer (the main loop may wait for tasks indefinitely).
    pub fn next_timeout(&self) -> Option<Duration> {
        let now = Instant::now();
        self.timers.borrow().entries.iter().map(|(at, _, _)| at.saturating_duration_since(now)).min()
    }

    /// Runs timers that are due. A callback may start or cancel timers, so they are taken out before running.
    pub fn run_due(&self) {
        let now = Instant::now();
        let due: Vec<Box<dyn FnOnce()>> = {
            let mut timers = self.timers.borrow_mut();
            let mut due = Vec::new();
            let mut i = 0;
            while i < timers.entries.len() {
                if timers.entries[i].0 <= now {
                    due.push(timers.entries.remove(i).2);
                } else {
                    i += 1;
                }
            }
            due
        };
        for f in due {
            f();
        }
    }
}

impl UiHost for LoopHost {
    fn start_timer(&self, delay: Duration, f: Box<dyn FnOnce()>) -> TimerHandle {
        let id = {
            let mut timers = self.timers.borrow_mut();
            timers.next_id += 1;
            let id = timers.next_id;
            timers.entries.push((Instant::now() + delay, id, f));
            id
        };
        let weak = Rc::downgrade(&self.timers);
        TimerHandle::new(move || {
            if let Some(timers) = weak.upgrade() {
                timers.borrow_mut().entries.retain(|(_, i, _)| *i != id);
            }
        })
    }

    fn main_thread_poster(&self) -> MainPoster {
        let jobs = self.jobs.lock().unwrap().clone();
        let jobs = Mutex::new(jobs);
        Arc::new(move |f: Box<dyn FnOnce() + Send>| {
            let _ = jobs.lock().unwrap().send(Job::Call(f));
        })
    }

    fn log_info(&self, message: &str) {
        log::info(message);
    }

    fn log_warn(&self, message: &str) {
        log::warn(message);
    }
}
