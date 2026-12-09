//! 一条连接的状态和协议处理。对应 C++ proxy-server.cpp 里的 `Connection`。
//!
//! 所有方法都只在主循环的线程上调用(读线程只负责把帧投递过去)。

use std::rc::Rc;
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::Duration;

use pinshuo_frontend_core::card_view::CardView;
use pinshuo_frontend_core::host::UiHost;
use pinshuo_frontend_core::types::{CaretRect, PinyinView as CoreView};
use pinshuo_frontend_core::ui_client::UiClient;

use pinshuo_tsf_ipc::{encode_render, FromProxy, Msg, Reader, RenderState, MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_SUPER, PROTOCOL_VERSION};

use pinshuo_symbols::is_symbol_keysym;
use crate::controller::{default_symbol_source, map_key_sym, PinyinController, PinyinHost, PinyinView, PushNotifier, SymbolSource};
use crate::gateway::{Gateway, PinyinPush};
use crate::log;
use crate::server::Job;
use crate::transport::FrameWriter;
use crate::ui::LoopHost;

/// 一个请求处理期间收集的效果,在回 `KeyReply` 之前一并发出。
struct Effect {
    is_render: bool,
    frame: Vec<u8>,
}

/// 把控制器的 `render`、`commit` 收集成待发的帧,并把同样的状态交给候选卡片(界面辅助进程)。
///
/// 候选卡片的规则在前端核心的 `CardView` 里(与 Linux 前端共用):辅助进程确认显示了卡片之后,
/// 系统自带的预编辑和候选窗才让位(`helper_showing`);没确认、超时、失败、断流都回到系统界面。
/// 让位和回退都经 `Render` 帧里的 `card` 标志告诉 DLL。
pub struct EffectBuffer {
    effects: Vec<Effect>,
    card: Option<CardView>,
    /// DLL 最近一次报告的光标矩形(屏幕物理像素)。
    caret: Option<CaretRect>,
    /// 这一次请求里上屏的文字,交给卡片接到累计行后面。
    pending_commit: String,
    last_view: PinyinView,
}

impl Default for EffectBuffer {
    fn default() -> Self {
        EffectBuffer { effects: Vec::new(), card: None, caret: None, pending_commit: String::new(), last_view: PinyinView::default() }
    }
}

impl EffectBuffer {
    fn take(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    fn with_card(card: CardView) -> Self {
        EffectBuffer { card: Some(card), ..Self::default() }
    }

    /// 一次请求处理完:上屏了文字却没有重画(例如符号键直接上屏)就结束这一轮连续输入,累计行清空。
    fn finish_request(&mut self) {
        if !self.pending_commit.is_empty() {
            self.pending_commit.clear();
            if let Some(card) = &self.card {
                card.end_run(true);
            }
        }
    }

    /// 卡片的显示状态变了:按当前状态重画系统界面(让位或回退)。
    fn redraw(&mut self) {
        let view = self.last_view.clone();
        self.draw_system(&view);
    }

    fn composing(&self) -> bool {
        self.last_view.composing
    }

    /// 辅助进程在组合开始之后才连上:把当前组合再交给卡片一次(不改变累计行),并按结果重画系统界面。
    fn reshow_card(&mut self) {
        let view = self.last_view.clone();
        if let Some(card) = &self.card {
            let core = CoreView { composing: view.composing, preedit: view.preedit.clone(), cursor: view.cursor, page: view.page.clone(), system_ui: true, segments: Vec::new() };
            card.show(&core, "", self.caret);
        }
        self.draw_system(&view);
    }

    fn set_caret(&mut self, caret: CaretRect) {
        self.caret = Some(caret);
        if let Some(card) = &self.card {
            card.caret_moved(Some(caret));
        }
    }

    fn set_toolbar_active(&self, active: bool) {
        if let Some(card) = &self.card {
            card.set_toolbar_active(active);
        }
    }

    fn draw_system(&mut self, view: &PinyinView) {
        let card = view.composing && self.card.as_ref().is_some_and(|c| c.helper_showing());
        let state = if view.composing {
            RenderState {
                composing: true,
                preedit: view.preedit.clone(),
                cursor: if view.cursor as usize <= view.preedit.len() { view.cursor } else { view.preedit.len() as u32 },
                highlight: view.page.highlight_in_page,
                candidates: view.page.texts.clone(),
                card,
            }
        } else {
            RenderState::default()
        };
        let frame = encode_render(&state);
        match self.effects.last_mut() {
            // 同一次请求里连续的多次重画只留最后一次
            Some(last) if last.is_render => last.frame = frame,
            _ => self.effects.push(Effect { is_render: true, frame }),
        }
    }
}

impl PinyinHost for EffectBuffer {
    fn render(&mut self, view: &PinyinView) {
        let first = view.composing && !self.last_view.composing;
        self.last_view = view.clone();
        if let Some(card) = &self.card {
            if first {
                card.warm_up(); // 第一次组合:让辅助进程开始连接,不阻塞
            }
            let committed = std::mem::take(&mut self.pending_commit);
            let core = CoreView { composing: view.composing, preedit: view.preedit.clone(), cursor: view.cursor, page: view.page.clone(), system_ui: true, segments: Vec::new() };
            card.show(&core, &committed, self.caret);
        }
        self.draw_system(view);
    }

