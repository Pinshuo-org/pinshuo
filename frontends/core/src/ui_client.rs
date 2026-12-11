//! 界面辅助进程(pinshuo-ui)的客户端,框架无关(决策 0004、0005、0006;契约 `protocol/ui/ui.proto`)。对应 C++ 的 `ui-client.*`。
//!
//! 它管:找到或拉起辅助进程、经本机 Unix socket(Windows 上是命名管道)开一条 `UiService.Session` 流、握手(Hello 与版本)、把 Scene 发过去、
//! 把 SceneResult 和取消请求交回订阅者。它不决定画什么,也不决定要不要收起系统自带的界面:那是订阅者(`CardView`、`VoiceView`)的事。
//!
//! 安全规则(契约):
//! - 只有 Hello 里 overlay 为真,[`UiClient::can_replace_system_ui`] 才为真。辅助进程不能覆盖时,前端不得因它而收起系统自带的界面。
//!   默认连这样的辅助进程都不用(无覆盖层的窗口可能抢走输入焦点);`PINSHUO_UI_PREVIEW=1` 允许发 Scene 给它看效果,但系统界面照旧。
//! - 连不上、握手失败、版本不同、流断开:`usable()` 变假,订阅者收到 `link_lost`,必须立刻改用系统自带的界面。
//! - 每个 Scene 的 SceneResult 的 200 毫秒期限由订阅者用自己的定时器盯([`SCENE_RESULT_TIMEOUT`]),这里不替它判断。
//!
//! # 线程
//! `UiClient` 是 `Send + Sync`,所有公开方法可从任意线程调用(通常是框架主线程)。网络在进程共用的 tokio 运行时上做;
//! 订阅者的回调经订阅时给的 [`MainPoster`] 回到订阅者自己的线程(框架主线程)。
//!
//! 回调本身不要求 `Send`(它们通常捕获 `Rc`):[`UiHandlers`] 存在**订阅所在线程**的线程局部表里,
//! 后台任务只把"订阅号 + 参数"交给 poster,poster 在同一个线程上执行时再去表里取回调。
//! 所以 `subscribe` / `unsubscribe` 必须在 poster 执行闭包的那个线程(框架主线程)上调用。
//!
//! # 隐私
//! Scene 里的草稿、最终文字、预编辑、候选不写日志;本模块不写任何日志,只把原因(固定字符串)交给订阅者。

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

use hyper_util::rt::TokioIo;
use pinshuo_proto::ui::frontend_message::Message as FrontendBody;
use pinshuo_proto::ui::helper_message::Message as HelperBody;
use pinshuo_proto::ui::ui_service_client::UiServiceClient;
use pinshuo_proto::ui::{
    DisplayFailure, DisplayState, ExitStyle, FrontendHello, FrontendMessage, OpenSettings, Placement, Platform, Scene,
    ServiceOverview, Toolbar,
};
use pinshuo_proto::UI_PROTOCOL_VERSION;
#[cfg(unix)]
use tokio::net::UnixStream;
use tokio::sync::{mpsc, Notify};
use tokio::time::Instant;
use tokio_stream::wrappers::ReceiverStream;
use tonic::transport::{Channel, Endpoint, Uri};

use crate::host::MainPoster;

/// 每个 Scene 必须在这个时间内得到 SceneResult(契约),否则前端改用系统界面。
pub const SCENE_RESULT_TIMEOUT: Duration = Duration::from_millis(200);

/// 辅助进程已经在跑时,连接应当很快成功。
const PROBE_TIMEOUT: Duration = Duration::from_millis(150);
/// 拉起辅助进程后等它开始监听(Qt 和 QML 加载要一会儿)。
const LAUNCH_WAIT: Duration = Duration::from_millis(4000);
/// 重试连接的间隔(拉起之后)。
const LAUNCH_POLL: Duration = Duration::from_millis(50);
/// 流打开后等 HelperHello 的上限。
const HELLO_TIMEOUT: Duration = Duration::from_millis(1000);
/// 一次失败或断开之后多久内不再重试。
const RETRY_DELAY: Duration = Duration::from_secs(3);
/// 记住最近多少个 seq 的归属。
const SEQ_OWNER_KEEP: usize = 64;

/// 订阅者的线程里用来交回调的函数。就是 [`MainPoster`]。
pub type UiPoster = MainPoster;

// 后台任务跑在 `connection::runtime()` 上:进程里所有 gRPC 流共用这一个运行时。
use crate::connection::runtime;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ---------------------------------------------------------------------------
// 配置
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct UiConfig {
    /// 辅助进程监听的地址:Unix socket 路径;Windows 上是命名管道名(`\\.\pipe\...`)。
    pub socket_path: String,
    /// 辅助进程的可执行文件(含路径分隔符按路径用,否则在 PATH 里找;Windows 上先找本进程所在目录);空表示不拉起,只连已有的。
    pub helper_path: String,
    /// `FrontendHello.frontend_id`,例如 "fcitx5"、"ibus"。
    pub frontend_id: String,
    pub platform: Platform,
    /// 辅助进程不能覆盖时仍发 Scene(开发用);系统界面照旧显示。
    pub preview: bool,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            socket_path: String::new(),
            helper_path: String::new(),
            frontend_id: String::new(),
            platform: Platform::Unspecified,
            preview: false,
        }
    }
}

fn is_off(value: Option<&str>) -> bool {
    matches!(value, Some("off" | "0" | "false"))
}

/// 从环境变量取配置。返回 `None` 表示界面辅助进程被关掉了(`PINSHUO_UI=off`)或没有地方放 socket。
///
/// - `PINSHUO_UI`:off、0、false 关闭
/// - `PINSHUO_UI_SOCKET`:socket 路径,默认 `$XDG_RUNTIME_DIR/pinshuo-ui.sock`
/// - `PINSHUO_UI_BIN`:辅助进程,默认 `pinshuo-ui`;设为空表示不拉起
/// - `PINSHUO_UI_PREVIEW`:1 开启预览
pub fn ui_config_from_environment(frontend_id: &str) -> Option<UiConfig> {
    ui_config_from_vars(frontend_id, &|name| std::env::var(name).ok())
}

