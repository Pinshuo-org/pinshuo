//! Timers and "run on the main thread" for the core's [`UiHost`](pinshuo_frontend_core::host::UiHost), on top of a [`Dispatcher`].
//!
//! On macOS the dispatcher is the main dispatch queue, which the IMK server's run loop drains. A dispatch queue only takes `Send` work, but the core's timer
//! callbacks are not `Send` (they hold `Rc`s of the controller). So the callback stays on the main thread in a table, and only its id crosses the dispatcher;
//! when the id comes back on the main thread the callback is taken out and run. Cancelling removes it from the table, so a cancelled timer that still fires does nothing.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use pinshuo_frontend_core::host::{MainPoster, TimerHandle};

/// Runs work on the main thread, now or after a delay. Both methods may be called from any thread and must never run the task on the caller's stack.
pub trait Dispatcher: Send + Sync + 'static {
    fn post(&self, task: Box<dyn FnOnce() + Send>);
    fn post_after(&self, delay: Duration, task: Box<dyn FnOnce() + Send>);
}

type Callback = Box<dyn FnOnce()>;

thread_local! {
    /// Timer callbacks waiting on this (the main) thread, by id.
    static PENDING: RefCell<HashMap<u64, Callback>> = RefCell::new(HashMap::new());
}

static NEXT_TIMER: AtomicU64 = AtomicU64::new(1);

/// Takes a callback out of the table. The table borrow ends before the caller runs or drops it, so the callback may start or cancel other timers.
fn take(id: u64) -> Option<Callback> {
    PENDING.with(|pending| pending.borrow_mut().remove(&id))
}

/// Number of timers waiting on this thread (for tests and diagnostics).
pub fn pending_timers() -> usize {
    PENDING.with(|pending| pending.borrow().len())
}

/// Cheap to clone; one per process is enough.
#[derive(Clone)]
pub struct MainThread {
    dispatcher: Arc<dyn Dispatcher>,
}

impl MainThread {
    pub fn new(dispatcher: Arc<dyn Dispatcher>) -> Self {
        Self { dispatcher }
    }

    /// One-shot timer, called on the main thread (the thread calling this). Dropping the handle cancels it.
    pub fn start_timer(&self, delay: Duration, f: Box<dyn FnOnce()>) -> TimerHandle {
        let id = NEXT_TIMER.fetch_add(1, Ordering::Relaxed);
        PENDING.with(|pending| pending.borrow_mut().insert(id, f));
        self.dispatcher.post_after(
            delay,
            Box::new(move || {
                if let Some(callback) = take(id) {
                    callback();
                }
            }),
        );
        TimerHandle::new(move || drop(take(id)))
    }

    /// The core's [`MainPoster`]: hands `Send` closures from background threads to the main thread.
    pub fn poster(&self) -> MainPoster {
        let dispatcher = self.dispatcher.clone();
        Arc::new(move |task| dispatcher.post(task))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::Mutex;

    type Task = Box<dyn FnOnce() + Send>;

    /// Collects tasks; the test runs them on its own thread, in order, ignoring the delay.
    #[derive(Default)]
    struct Queue(Mutex<Vec<(Duration, Task)>>);

    impl Dispatcher for Queue {
        fn post(&self, task: Box<dyn FnOnce() + Send>) {
            self.0.lock().unwrap().push((Duration::ZERO, task));
        }
        fn post_after(&self, delay: Duration, task: Box<dyn FnOnce() + Send>) {
            self.0.lock().unwrap().push((delay, task));
        }
    }

    impl Queue {
        fn run(&self) -> usize {
            let tasks: Vec<_> = std::mem::take(&mut *self.0.lock().unwrap());
            let n = tasks.len();
            for (_, task) in tasks {
                task();
            }
            n
        }
    }

    #[test]
    fn timer_runs_on_the_main_thread_once() {
        let queue = Arc::new(Queue::default());
        let main = MainThread::new(queue.clone());
        let hits = Rc::new(Cell::new(0));
        let h = hits.clone();
        let handle = main.start_timer(
            Duration::from_millis(5),
            Box::new(move || h.set(h.get() + 1)),
        );
        assert_eq!(pending_timers(), 1);
        assert_eq!(queue.run(), 1);
        assert_eq!(hits.get(), 1);
        drop(handle); // dropping after it fired is harmless
        assert_eq!(pending_timers(), 0);
    }

    #[test]
    fn dropped_handle_cancels() {
        let queue = Arc::new(Queue::default());
        let main = MainThread::new(queue.clone());
        let hits = Rc::new(Cell::new(0));
        let h = hits.clone();
        drop(main.start_timer(Duration::from_millis(5), Box::new(move || h.set(1))));
        queue.run();
        assert_eq!(hits.get(), 0);
        assert_eq!(pending_timers(), 0);
    }

    #[test]
    fn a_callback_may_start_and_cancel_timers() {
        let queue = Arc::new(Queue::default());
        let main = MainThread::new(queue.clone());
        let inner: Rc<RefCell<Option<TimerHandle>>> = Rc::new(RefCell::new(None));
        let (m, i) = (main.clone(), inner.clone());
        let _outer = main.start_timer(
            Duration::ZERO,
            Box::new(move || {
                *i.borrow_mut() = Some(m.start_timer(Duration::ZERO, Box::new(|| {})));
                i.borrow_mut().take(); // cancel it again from inside a callback
            }),
        );
        queue.run();
        assert_eq!(pending_timers(), 0);
    }

    #[test]
    fn poster_forwards_to_the_dispatcher() {
        let queue = Arc::new(Queue::default());
        let main = MainThread::new(queue.clone());
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let d = done.clone();
        let poster = main.poster();
        std::thread::spawn(move || poster(Box::new(move || d.store(true, Ordering::SeqCst))))
            .join()
            .unwrap();
        assert!(
            !done.load(Ordering::SeqCst),
            "never runs on the caller's stack"
        );
        queue.run();
        assert!(done.load(Ordering::SeqCst));
    }
}