    fn commit(&mut self, text: &str) {
        self.pending_commit.push_str(text);
        self.effects.push(Effect { is_render: false, frame: FromProxy::Commit(text.to_string()).encode() });
    }

    fn log_info(&mut self, message: &str) {
        log::info(message);
    }

    fn log_warn(&mut self, message: &str) {
        log::warn(message);
    }
}

pub struct Connection {
    id: u64,
    jobs: Sender<Job>,
    writer: Box<dyn FrameWriter>,
    gateway: Arc<dyn Gateway>,
    pinyin: Option<PinyinController<EffectBuffer>>,
    symbols: SymbolSource,
    ui: Option<(Rc<LoopHost>, Arc<UiClient>)>,
    caret_logged: bool,
    /// 辅助进程还没连上时,每隔一会儿看一次:连上了就把正在进行的组合再画成卡片。
    helper_wait: Option<(pinshuo_frontend_core::host::TimerHandle, u32)>,
    closed: bool,
}

impl Connection {
    /// `jobs` 是主循环的投递口:拼音事件流在后台线程收到事件后,经它把事件交回主循环(`handle_push`)。
    pub fn new(id: u64, writer: Box<dyn FrameWriter>, gateway: Arc<dyn Gateway>, jobs: Sender<Job>) -> Self {
        Connection { id, jobs, writer, gateway, pinyin: None, symbols: default_symbol_source(), ui: None, caret_logged: false, helper_wait: None, closed: false }
    }

    /// 换掉符号模式的来源(默认读配置目录里的设置文件)。要在连接收到 Hello 之前调用。
    pub fn set_symbol_source(&mut self, source: SymbolSource) {
        self.symbols = source;
    }

    /// 接上界面辅助进程(候选卡片、悬浮工具栏)。要在收到 Hello 之前调用。
    pub fn set_ui(&mut self, host: Rc<LoopHost>, ui: Arc<UiClient>) {
        self.ui = Some((host, ui));
    }

    /// 第一次组合时辅助进程可能还在启动(Qt 冷启动要几秒):没连上就每 400 毫秒看一次,最多 40 次,
    /// 连上而组合还在,就把它画成卡片。
    fn watch_helper(&mut self, tries: u32) {
        let Some((host, ui)) = self.ui.clone() else { return };
        let composing = self.pinyin.as_ref().is_some_and(|p| p.host().composing());
        if !composing || ui.usable() || tries >= 40 {
            self.helper_wait = None;
            return;
        }
        let (jobs, id) = (self.jobs.clone(), self.id);
        let handle = host.start_timer(Duration::from_millis(400), Box::new(move || {
            let _ = jobs.send(Job::HelperPoll(id, tries + 1));
        }));
        self.helper_wait = Some((handle, tries));
    }

