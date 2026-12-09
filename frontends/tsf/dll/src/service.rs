//! 拼说文本服务(TIP):按键 → 代理 → 预编辑、候选窗、上屏。逻辑与 C++ 版 text-service.cpp 一一对应。
//!
//! 线程模型:ThreadingModel=Apartment,所有回调都在创建它的线程上,所以用 Rc/RefCell。
//! 借用规则:不在持有 RefCell 借用时调用 COM(编辑会话、代理请求会同步回到本对象)。
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::{Rc, Weak};
use std::sync::atomic::Ordering;

use pinshuo_tsf_ipc::{RenderState, MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_SUPER};
use windows::core::{implement, Interface, IUnknownImpl, Ref, Result, BOOL, GUID};
use windows::Win32::Foundation::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::TextServices::*;
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};

use crate::client::{Effect, ProxyClient};
use crate::keys::{is_modifier_keysym, keysym_from_key_with_shift};
use pinshuo_symbols::is_symbol_keysym;
use crate::text::{utf16_offset, widen};
use crate::window::CandidateWindow;

/// 组合期间轮询代理主动推来的帧的间隔。候选在后台整合的更新对延迟不敏感,80 毫秒足够,也不占 CPU。
const PUSH_POLL_MS: u32 = 80;

thread_local! {
    /// 定时器 id → 文本服务。定时器过程是裸函数,没有闭包可带,只能按 id 找回 Core。STA:只在创建它的线程上用。
    static PUSH_POLLERS: RefCell<Vec<(usize, Weak<Core>)>> = const { RefCell::new(Vec::new()) };
}

unsafe extern "system" fn push_poll_proc(_hwnd: HWND, _msg: u32, id: usize, _time: u32) {
    let core = PUSH_POLLERS.with(|p| p.borrow().iter().find(|(i, _)| *i == id).and_then(|(_, w)| w.upgrade()));
    match core {
        Some(core) => guard((), || core.poll_proxy()),
        None => {
            let _ = KillTimer(None, id); // 文本服务已经没了:定时器自己停
            PUSH_POLLERS.with(|p| p.borrow_mut().retain(|(i, _)| *i != id));
        }
    }
}

/// panic 不能穿出 COM 边界进到宿主应用里:每个入口都包一层。
fn guard<T>(default: T, f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(default)
}
fn guard_result<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| Err(E_FAIL.into()))
}

fn current_mods() -> u32 {
    let down = |vk: VIRTUAL_KEY| (unsafe { GetKeyState(vk.0 as i32) } as u16) & 0x8000 != 0;
    let mut m = 0;
    if down(VK_SHIFT) {
        m |= MOD_SHIFT;
    }
    if down(VK_CONTROL) {
        m |= MOD_CTRL;
    }
    if down(VK_MENU) {
        m |= MOD_ALT;
    }
    if down(VK_LWIN) || down(VK_RWIN) {
        m |= MOD_SUPER;
    }
    m
}

// ---- 编辑会话:在 DoEditSession 里执行一个函数 ----

type SessionFn = Box<dyn FnOnce(u32) -> Result<()>>;

/// `#[implement]` 要求对象 Send + Sync,而单元线程(STA)里的对象用 Rc/RefCell 才自然。
/// 这个包装只在一种前提下成立:对象只在创建它的线程上被调用。注册表里 ThreadingModel=Apartment,
/// COM 因此保证接口调用都落在那个线程;编辑会话(同步和异步)也由 TSF 在同一线程上回调。
/// 对象若被塞进别的线程的指针(例如自己 CoMarshal 出去),这个假设就不成立,所以不要那样做。
struct Sta<T>(T);
// SAFETY: 见上。
unsafe impl<T> Send for Sta<T> {}
unsafe impl<T> Sync for Sta<T> {}
impl<T> std::ops::Deref for Sta<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

#[implement(ITfEditSession)]
struct EditSession {
    f: Sta<RefCell<Option<SessionFn>>>,
}

impl EditSession {
    fn new(f: impl FnOnce(u32) -> Result<()> + 'static) -> ITfEditSession {
        EditSession { f: Sta(RefCell::new(Some(Box::new(f)))) }.into()
    }
}

