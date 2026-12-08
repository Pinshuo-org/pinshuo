//! 界面辅助进程一侧的测试装置:假适配层(`TestHost`:手动触发的定时器、测试自己的"主线程"队列)和
//! 一对"假辅助进程 + 连着它的 `UiClient`"(`UiRig`)。对应 C++ `voice-core-harness.cpp` 里的 `FakeHost` 和 `UiRig`。
//!
//! 用法:测试文件顶部
//! ```ignore
//! #[path = "common/fake_helper.rs"] mod fake_helper;
//! #[path = "common/ui_rig.rs"] mod ui_rig;
//! ```
//! (这个文件通过 `crate::fake_helper` 引用假辅助进程。)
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

/// 假的框架适配层:定时器由测试手动触发,"主线程"是测试自己的队列(`drain` / `pump_until` 执行)。
pub struct TestHost {
    timers: RefCell<Vec<Rc<TimerState>>>,
    queue: Arc<(Mutex<VecDeque<Task>>, Condvar)>,
    /// 日志里的警告和信息(检查不含输入内容)。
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

    /// 触发所有还没取消、延迟不超过 `up_to` 的定时器(按创建顺序),每个只触发一次。返回触发了几个。
    pub fn fire_timers(&self, up_to: Duration) -> usize {
        let current: Vec<Rc<TimerState>> = self.timers.borrow().clone(); // 回调里可能再创建定时器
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

    /// 还在等待触发的定时器数。
    pub fn pending_timers(&self) -> usize {
        self.timers.borrow().iter().filter(|t| !t.cancelled.get() && !t.fired.get()).count()
    }

    /// 执行"主线程"队列里已有的任务。返回执行了几个。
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

    /// 一直 `drain`,直到 `pred` 为真或超时。返回 `pred` 是否成立。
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

    /// 只是泵一会儿(处理到达的消息),不等条件。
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

/// 不用适配层的测试里等条件成立(轮询,有上限)。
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

/// 假界面辅助进程加连着它的 `UiClient`。临时目录放 socket。
pub struct UiRig {
    pub dir: tempfile::TempDir,
    pub socket: PathBuf,
    pub helper: Option<FakeHelper>,
    pub client: Option<Arc<UiClient>>,
}

/// `UiRig` 的构造选项。
pub struct RigOptions {
    /// 为假时只配好客户端(socket 上没人),用来测辅助进程缺席。
    pub start_helper: bool,
    pub preview: bool,
    /// 空:不拉起,只连已有的。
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
        // 拉起的辅助进程(ui-launch)留着一个 pid 文件:收拾掉。
        if let Ok(text) = std::fs::read_to_string(self.pid_file()) {
            if let Ok(pid) = text.trim().parse::<i32>() {
                if pid > 1 {
                    // SAFETY: 向测试自己拉起的进程发 SIGTERM。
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

/// 当前进程的子进程里处于僵尸状态的数目(读 /proc)。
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
            // 格式:pid (comm) state ppid ...;comm 里可能有空格和括号,从最后一个 ')' 起算。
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
