//! 把青简的 `Engine` 接到拼说的 [`Ime`] 接口上。
//!
//! - 一个进程里只有一个 `Engine`(词库和学习数据只有一份),每个拼说会话是一份 `EngineSession`;
//!   每次操作先 `swap_session` 换进来、做完再换出去。`Engine` 是 `Send` 不是 `Sync`,所以整个放在一把锁里。
//! - 选词时关掉 `hold_selections`:候选比输入短(`kaifazhe` 选了"开发")时,青简立刻返回选中的文字,
//!   剩余拼音留在它的缓冲区。这正是拼说协议要的"部分选词当场上屏、剩余拼音留在组合里",
//!   所以 `ImeContext::sel_start` 恒为 0,协议层不需要走"取出已选文字再重放"的那条路。
//! - 隐私:预编辑、候选、上屏文字不写日志。

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use pinshuo_backend_wanxiang::keymap::{XK_BACKSPACE, XK_ESCAPE, XK_RETURN};
use pinshuo_backend_wanxiang::{Ime, ImeContext, SoftwareInfo};
use qingjian_core::{Backspace, Engine, EngineSession};

/// 每次最多交给协议层的候选数。青简自己的查询最多给 500 个,拼说的页大小是 5,取一百个绰绰有余。
const MAX_CANDIDATES: usize = 100;
/// 青简里的页大小由前端决定,这里按拼说协议的默认值报。
const PAGE_SIZE: u32 = 5;

struct Slot {
    session: EngineSession,
    /// 已上屏、还没被 `take_commit` 取走的文字。
    commit: Option<String>,
}

struct Inner {
    engine: Engine,
    next_id: u64,
    sessions: HashMap<u64, Slot>,
}

pub struct QingjianIme {
    inner: Mutex<Inner>,
    /// 输入法软件的信息(青简源码的提交、词库文件),写进能力声明。
    software: SoftwareInfo,
}

impl QingjianIme {
    pub fn new(mut engine: Engine) -> Self {
        // 见模块说明:选词后剩余拼音留在缓冲区,选中的文字立刻返回。
        engine.set_hold_selections(false);
        Self {
            inner: Mutex::new(Inner {
                engine,
                next_id: 1,
                sessions: HashMap::new(),
            }),
            software: SoftwareInfo::default(),
        }
    }

    /// 带上输入法软件的信息,写进能力声明的 `software.pinshuo.dev/*`。
    pub fn with_software(mut self, software: SoftwareInfo) -> Self {
        self.software = software;
        self
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Inner {
    /// 把会话 `id` 换进引擎,执行 `f`,再换出去。会话不存在时返回 `None`。
    fn with_session<R>(&mut self, id: u64, f: impl FnOnce(&mut Engine, &mut Option<String>) -> R) -> Option<R> {
        let slot = self.sessions.get_mut(&id)?;
        self.engine.swap_session(&mut slot.session);
        let out = f(&mut self.engine, &mut slot.commit);
        self.engine.swap_session(&mut slot.session);
        Some(out)
    }
}

impl Ime for QingjianIme {
    fn software_info(&self) -> SoftwareInfo {
        self.software.clone()
    }

    fn create_session(&self) -> Option<u64> {
        let mut inner = self.lock();
        let id = inner.next_id;
        inner.next_id += 1;
        inner.sessions.insert(
            id,
            Slot {
                session: EngineSession::default(),
                commit: None,
            },
        );
        Some(id)
    }

    fn destroy_session(&self, id: u64) {
        self.lock().sessions.remove(&id);
    }

    fn process_key(&self, id: u64, keycode: u32, _mask: u32) -> bool {
        self.lock()
            .with_session(id, |engine, commit| match keycode {
                // 小写字母进组合。大写和其他可打印字符青简有自己的规则(英文直输、标点),拼说的后端协议只发字母。
                0x61..=0x7a => {
                    engine.push(keycode as u8 as char);
                    true
                }
                XK_BACKSPACE if !engine.composition().is_empty() => {
                    matches!(engine.backspace(false), Backspace::Deleted | Backspace::Held)
                }
                XK_ESCAPE if !engine.composition().is_empty() => {
                    engine.clear();
                    true
                }
                // 回车:原样上屏拼音(和 librime 的行为一致)。
                XK_RETURN if !engine.composition().is_empty() => {
                    *commit = Some(engine.take_raw());
                    true
                }
                _ => false,
            })
            .unwrap_or(false)
    }

    fn take_commit(&self, id: u64) -> Option<String> {
        self.lock().sessions.get_mut(&id)?.commit.take().filter(|t| !t.is_empty())
    }

    fn context(&self, id: u64) -> Option<ImeContext> {
        self.lock().with_session(id, |engine, _| {
            let composition = engine.composition();
            if composition.is_empty() {
                return ImeContext::default();
            }
            let preedit = composition.text().to_string();
            let cursor = composition.cursor() as u32;
            let candidates = match engine.query() {
                Ok(query) => query
                    .candidates
                    .items
                    .into_iter()
                    .take(MAX_CANDIDATES)
                    .map(|c| c.text)
                    .collect(),
                // 解析失败(例如全是不认识的字母):没有候选,组合仍然存在,让用户退格。
                Err(_) => Vec::new(),
            };
            ImeContext {
                preedit,
                cursor,
                sel_start: 0,
                page_size: PAGE_SIZE,
                composing: true,
                candidates,
            }
        })
    }

    fn select(&self, id: u64, index: usize) -> bool {
        self.lock()
            .with_session(id, |engine, commit| {
                let Ok(query) = engine.query() else {
                    return false;
                };
                let Some(candidate) = query.candidates.items.into_iter().take(MAX_CANDIDATES).nth(index) else {
                    return false;
                };
                let text = engine.commit(&candidate);
                if !text.is_empty() {
                    // 部分选词时是这一次选中的文字;整段选完时是连同前面留着的一起(hold 关了,所以就是这一次的)。
                    commit.get_or_insert_with(String::new).push_str(&text);
                }
                true
            })
            .unwrap_or(false)
    }

    fn clear(&self, id: u64) {
        let _ = self.lock().with_session(id, |engine, commit| {
            engine.clear();
            *commit = None;
        });
    }
}