/// [`ui_config_from_environment`] 的纯函数形式:变量从 `get` 取,测试用。
pub fn ui_config_from_vars(frontend_id: &str, get: &dyn Fn(&str) -> Option<String>) -> Option<UiConfig> {
    if cfg!(windows) {
        windows_ui_config(frontend_id, get)
    } else {
        unix_ui_config(frontend_id, get)
    }
}

fn unix_ui_config(frontend_id: &str, get: &dyn Fn(&str) -> Option<String>) -> Option<UiConfig> {
    if is_off(get("PINSHUO_UI").as_deref()) {
        return None;
    }
    let socket_path = match get("PINSHUO_UI_SOCKET").filter(|s| !s.is_empty()) {
        Some(socket) => socket,
        // 没有安全的地方放 socket 就没有这一层
        None => format!("{}/pinshuo-ui.sock", get("XDG_RUNTIME_DIR").filter(|s| !s.is_empty())?),
    };
    let helper_path = get("PINSHUO_UI_BIN").unwrap_or_else(|| "pinshuo-ui".to_string());
    let platform = if get("XDG_SESSION_TYPE").as_deref() == Some("wayland") || get("WAYLAND_DISPLAY").is_some() {
        Platform::LinuxWayland
    } else if get("DISPLAY").is_some() {
        Platform::LinuxX11
    } else {
        Platform::Unspecified
    };
    Some(UiConfig {
        socket_path,
        helper_path,
        frontend_id: frontend_id.to_string(),
        platform,
        preview: get("PINSHUO_UI_PREVIEW").as_deref() == Some("1"),
    })
}

/// Windows 上的默认命名管道名:`\\.\pipe\pinshuo-ui-<用户名>`。管道名是整台机器共享的,
/// 多个用户同时登录(快速用户切换、远程桌面)时不能撞名;用户名里不能进管道名的字符换成下划线。
pub fn windows_default_pipe_name(user: &str) -> String {
    let clean: String = user.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' { c } else { '_' }).collect();
    format!(r"\\.\pipe\pinshuo-ui-{}", if clean.is_empty() { "user" } else { &clean })
}

fn windows_ui_config(frontend_id: &str, get: &dyn Fn(&str) -> Option<String>) -> Option<UiConfig> {
    if is_off(get("PINSHUO_UI").as_deref()) {
        return None;
    }
    let socket_path = match get("PINSHUO_UI_SOCKET").filter(|s| !s.is_empty()) {
        Some(pipe) => pipe,
        // 没有用户名就没有不会撞名的默认管道名:与 Unix 上"没地方放 socket"一样,没有这一层。
        None => windows_default_pipe_name(&get("USERNAME").filter(|s| !s.is_empty())?),
    };
    Some(UiConfig {
        socket_path,
        // 默认找本进程所在目录里的 pinshuo-ui.exe(安装包把它放在代理旁边),再找 PATH。
        helper_path: get("PINSHUO_UI_BIN").unwrap_or_else(|| "pinshuo-ui.exe".to_string()),
        frontend_id: frontend_id.to_string(),
        platform: Platform::Windows,
        preview: get("PINSHUO_UI_PREVIEW").as_deref() == Some("1"),
    })
}

// ---------------------------------------------------------------------------
// 订阅者的回调
// ---------------------------------------------------------------------------

type SceneResultHandler = Box<dyn Fn(u64, DisplayState, DisplayFailure)>;
type ChoiceHandler = Box<dyn Fn(u64, u32)>;
type CandidateHandler = Box<dyn Fn(u64, u32, u64)>;
type LinkLostHandler = Box<dyn Fn(&str)>;

/// 订阅者的回调。都在订阅者线程上(经 poster)执行,不要求 `Send`。
#[derive(Default)]
pub struct UiHandlers {
    /// `(seq, state, failure)`:某个 Scene 的结果。
    pub scene_result: Option<SceneResultHandler>,
    /// 用户点了语音面板上的取消。只交给当前拥有面板的订阅者。
    pub cancel_requested: Option<Box<dyn Fn()>>,
    /// `(scene_seq, index)`:用户用鼠标点了选择卡的第 index 项。`scene_seq` 是画着选择卡的那个 Scene 的 seq。只交给当前拥有面板的订阅者。
    pub choice_picked: Option<ChoiceHandler>,
    /// `(scene_seq, index)`:识别还在进行时,用户用鼠标点了对比面板(通道视图)的第 index 路。`index` 与 `VoicePanel.lanes` 同序。只交给当前拥有面板的订阅者。
    pub lane_picked: Option<ChoiceHandler>,
    /// `(scene_seq, index)`:用户用鼠标点了候选卡分段条的第 index 段。只交给当前拥有面板的订阅者。
    pub segment_picked: Option<ChoiceHandler>,
    /// `(scene_seq, index_in_page, snapshot)`:用户用鼠标点了候选卡的一个候选。只交给当前拥有面板的订阅者。
    pub candidate_picked: Option<CandidateHandler>,
    /// 辅助进程变得不可用;参数是固定字符串,不含输入内容。每次连接结束(包括没连上)都会收到。
    pub link_lost: Option<LinkLostHandler>,
}

thread_local! {
    /// 本线程上订阅的回调。键是全局唯一的订阅号。
    static HANDLERS: RefCell<HashMap<u64, Rc<UiHandlers>>> = RefCell::new(HashMap::new());
}

/// 订阅号在整个进程里唯一(与哪个 `UiClient` 无关),线程局部表才不会串。
static NEXT_SUBSCRIPTION: AtomicU64 = AtomicU64::new(1);

fn with_handlers(subscription: u64, call: impl FnOnce(&UiHandlers)) {
    // 先取出 Rc 再放开借用:回调里可能再订阅、退订。
    let handlers = HANDLERS.try_with(|table| table.borrow().get(&subscription).cloned()).ok().flatten();
    if let Some(handlers) = handlers {
        call(&handlers);
    }
}

// ---------------------------------------------------------------------------
// 拉起辅助进程
// ---------------------------------------------------------------------------

