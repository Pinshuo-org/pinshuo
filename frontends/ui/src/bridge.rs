//! Rust 与 QML 之间的桥:一个 QObject(`UiBridge`),属性就是界面要显示的扁平状态。
//!
//! 线程:界面协议的 gRPC 服务跑在自己的线程和 tokio 运行时里,收到 Scene 后经 `qt_thread().queue`
//! 排回 Qt 主线程,在那里一次性更新全部属性。属性只在主线程上被写。

use core::pin::Pin;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use cxx_qt::{CxxQtThread, Threading};
use cxx_qt_lib::QString;
use pinshuo_proto::ui::ui_service_server::UiServiceServer;
use pinshuo_proto::ui::{Appearance, ColorScheme, DisplayFailure, DisplayState, HelperFeatures, Placement, Scene};

use crate::overlay;
use crate::server::{Reply, Sink, UiServer};
use crate::view::View;

/// 进程级配置,由 main 在启动 Qt 之前写入。
pub struct Config {
    pub listen: PathBuf,
    /// 设置后,每个 Scene 应用完把界面渲染成 PNG 存到这个目录(测试和肉眼检查用)。
    pub snapshot_dir: Option<PathBuf>,
    /// 覆盖层模式(由 main 在创建 QGuiApplication 之前探测)。
    pub overlay: overlay::Mode,
}

pub static CONFIG: OnceLock<Config> = OnceLock::new();

#[cxx_qt::bridge]
pub mod qobject {
    unsafe extern "C++" {
        include!("cxx-qt-lib/qstring.h");
        type QString = cxx_qt_lib::QString;
    }

    extern "RustQt" {
        #[qobject]
        #[qml_element]
        #[qproperty(bool, card_visible, cxx_name = "cardVisible")]
        #[qproperty(QString, preedit)]
        #[qproperty(QString, candidates)]
        #[qproperty(i32, highlight)]
        #[qproperty(i32, page_index, cxx_name = "pageIndex")]
        #[qproperty(i32, page_count, cxx_name = "pageCount")]
        #[qproperty(QString, run_text, cxx_name = "runText")]
        #[qproperty(i32, picked)]
        #[qproperty(bool, voice_visible, cxx_name = "voiceVisible")]
        #[qproperty(i32, voice_phase, cxx_name = "voicePhase")]
        #[qproperty(f32, voice_level, cxx_name = "voiceLevel")]
        #[qproperty(QString, voice_draft, cxx_name = "voiceDraft")]
        #[qproperty(i32, voice_outcome, cxx_name = "voiceOutcome")]
        #[qproperty(QString, voice_final, cxx_name = "voiceFinal")]
        #[qproperty(bool, notice_visible, cxx_name = "noticeVisible")]
        #[qproperty(QString, notice_text, cxx_name = "noticeText")]
        #[qproperty(bool, exit_immediate, cxx_name = "exitImmediate")]
        #[qproperty(i32, scene_seq, cxx_name = "sceneSeq")]
        #[qproperty(i32, color_scheme, cxx_name = "colorScheme")]
        #[qproperty(bool, reduce_motion, cxx_name = "reduceMotion")]
        #[qproperty(QString, snapshot_dir, cxx_name = "snapshotDir")]
        #[qproperty(i32, overlay_mode, cxx_name = "overlayMode")]
        #[qproperty(bool, caret_known, cxx_name = "caretKnown")]
        #[qproperty(f32, caret_x, cxx_name = "caretX")]
        #[qproperty(f32, caret_y, cxx_name = "caretY")]
        #[qproperty(f32, caret_w, cxx_name = "caretW")]
        #[qproperty(f32, caret_h, cxx_name = "caretH")]
        #[qproperty(QString, output_name, cxx_name = "outputName")]
        #[qproperty(i32, fallback_position, cxx_name = "fallbackPosition")]
        type UiBridge = super::UiBridgeRust;

        /// QML 在根对象创建完成后调用一次,启动界面协议的服务。
        #[qinvokable]
        fn start(self: Pin<&mut UiBridge>);

        /// QML 算出窗口应在的位置后调用(全局逻辑坐标)。覆盖层的摆放在平台薄壳里做。
        #[qinvokable]
        #[cxx_name = "placeWindow"]
        fn place_window(self: &UiBridge, x: i32, y: i32);
    }

