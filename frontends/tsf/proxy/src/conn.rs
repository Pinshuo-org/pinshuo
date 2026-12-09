//! 一条连接的状态和协议处理。对应 C++ proxy-server.cpp 里的 `Connection`。
//!
//! 所有方法都只在主循环的线程上调用(读线程只负责把帧投递过去)。

use std::sync::mpsc::Sender;
use std::sync::Arc;

use pinshuo_tsf_ipc::{encode_render, FromProxy, Msg, Reader, RenderState, MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_SUPER, PROTOCOL_VERSION};

use pinshuo_symbols::is_symbol_keysym;
use crate::controller::{default_symbol_source, map_key_sym, PinyinController, PinyinHost, PinyinView, PushNotifier, SymbolSource};
use crate::gateway::{Gateway, PinyinPush};
use crate::log;
use crate::server::Job;
use crate::transport::FrameWriter;

/// 一个请求处理期间收集的效果,在回 `KeyReply` 之前一并发出。
struct Effect {
    is_render: bool,
    frame: Vec<u8>,
}

/// 把控制器的 `render`、`commit` 收集成待发的帧。
#[derive(Default)]
pub struct EffectBuffer {
    effects: Vec<Effect>,
}

impl EffectBuffer {
    fn take(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }
}

impl PinyinHost for EffectBuffer {
    fn render(&mut self, view: &PinyinView) {
        let state = if view.composing {
            RenderState {
                composing: true,
                preedit: view.preedit.clone(),
                cursor: if view.cursor as usize <= view.preedit.len() { view.cursor } else { view.preedit.len() as u32 },
                highlight: view.page.highlight_in_page,
                candidates: view.page.texts.clone(),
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

    fn commit(&mut self, text: &str) {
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
    closed: bool,
}

impl Connection {
    /// `jobs` 是主循环的投递口:拼音事件流在后台线程收到事件后,经它把事件交回主循环(`handle_push`)。
    pub fn new(id: u64, writer: Box<dyn FrameWriter>, gateway: Arc<dyn Gateway>, jobs: Sender<Job>) -> Self {
        Connection { id, jobs, writer, gateway, pinyin: None, symbols: default_symbol_source(), closed: false }
    }

    /// 换掉符号模式的来源(默认读配置目录里的设置文件)。要在连接收到 Hello 之前调用。
    pub fn set_symbol_source(&mut self, source: SymbolSource) {
        self.symbols = source;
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
                    if !focus_in {
                        p.release(); // 焦点进来时 C++ 只通知界面辅助进程,这里没有,什么也不做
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
                // 光标矩形只给候选卡片用,这一版没有卡片;按协议不回应。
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
            let mut controller = PinyinController::with_events(self.gateway.clone(), EffectBuffer::default(), notifier);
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
