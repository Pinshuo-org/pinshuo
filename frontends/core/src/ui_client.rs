//! Client for the UI helper process (pinshuo-ui), framework-independent (decisions 0004, 0005, 0006; contract `protocol/ui/ui.proto`). Corresponds to the C++ `ui-client.*`.
//!
//! It handles: finding or launching the helper process, opening a `UiService.Session` stream over the local Unix socket (a named pipe on Windows), the handshake (Hello and version), sending Scenes to it,
//! and passing SceneResult and cancel requests back to subscribers. It does not decide what to draw, nor whether to hide the system's own UI: that is up to the subscribers (`CardView`, `VoiceView`).
//!
//! Safety rules (contract):
//! - Only when the Hello has overlay true does [`UiClient::can_replace_system_ui`] return true. When the helper cannot overlay, the frontend must not hide the system's own UI because of it.
//!   By default such a helper is not used at all (a window without an overlay may steal input focus); `PINSHUO_UI_PREVIEW=1` allows sending Scenes to it to show the effect, but the system UI stays as it is.
//! - Cannot connect, handshake fails, version differs, or the stream breaks: `usable()` becomes false, subscribers receive `link_lost`, and must switch to the system UI at once.
//! - Each Scene's 200 ms deadline for SceneResult is watched by the subscriber with its own timer ([`SCENE_RESULT_TIMEOUT`]); it is not judged here.
//!
//! # Threading
//! `UiClient` is `Send + Sync`, and all public methods can be called from any thread (usually the framework's main thread). The network runs on the process-shared tokio runtime;
//! subscribers' callbacks return to the subscriber's own thread (the framework's main thread) through the [`MainPoster`] given at subscription.
//!
//! The callbacks themselves do not require `Send` (they usually capture `Rc`): [`UiHandlers`] lives in a thread-local table on the **thread where subscription happened**,
//! and the background task only hands "subscription id + arguments" to the poster; when the poster runs on that same thread, it looks the callback up in the table.
//! So `subscribe` / `unsubscribe` must be called on the thread where the poster runs closures (the framework's main thread).
//!
//! # Privacy
//! Drafts, final text, preedit and candidates in a Scene are not written to logs. This module writes no logs at all; it hands only the reason (a fixed string) to subscribers.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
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
    ServiceOverview, InputMode, Toolbar,
};
use pinshuo_proto::UI_PROTOCOL_VERSION;
#[cfg(unix)]
use tokio::net::UnixStream;
use tokio::sync::{mpsc, Notify};
use tokio::time::Instant;
use tokio_stream::wrappers::ReceiverStream;
use tonic::transport::{Channel, Endpoint, Uri};

use crate::host::MainPoster;

/// Each Scene must get a SceneResult within this time (contract), otherwise the frontend switches to the system UI.
pub const SCENE_RESULT_TIMEOUT: Duration = Duration::from_millis(200);

/// When the helper is already running, the connection should succeed quickly.
const PROBE_TIMEOUT: Duration = Duration::from_millis(150);
/// After launching the helper, time to wait for it to start listening (Qt and QML take a while to load).
const LAUNCH_WAIT: Duration = Duration::from_millis(4000);
/// Interval between connection retries (after launching).
const LAUNCH_POLL: Duration = Duration::from_millis(50);
/// Upper limit to wait for HelperHello after the stream opens.
const HELLO_TIMEOUT: Duration = Duration::from_millis(1000);
/// After a failure or disconnect, do not retry for this long.
const RETRY_DELAY: Duration = Duration::from_secs(3);
/// How many recent seq ownership records to remember.
const SEQ_OWNER_KEEP: usize = 64;

/// The function used on the subscriber's thread to hand callbacks back. This is [`MainPoster`].
pub type UiPoster = MainPoster;

