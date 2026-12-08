//! 一个输入上下文在 Gateway 上的会话:会话 id 的打开、遗忘和关闭,以及拼音和语音之间要互相知道的几个标志。
//! 对应 C++ 的 `gateway-session.*`。
//!
//! 这一层不依赖任何输入法框架(fcitx5、IBus 都用它)。拼音和语音共用同一个 [`GatewaySession`]:Gateway 的拼音与语音互斥
//! 发生在同一个会话内部(决策 0004),所以同一输入上下文里的两个能力不能各开一个会话。
//!
//! 拼音和语音是两个互相独立的控制器,它们之间没有别的通道,所以"拼音有没有组合"、"语音是否进行中"这两个互斥所需的
//! 事实也放在这里。两个控制器通过 [`SessionTable`] 按输入上下文拿到同一个对象。
//!
//! 线程:所有方法都在框架的主线程上调用(`Rc`、`Cell`,不是 `Send`)。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use crate::client::Client;

/// 收到的是只含方法名与状态码的短说明(不含识别文字和拼音),由适配层写进框架自己的日志。
pub type WarnFn = Rc<dyn Fn(&str)>;

pub struct GatewaySession {
    client: Rc<Client>,
    warn: WarnFn,
    /// 空表示没有打开的会话。
    id: RefCell<String>,
    users: Cell<i32>,
    pinyin_composing: Cell<bool>,
    voice_active: Cell<bool>,
    panel_epoch: Cell<u64>,
}

impl GatewaySession {
    pub fn new(client: Rc<Client>, warn: WarnFn) -> Self {
        Self {
            client,
            warn,
            id: RefCell::new(String::new()),
            users: Cell::new(0),
            pinyin_composing: Cell::new(false),
            voice_active: Cell::new(false),
            panel_epoch: Cell::new(0),
        }
    }

    pub fn client(&self) -> &Rc<Client> {
        &self.client
    }

    /// 当前会话 id;没有会话时是空串。
    pub fn id(&self) -> String {
        self.id.borrow().clone()
    }

    pub fn is_open(&self) -> bool {
        !self.id.borrow().is_empty()
    }

    /// 还没有会话就打开一个。失败返回 `false`(已通过 `warn` 记录)。
    pub fn ensure_open(&self) -> bool {
        if self.is_open() {
            return true;
        }
        match self.client.open_session() {
            Ok(id) => {
                *self.id.borrow_mut() = id;
                true
            }
            Err(failure) => {
                (self.warn)(&format!("pinshuo: {}", failure.detail));
                false
            }
        }
    }

    /// Gateway 不再认得这个会话(`UNKNOWN_SESSION`):只忘掉 id,不发请求。下一次 `ensure_open` 会重新打开。
    pub fn forget(&self) {
        self.id.borrow_mut().clear();
    }

    /// 关闭会话。`reset_pinyin_first` 为真时先 `PinyinReset`(组合还在),再 `CloseSession`;Gateway 会一并释放语音。
    /// 没有会话时什么也不做。只有一个使用者时直接用它;有多个使用者时用 [`SessionLease`],由最后一个放手的关闭。
    pub fn close(&self, reset_pinyin_first: bool) {
        let id = self.id();
        if id.is_empty() {
            return;
        }
        if reset_pinyin_first {
            if let Err(failure) = self.client.pinyin_reset(&id) {
                (self.warn)(&format!("pinshuo: {}", failure.detail));
            }
        }
        if let Err(failure) = self.client.close_session(&id) {
            (self.warn)(&format!("pinshuo: {}", failure.detail));
        }
        self.id.borrow_mut().clear();
    }

    /// 使用者计数。[`SessionLease`] 是它的 RAII 包装:最后一个使用者放手时关闭会话(不带 `PinyinReset`,
    /// 拼音一侧在放手前自己重置组合)。
    pub fn retain(&self) {
        self.users.set(self.users.get() + 1);
    }