impl ITfEditSession_Impl for EditSession_Impl {
    fn DoEditSession(&self, ec: u32) -> Result<()> {
        guard_result(|| {
            let f = self.f.borrow_mut().take();
            match f {
                Some(f) => f(ec),
                None => Ok(()),
            }
        })
    }
}

// ---- 文本服务的状态与逻辑 ----

struct Core {
    thread_mgr: RefCell<Option<ITfThreadMgr>>,
    client_id: Cell<u32>,
    thread_sink_cookie: Cell<u32>,
    key_sink_advised: Cell<bool>,
    /// 组合的 sink 就是文本服务自己:Activate 时存下,Deactivate 时放掉(解开引用环)。
    comp_sink: RefCell<Option<ITfCompositionSink>>,
    focus_doc: RefCell<Option<ITfDocumentMgr>>,
    last_context: RefCell<Option<ITfContext>>,
    composition: RefCell<Option<ITfComposition>>,
    composition_ctx: RefCell<Option<ITfContext>>,
    window: RefCell<Option<Rc<CandidateWindow>>>,
    proxy: RefCell<ProxyClient>,
    /// 轮询代理推送的定时器 id,0 表示没有。只在组合期间开着。
    push_timer: Cell<usize>,
    /// 轮询正在进行,防止重入。
    polling: Cell<bool>,
    /// 按下时吃了的键,抬起也吃掉,免得应用只看到半截按键。
    eaten_keys: RefCell<HashSet<usize>>,
    /// 最近一次发给代理的光标矩形(屏幕物理像素:左、上、宽、高),没变就不重发。
    last_caret: Cell<Option<(i32, i32, i32, i32)>>,
}

impl Core {
    fn new() -> Rc<Core> {
        Rc::new_cyclic(|weak: &Weak<Core>| Core {
            thread_mgr: RefCell::new(None),
            client_id: Cell::new(0),
            thread_sink_cookie: Cell::new(TF_INVALID_COOKIE),
            key_sink_advised: Cell::new(false),
            comp_sink: RefCell::new(None),
            focus_doc: RefCell::new(None),
            last_context: RefCell::new(None),
            composition: RefCell::new(None),
            composition_ctx: RefCell::new(None),
            window: RefCell::new(None),
            proxy: RefCell::new(ProxyClient::new(weak.as_ptr() as usize as u64)),
            push_timer: Cell::new(0),
            polling: Cell::new(false),
            eaten_keys: RefCell::new(HashSet::new()),
            last_caret: Cell::new(None),
        })
    }

    fn window(&self) -> Option<Rc<CandidateWindow>> {
        self.window.borrow().clone()
    }

    /// 开始轮询代理的推送(已经开着就什么也不做)。组合开始时调用。
    fn start_poll(self: &Rc<Self>) {
        if self.push_timer.get() != 0 {
            return;
        }
        let id = unsafe { SetTimer(None, 0, PUSH_POLL_MS, Some(push_poll_proc)) };
        if id != 0 {
            self.push_timer.set(id);
            PUSH_POLLERS.with(|p| p.borrow_mut().push((id, Rc::downgrade(self))));
        }
    }

    fn stop_poll(&self) {
        let id = self.push_timer.replace(0);
        if id != 0 {
            unsafe {
                let _ = KillTimer(None, id);
            }
            PUSH_POLLERS.with(|p| p.borrow_mut().retain(|(i, _)| *i != id));
        }
    }

    /// 定时器到点:取代理主动推来的帧(候选在后台整合后的更新、组合丢弃),异步应用到当前组合所在的输入框。
    /// 没有组合了就把定时器停掉。代理正被占用(同一线程上有请求在进行)时这一次跳过。
    fn poll_proxy(self: &Rc<Self>) {
        if self.composition.borrow().is_none() && self.composition_ctx.borrow().is_none() {
            self.stop_poll();
            return;
        }
        if self.polling.replace(true) {
            return;
        }
        let effects = match self.proxy.try_borrow_mut() {
            Ok(mut proxy) => proxy.poll(),
            Err(_) => None,
        };
        self.polling.set(false);
        let Some(effects) = effects else { return };
        let Some(ctx) = self.composition_ctx.borrow().clone() else { return };
        self.apply_effects(&ctx, effects, false);
    }