// The background task runs on `connection::runtime()`: all gRPC streams in the process share this one runtime.
use crate::connection::runtime;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct UiConfig {
    /// Address the helper listens on: a Unix socket path; on Windows, a named pipe name (`\\.\pipe\...`).
    pub socket_path: String,
    /// The helper's executable (a path containing a separator is used as is; otherwise it is looked up in PATH, and on Windows the directory of this process is checked first). Empty means do not launch, only connect to an existing one.
    pub helper_path: String,
    /// `FrontendHello.frontend_id`, e.g. "fcitx5", "ibus".
    pub frontend_id: String,
    pub platform: Platform,
    /// Still send Scenes when the helper cannot overlay (for development); the system UI is still shown.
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

/// Reads the configuration from environment variables. Returns `None` if the UI helper is disabled (`PINSHUO_UI=off`) or there is nowhere to put the socket.
///
/// - `PINSHUO_UI`: off, 0, false disable it
/// - `PINSHUO_UI_SOCKET`: socket path, default `$XDG_RUNTIME_DIR/pinshuo-ui.sock`
/// - `PINSHUO_UI_BIN`: the helper executable, default `pinshuo-ui`; set to empty to not launch it
/// - `PINSHUO_UI_PREVIEW`: 1 enables preview
pub fn ui_config_from_environment(frontend_id: &str) -> Option<UiConfig> {
    ui_config_from_vars(frontend_id, &|name| std::env::var(name).ok())
}

/// Pure-function form of [`ui_config_from_environment`]: variables are taken from `get`, for tests.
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
        // Without a safe place for the socket, there is no such layer. macOS has no XDG_RUNTIME_DIR; its TMPDIR is private to the user.
        None => {
            let dir = get("XDG_RUNTIME_DIR").filter(|s| !s.is_empty()).or_else(|| get("TMPDIR").filter(|s| cfg!(target_os = "macos") && !s.is_empty()))?;
            format!("{}/pinshuo-ui.sock", dir.trim_end_matches('/'))
        }
    };
    let helper_path = get("PINSHUO_UI_BIN").or_else(bundled_helper).unwrap_or_else(|| match get("HOME") {
        // An input method process gets no useful PATH on macOS; the developer install puts the helper here.
        Some(home) if cfg!(target_os = "macos") => format!("{home}/Library/Application Support/pinshuo/bin/pinshuo-ui"),
        _ => "pinshuo-ui".to_string(),
    });
    let platform = if get("XDG_SESSION_TYPE").as_deref() == Some("wayland") || get("WAYLAND_DISPLAY").is_some() {
        Platform::LinuxWayland
    } else if get("DISPLAY").is_some() {
        Platform::LinuxX11
    } else if cfg!(target_os = "macos") {
        Platform::Macos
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

/// The helper shipped inside Pinshuo.app by the macOS package (`frontends/macos/scripts/bundle.sh --ui`).
fn bundled_helper() -> Option<String> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let helper = helper_beside(&std::env::current_exe().ok()?);
    helper.is_file().then(|| helper.to_string_lossy().into_owned())
}

/// Where that helper sits relative to `Pinshuo.app/Contents/MacOS/<executable>`.
fn helper_beside(exe: &std::path::Path) -> std::path::PathBuf {
    let contents = exe.parent().and_then(std::path::Path::parent).unwrap_or(std::path::Path::new(""));
    contents.join("Helpers/pinshuo-ui.app/Contents/MacOS/pinshuo-ui")
}

/// The default named pipe name on Windows: `\\.\pipe\pinshuo-ui-<username>`. Pipe names are shared across the whole machine,
/// so they must not collide when several users are logged in at once (fast user switching, remote desktop); characters in the username that cannot go in a pipe name are replaced with underscores.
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
        // Without a username there is no default pipe name that cannot collide: like on Unix where there is no place for the socket, there is no such layer.
        None => windows_default_pipe_name(&get("USERNAME").filter(|s| !s.is_empty())?),
    };
    Some(UiConfig {
        socket_path,
        // By default look for pinshuo-ui.exe in the directory of this process (the installer puts it next to the proxy), then in PATH.
        helper_path: get("PINSHUO_UI_BIN").unwrap_or_else(|| "pinshuo-ui.exe".to_string()),
        frontend_id: frontend_id.to_string(),
        platform: Platform::Windows,
        preview: get("PINSHUO_UI_PREVIEW").as_deref() == Some("1"),
    })
}

/// What the user chose for the switches after the commit button of the choice card (decision 0090); `None` leaves the default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OptionPicks {
    pub suffix: Option<bool>,
    pub translate: Option<bool>,
}

