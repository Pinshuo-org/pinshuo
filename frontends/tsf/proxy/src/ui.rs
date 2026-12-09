//! 界面辅助进程(候选卡片、悬浮工具栏、托盘)在代理里的接入:主循环线程上的 `UiHost`。
//!
//! 前端核心的 `CardView` 要三样东西:一次性定时器、"把闭包交回主线程"、日志。代理的主循环线程是
//! 唯一碰连接和控制器的线程(见 `server`),所以三样都落在它上面:定时器由主循环在等任务的间隙执行,
//! 投递走主循环的任务队列(`Job::Call`)。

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

/// 主循环线程上的宿主。只在主循环线程里创建和使用(里面有 `Rc`)。
pub struct LoopHost {
    jobs: Mutex<Sender<Job>>,
    timers: Rc<RefCell<Timers>>,
}

impl LoopHost {
    pub fn new(jobs: Sender<Job>) -> Rc<LoopHost> {
        Rc::new(LoopHost { jobs: Mutex::new(jobs), timers: Rc::new(RefCell::new(Timers::default())) })
    }

    /// 离最近的定时器还有多久;没有定时器是 `None`(主循环可以一直等任务)。
    pub fn next_timeout(&self) -> Option<Duration> {
        let now = Instant::now();
        self.timers.borrow().entries.iter().map(|(at, _, _)| at.saturating_duration_since(now)).min()
    }

    /// 执行已到点的定时器。回调里可以再开定时器、取消定时器,所以先取出再执行。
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