#[cfg(unix)]
mod spawn {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::CommandExt;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};

    fn is_executable_file(path: &std::path::Path) -> bool {
        match std::fs::metadata(path) {
            Ok(meta) => meta.is_file() && meta.permissions().mode() & 0o111 != 0,
            Err(_) => false,
        }
    }

    /// 在 PATH 里找可执行文件。含 '/' 的按路径本身。找不到返回 `None`。
    pub fn resolve_executable(name: &str) -> Option<PathBuf> {
        if name.is_empty() {
            return None;
        }
        if name.contains('/') {
            let path = PathBuf::from(name);
            return is_executable_file(&path).then_some(path);
        }
        let path = std::env::var_os("PATH")?;
        std::env::split_paths(&path)
            .filter(|dir| !dir.as_os_str().is_empty())
            .map(|dir| dir.join(name))
            .find(|candidate| is_executable_file(candidate))
    }

    /// 让本进程继承来的文件描述符(0、1、2 之外)在 exec 时全部关掉,
    /// 免得常驻的辅助进程握着输入法的连接不放。
    ///
    /// 只用异步信号安全的调用(本进程是多线程的输入法)。优先 `close_range(3, ~0, CLOSE_RANGE_CLOEXEC)`:
    /// 与 C++ 版的 `close_range(3, ~0, 0)` 效果相同(exec 之后这些描述符都不在了),但 Rust 标准库用来把 exec 失败报回父进程的管道
    /// 也带 CLOEXEC,不会在 exec 之前被误关,所以 exec 失败仍能被父进程看到。内核没有 `close_range`(< 5.9)时逐个标 CLOEXEC。
    unsafe fn close_inherited_descriptors() {
        const CLOSE_RANGE_CLOEXEC: libc::c_uint = 4;
        let result = libc::syscall(libc::SYS_close_range, 3 as libc::c_uint, libc::c_uint::MAX, CLOSE_RANGE_CLOEXEC);
        if result == 0 {
            return;
        }
        let mut limit = libc::sysconf(libc::_SC_OPEN_MAX);
        if !(0..=65536).contains(&limit) {
            limit = 4096;
        }
        for fd in 3..limit as libc::c_int {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags >= 0 {
                libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
            }
        }
    }

    /// 拉起辅助进程并让它脱离本进程:fork 两次,中间进程立刻退出,辅助进程由 init 接管,不留僵尸。
    /// 与 C++ 版同样的做法:`pre_exec` 里 `setsid`,再 `fork` 一次让中间进程 `_exit(0)`,孙进程继续 exec。
    /// 标准输入输出接 /dev/null,继承来的其他描述符在 exec 时关掉。
    ///
    /// 返回是否成功拉起(可执行文件找得到、exec 没有失败)。不等辅助进程开始监听。
    pub fn spawn_helper(path: &str, socket_path: &str) -> bool {
        let Some(exe) = resolve_executable(path) else { return false };
        let mut command = Command::new(exe);
        command.arg("--listen").arg(socket_path).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        // SAFETY: pre_exec 里只调用 setsid、fork、_exit、syscall、fcntl、sysconf(都是异步信号安全的),不分配内存。
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                let grandchild = libc::fork();
                if grandchild < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if grandchild != 0 {
                    // 中间进程:没有留下的理由。孙进程已经脱离会话,由 init 接管。
                    libc::_exit(0);
                }
                close_inherited_descriptors();
                Ok(())
            });
        }
        match command.spawn() {
            Ok(mut intermediate) => {
                // 收掉中间进程,不留僵尸。孙进程不是我们的子进程,不会出现在这里。
                let _ = intermediate.wait();
                true
            }
            Err(_) => false,
        }
    }
}

#[cfg(windows)]
mod spawn {
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};

    /// `DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW`:不继承输入法宿主的控制台,宿主退出后辅助进程照常活着。
    const CREATION_FLAGS: u32 = 0x0000_0008 | 0x0000_0200 | 0x0800_0000;

    fn is_file(path: &Path) -> bool {
        std::fs::metadata(path).map(|meta| meta.is_file()).unwrap_or(false)
    }

    /// 找可执行文件。带路径分隔符的按路径本身;否则先找本进程所在目录,再找 PATH。找不到返回 `None`。
    pub fn resolve_executable(name: &str) -> Option<PathBuf> {
        if name.is_empty() {
            return None;
        }
        if name.contains('\\') || name.contains('/') {
            let path = PathBuf::from(name);
            return is_file(&path).then_some(path);
        }
        let beside = std::env::current_exe().ok().and_then(|exe| exe.parent().map(|dir| dir.join(name)));
        let on_path = std::env::var_os("PATH").into_iter().flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>()).map(|dir| dir.join(name));
        beside.into_iter().chain(on_path).filter(|candidate| candidate.parent().is_some_and(|dir| !dir.as_os_str().is_empty())).find(|candidate| is_file(candidate))
    }

    /// 拉起辅助进程并让它脱离本进程。标准输入输出接空。返回是否成功拉起;不等辅助进程开始监听。
    pub fn spawn_helper(path: &str, pipe_name: &str) -> bool {
        let Some(exe) = resolve_executable(path) else { return false };
        Command::new(exe)
            .arg("--listen")
            .arg(pipe_name)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATION_FLAGS)
            .spawn()
            .is_ok()
    }
}

// ---------------------------------------------------------------------------
// 连接:Unix socket(Linux、macOS)或命名管道(Windows)
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct LocalConnector {
    path: Arc<String>,
}

#[cfg(unix)]
type LocalStream = UnixStream;
#[cfg(windows)]
type LocalStream = tokio::net::windows::named_pipe::NamedPipeClient;

impl tower::Service<Uri> for LocalConnector {
    type Response = TokioIo<LocalStream>;
    type Error = io::Error;
    type Future = Pin<Box<dyn Future<Output = io::Result<Self::Response>> + Send>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, _: Uri) -> Self::Future {
        let path = self.path.clone();
        Box::pin(async move { open_local(path.as_str()).await.map(TokioIo::new) })
    }
}