/// A sentence put together on the choice card, with where its forks stand (decisions 0088 and 0091). Empty for "the item as it is".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Composed {
    pub text: String,
    pub forks: Vec<pinshuo_proto::ui::ForkMark>,
}

// ---------------------------------------------------------------------------
// Subscriber callbacks
// ---------------------------------------------------------------------------

type SceneResultHandler = Box<dyn Fn(u64, DisplayState, DisplayFailure)>;
type ChoiceHandler = Box<dyn Fn(u64, u32)>;
type ChoiceTextHandler = Box<dyn Fn(u64, u32, Composed, OptionPicks)>;
type ComposedHandler = Box<dyn Fn(u64, Composed, OptionPicks)>;
pub type ForksHandler = Box<dyn Fn(u64, bool)>;
type CandidateHandler = Box<dyn Fn(u64, u32, u64)>;
type LinkLostHandler = Box<dyn Fn(&str)>;

/// Subscriber callbacks. All run on the subscriber's thread (via the poster) and do not require `Send`.
#[derive(Default)]
pub struct UiHandlers {
    /// `(seq, state, failure)`: the result of a Scene.
    pub scene_result: Option<SceneResultHandler>,
    /// The user clicked cancel on the voice panel. Only given to the subscriber that currently owns the panel.
    pub cancel_requested: Option<Box<dyn Fn()>>,
    /// `(scene_seq, index)`: the user mouse-clicked item `index` of the choice card. `scene_seq` is the seq of the Scene that drew the choice card. Only given to the subscriber that currently owns the panel.
    pub choice_picked: Option<ChoiceTextHandler>,
    /// `(scene_seq, text)`: the user is putting a sentence together on the choice card, not yet confirmed.
    pub choice_composed: Option<ComposedHandler>,
    /// `(scene_seq, shown)`: the choice card started or stopped showing forks (decision 0088), so arrow keys mean forks or items.
    pub choice_forks: Option<ForksHandler>,
    /// `(scene_seq, index)`: while recognition is still in progress, the user mouse-clicked lane `index` of the comparison panel (lane view). `index` has the same order as `VoicePanel.lanes`. Only given to the subscriber that currently owns the panel.
    pub lane_picked: Option<ChoiceHandler>,
    /// `(scene_seq, index_in_page, snapshot)`: the user mouse-clicked a candidate on the candidate card. Only given to the subscriber that currently owns the panel.
    pub candidate_picked: Option<CandidateHandler>,
    /// `(english)`: the user clicked the mode button on the floating toolbar. Given to the subscriber whose mode the toolbar shows.
    pub mode_picked: Option<Box<dyn Fn(bool)>>,
    /// The helper became unusable; the argument is a fixed string with no input content. Received at the end of every connection (including failed ones).
    pub link_lost: Option<LinkLostHandler>,
}

thread_local! {
    /// Callbacks subscribed on this thread. Keys are globally unique subscription ids.
    static HANDLERS: RefCell<HashMap<u64, Rc<UiHandlers>>> = RefCell::new(HashMap::new());
}

/// Subscription ids are unique across the whole process (regardless of which `UiClient`), so the thread-local tables never mix.
static NEXT_SUBSCRIPTION: AtomicU64 = AtomicU64::new(1);

fn with_handlers(subscription: u64, call: impl FnOnce(&UiHandlers)) {
    // Take the Rc out first, then release the borrow: a callback may subscribe or unsubscribe again.
    let handlers = HANDLERS.try_with(|table| table.borrow().get(&subscription).cloned()).ok().flatten();
    if let Some(handlers) = handlers {
        call(&handlers);
    }
}