    impl cxx_qt::Threading for UiBridge {}
}

#[derive(Default)]
pub struct UiBridgeRust {
    card_visible: bool,
    preedit: QString,
    candidates: QString,
    highlight: i32,
    page_index: i32,
    page_count: i32,
    run_text: QString,
    picked: i32,
    voice_visible: bool,
    voice_phase: i32,
    voice_level: f32,
    voice_draft: QString,
    voice_outcome: i32,
    voice_final: QString,
    notice_visible: bool,
    notice_text: QString,
    exit_immediate: bool,
    scene_seq: i32,
    color_scheme: i32,
    reduce_motion: bool,
    snapshot_dir: QString,
    overlay_mode: i32,
    caret_known: bool,
    caret_x: f32,
    caret_y: f32,
    caret_w: f32,
    caret_h: f32,
    output_name: QString,
    fallback_position: i32,
}

impl qobject::UiBridge {
    /// 把扁平状态写进属性。顺序:先内容,再可见性,最后序号(序号变化触发快照)。
    fn apply_view(mut self: Pin<&mut Self>, v: &View, seq: i32) {
        self.as_mut().set_preedit(QString::from(v.preedit.as_str()));
        self.as_mut().set_candidates(QString::from(v.candidates.as_str()));
        self.as_mut().set_highlight(v.highlight);
        self.as_mut().set_page_index(v.page_index);
        self.as_mut().set_page_count(v.page_count);
        self.as_mut().set_run_text(QString::from(v.run_text.as_str()));
        self.as_mut().set_picked(v.picked);
        self.as_mut().set_voice_phase(v.voice_phase);
        self.as_mut().set_voice_level(v.voice_level);
        self.as_mut().set_voice_draft(QString::from(v.voice_draft.as_str()));
        self.as_mut().set_voice_outcome(v.voice_outcome);
        self.as_mut().set_voice_final(QString::from(v.voice_final.as_str()));
        self.as_mut().set_notice_text(QString::from(v.notice_text.as_str()));
        self.as_mut().set_exit_immediate(v.exit_immediate);
        self.as_mut().set_card_visible(v.card_visible);
        self.as_mut().set_voice_visible(v.voice_visible);
        self.as_mut().set_notice_visible(v.notice_visible);
        self.as_mut().set_scene_seq(seq);
    }

    pub fn place_window(&self, x: i32, y: i32) {
        overlay::move_to(x, y);
    }

    pub fn start(mut self: Pin<&mut Self>) {
        let config = CONFIG.get().expect("main 必须先写入配置");
        self.as_mut().set_overlay_mode(config.overlay as i32);
        // 窗口对象此刻已经存在(QML 根对象的 Component.onCompleted),配置覆盖层属性。
        overlay::attach();
        if let Some(dir) = &config.snapshot_dir {
            self.as_mut().set_snapshot_dir(QString::from(dir.to_string_lossy().as_ref()));
        }
        let qt = self.qt_thread();
        let listen = config.listen.clone();
        let overlay_mode = config.overlay;
        let spawned = std::thread::Builder::new().name("ui-server".into()).spawn(move || run_server(qt, listen, overlay_mode));
        if let Err(e) = spawned {
            eprintln!("pinshuo-ui: 无法启动服务线程: {e}");
            std::process::exit(1);
        }
    }
}

/// 界面一侧:把调用排回 Qt 主线程。
struct QtSink {
    qt: Mutex<CxxQtThread<qobject::UiBridge>>,
}