    fn hide_window(&self) {
        if let Some(w) = self.window() {
            w.hide();
        }
    }

    fn activate(
        self: &Rc<Self>,
        thread_mgr: &ITfThreadMgr,
        client_id: u32,
        thread_sink: ITfThreadMgrEventSink,
        key_sink: ITfKeyEventSink,
        comp_sink: ITfCompositionSink,
    ) {
        *self.thread_mgr.borrow_mut() = Some(thread_mgr.clone());
        self.client_id.set(client_id);
        *self.comp_sink.borrow_mut() = Some(comp_sink);
        unsafe {
            if let Ok(source) = thread_mgr.cast::<ITfSource>() {
                if let Ok(cookie) = source.AdviseSink(&ITfThreadMgrEventSink::IID, &thread_sink) {
                    self.thread_sink_cookie.set(cookie);
                }
            }
            if let Ok(keystroke) = thread_mgr.cast::<ITfKeystrokeMgr>() {
                if keystroke.AdviseKeyEventSink(client_id, &key_sink, true).is_ok() {
                    self.key_sink_advised.set(true);
                }
            }
        }
        let weak = Rc::downgrade(self);
        let window = CandidateWindow::new(Box::new(move |row| {
            if let Some(core) = weak.upgrade() {
                guard((), || core.pick_row(row));
            }
        }));
        *self.window.borrow_mut() = Some(Rc::new(window));
        if let Ok(doc) = unsafe { thread_mgr.GetFocus() } {
            *self.focus_doc.borrow_mut() = Some(doc);
            // 激活时输入框已经有焦点(切换输入法):和焦点移进来一样,拼说成为当前输入法,悬浮工具栏显示。
            let _ = self.proxy.borrow_mut().focus(true);
        }
    }

    fn deactivate(self: &Rc<Self>) {
        self.stop_poll();
        self.cancel_composition();
        self.release_focus();
        self.proxy.borrow_mut().close();
        let window = self.window.borrow_mut().take();
        drop(window);
        let tm = self.thread_mgr.borrow_mut().take();
        if let Some(tm) = tm {
            unsafe {
                if self.key_sink_advised.get() {
                    if let Ok(keystroke) = tm.cast::<ITfKeystrokeMgr>() {
                        let _ = keystroke.UnadviseKeyEventSink(self.client_id.get());
                    }
                    self.key_sink_advised.set(false);
                }
                if self.thread_sink_cookie.get() != TF_INVALID_COOKIE {
                    if let Ok(source) = tm.cast::<ITfSource>() {
                        let _ = source.UnadviseSink(self.thread_sink_cookie.get());
                    }
                    self.thread_sink_cookie.set(TF_INVALID_COOKIE);
                }
            }
        }
        *self.focus_doc.borrow_mut() = None;
        *self.last_context.borrow_mut() = None;
        *self.comp_sink.borrow_mut() = None;
        self.client_id.set(0);
    }

    /// 文档焦点换了(切窗口、切输入框):丢掉当前组合,放手会话。
    fn on_doc_focus(self: &Rc<Self>, focus: Option<&ITfDocumentMgr>) {
        let same = {
            let cur = self.focus_doc.borrow();
            match (cur.as_ref(), focus) {
                (Some(a), Some(b)) => a.as_raw() == b.as_raw(),
                (None, None) => true,
                _ => false,
            }
        };
        if !same {
            self.cancel_composition();
            self.release_focus();
            *self.focus_doc.borrow_mut() = focus.cloned();
            self.last_caret.set(None);
            // 焦点进到一个输入框:拼说成为当前输入法,悬浮工具栏显示(失焦时 release_focus 通知收起)。
            if focus.is_some() {
                let _ = self.proxy.borrow_mut().focus(true);
            }
        }
    }