#[cfg(unix)]
async fn open_local(path: &str) -> io::Result<LocalStream> {
    UnixStream::connect(path).await
}

/// `ERROR_PIPE_BUSY`:管道存在,但服务端此刻没有空闲的实例(正在接别的连接)。稍等再试,不是"没有辅助进程"。
#[cfg(windows)]
const ERROR_PIPE_BUSY: i32 = 231;

#[cfg(windows)]
async fn open_local(path: &str) -> io::Result<LocalStream> {
    use tokio::net::windows::named_pipe::ClientOptions;
    loop {
        match ClientOptions::new().open(path) {
            Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY) => tokio::time::sleep(Duration::from_millis(10)).await,
            other => return other,
        }
    }
}

async fn connect_channel(socket_path: &str) -> Option<Channel> {
    let connector = LocalConnector { path: Arc::new(socket_path.to_string()) };
    let endpoint = Endpoint::from_static("http://pinshuo-ui.local");
    tokio::time::timeout(PROBE_TIMEOUT, endpoint.connect_with_connector(connector)).await.ok()?.ok()
}

// ---------------------------------------------------------------------------
// UiClient
// ---------------------------------------------------------------------------

/// 一条已握手(或正在握手)的连接:发往辅助进程的队列。
/// 握手确认前消息只排队,确认后由写任务按顺序发出。
struct Link {
    queue: mpsc::UnboundedSender<FrontendMessage>,
    accepted: Notify,
}

impl Link {
    fn push(&self, message: FrontendMessage) {
        let _ = self.queue.send(message);
    }
}

struct Subscriber {
    poster: UiPoster,
}

#[derive(Default)]
struct State {
    stop: bool,
    want: bool,
    connecting: bool,
    usable: bool,
    can_replace: bool,
    can_follow: bool,
    locates_popup: bool,
    helper_toolbar: bool,
    helper_settings: bool,
    helper_tray: bool,
    helper_segment_pick: bool,
    have_overview: bool,
    overview: ServiceOverview,
    /// 报告"拼说是当前输入法"的订阅者。
    toolbar_active: HashSet<u64>,
    /// 当前连接上最后发出的整体状态。
    toolbar_sent: bool,
    /// 连上后要发 OpenSettings。
    settings_pending: bool,
    settings_page: String,
    retry_at: Option<Instant>,
    worker: Option<tokio::task::JoinHandle<()>>,
    subscribers: HashMap<u64, Subscriber>,
    /// 当前拥有面板的订阅者。
    owner: u64,
    /// 当前连接上已发的最大 seq(每条流从 1 开始)。
    seq: u64,
    /// seq -> 订阅者,用来把 SceneResult 交给发它的人。
    seq_owner: BTreeMap<u64, u64>,
    /// 当前已握手的连接。
    link: Option<Arc<Link>>,
}

struct Inner {
    config: UiConfig,
    state: Mutex<State>,
    wake: Notify,
}

pub struct UiClient {
    inner: Arc<Inner>,
}

impl Drop for UiClient {
    fn drop(&mut self) {
        let worker = {
            let mut state = lock(&self.inner.state);
            state.stop = true;
            state.link = None;
            state.worker.take()
        };
        // 后台任务可能卡在读流上:中止它,流随之取消(辅助进程那一侧看到流结束)。不阻塞调用线程。
        if let Some(worker) = worker {
            worker.abort();
        }
    }
}

impl UiClient {
    pub fn new(config: UiConfig) -> UiClient {
        UiClient { inner: Arc::new(Inner { config, state: Mutex::new(State::default()), wake: Notify::new() }) }
    }

    /// 进程内共用的实例,按环境变量配置。界面被关掉时返回 `None`。`frontend_id` 以第一次调用的为准。
    pub fn shared(frontend_id: &str) -> Option<Arc<UiClient>> {
        static INSTANCE: OnceLock<Option<Arc<UiClient>>> = OnceLock::new();
        INSTANCE.get_or_init(|| ui_config_from_environment(frontend_id).map(|config| Arc::new(UiClient::new(config)))).clone()
    }

    /// 在后台开始连接(必要时拉起辅助进程)。重复调用无害;失败后短时间内不重试。第一次激活时调用,不阻塞。
    pub fn warm_up(&self) {
        let mut state = lock(&self.inner.state);
        self.inner.warm_up_locked(&mut state);
    }

    /// 已连上、版本一致、能力够用。
    pub fn usable(&self) -> bool {
        lock(&self.inner.state).usable
    }

    /// 辅助进程能覆盖显示,前端因此可以收起系统自带的界面。
    pub fn can_replace_system_ui(&self) -> bool {
        let state = lock(&self.inner.state);
        state.usable && state.can_replace
    }

    /// 辅助进程能显示悬浮工具栏(`HelperFeatures.toolbar`)。老的辅助进程不报告,前端就不发 `Toolbar`。
    pub fn supports_toolbar(&self) -> bool {
        let state = lock(&self.inner.state);
        state.usable && state.helper_toolbar
    }

    /// 辅助进程能显示设置面板(`HelperFeatures.settings_panel`)。
    pub fn supports_settings_panel(&self) -> bool {
        let state = lock(&self.inner.state);
        state.usable && state.helper_settings
    }

    /// 辅助进程能在系统托盘里显示服务状态(`HelperFeatures.tray`)。
    pub fn supports_tray(&self) -> bool {
        let state = lock(&self.inner.state);
        state.usable && state.helper_tray
    }

    /// 辅助进程能让带分段条的候选卡被鼠标点选(`HelperFeatures.segment_pick`)。老的辅助进程不报告:
    /// 流式分段输入照常用键盘,卡片上的分段条只是看不到点选。
    pub fn supports_segment_pick(&self) -> bool {
        let state = lock(&self.inner.state);
        state.usable && state.helper_segment_pick
    }

    /// 辅助进程还能按光标矩形摆放(`HelperFeatures.caret_follow`)。候选卡片要求它:卡片取代的系统候选窗是跟着光标的,
    /// 换成不跟随的窗口是退步。语音面板不要求(它本来就在固定位置)。
    pub fn can_follow_caret(&self) -> bool {
        let state = lock(&self.inner.state);
        state.usable && state.can_replace && state.can_follow
    }