// ---------------------------------------------------------------------------
// Launching the helper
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

    /// Looks for an executable in PATH. A name containing '/' is used by its path itself. Returns `None` if not found.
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

    /// Closes, at exec time, all file descriptors inherited by this process (other than 0, 1, 2),
    /// so that the long-lived helper does not hold on to the input method's connections.
    ///
    /// Only async-signal-safe calls are used (this process is multi-threaded, as an input method). Preferably `close_range(3, ~0, CLOSE_RANGE_CLOEXEC)`:
    /// same effect as the C++ version's `close_range(3, ~0, 0)` (after exec these descriptors are gone), but the pipe the Rust standard library uses to report exec failure to the parent also has CLOEXEC,
    /// so it is not closed by mistake before exec, and exec failures can still be seen by the parent. When the kernel has no `close_range` (< 5.9), each descriptor is marked CLOEXEC one by one.
    /// macOS and other Unix systems have no `close_range`, so they go straight to the per-descriptor loop.
    unsafe fn close_inherited_descriptors() {
        #[cfg(target_os = "linux")]
        {
            const CLOSE_RANGE_CLOEXEC: libc::c_uint = 4;
            let result = libc::syscall(libc::SYS_close_range, 3 as libc::c_uint, libc::c_uint::MAX, CLOSE_RANGE_CLOEXEC);
            if result == 0 {
                return;
            }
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

    /// Launches the helper and detaches it from this process: fork twice; the middle process exits at once, the helper is taken over by init, leaving no zombie.
    /// The same approach as the C++ version: `setsid` in `pre_exec`, then one more `fork` so that the middle process does `_exit(0)`, and the grandchild continues to exec.
    /// Standard input and output are connected to /dev/null; other inherited descriptors are closed at exec time.
    ///
    /// Returns whether the launch succeeded (the executable was found and exec did not fail). Does not wait for the helper to start listening.
    pub fn spawn_helper(path: &str, socket_path: &str) -> bool {
        let Some(exe) = resolve_executable(path) else { return false };
        let mut command = Command::new(exe);
        command.arg("--listen").arg(socket_path).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        // SAFETY: pre_exec only calls setsid, fork, _exit, syscall, fcntl and sysconf (all async-signal-safe), and does not allocate memory.
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                let grandchild = libc::fork();
                if grandchild < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if grandchild != 0 {
                    // Middle process: nothing to keep. The grandchild has already left the session and is taken over by init.
                    libc::_exit(0);
                }
                close_inherited_descriptors();
                Ok(())
            });
        }
        match command.spawn() {
            Ok(mut intermediate) => {
                // Reap the middle process, leaving no zombie. The grandchild is not our child, so it will not show up here.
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

    /// `DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW`: does not inherit the input method host's console, so the helper stays alive after the host exits.
    const CREATION_FLAGS: u32 = 0x0000_0008 | 0x0000_0200 | 0x0800_0000;

    fn is_file(path: &Path) -> bool {
        std::fs::metadata(path).map(|meta| meta.is_file()).unwrap_or(false)
    }

    /// Looks for the executable. A path containing a separator is used as is; otherwise the directory of this process is searched first, then PATH. Returns `None` if not found.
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

    /// Launches the helper and detaches it from this process. Standard input and output are empty. Returns whether the launch succeeded; does not wait for the helper to start listening.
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
// Connection: Unix socket (Linux, macOS) or named pipe (Windows)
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

/// `ERROR_PIPE_BUSY`: the pipe exists, but the server has no free instance at this moment (it is serving another connection). Try again shortly; this does not mean "no helper process".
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

/// One connection that has handshaken (or is handshaking): the queue of messages to the helper.
/// Before handshake confirmation, messages are only queued; after confirmation the write task sends them in order.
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
    have_overview: bool,
    overview: ServiceOverview,
    /// Subscribers that report "Pinshuo is the current input method", with their Chinese / English mode.
    toolbar_active: HashMap<u64, InputMode>,
    /// The subscriber that reported last: the toolbar shows its mode and a click on the mode button goes to it.
    toolbar_owner: u64,
    /// The last overall state sent on the current connection.
    toolbar_sent: (bool, InputMode),
    /// After connecting, OpenSettings must be sent.
    settings_pending: bool,
    settings_page: String,
    retry_at: Option<Instant>,
    worker: Option<tokio::task::JoinHandle<()>>,
    subscribers: HashMap<u64, Subscriber>,
    /// The subscriber that currently owns the panel.
    owner: u64,
    /// The largest seq sent on the current connection (each stream starts from 1).
    seq: u64,
    /// seq -> subscriber, used to hand SceneResult to whoever sent the Scene.
    seq_owner: BTreeMap<u64, u64>,
    /// The currently handshaken connection.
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
        // The background task may be stuck reading the stream: abort it; the stream is cancelled with it (the helper side sees the stream end). Does not block the calling thread.
        if let Some(worker) = worker {
            worker.abort();
        }
    }
}