    fn on_composition_terminated(self: &Rc<Self>, composition: Option<&ITfComposition>) {
        // 应用自己结束了组合(例如点了别处):本地状态作废,代理那边的组合也重置。
        let same = match (self.composition.borrow().as_ref(), composition) {
            (Some(a), Some(b)) => a.as_raw() == b.as_raw(),
            _ => false,
        };
        if same {
            *self.composition.borrow_mut() = None;
            *self.composition_ctx.borrow_mut() = None;
            self.stop_poll();
        }
        self.hide_window();
        let _ = self.proxy.borrow_mut().reset();
    }

    fn release_focus(&self) {
        self.hide_window();
        let _ = self.proxy.borrow_mut().focus(false); // 重置组合并放手会话;失败(代理不在)就算了
    }

    fn process_key(self: &Rc<Self>, context: &ITfContext, wp: usize, lp: isize, probe: bool) -> bool {
        let mods = current_mods();
        let keysym = keysym_from_key_with_shift(wp as u32, lp, mods & MOD_SHIFT != 0);
        if keysym == 0 || is_modifier_keysym(keysym) {
            return false; // 不认识的键和单独的修饰键(语音键接入后另议)
        }
        // 这些键代理也会交还应用(见 Connection::on_key),在这里就挡掉,省一次管道往返:
        // 带 Ctrl、Alt、Super 的键;带 Shift 的非符号键(Shift+符号要让代理看到,全角/半角、中文标点要转换它);
        // 没有组合时除字母和符号以外的键(字母开始组合,符号可能被转换)。
        if mods & (MOD_CTRL | MOD_ALT | MOD_SUPER) != 0 || (mods & MOD_SHIFT != 0 && !is_symbol_keysym(keysym)) {
            return false;
        }
        // 虚拟组合(候选卡片在画,应用里没有 TSF 组合)也算在组合中
        let composing = self.composition.borrow().is_some() || self.composition_ctx.borrow().is_some();
        if !composing && !(b'a' as u32..=b'z' as u32).contains(&keysym) && !is_symbol_keysym(keysym) {
            return false;
        }
        *self.last_context.borrow_mut() = Some(context.clone());
        let reply = self.proxy.borrow_mut().key(keysym, mods, false, probe);
        let Some(reply) = reply else { return false };
        if !probe && !reply.effects.is_empty() {
            self.apply_effects(context, reply.effects, true);
        }
        reply.eaten
    }

    fn pick_row(self: &Rc<Self>, row: u32) {
        let Some(ctx) = self.last_context.borrow().clone() else { return };
        let reply = self.proxy.borrow_mut().pick_row(row);
        let Some(reply) = reply else { return };
        if !reply.effects.is_empty() {
            self.apply_effects(&ctx, reply.effects, false);
        }
    }

    fn apply_effects(self: &Rc<Self>, context: &ITfContext, effects: Vec<Effect>, synchronous: bool) -> bool {
        let core = self.clone(); // 异步会话到来时服务可能已被应用放手:闭包持有 Core
        let ctx = context.clone();
        let session = EditSession::new(move |ec| core.apply_in_session(ec, &ctx, effects));
        let flags = TF_ES_READWRITE | if synchronous { TF_ES_SYNC } else { TF_ES_ASYNCDONTCARE };
        match unsafe { context.RequestEditSession(self.client_id.get(), &session, flags) } {
            Ok(inner) => !synchronous || inner.is_ok(),
            Err(_) => false,
        }
    }

    fn apply_in_session(self: &Rc<Self>, ec: u32, context: &ITfContext, effects: Vec<Effect>) -> Result<()> {
        for e in effects {
            match e {
                Effect::Render(state) => self.show_composition(ec, context, &state)?,
                Effect::Commit(text) => self.commit_text(ec, context, &widen(&text))?,
            }
        }
        Ok(())
    }