    /// 辅助进程能自己找到系统候选窗的位置并把卡片摆在那里(Wayland + KWin)。
    /// 为真时前端在 Wayland 下也发候选卡片,但系统界面照常画。
    pub fn locates_system_popup(&self) -> bool {
        let state = lock(&self.inner.state);
        state.usable && state.can_replace && state.locates_popup
    }

    /// 前端所在的平台(来自环境)。光标矩形是不是全局坐标取决于它:X11 是,Wayland 不是。
    pub fn platform(&self) -> Platform {
        self.inner.config.platform
    }

    /// 订阅。返回的号用于 `show`、`hide`、`unsubscribe`。
    ///
    /// 必须在 `poster` 执行闭包的那个线程(框架主线程)上调用:`handlers` 存在本线程的线程局部表里,
    /// 事件到达时 poster 在本线程上执行闭包,再从表里取回调。
    pub fn subscribe(&self, handlers: UiHandlers, poster: UiPoster) -> u64 {
        let id = NEXT_SUBSCRIPTION.fetch_add(1, Ordering::Relaxed);
        HANDLERS.with(|table| table.borrow_mut().insert(id, Rc::new(handlers)));
        lock(&self.inner.state).subscribers.insert(id, Subscriber { poster });
        id
    }

    /// 退订。同时撤销它的工具栏状态,并丢掉它的面板所有权。与 `subscribe` 在同一个线程上调用。
    pub fn unsubscribe(&self, subscription: u64) {
        let _ = HANDLERS.try_with(|table| table.borrow_mut().remove(&subscription));
        let mut state = lock(&self.inner.state);
        state.subscribers.remove(&subscription);
        if state.owner == subscription {
            state.owner = 0;
        }
        if state.toolbar_active.remove(&subscription) {
            self.inner.push_toolbar_locked(&mut state, false);
        }
        state.seq_owner.retain(|_, owner| *owner != subscription);
    }

    /// 悬浮工具栏:当前输入法是拼说(输入上下文里它被激活)。每个订阅者各记各的状态,任一订阅者为活动则整体活动;
    /// 订阅者取消订阅时它的状态撤销。整体状态变化时发一条 `Toolbar`(不带 seq,不回话,不受 200 毫秒规则约束:没有工具栏输入照常),
    /// 辅助进程重新连上时补发当前状态。是否真的显示取决于辅助进程里的用户设置。辅助进程不支持(没报告 toolbar)就不发。
    pub fn set_toolbar_active(&self, subscription: u64, active: bool) {
        let mut state = lock(&self.inner.state);
        if !state.subscribers.contains_key(&subscription) {
            return;
        }
        if active {
            state.toolbar_active.insert(subscription);
        } else {
            state.toolbar_active.remove(&subscription);
        }
        self.inner.push_toolbar_locked(&mut state, false);
    }

    /// 请求打开设置面板(`page` 是页面 id,空表示上次的或第一页)。已连上就直接发;没连上就先拉起(`warm_up`),连上后发,
    /// 这次连接失败或辅助进程不支持就丢弃(不会在很久以后突然弹出)。
    pub fn open_settings(&self, page: &str) {
        let mut state = lock(&self.inner.state);
        if state.usable {
            if let Some(link) = state.link.clone() {
                if state.helper_settings {
                    link.push(FrontendMessage {
                        message: Some(FrontendBody::OpenSettings(OpenSettings { page: page.to_string() })),
                    });
                }
                return;
            }
        }
        state.settings_pending = true;
        state.settings_page = page.to_string();
        self.inner.warm_up_locked(&mut state);
    }

    /// 托盘的服务状态(Gateway 是否在线、各能力和各后端)。只记最近一次;已连上且辅助进程支持托盘就立即发,
    /// 之后每次连上辅助进程都补发。不回话、不受 200 毫秒规则约束。辅助进程不支持(没报告 tray)就不发。
    /// 从收到第一条状态起主动连接辅助进程,断开后会重试,即使状态没有变化。
    pub fn set_service_overview(&self, overview: &ServiceOverview) {
        let mut state = lock(&self.inner.state);
        state.overview = overview.clone();
        state.have_overview = true;
        self.inner.push_overview_locked(&state);
        self.inner.warm_up_locked(&mut state);
    }

    /// 发一个带面板的 Scene(seq 由这里分配)。返回 seq;返回 0 表示不可用,调用者此刻就要画系统自带的界面。
    /// `placement` 不为空时,先于 Scene 发出(同一把锁内,中间不会插进别人的消息),面板出现时位置已经对了。
    pub fn show(&self, subscription: u64, mut scene: Scene, placement: Option<&Placement>) -> u64 {
        let mut state = lock(&self.inner.state);
        let Some(link) = state.link.clone() else { return 0 };
        if !state.usable || !state.subscribers.contains_key(&subscription) {
            return 0;
        }
        if let Some(placement) = placement {
            link.push(FrontendMessage { message: Some(FrontendBody::Placement(placement.clone())) });
        }
        state.seq += 1;
        let seq = state.seq;
        scene.seq = seq;
        state.owner = subscription;
        state.seq_owner.insert(seq, subscription);
        while state.seq_owner.len() > SEQ_OWNER_KEEP {
            state.seq_owner.pop_first();
        }
        link.push(FrontendMessage { message: Some(FrontendBody::Scene(scene)) });
        seq
    }

    /// 光标动了:只更新位置。只有当前拥有面板的订阅者才有效。
    pub fn place(&self, subscription: u64, placement: &Placement) {
        let state = lock(&self.inner.state);
        let Some(link) = state.link.as_ref() else { return };
        if !state.usable || state.owner != subscription {
            return;
        }
        link.push(FrontendMessage { message: Some(FrontendBody::Placement(placement.clone())) });
    }