impl UiClient {
    pub fn new(config: UiConfig) -> UiClient {
        UiClient { inner: Arc::new(Inner { config, state: Mutex::new(State::default()), wake: Notify::new() }) }
    }

    /// The process-shared instance, configured from environment variables. Returns `None` when the UI is disabled. `frontend_id` is taken from the first call.
    pub fn shared(frontend_id: &str) -> Option<Arc<UiClient>> {
        static INSTANCE: OnceLock<Option<Arc<UiClient>>> = OnceLock::new();
        INSTANCE.get_or_init(|| ui_config_from_environment(frontend_id).map(|config| Arc::new(UiClient::new(config)))).clone()
    }

    /// Starts connecting in the background (launching the helper if needed). Calling repeatedly is harmless; after a failure there is no retry for a short time. Called on first activation; does not block.
    pub fn warm_up(&self) {
        let mut state = lock(&self.inner.state);
        self.inner.warm_up_locked(&mut state);
    }

    /// Connected, versions match, and capabilities are sufficient.
    pub fn usable(&self) -> bool {
        lock(&self.inner.state).usable
    }

    /// The helper can overlay the display, so the frontend may hide the system's own UI.
    pub fn can_replace_system_ui(&self) -> bool {
        let state = lock(&self.inner.state);
        state.usable && state.can_replace
    }

    /// The helper can show the floating toolbar (`HelperFeatures.toolbar`). An old helper does not report it, so the frontend does not send `Toolbar`.
    pub fn supports_toolbar(&self) -> bool {
        let state = lock(&self.inner.state);
        state.usable && state.helper_toolbar
    }

    /// The helper can show the settings panel (`HelperFeatures.settings_panel`).
    pub fn supports_settings_panel(&self) -> bool {
        let state = lock(&self.inner.state);
        state.usable && state.helper_settings
    }

    /// The helper can show service status in the system tray (`HelperFeatures.tray`).
    pub fn supports_tray(&self) -> bool {
        let state = lock(&self.inner.state);
        state.usable && state.helper_tray
    }

    /// The helper can also place the card by the caret rectangle (`HelperFeatures.caret_follow`). The candidate card requires it: the system candidate window the card replaces follows the caret,
    /// and replacing it with a window that does not follow would be a regression. The voice panel does not require it (it is at a fixed position anyway).
    pub fn can_follow_caret(&self) -> bool {
        let state = lock(&self.inner.state);
        state.usable && state.can_replace && state.can_follow
    }

    /// The helper can find the system candidate window's position itself and place the card there (Wayland + KWin).
    /// When true, the frontend also sends candidate cards under Wayland, but the system UI is still drawn as usual.
    pub fn locates_system_popup(&self) -> bool {
        let state = lock(&self.inner.state);
        state.usable && state.can_replace && state.locates_popup
    }

    /// The frontend's platform (from the environment). Whether the caret rectangle is in global coordinates depends on it: X11 yes, Wayland no.
    pub fn platform(&self) -> Platform {
        self.inner.config.platform
    }

    /// Subscribes. The returned id is used for `show`, `hide` and `unsubscribe`.
    ///
    /// Must be called on the thread where `poster` runs closures (the framework's main thread): `handlers` lives in this thread's thread-local table,
    /// and when an event arrives the poster runs the closure on this thread, then fetches the callback from the table.
    pub fn subscribe(&self, handlers: UiHandlers, poster: UiPoster) -> u64 {
        let id = NEXT_SUBSCRIPTION.fetch_add(1, Ordering::Relaxed);
        HANDLERS.with(|table| table.borrow_mut().insert(id, Rc::new(handlers)));
        lock(&self.inner.state).subscribers.insert(id, Subscriber { poster });
        id
    }