    /// 上屏:有组合就把预编辑换成文字并结束组合;没有组合就在选区处插入。光标落在文字之后。
    fn commit_text(self: &Rc<Self>, ec: u32, context: &ITfContext, text: &[u16]) -> Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        let composition = self.composition.borrow().clone();
        let range = unsafe {
            if let Some(comp) = &composition {
                let range = comp.GetRange()?;
                range.SetText(ec, 0, text)?;
                range
            } else {
                let insert: ITfInsertAtSelection = context.cast()?;
                insert.InsertTextAtSelection(ec, INSERT_TEXT_AT_SELECTION_FLAGS(0), text)?
            }
        };
        unsafe {
            let _ = range.Collapse(ec, TF_ANCHOR_END);
            set_caret(ec, context, &range);
        }
        if composition.is_some() {
            let _ = self.end_composition(ec, false);
        }
        Ok(())
    }

    /// 显示或更新组合(预编辑)和候选窗;composing 为假就收掉。
    fn show_composition(self: &Rc<Self>, ec: u32, context: &ITfContext, state: &RenderState) -> Result<()> {
        if !state.composing {
            if self.composition.borrow().is_some() {
                let _ = self.end_composition(ec, true);
            }
            // 虚拟组合(下面的卡片模式)没有 TSF 组合,只留了上下文和轮询
            *self.composition_ctx.borrow_mut() = None;
            self.stop_poll();
            self.hide_window();
            return Ok(());
        }
        if state.card {
            // 界面辅助进程的候选卡片在画:应用里不放任何组合文字(Win32 的编辑框还会立刻结束空组合,
            // 把代理那边的组合也重置掉)。组合只存在于代理:这里只记着输入框,继续轮询代理的推送,
            // 上屏时没有组合就在插入点插入。卡片回退到系统界面时(card 变假)再从插入点起一个真的组合。
            if self.composition.borrow().is_some() {
                let _ = self.end_composition(ec, true);
            }
            *self.composition_ctx.borrow_mut() = Some(context.clone());
            self.start_poll();
            if let Some(window) = self.window() {
                window.hide();
            }
            unsafe { self.report_selection_caret(ec, context) };
            return Ok(());
        }
        let preedit = widen(&state.preedit);
        unsafe {
            if self.composition.borrow().is_none() {
                let insert: ITfInsertAtSelection = context.cast()?;
                let at = insert.InsertTextAtSelection(ec, TF_IAS_QUERYONLY, &[])?;
                let cc: ITfContextComposition = context.cast()?;
                let sink = self.comp_sink.borrow().clone().ok_or_else(|| windows::core::Error::from(E_FAIL))?;
                let comp = cc.StartComposition(ec, &at, &sink)?;
                *self.composition.borrow_mut() = Some(comp);
                *self.composition_ctx.borrow_mut() = Some(context.clone());
                self.start_poll(); // 组合期间轮询代理推来的候选更新和组合丢弃
            }
            let comp = self.composition.borrow().clone().ok_or_else(|| windows::core::Error::from(E_FAIL))?;
            let range = comp.GetRange()?;
            range.SetText(ec, 0, &preedit)?;

            // 编辑光标放在预编辑里 cursor 的位置。
            if let Ok(caret) = range.Clone() {
                let mut moved = 0i32;
                let _ = caret.Collapse(ec, TF_ANCHOR_START);
                let _ = caret.ShiftStart(ec, utf16_offset(&state.preedit, state.cursor), &mut moved, std::ptr::null());
                let _ = caret.Collapse(ec, TF_ANCHOR_START);
                set_caret(ec, context, &caret);
            }

            // 组合文字的屏幕位置。取不到(应用不支持)就没有候选窗,拼音仍然在预编辑里。
            let mut rc = windows::Win32::Foundation::RECT::default();
            let mut clipped = BOOL(0);
            let located = context.GetActiveView().and_then(|view| {
                let r = view.GetTextExt(ec, &range, &mut rc, &mut clipped);
                if r.is_err() {
                    return r; // 空范围有的应用报不出位置:下面退到选区
                }
                self.report_caret(&view, &rc);
                Ok(())
            });
            if located.is_err() {
                self.report_selection_caret(ec, context);
            }
            if let Some(window) = self.window() {
                if located.is_ok() {
                    window.show(&state.candidates, state.highlight, rc.left, rc.bottom + 2);
                } else {
                    window.hide();
                }
            }
        }
        Ok(())
    }

    /// 把光标矩形(屏幕坐标)转成物理像素发给代理,候选卡片按它摆放。没变就不发。
    /// 应用不是 DPI 感知的时候,TSF 给的是虚拟化后的坐标,要先转回物理像素。
    unsafe fn report_caret(&self, view: &ITfContextView, rc: &RECT) {
        let hwnd = view.GetWnd().ok();
        let mut top_left = POINT { x: rc.left, y: rc.top };
        let mut bottom_right = POINT { x: rc.right, y: rc.bottom };
        if let Some(h) = hwnd {
            let _ = windows::Win32::UI::HiDpi::LogicalToPhysicalPointForPerMonitorDPI(Some(h), &mut top_left);
            let _ = windows::Win32::UI::HiDpi::LogicalToPhysicalPointForPerMonitorDPI(Some(h), &mut bottom_right);
        }
        let sent = (top_left.x, top_left.y, (bottom_right.x - top_left.x).max(1), (bottom_right.y - top_left.y).max(1));
        if self.last_caret.get() == Some(sent) {
            return;
        }
        self.last_caret.set(Some(sent));
        if let Ok(mut proxy) = self.proxy.try_borrow_mut() {
            proxy.caret(sent.0, sent.1, sent.2, sent.3);
        }
    }

    /// 组合范围报不出位置时,用选区(插入点)的位置。
    unsafe fn report_selection_caret(&self, ec: u32, context: &ITfContext) {
        let mut sel = [TF_SELECTION::default()];
        let mut fetched = 0u32;
        if context.GetSelection(ec, TF_DEFAULT_SELECTION, &mut sel, &mut fetched).is_err() || fetched == 0 {
            return;
        }
        let Some(range) = sel[0].range.take() else { return };
        let Ok(view) = context.GetActiveView() else { return };
        let mut rc = RECT::default();
        let mut clipped = BOOL(0);
        if view.GetTextExt(ec, &range, &mut rc, &mut clipped).is_ok() {
            self.report_caret(&view, &rc);
        }
    }

    fn end_composition(&self, ec: u32, remove_text: bool) -> Result<()> {
        let comp = self.composition.borrow_mut().take();
        *self.composition_ctx.borrow_mut() = None;
        self.stop_poll();
        let Some(comp) = comp else { return Ok(()) };
        unsafe {
            if remove_text {
                if let Ok(range) = comp.GetRange() {
                    let _ = range.SetText(ec, 0, &[]);
                }
            }
            comp.EndComposition(ec)
        }
    }

    /// 失焦或停用时丢弃还在的组合:删掉预编辑文字。此刻不一定在回调里能同步请求会话,所以用异步。
    fn cancel_composition(&self) {
        let comp = self.composition.borrow_mut().take();
        let ctx = self.composition_ctx.borrow_mut().take();
        self.stop_poll();
        let (Some(comp), Some(ctx)) = (comp, ctx) else { return };
        let session = EditSession::new(move |ec| unsafe {
            if let Ok(range) = comp.GetRange() {
                let _ = range.SetText(ec, 0, &[]);
            }
            comp.EndComposition(ec)
        });
        let _ = unsafe { ctx.RequestEditSession(self.client_id.get(), &session, TF_ES_READWRITE | TF_ES_ASYNCDONTCARE) };
    }
}