    /// 收起面板。只有当前拥有面板的订阅者才有效,别人的收起请求被忽略(免得误收另一个输入上下文的面板)。
    pub fn hide(&self, subscription: u64, exit: ExitStyle) {
        let mut state = lock(&self.inner.state);
        let Some(link) = state.link.clone() else { return };
        if !state.usable || state.owner != subscription {
            return;
        }
        state.seq += 1;
        let seq = state.seq;
        state.owner = 0;
        state.seq_owner.insert(seq, subscription);
        let scene = Scene { seq, exit: exit as i32, ..Default::default() };
        link.push(FrontendMessage { message: Some(FrontendBody::Scene(scene)) });
    }
}

impl Inner {
    /// 要持有 `state`。已在连接或已可用就什么也不做;第一次调用时起后台任务。
    fn warm_up_locked(self: &Arc<Self>, state: &mut State) {
        if state.stop || state.usable || state.connecting {
            return;
        }
        state.want = true;
        if state.worker.is_none() {
            let inner = self.clone();
            state.worker = Some(runtime().spawn(async move { inner.run().await }));
        }
        self.wake.notify_one();
    }

    /// 把最近一次的托盘状态发给辅助进程(要持有 `state`)。没有状态或辅助进程不支持就什么也不做。
    fn push_overview_locked(&self, state: &State) {
        let Some(link) = state.link.as_ref() else { return };
        if !state.usable || !state.helper_tray || !state.have_overview {
            return;
        }
        link.push(FrontendMessage { message: Some(FrontendBody::Overview(state.overview.clone())) });
    }

    /// 整体工具栏状态变了或刚连上:把当前状态发给辅助进程(要持有 `state`)。`force` 为真时即使与上次发的相同也发(新连接)。
    fn push_toolbar_locked(&self, state: &mut State, force: bool) {
        let Some(link) = state.link.clone() else { return };
        if !state.usable || !state.helper_toolbar {
            return;
        }
        let active = !state.toolbar_active.is_empty();
        if !force && active == state.toolbar_sent {
            return;
        }
        // 新连接上什么都没有活动时不必发:辅助进程的工具栏默认就是收起的。
        if force && !active {
            state.toolbar_sent = false;
            return;
        }
        state.toolbar_sent = active;
        link.push(FrontendMessage { message: Some(FrontendBody::Toolbar(Toolbar { active, ..Default::default() })) });
    }

    /// 后台任务:等触发,连一次,读到流结束,通知订阅者,过重试间隔再来。
    async fn run(self: Arc<Self>) {
        loop {
            // 等"有人要连"或"有托盘状态要送"。notify_one 会存一个许可,检查和等待之间不会丢唤醒。
            loop {
                {
                    let state = lock(&self.state);
                    if state.stop {
                        return;
                    }
                    if state.want || state.have_overview {
                        break;
                    }
                }
                self.wake.notified().await;
            }
            // 托盘在没有输入事件、Gateway 状态不变时也要恢复连接:有托盘状态就一直等到重试时间到。
            let (have_overview, retry_at) = {
                let state = lock(&self.state);
                (state.have_overview, state.retry_at)
            };
            if have_overview {
                if let Some(retry_at) = retry_at {
                    tokio::time::sleep_until(retry_at).await;
                }
            }
            {
                let mut state = lock(&self.state);
                if state.stop {
                    return;
                }
                state.want = false;
                if state.retry_at.is_some_and(|at| Instant::now() < at) {
                    continue;
                }
                state.connecting = true;
            }
            let reason = self.run_connection().await;
            {
                let mut state = lock(&self.state);
                state.connecting = false;
                state.usable = false;
                state.can_replace = false;
                state.can_follow = false;
                state.locates_popup = false;
                state.helper_toolbar = false;
                state.helper_settings = false;
                state.helper_tray = false;
                state.helper_segment_pick = false;
                state.toolbar_sent = false;
                state.settings_pending = false; // 这次连接没把它送出去(失败、断了):丢掉,免得很久以后突然弹出
                state.link = None;
                state.owner = 0;
                state.retry_at = Some(Instant::now() + RETRY_DELAY);
                if state.stop {
                    return;
                }
            }
            self.post_link_lost(&reason);
        }
    }

    fn post_link_lost(&self, reason: &str) {
        let targets: Vec<(u64, UiPoster)> =
            lock(&self.state).subscribers.iter().map(|(id, sub)| (*id, sub.poster.clone())).collect();
        for (id, poster) in targets {
            let reason = reason.to_string();
            poster(Box::new(move || with_handlers(id, |h| {
                if let Some(link_lost) = &h.link_lost {
                    link_lost(&reason);
                }
            })));
        }
    }