    /// Unsubscribes. Also revokes its toolbar state and drops its panel ownership. Call on the same thread as `subscribe`.
    pub fn unsubscribe(&self, subscription: u64) {
        let _ = HANDLERS.try_with(|table| table.borrow_mut().remove(&subscription));
        let mut state = lock(&self.inner.state);
        state.subscribers.remove(&subscription);
        if state.owner == subscription {
            state.owner = 0;
        }
        if state.toolbar_active.remove(&subscription).is_some() {
            self.inner.push_toolbar_locked(&mut state, false);
        }
        state.seq_owner.retain(|_, owner| *owner != subscription);
    }

    /// Floating toolbar: whether the current input method is Pinshuo (it is activated in the input context). Each subscriber keeps its own state; if any subscriber is active, the whole is active;
    /// when a subscriber unsubscribes, its state is revoked. When the overall state changes, a `Toolbar` is sent (without seq, no reply expected, not subject to the 200 ms rule: toolbar input works regardless),
    /// and after the helper reconnects the current state is re-sent. Whether it is actually shown depends on the user's setting in the helper. Not sent if the helper does not support it (did not report toolbar).
    pub fn set_toolbar_active(&self, subscription: u64, active: bool, mode: InputMode) {
        let mut state = lock(&self.inner.state);
        if !state.subscribers.contains_key(&subscription) {
            return;
        }
        if active {
            state.toolbar_active.insert(subscription, mode);
            state.toolbar_owner = subscription;
        } else {
            state.toolbar_active.remove(&subscription);
        }
        self.inner.push_toolbar_locked(&mut state, false);
    }

    /// The mode of a subscriber changed. Ignored while that subscriber is not active.
    pub fn set_input_mode(&self, subscription: u64, mode: InputMode) {
        let mut state = lock(&self.inner.state);
        let Some(current) = state.toolbar_active.get_mut(&subscription) else { return };
        *current = mode;
        state.toolbar_owner = subscription;
        self.inner.push_toolbar_locked(&mut state, false);
    }

    /// Requests opening the settings panel (`page` is a page id; empty means the last one or the first page). If connected, sends at once; if not, launches first (`warm_up`) and sends after connecting,
    /// and if this connection fails or the helper does not support it, the request is dropped (it will not pop up suddenly much later).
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

    /// Service status for the tray (whether the Gateway is online, each capability and each backend). Only the latest is kept; if connected and the helper supports the tray, it is sent at once,
    /// and re-sent every time the helper reconnects. No reply expected; not subject to the 200 ms rule. Not sent if the helper does not support it (did not report tray).
    /// From the first status received, actively connects to the helper, and retries after a disconnect, even if the status does not change.
    pub fn set_service_overview(&self, overview: &ServiceOverview) {
        let mut state = lock(&self.inner.state);
        state.overview = overview.clone();
        state.have_overview = true;
        self.inner.push_overview_locked(&state);
        self.inner.warm_up_locked(&mut state);
    }

    /// Sends one Scene with a panel (seq is assigned here). Returns the seq; 0 means unavailable, and the caller must draw the system's own UI right now.
    /// When `placement` is not empty, it is sent before the Scene (within the same lock, so no one else's message is interleaved), so the position is right when the panel appears.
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

    /// The caret moved: only the position is updated. Only valid for the subscriber that currently owns the panel.
    pub fn place(&self, subscription: u64, placement: &Placement) {
        let state = lock(&self.inner.state);
        let Some(link) = state.link.as_ref() else { return };
        if !state.usable || state.owner != subscription {
            return;
        }
        link.push(FrontendMessage { message: Some(FrontendBody::Placement(placement.clone())) });
    }

    /// Dismisses the panel. Only valid for the subscriber that currently owns the panel; another's dismiss request is ignored (to avoid accidentally closing another input context's panel).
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
    /// Must hold `state`. If already connecting or usable, does nothing; the first call starts the background task.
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

    /// Sends the latest tray status to the helper (must hold `state`). Does nothing if there is no status or the helper does not support it.
    fn push_overview_locked(&self, state: &State) {
        let Some(link) = state.link.as_ref() else { return };
        if !state.usable || !state.helper_tray || !state.have_overview {
            return;
        }
        link.push(FrontendMessage { message: Some(FrontendBody::Overview(state.overview.clone())) });
    }