unsafe fn set_caret(ec: u32, context: &ITfContext, range: &ITfRange) {
    let sel = TF_SELECTION {
        range: std::mem::ManuallyDrop::new(Some(range.clone())),
        style: TF_SELECTIONSTYLE { ase: TF_AE_NONE, fInterimChar: BOOL(0) },
    };
    let _ = context.SetSelection(ec, &[sel.clone()]);
    drop(std::mem::ManuallyDrop::into_inner(sel.range));
}

// ---- COM 对象 ----

#[implement(ITfTextInputProcessorEx, ITfThreadMgrEventSink, ITfKeyEventSink, ITfCompositionSink)]
pub struct TextService {
    core: Sta<Rc<Core>>,
}

impl TextService {
    pub fn new() -> Self {
        crate::com::OBJECTS.fetch_add(1, Ordering::SeqCst);
        TextService { core: Sta(Core::new()) }
    }
}

impl Drop for TextService {
    fn drop(&mut self) {
        crate::com::OBJECTS.fetch_sub(1, Ordering::SeqCst);
    }
}

impl ITfTextInputProcessor_Impl for TextService_Impl {
    fn Activate(&self, ptim: Ref<ITfThreadMgr>, tid: u32) -> Result<()> {
        self.ActivateEx(ptim, tid, 0)
    }
    fn Deactivate(&self) -> Result<()> {
        guard_result(|| {
            self.core.deactivate();
            Ok(())
        })
    }
}