    /// 连一次并一直读到流结束。返回结束的原因(固定字符串)。
    async fn run_connection(self: &Arc<Self>) -> String {
        let Some(channel) = self.connect().await else { return "helper not reachable".to_string() };

        let (queue_tx, queue_rx) = mpsc::unbounded_channel::<FrontendMessage>();
        let link = Arc::new(Link { queue: queue_tx, accepted: Notify::new() });

        // 请求流:Hello 先放进去,服务端(例如先读后写的实现)不必等我们。之后的消息等握手确认才从队列里转进来。
        let (out_tx, out_rx) = mpsc::channel::<FrontendMessage>(32);
        let hello = FrontendMessage {
            message: Some(FrontendBody::Hello(FrontendHello {
                protocol_version: UI_PROTOCOL_VERSION,
                frontend_id: self.config.frontend_id.clone(),
                platform: self.config.platform as i32,
            })),
        };
        if out_tx.try_send(hello).is_err() {
            return "helper closed the stream".to_string();
        }
        let deadline = Instant::now() + HELLO_TIMEOUT;
        let mut client = UiServiceClient::new(channel);
        let response = match tokio::time::timeout_at(deadline, client.session(ReceiverStream::new(out_rx))).await {
            Ok(Ok(response)) => response,
            _ => return "helper closed the stream".to_string(),
        };
        let mut inbound = response.into_inner();

        // 写任务:等 HelperHello 被接受(超时就结束,连接随之取消),然后按队列顺序发。
        let pump = pump_outgoing(link.clone(), queue_rx, out_tx, deadline);
        tokio::pin!(pump);

        let mut reason = "helper closed the stream".to_string();
        let mut got_hello = false;
        loop {
            let message = tokio::select! {
                message = inbound.message() => message,
                _ = &mut pump => break,
            };
            let Ok(Some(message)) = message else { break };
            match message.message {
                Some(HelperBody::Hello(hello)) => {
                    if got_hello {
                        continue;
                    }
                    got_hello = true;
                    if hello.protocol_version != UI_PROTOCOL_VERSION {
                        reason = "protocol version mismatch".to_string();
                        break;
                    }
                    let features = hello.features.unwrap_or_default();
                    if !features.overlay && !self.config.preview {
                        reason = "helper cannot overlay".to_string();
                        break;
                    }
                    {
                        let mut state = lock(&self.state);
                        if state.stop {
                            break;
                        }
                        state.seq = 0; // 辅助进程按流记 seq,每条新流从 1 开始
                        state.seq_owner.clear();
                        state.owner = 0;
                        state.link = Some(link.clone());
                        state.usable = true;
                        state.can_replace = features.overlay;
                        state.can_follow = features.caret_follow;
                        state.locates_popup = features.locates_system_popup;
                        state.helper_toolbar = features.toolbar;
                        state.helper_settings = features.settings_panel;
                        state.helper_tray = features.tray;
                        state.helper_segment_pick = features.segment_pick;
                        // 重连后补发当前的工具栏状态;等着的"打开设置"此刻发出(消息进队列,握手确认后由写任务发)。
                        self.push_toolbar_locked(&mut state, true);
                        self.push_overview_locked(&state); // 托盘:重连后补发最近一次状态
                        if state.settings_pending {
                            state.settings_pending = false;
                            if state.helper_settings {
                                let page = state.settings_page.clone();
                                link.push(FrontendMessage { message: Some(FrontendBody::OpenSettings(OpenSettings { page })) });
                            }
                        }
                    }
                    link.accepted.notify_one();
                }
                Some(HelperBody::SceneResult(result)) => {
                    let target = {
                        let state = lock(&self.state);
                        state
                            .seq_owner
                            .get(&result.seq)
                            .and_then(|owner| state.subscribers.get(owner).map(|sub| (*owner, sub.poster.clone())))
                    };
                    if let Some((subscription, poster)) = target {
                        let (seq, state, failure) = (
                            result.seq,
                            DisplayState::try_from(result.state).unwrap_or(DisplayState::Unspecified),
                            DisplayFailure::try_from(result.failure).unwrap_or(DisplayFailure::Unspecified),
                        );
                        poster(Box::new(move || {
                            with_handlers(subscription, |h| {
                                if let Some(scene_result) = &h.scene_result {
                                    scene_result(seq, state, failure);
                                }
                            })
                        }));
                    }
                }
                Some(HelperBody::CancelRequested(_)) => {
                    if let Some((subscription, poster)) = self.owner_target() {
                        poster(Box::new(move || {
                            with_handlers(subscription, |h| {
                                if let Some(cancel_requested) = &h.cancel_requested {
                                    cancel_requested();
                                }
                            })
                        }));
                    }
                }
                Some(HelperBody::ChoicePicked(picked)) => {
                    if let Some((subscription, poster)) = self.owner_target() {
                        let (scene_seq, index) = (picked.scene_seq, picked.index);
                        poster(Box::new(move || {
                            with_handlers(subscription, |h| {
                                if let Some(choice_picked) = &h.choice_picked {
                                    choice_picked(scene_seq, index);
                                }
                            })
                        }));
                    }
                }
                Some(HelperBody::LanePicked(picked)) => {
                    if let Some((subscription, poster)) = self.owner_target() {
                        let (scene_seq, index) = (picked.scene_seq, picked.index);
                        poster(Box::new(move || {
                            with_handlers(subscription, |h| {
                                if let Some(lane_picked) = &h.lane_picked {
                                    lane_picked(scene_seq, index);
                                }
                            })
                        }));
                    }
                }
                Some(HelperBody::SegmentPicked(picked)) => {
                    if let Some((subscription, poster)) = self.owner_target() {
                        let (scene_seq, index) = (picked.scene_seq, picked.index);
                        poster(Box::new(move || {
                            with_handlers(subscription, |h| {
                                if let Some(segment_picked) = &h.segment_picked {
                                    segment_picked(scene_seq, index);
                                }
                            })
                        }));
                    }
                }
                Some(HelperBody::CandidatePicked(picked)) => {
                    if let Some((subscription, poster)) = self.owner_target() {
                        let (scene_seq, index, snapshot) = (picked.scene_seq, picked.index_in_page, picked.snapshot);
                        poster(Box::new(move || {
                            with_handlers(subscription, |h| {
                                if let Some(candidate_picked) = &h.candidate_picked {
                                    candidate_picked(scene_seq, index, snapshot);
                                }
                            })
                        }));
                    }
                }
                // PageRequested:翻页还没有前端回调,收到就忽略。
                _ => {}
            }
        }

        {
            let mut state = lock(&self.state);
            state.usable = false;
            state.can_replace = false;
            state.can_follow = false;
            state.locates_popup = false;
            state.helper_toolbar = false;
            state.helper_settings = false;
            state.helper_tray = false;
            state.helper_segment_pick = false;
            state.toolbar_sent = false;
        }
        // inbound、out_tx 随函数返回而销毁:请求流结束、响应流被取消,辅助进程那一侧看到流结束。
        reason
    }

    fn owner_target(&self) -> Option<(u64, UiPoster)> {
        let state = lock(&self.state);
        state.subscribers.get(&state.owner).map(|sub| (state.owner, sub.poster.clone()))
    }