impl Sink for QtSink {
    fn apply_scene(&self, scene: Scene, reply: Reply) {
        let view = View::from_scene(&scene);
        let shown = if view.is_empty() { DisplayState::Hidden } else { DisplayState::Shown };
        let seq = (scene.seq & 0x7fff_ffff) as i32;
        // 队列失败时闭包不会运行,所以 reply 放在共享槽里,谁先取到谁调用。
        let slot = Arc::new(Mutex::new(Some(reply)));
        let queued = self.qt.lock().unwrap().queue({
            let slot = slot.clone();
            move |obj| {
                obj.apply_view(&view, seq);
                if let Some(reply) = slot.lock().unwrap().take() {
                    reply(shown, DisplayFailure::Unspecified);
                }
            }
        });
        if queued.is_err() {
            if let Some(reply) = slot.lock().unwrap().take() {
                reply(DisplayState::Failed, DisplayFailure::RenderError);
            }
        }
    }

    fn apply_appearance(&self, appearance: Appearance) {
        let scheme = ColorScheme::try_from(appearance.color_scheme).unwrap_or(ColorScheme::Unspecified) as i32;
        let reduce = appearance.reduce_motion;
        let fallback = appearance.fallback_position;
        let _ = self.qt.lock().unwrap().queue(move |mut obj| {
            obj.as_mut().set_color_scheme(scheme);
            obj.as_mut().set_fallback_position(fallback);
            if let Some(reduce) = reduce {
                obj.as_mut().set_reduce_motion(reduce);
            }
        });
    }

    fn apply_placement(&self, placement: Placement) {
        // 只记下光标和屏幕名;摆在哪里由 QML 按内容大小和屏幕范围算(窗口位置随后经 placeWindow 交给平台薄壳)。
        let caret = placement.caret.unwrap_or_default();
        let known = placement.caret_known && placement.caret.is_some();
        let output = placement.output_name;
        let _ = self.qt.lock().unwrap().queue(move |mut obj| {
            obj.as_mut().set_caret_x(caret.x);
            obj.as_mut().set_caret_y(caret.y);
            obj.as_mut().set_caret_w(caret.width);
            obj.as_mut().set_caret_h(caret.height);
            obj.as_mut().set_output_name(QString::from(output.as_str()));
            obj.as_mut().set_caret_known(known);
        });
    }
}

fn run_server(qt: CxxQtThread<qobject::UiBridge>, listen: PathBuf, overlay_mode: overlay::Mode) {
    let runtime = match tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("pinshuo-ui: 无法创建 tokio 运行时: {e}");
            std::process::exit(1);
        }
    };
    runtime.block_on(async move {
        // 上一次异常退出留下的套接字文件,先清掉。
        let _ = std::fs::remove_file(&listen);
        let listener = match tokio::net::UnixListener::bind(&listen) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("pinshuo-ui: 无法监听 {}: {e}", listen.display());
                std::process::exit(1);
            }
        };
        // 只有当前用户能连。
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&listen, std::fs::Permissions::from_mode(0o600));
        }
        // 覆盖层和光标跟随由平台薄壳决定(cpp/overlay.cpp):拿到 layer-shell 或 X11 才为真,否则前端不会收起系统自带候选窗。
        // 窗口是点击穿透的,所以鼠标点选还不能用。
        let can_overlay = overlay_mode.can_overlay();
        let features = HelperFeatures { overlay: can_overlay, caret_follow: can_overlay, mouse_pick: false, animation: true };
        let server = UiServer::new(Arc::new(QtSink { qt: Mutex::new(qt) }), features, env!("CARGO_PKG_VERSION"));
        let incoming = tokio_stream::wrappers::UnixListenerStream::new(listener);
        eprintln!("pinshuo-ui: 监听 {}", listen.display());
        if let Err(e) = tonic::transport::Server::builder().add_service(UiServiceServer::new(server)).serve_with_incoming(incoming).await {
            eprintln!("pinshuo-ui: 服务退出: {e}");
            std::process::exit(1);
        }
    });
}