impl ITfTextInputProcessorEx_Impl for TextService_Impl {
    fn ActivateEx(&self, ptim: Ref<ITfThreadMgr>, tid: u32, _flags: u32) -> Result<()> {
        guard_result(|| {
            let tm = ptim.ok()?;
            let obj = self.to_object();
            self.core.activate(tm, tid, obj.to_interface(), obj.to_interface(), obj.to_interface());
            Ok(())
        })
    }
}

impl ITfThreadMgrEventSink_Impl for TextService_Impl {
    fn OnInitDocumentMgr(&self, _pdim: Ref<ITfDocumentMgr>) -> Result<()> {
        Ok(())
    }
    fn OnUninitDocumentMgr(&self, _pdim: Ref<ITfDocumentMgr>) -> Result<()> {
        Ok(())
    }
    fn OnSetFocus(&self, pdimfocus: Ref<ITfDocumentMgr>, _pdimprevfocus: Ref<ITfDocumentMgr>) -> Result<()> {
        guard_result(|| {
            self.core.on_doc_focus(pdimfocus.as_ref());
            Ok(())
        })
    }
    fn OnPushContext(&self, _pic: Ref<ITfContext>) -> Result<()> {
        Ok(())
    }
    fn OnPopContext(&self, _pic: Ref<ITfContext>) -> Result<()> {
        Ok(())
    }
}

impl ITfKeyEventSink_Impl for TextService_Impl {
    fn OnSetFocus(&self, foreground: BOOL) -> Result<()> {
        guard_result(|| {
            if !foreground.as_bool() {
                self.core.cancel_composition();
                self.core.release_focus();
            }
            Ok(())
        })
    }
    fn OnTestKeyDown(&self, pic: Ref<ITfContext>, wparam: WPARAM, lparam: LPARAM) -> Result<BOOL> {
        guard_result(|| {
            let ate = match pic.as_ref() {
                Some(ctx) => self.core.process_key(ctx, wparam.0, lparam.0, true),
                None => false,
            };
            Ok(BOOL(ate as i32))
        })
        .or(Ok(BOOL(0)))
    }
    fn OnKeyDown(&self, pic: Ref<ITfContext>, wparam: WPARAM, lparam: LPARAM) -> Result<BOOL> {
        guard_result(|| {
            let ate = match pic.as_ref() {
                Some(ctx) => self.core.process_key(ctx, wparam.0, lparam.0, false),
                None => false,
            };
            if ate {
                self.core.eaten_keys.borrow_mut().insert(wparam.0);
            }
            Ok(BOOL(ate as i32))
        })
        .or(Ok(BOOL(0)))
    }
    // 抬起:按下时吃了的键,抬起也吃掉,免得应用只看到半截按键。
    fn OnTestKeyUp(&self, _pic: Ref<ITfContext>, wparam: WPARAM, _lparam: LPARAM) -> Result<BOOL> {
        Ok(BOOL(guard(false, || self.core.eaten_keys.borrow().contains(&wparam.0)) as i32))
    }
    fn OnKeyUp(&self, _pic: Ref<ITfContext>, wparam: WPARAM, _lparam: LPARAM) -> Result<BOOL> {
        Ok(BOOL(guard(false, || self.core.eaten_keys.borrow_mut().remove(&wparam.0)) as i32))
    }
    fn OnPreservedKey(&self, _pic: Ref<ITfContext>, _rguid: *const GUID) -> Result<BOOL> {
        Ok(BOOL(0))
    }
}

impl ITfCompositionSink_Impl for TextService_Impl {
    fn OnCompositionTerminated(&self, _ecwrite: u32, pcomposition: Ref<ITfComposition>) -> Result<()> {
        guard_result(|| {
            self.core.on_composition_terminated(pcomposition.as_ref());
            Ok(())
        })
    }
}