    /// 连上辅助进程的 socket。连不上且配置了辅助进程就拉起它,等它开始监听。
    async fn connect(&self) -> Option<Channel> {
        if let Some(channel) = connect_channel(&self.config.socket_path).await {
            return Some(channel);
        }
        if self.config.helper_path.is_empty() {
            return None;
        }
        let (path, socket) = (self.config.helper_path.clone(), self.config.socket_path.clone());
        let spawned = tokio::task::spawn_blocking(move || spawn::spawn_helper(&path, &socket)).await.unwrap_or(false);
        if !spawned {
            return None;
        }
        let until = Instant::now() + LAUNCH_WAIT;
        while Instant::now() < until {
            if let Some(channel) = connect_channel(&self.config.socket_path).await {
                return Some(channel);
            }
            tokio::time::sleep(LAUNCH_POLL).await;
        }
        None
    }
}

/// 写任务:等握手确认(`HELLO_TIMEOUT` 内),然后把队列里的消息按顺序转进请求流。
/// 返回就意味着这条连接该结束了(没等到握手、请求流已关)。
async fn pump_outgoing(
    link: Arc<Link>,
    mut queue: mpsc::UnboundedReceiver<FrontendMessage>,
    out: mpsc::Sender<FrontendMessage>,
    hello_deadline: Instant,
) {
    if tokio::time::timeout_at(hello_deadline, link.accepted.notified()).await.is_err() {
        return;
    }
    while let Some(message) = queue.recv().await {
        if out.send(message).await.is_err() {
            return;
        }
    }
}

// 让 `UiClient` 可以放进 `Arc` 在线程间传:内部只有互斥量保护的状态和 `Arc`。
const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<UiClient>();
};

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |name| map.get(name).cloned()
    }

    #[cfg(unix)]
    #[test]
    fn config_defaults_to_runtime_dir_socket_and_helper_name() {
        let get = vars(&[("XDG_RUNTIME_DIR", "/run/user/1000"), ("DISPLAY", ":0")]);
        let config = ui_config_from_vars("fcitx5", &get).unwrap();
        assert_eq!(config.socket_path, "/run/user/1000/pinshuo-ui.sock");
        assert_eq!(config.helper_path, "pinshuo-ui");
        assert_eq!(config.frontend_id, "fcitx5");
        assert_eq!(config.platform, Platform::LinuxX11);
        assert!(!config.preview);
    }

    #[cfg(unix)]
    #[test]
    fn config_is_none_when_off_or_nowhere_to_put_the_socket() {
        for off in ["off", "0", "false"] {
            let get = vars(&[("PINSHUO_UI", off), ("XDG_RUNTIME_DIR", "/run/user/1000")]);
            assert!(ui_config_from_vars("x", &get).is_none(), "PINSHUO_UI={off}");
        }
        assert!(ui_config_from_vars("x", &vars(&[])).is_none());
        assert!(ui_config_from_vars("x", &vars(&[("XDG_RUNTIME_DIR", "")])).is_none());
        // 其他取值不是"关"。
        assert!(ui_config_from_vars("x", &vars(&[("PINSHUO_UI", "on"), ("XDG_RUNTIME_DIR", "/r")])).is_some());
    }

    #[cfg(unix)]
    #[test]
    fn config_reads_overrides_platform_and_preview() {
        let get = vars(&[
            ("PINSHUO_UI_SOCKET", "/tmp/s.sock"),
            ("PINSHUO_UI_BIN", ""),
            ("PINSHUO_UI_PREVIEW", "1"),
            ("XDG_SESSION_TYPE", "wayland"),
            ("DISPLAY", ":0"),
        ]);
        let config = ui_config_from_vars("ibus", &get).unwrap();
        assert_eq!(config.socket_path, "/tmp/s.sock");
        assert_eq!(config.helper_path, "", "设为空表示不拉起");
        assert!(config.preview);
        assert_eq!(config.platform, Platform::LinuxWayland, "wayland 优先于 DISPLAY(XWayland 也会有 DISPLAY)");
        let preview_other = vars(&[("PINSHUO_UI_SOCKET", "/s"), ("PINSHUO_UI_PREVIEW", "yes")]);
        assert!(!ui_config_from_vars("x", &preview_other).unwrap().preview, "只有 1 开启预览");
    }

    #[cfg(unix)]
    #[test]
    fn resolve_executable_handles_paths_and_path_search() {
        assert!(spawn::resolve_executable("").is_none());
        assert!(spawn::resolve_executable("/nonexistent/helper").is_none());
        assert!(spawn::resolve_executable("/bin/sh").is_some());
        assert!(spawn::resolve_executable("sh").is_some(), "在 PATH 里找");
        assert!(spawn::resolve_executable("definitely-not-a-real-binary-xyz").is_none());
        // 目录不是可执行文件。
        assert!(spawn::resolve_executable("/usr/bin").is_none());
    }

    // Windows 的配置是纯函数,在 Linux 上也能测。
    #[test]
    fn windows_config_uses_a_per_user_pipe_and_the_windows_platform() {
        let config = windows_ui_config("tsf", &vars(&[("USERNAME", "Ada Lovelace")])).unwrap();
        assert_eq!(config.socket_path, r"\\.\pipe\pinshuo-ui-Ada_Lovelace");
        assert_eq!(config.helper_path, "pinshuo-ui.exe");
        assert_eq!(config.platform, Platform::Windows);
        assert_eq!(config.frontend_id, "tsf");
        assert!(!config.preview);
    }

    #[test]
    fn windows_config_overrides_off_and_missing_user() {
        let get = vars(&[("PINSHUO_UI_SOCKET", r"\\.\pipe\test"), ("PINSHUO_UI_BIN", ""), ("PINSHUO_UI_PREVIEW", "1")]);
        let config = windows_ui_config("tsf", &get).unwrap();
        assert_eq!((config.socket_path.as_str(), config.helper_path.as_str(), config.preview), (r"\\.\pipe\test", "", true));
        assert!(windows_ui_config("tsf", &vars(&[("PINSHUO_UI", "off"), ("USERNAME", "a")])).is_none());
        assert!(windows_ui_config("tsf", &vars(&[])).is_none(), "没有用户名就没有不撞名的默认管道");
        assert_eq!(windows_default_pipe_name(""), r"\\.\pipe\pinshuo-ui-user");
        assert_eq!(windows_default_pipe_name(r"a\b"), r"\\.\pipe\pinshuo-ui-a_b", "反斜杠不能进管道名");
    }
}