    pub fn release(&self) {
        if self.users.get() <= 0 {
            return;
        }
        self.users.set(self.users.get() - 1);
        if self.users.get() == 0 {
            self.close(false);
        }
    }

    pub fn users(&self) -> i32 {
        self.users.get()
    }

    /// 拼音有组合。拼音一侧写,语音一侧读:组合中语音键交还应用(Gateway 也会拒绝:`PINYIN_COMPOSING`)。
    pub fn pinyin_composing(&self) -> bool {
        self.pinyin_composing.get()
    }

    pub fn set_pinyin_composing(&self, composing: bool) {
        self.pinyin_composing.set(composing);
    }

    /// 语音段进行中。语音一侧写,拼音一侧读:语音中拼音键不处理(Gateway 也会拒绝:`SPEECH_IN_PROGRESS`)。
    pub fn voice_active(&self) -> bool {
        self.voice_active.get()
    }

    pub fn set_voice_active(&self, active: bool) {
        self.voice_active.set(active);
    }

    /// 输入面板的"版本":拼音每次重画面板都加一。语音记下自己画短提示时的版本,版本变了说明面板已被拼音重画,
    /// 提示不再有效。
    pub fn panel_epoch(&self) -> u64 {
        self.panel_epoch.get()
    }

    pub fn bump_panel_epoch(&self) {
        self.panel_epoch.set(self.panel_epoch.get() + 1);
    }
}

/// 一个使用者对会话的占用。`acquire()` 幂等;`reset()` 或销毁时放手,最后一个放手的关闭会话。
pub struct SessionLease {
    session: Rc<GatewaySession>,
    held: Cell<bool>,
}

impl SessionLease {
    pub fn new(session: Rc<GatewaySession>) -> Self {
        Self {
            session,
            held: Cell::new(false),
        }
    }

    pub fn acquire(&self) {
        if self.held.get() {
            return;
        }
        self.session.retain();
        self.held.set(true);
    }

    pub fn reset(&self) {
        if !self.held.replace(false) {
            return;
        }
        self.session.release();
    }

    pub fn held(&self) -> bool {
        self.held.get()
    }
}

impl Drop for SessionLease {
    fn drop(&mut self) {
        self.reset();
    }
}

thread_local! {
    static SESSIONS: RefCell<HashMap<usize, Weak<GatewaySession>>> = RefCell::new(HashMap::new());
}

/// 按输入上下文共享会话。`key` 是框架给的、在输入上下文存活期间唯一的值(fcitx5 用 `InputContext` 的地址,
/// IBus 用引擎对象的地址)。同一个 key 的所有使用者拿到同一个 `GatewaySession`;所有使用者都放手销毁后,表里的项自然失效。
///
/// 表在主线程的线程局部变量里:框架的所有回调都在同一个主线程上,所以进程里同一个核心的两个控制器看到同一张表。
pub struct SessionTable;

impl SessionTable {
    /// 取这个 `key` 的会话;还没有就用 `client` 和 `warn` 新建一个(不打开)。已有会话时 `client` 和 `warn` 被忽略。
    pub fn acquire(key: usize, client: &Rc<Client>, warn: &WarnFn) -> Rc<GatewaySession> {
        SESSIONS.with(|table| {
            let mut table = table.borrow_mut();
            // 顺手清掉已经失效的项,表不会无限增长;key 被新的输入上下文复用时也不会拿到旧会话。
            table.retain(|_, weak| weak.strong_count() > 0);
            if let Some(existing) = table.get(&key).and_then(Weak::upgrade) {
                return existing;
            }
            let created = Rc::new(GatewaySession::new(client.clone(), warn.clone()));
            table.insert(key, Rc::downgrade(&created));
            created
        })
    }

    /// 表里还活着的会话数(测试和诊断用)。
    pub fn live_sessions() -> usize {
        SESSIONS.with(|table| {
            table
                .borrow()
                .values()
                .filter(|weak| weak.strong_count() > 0)
                .count()
        })
    }
}