    /// When the overall toolbar state changed or a connection was just made: sends the current state to the helper (must hold `state`). When `force` is true it is sent even if it equals the last one sent (new connection).
    fn push_toolbar_locked(&self, state: &mut State, force: bool) {
        let Some(link) = state.link.clone() else { return };
        if !state.usable || !state.helper_toolbar {
            return;
        }
        let active = !state.toolbar_active.is_empty();
        if !state.toolbar_active.contains_key(&state.toolbar_owner) {
            state.toolbar_owner = state.toolbar_active.keys().max().copied().unwrap_or(0);
        }
        // Inactive: keep the mode already shown, so the button does not vanish while the toolbar is still fading.
        let mode = state.toolbar_active.get(&state.toolbar_owner).copied().unwrap_or(state.toolbar_sent.1);
        if !force && (active, mode) == state.toolbar_sent {
            return;
        }
        // Nothing is active on a new connection, so nothing needs to be sent: the helper's toolbar is collapsed by default.
        if force && !active {
            state.toolbar_sent = Default::default();
            return;
        }
        state.toolbar_sent = (active, mode);
        link.push(FrontendMessage { message: Some(FrontendBody::Toolbar(Toolbar { active, input_mode: mode as i32, ..Default::default() })) });
    }

    /// Background task: waits for a trigger, connects once, reads until the stream ends, notifies subscribers, then comes back after the retry interval.
    async fn run(self: Arc<Self>) {
        loop {
            // Wait for "someone wants to connect" or "a tray status is to be sent". notify_one stores a permit, so no wakeup is lost between the check and the wait.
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
            // Even without input events and with an unchanged Gateway status, the tray must recover the connection: while there is a tray status, wait until the retry time.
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
                state.toolbar_sent = Default::default();
                state.settings_pending = false; // this connection did not deliver it (failed or dropped): discard, so it does not pop up much later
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

    /// Connects once and reads until the stream ends. Returns the reason it ended (a fixed string).
    async fn run_connection(self: &Arc<Self>) -> String {
        let Some(channel) = self.connect().await else { return "helper not reachable".to_string() };

        let (queue_tx, queue_rx) = mpsc::unbounded_channel::<FrontendMessage>();
        let link = Arc::new(Link { queue: queue_tx, accepted: Notify::new() });

        // Request stream: Hello is put in first, so the server (e.g. an implementation that reads before writing) need not wait for us. Later messages move from the queue only after handshake confirmation.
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

        // Write task: waits for HelperHello to be accepted (on timeout it ends, and the connection is cancelled with it), then sends in queue order.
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
                        state.seq = 0; // the helper keeps seq per stream; each new stream starts from 1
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
                        // After reconnecting, re-send the current toolbar state; a pending "open settings" is sent now (the message goes into the queue and the write task sends it after handshake confirmation).
                        self.push_toolbar_locked(&mut state, true);
                        self.push_overview_locked(&state); // tray: after reconnect, re-send the latest status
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
                Some(HelperBody::ChoiceComposed(composed)) => {
                    if let Some((subscription, poster)) = self.owner_target() {
                        let picks = OptionPicks { suffix: composed.suffix, translate: composed.translate };
                        let (scene_seq, text) = (composed.scene_seq, Composed { text: composed.text, forks: composed.forks });
                        poster(Box::new(move || {
                            with_handlers(subscription, |h| {
                                if let Some(choice_composed) = &h.choice_composed {
                                    choice_composed(scene_seq, text, picks);
                                }
                            })
                        }));
                    }
                }
                Some(HelperBody::ChoiceForks(forks)) => {
                    if let Some((subscription, poster)) = self.owner_target() {
                        let (scene_seq, shown) = (forks.scene_seq, forks.shown);
                        poster(Box::new(move || {
                            with_handlers(subscription, |h| {
                                if let Some(choice_forks) = &h.choice_forks {
                                    choice_forks(scene_seq, shown);
                                }
                            })
                        }));
                    }
                }
                Some(HelperBody::ChoicePicked(picked)) => {
                    if let Some((subscription, poster)) = self.owner_target() {
                        let picks = OptionPicks { suffix: picked.suffix, translate: picked.translate };
                        let (scene_seq, index, text) = (picked.scene_seq, picked.index, Composed { text: picked.text, forks: picked.forks });
                        poster(Box::new(move || {
                            with_handlers(subscription, |h| {
                                if let Some(choice_picked) = &h.choice_picked {
                                    choice_picked(scene_seq, index, text, picks);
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
                Some(HelperBody::ModePicked(picked)) => {
                    let target = {
                        let state = lock(&self.state);
                        state.subscribers.get(&state.toolbar_owner).map(|sub| (state.toolbar_owner, sub.poster.clone()))
                    };
                    let mode = InputMode::try_from(picked.mode).unwrap_or(InputMode::Unspecified);
                    if let (Some((subscription, poster)), false) = (target, mode == InputMode::Unspecified) {
                        poster(Box::new(move || {
                            with_handlers(subscription, |h| {
                                if let Some(mode_picked) = &h.mode_picked {
                                    mode_picked(mode == InputMode::English);
                                }
                            })
                        }));
                    }
                }
                // PageRequested: there is no frontend callback for paging yet; ignored when received.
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
            state.toolbar_sent = Default::default();
        }
        // inbound and out_tx are destroyed when the function returns: the request stream ends, the response stream is cancelled, and the helper side sees the stream end.
        reason
    }

    fn owner_target(&self) -> Option<(u64, UiPoster)> {
        let state = lock(&self.state);
        state.subscribers.get(&state.owner).map(|sub| (state.owner, sub.poster.clone()))
    }

    /// Connects to the helper's socket. If the connection fails and a helper is configured, launches it and waits for it to start listening.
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

/// Write task: waits for handshake confirmation (within `HELLO_TIMEOUT`), then moves the messages in the queue into the request stream in order.
/// Returning means this connection should end (no handshake within the time, or the request stream is closed).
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

// Lets `UiClient` be put in an `Arc` and passed between threads: it only contains state protected by a mutex, and `Arc`s.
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
        // Other values are not "off".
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
        assert_eq!(config.helper_path, "", "empty means do not launch");
        assert!(config.preview);
        assert_eq!(config.platform, Platform::LinuxWayland, "wayland takes priority over DISPLAY (XWayland also sets DISPLAY)");
        let preview_other = vars(&[("PINSHUO_UI_SOCKET", "/s"), ("PINSHUO_UI_PREVIEW", "yes")]);
        assert!(!ui_config_from_vars("x", &preview_other).unwrap().preview, "only 1 enables preview");
    }

    #[cfg(unix)]
    #[test]
    fn resolve_executable_handles_paths_and_path_search() {
        assert!(spawn::resolve_executable("").is_none());
        assert!(spawn::resolve_executable("/nonexistent/helper").is_none());
        assert!(spawn::resolve_executable("/bin/sh").is_some());
        assert!(spawn::resolve_executable("sh").is_some(), "looked up in PATH");
        assert!(spawn::resolve_executable("definitely-not-a-real-binary-xyz").is_none());
        // A directory is not an executable.
        assert!(spawn::resolve_executable("/usr/bin").is_none());
    }

    // The Windows configuration is a pure function, so it can also be tested on Linux.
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
        assert!(windows_ui_config("tsf", &vars(&[])).is_none(), "without a username there is no default pipe name that cannot collide");
        assert_eq!(windows_default_pipe_name(""), r"\\.\pipe\pinshuo-ui-user");
        assert_eq!(windows_default_pipe_name(r"a\b"), r"\\.\pipe\pinshuo-ui-a_b", "backslashes cannot go into a pipe name");
    }
}

#[cfg(test)]
mod bundled_helper_tests {
    use super::helper_beside;
    use std::path::Path;

    #[test]
    fn the_bundled_helper_sits_in_contents_helpers() {
        assert_eq!(
            helper_beside(Path::new("/L/Pinshuo.app/Contents/MacOS/pinshuo-macos")),
            Path::new("/L/Pinshuo.app/Contents/Helpers/pinshuo-ui.app/Contents/MacOS/pinshuo-ui")
        );
    }
}
