//! 把 libime 的 `PinyinContext` 接到拼说的 [`Ime`] 接口上。
//!
//! - 一个进程里一份 `PinyinIME`(系统词库、语言模型和内存里的输入历史),每个拼说会话一个 `PinyinContext`。
//!   libime 不是线程安全的,所有访问放在一把锁里。
//! - 部分选词:libime 把已选文字留在预编辑开头(和 librime 一样),所以 `ImeContext::sel_start` 报已选文字的字节数,
//!   协议层据此"当场上屏已选文字、清空、重放剩余拼音"。整段选完时本层学习、清空并把整句交给 `take_commit`。
//! - 预编辑用拼音分词形式(`ni hao`),协议层把空格换成撇号。
//! - 学习只在进程内存里(`learn()`),不落盘:没有用户词库持久化(见 README 的已知缺口)。
//! - 隐私:预编辑、候选、上屏文字不写日志。

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use pinshuo_backend_wanxiang::keymap::{XK_BACKSPACE, XK_ESCAPE, XK_RETURN};
use pinshuo_backend_wanxiang::{Ime, ImeContext, SoftwareInfo};

use crate::ffi::{Context, Shim};

/// 每次最多交给协议层的候选数。
const MAX_CANDIDATES: usize = 100;
/// libime 没有"页大小"概念,按拼说协议的默认值报。
const PAGE_SIZE: u32 = 5;

struct Slot {
    ctx: Context,
    /// 已上屏、还没被 `take_commit` 取走的文字。
    commit: Option<String>,
}

struct Inner {
    // 字段顺序即释放顺序:会话(上下文)先于 `Shim`(PinyinIME)释放。
    sessions: HashMap<u64, Slot>,
    next_id: u64,
    shim: Shim,
}

pub struct LibimeIme {
    inner: Mutex<Inner>,
    /// 输入法软件的信息(镜像构建时写下的发行版包版本),写进能力声明。
    software: SoftwareInfo,
}

impl LibimeIme {
    /// 载入系统词库(`sc.dict`)和语言模型(`zh_CN.lm`)。
    pub fn open(dict_path: &str, lm_path: &str) -> Result<Self, String> {
        Ok(Self {
            inner: Mutex::new(Inner {
                sessions: HashMap::new(),
                next_id: 1,
                shim: Shim::open(dict_path, lm_path)?,
            }),
            software: SoftwareInfo::default(),
        })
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

impl Ime for LibimeIme {
    fn software_info(&self) -> SoftwareInfo {
        self.software.clone()
    }

    fn create_session(&self) -> Option<u64> {
        let mut inner = self.lock();
        let ctx = inner.shim.new_context()?;
        let id = inner.next_id;
        inner.next_id += 1;
        inner.sessions.insert(id, Slot { ctx, commit: None });
        Some(id)
    }

    fn destroy_session(&self, id: u64) {
        self.lock().sessions.remove(&id);
    }

    fn process_key(&self, id: u64, keycode: u32, _mask: u32) -> bool {
        let mut inner = self.lock();
        let Some(slot) = inner.sessions.get_mut(&id) else {
            return false;
        };
        match keycode {
            // 小写字母和音节分隔符(撇号)进组合。拼说的后端协议只发这些。
            0x61..=0x7a | 0x27 => slot.ctx.type_text(&(keycode as u8 as char).to_string()),
            XK_BACKSPACE if !slot.ctx.is_empty() => slot.ctx.backspace(),
            XK_ESCAPE if !slot.ctx.is_empty() => {
                slot.ctx.clear();
                true
            }
            // 回车:原样上屏拼音(和 librime 的行为一致)。撇号和空格不留。
            XK_RETURN if !slot.ctx.is_empty() => {
                let (preedit, _) = slot.ctx.preedit();
                slot.commit = Some(preedit.chars().filter(|c| c.is_ascii_alphabetic()).collect());
                slot.ctx.clear();
                true
            }
            _ => false,
        }
    }

    fn take_commit(&self, id: u64) -> Option<String> {
        self.lock().sessions.get_mut(&id)?.commit.take().filter(|t| !t.is_empty())
    }

    fn context(&self, id: u64) -> Option<ImeContext> {
        let mut inner = self.lock();
        let slot = inner.sessions.get_mut(&id)?;
        if slot.ctx.is_empty() {
            return Some(ImeContext::default());
        }
        let (preedit, cursor) = slot.ctx.preedit();
        Some(ImeContext {
            preedit,
            cursor: cursor as u32,
            sel_start: slot.ctx.selected_len() as u32,
            page_size: PAGE_SIZE,
            composing: true,
            candidates: slot.ctx.candidates(MAX_CANDIDATES),
        })
    }

    fn select(&self, id: u64, index: usize) -> bool {
        let mut inner = self.lock();
        let Some(slot) = inner.sessions.get_mut(&id) else {
            return false;
        };
        match slot.ctx.select(index) {
            None => false,
            Some(None) => true,
            Some(Some(text)) => {
                slot.commit.get_or_insert_with(String::new).push_str(&text);
                true
            }
        }
    }

    fn clear(&self, id: u64) {
        if let Some(slot) = self.lock().sessions.get_mut(&id) {
            slot.ctx.clear();
            slot.commit = None;
        }
    }
}