    /// 主循环的定时到了(见 `watch_helper`)。
    pub fn helper_poll(&mut self, tries: u32) {
        if self.closed {
            return;
        }
        self.helper_wait = None;
        let ready = self.ui.as_ref().is_some_and(|(_, ui)| ui.usable());
        let composing = self.pinyin.as_ref().is_some_and(|p| p.host().composing());
        if ready && composing {
            if let Some(p) = self.pinyin.as_mut() {
                p.host_mut().reshow_card();
            }
            self.flush_effects();
        } else if !ready {
            self.watch_helper(tries);
        }
    }

    /// 候选卡片的显示状态变了(确认显示、超时、失败、断流):按新状态重画系统界面,推给 DLL。
    pub fn redraw(&mut self) {
        if self.closed {
            return;
        }
        let Some(p) = self.pinyin.as_mut() else { return };
        p.host_mut().redraw();
        self.flush_effects();
    }

    /// 主循环收到拼音事件流推来的事件:交给控制器,把由此产生的画面(预编辑和候选)主动发给 DLL。
    /// 这是没有请求在等的推送:只发 Render,不发 KeyReply。
    pub fn handle_push(&mut self, session_id: &str, push: PinyinPush) {
        if self.closed {
            return;
        }
        let Some(p) = self.pinyin.as_mut() else { return };
        p.handle_push(session_id, push);
        self.flush_effects();
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    pub fn handle(&mut self, payload: &[u8]) {
        if self.closed {
            return;
        }
        let mut r = Reader::new(payload);
        let Some(msg) = r.msg() else {
            self.warn("unknown message type");
            return self.close_now();
        };
        match msg {
            Msg::Hello => {
                let version = r.u32();
                r.u64(); // 实例号:只给日志用,这里不记
                r.u32();
                if !r.ok() || version != PROTOCOL_VERSION {
                    self.warn("hello: protocol mismatch");
                    return self.close_now();
                }
                self.open();
                self.send(&FromProxy::HelloAck { version: PROTOCOL_VERSION, gateway_ok: true }.encode());
            }
            Msg::Key => {
                let keysym = r.u32();
                let mods = r.u32();
                let release = r.u8() != 0;
                let probe = r.u8() != 0;
                if !r.ok() || self.pinyin.is_none() {
                    return self.reply_and_flush(false);
                }
                let eaten = self.on_key(keysym, mods, release, probe);
                self.reply_and_flush(eaten);
            }
            Msg::Focus => {
                let focus_in = r.u8() != 0;
                if let Some(p) = self.pinyin.as_mut() {
                    // 焦点进来:拼说成为当前输入法,悬浮工具栏显示;出去:放手会话,工具栏收起(去抖在辅助进程里)。
                    p.host_mut().set_toolbar_active(focus_in);
                    if !focus_in {
                        p.release();
                    }
                }
                self.reply_and_flush(false);
            }
            Msg::Reset => {
                if let Some(p) = self.pinyin.as_mut() {
                    p.reset_by_application();
                }
                self.reply_and_flush(false);
            }
            Msg::PickRow => {
                let row = r.u32();
                if let (Some(p), true) = (self.pinyin.as_mut(), r.ok()) {
                    p.pick_row(row as i32 as i64); // C++ 是 static_cast<int>:超大的值变负数,同样被忽略
                }
                self.reply_and_flush(true);
            }
            Msg::Caret => {
                // 光标矩形(屏幕物理像素)给候选卡片摆位置用;按协议不回应。
                let (x, y, w, h) = (r.i32(), r.i32(), r.i32(), r.i32());
                let first_caret = !std::mem::replace(&mut self.caret_logged, true);
                if let (Some(p), true) = (self.pinyin.as_mut(), r.ok()) {
                    if first_caret {
                        log::info(&format!("caret reported: {x},{y} {w}x{h}"));
                    }
                    p.host_mut().set_caret(CaretRect { x: x as f32, y: y as f32, width: w as f32, height: h as f32 });
                }
            }
            Msg::Bye => self.close_now(),
            // 代理方向的消息类型从 DLL 一侧发来:协议错误
            Msg::HelloAck | Msg::Render | Msg::Commit | Msg::KeyReply => {
                self.warn("unknown message type");
                self.close_now();
            }
        }
    }

    /// 先放手拼音一侧(组合中先 PinyinReset,再 CloseSession),再关管道。可重复调用。
    pub fn close_now(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.pinyin = None; // PinyinController 的 Drop:Reset(若在组合)然后 CloseSession
        self.writer.shutdown();
    }

    fn warn(&self, m: &str) {
        log::warn(m);
    }

    fn open(&mut self) {
        if self.pinyin.is_none() {
            let (id, jobs) = (self.id, self.jobs.clone());
            let notifier: PushNotifier = Arc::new(move |session, push| {
                let _ = jobs.send(Job::Push(id, session, push));
            });
            let host = match &self.ui {
                Some((loop_host, ui)) => {
                    let (jobs, id) = (self.jobs.clone(), self.id);
                    let card = CardView::new(loop_host.clone() as Rc<dyn UiHost>, Some(ui.clone()), move || {
                        let _ = jobs.send(Job::Redraw(id));
                    });
                    EffectBuffer::with_card(card)
                }
                None => EffectBuffer::default(),
            };
            let mut controller = PinyinController::with_events(self.gateway.clone(), host, notifier);
            controller.set_symbol_source(self.symbols.clone());
            self.pinyin = Some(controller);
        }
    }

    fn would_eat(&self, keysym: u32) -> bool {
        let composing = self.pinyin.as_ref().is_some_and(|p| p.composing());
        // 没有组合时,符号键按设置会被转换(没有虚拟键也行:`!`、`?` 要 Shift)。
        if !composing && self.pinyin.as_ref().is_some_and(|p| p.would_convert_symbol(keysym)) {
            return true;
        }
        let vk = map_key_sym(keysym);
        if vk == 0 {
            return false;
        }
        if self.pinyin.as_ref().is_some_and(|p| p.composing()) {
            return true;
        }
        (b'A' as u32..=b'Z' as u32).contains(&vk) // 没有组合时只有字母开始组合
    }

    fn on_key(&mut self, keysym: u32, mods: u32, release: bool, probe: bool) -> bool {
        if release {
            return false;
        }
        // 带 Ctrl、Alt、Super 的键交还应用;带 Shift 的键也交还,除非是符号(`!`、`?`、`(`:全角/半角、中文标点的转换要看到它们)。
        if mods & (MOD_CTRL | MOD_ALT | MOD_SUPER) != 0 || (mods & MOD_SHIFT != 0 && !is_symbol_keysym(keysym)) {
            return false;
        }
        if probe {
            return self.would_eat(keysym);
        }
        self.pinyin.as_mut().is_some_and(|p| p.key(keysym))
    }

    fn flush_effects(&mut self) {
        if let Some(p) = self.pinyin.as_mut() {
            p.host_mut().finish_request();
        }
        if self.helper_wait.is_none() {
            self.watch_helper(0);
        }
        let effects = self.pinyin.as_mut().map(|p| p.host_mut().take()).unwrap_or_default();
        for e in effects {
            self.send(&e.frame);
        }
    }

    fn reply_and_flush(&mut self, eaten: bool) {
        self.flush_effects();
        self.send(&FromProxy::KeyReply { eaten }.encode());
    }

    fn send(&mut self, frame: &[u8]) {
        if self.closed {
            return;
        }
        if self.writer.write_frame(frame).is_err() {
            self.close_now();
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.close_now();
    }
}
