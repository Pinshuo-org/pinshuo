//! 测试用的输入法替身:确定、同步,按 librime 的会话语义行事,不依赖 librime 和万象数据。
//!
//! 复刻的 librime 行为(都是在真实 librime 加万象上实测过的):
//! - 部分选词不上屏:选中的候选留在组合里,预编辑变成"已选文字加剩余拼音";最后一次选词才上屏全部文字。
//! - 部分选词之后退格,撤销最近一次选词。
//! - 回车上屏原始拼音(不是候选)。
//! - Esc 清空组合,不上屏;没有组合时按键不被处理。

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use crate::ime::{Ime, ImeContext};
use crate::keymap::{XK_BACKSPACE, XK_ESCAPE, XK_RETURN};

/// 小词表:(拼音, 候选)。整段匹配的排前面,之后是最长真前缀的。
const ENTRIES: &[(&str, &[&str])] = &[
    ("ni", &["你", "尼", "泥", "呢", "拟", "逆", "倪"]),
    ("hao", &["好", "号", "豪", "毫"]),
    ("nihao", &["你好", "拟好"]),
    ("ma", &["吗", "马", "码", "妈"]),
    ("haoma", &["号码", "好吗"]),
    ("nihaoma", &["你好吗", "你号码"]),
    ("shi", &["是", "十", "时", "事", "市", "实", "室"]),
];

#[derive(Default)]
struct Session {
    /// 用户敲进来的全部字母。
    input: String,
    /// 已选的候选:(文字, 它消耗的字母数)。
    selected: Vec<(String, usize)>,
    commit: Option<String>,
}

impl Session {
    fn consumed(&self) -> usize {
        self.selected.iter().map(|(_, n)| n).sum()
    }

    fn remaining(&self) -> &str {
        &self.input[self.consumed()..]
    }

    fn composing(&self) -> bool {
        !self.input.is_empty()
    }

    /// 剩余拼音的候选:(文字, 消耗的字母数)。
    fn candidates(&self) -> Vec<(String, usize)> {
        let rest = self.remaining();
        let mut out = Vec::new();
        if let Some((_, texts)) = ENTRIES.iter().find(|(k, _)| *k == rest) {
            out.extend(texts.iter().map(|t| (t.to_string(), rest.len())));
        }
        for end in (1..rest.len()).rev() {
            if let Some((_, texts)) = ENTRIES.iter().find(|(k, _)| *k == &rest[..end]) {
                out.extend(texts.iter().map(|t| (t.to_string(), end)));
                break;
            }
        }
        out
    }
}

struct State {
    next_id: u64,
    sessions: HashMap<u64, Session>,
    /// 为真时 `create_session` 失败,用来测"建不起会话"。
    fail_create: bool,
}

pub struct MockIme {
    state: Mutex<State>,
}

impl Default for MockIme {
    fn default() -> Self {
        Self::new()
    }
}

impl MockIme {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(State {
                next_id: 1,
                sessions: HashMap::new(),
                fail_create: false,
            }),
        }
    }

    /// 让之后的 `create_session` 失败(`true`)或恢复正常(`false`)。
    pub fn set_fail_create(&self, fail: bool) {
        self.lock().fail_create = fail;
    }

    /// 现存的会话数,测试里用来核对淘汰和销毁。
    pub fn session_count(&self) -> usize {
        self.lock().sessions.len()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Ime for MockIme {
    fn create_session(&self) -> Option<u64> {
        let mut st = self.lock();
        if st.fail_create {
            return None;
        }
        let id = st.next_id;
        st.next_id += 1;
        st.sessions.insert(id, Session::default());
        Some(id)
    }

    fn destroy_session(&self, id: u64) {
        self.lock().sessions.remove(&id);
    }

    fn process_key(&self, id: u64, keycode: u32, _mask: u32) -> bool {
        let mut st = self.lock();
        let Some(s) = st.sessions.get_mut(&id) else {
            return false;
        };
        match keycode {
            0x61..=0x7a => {
                s.input.push(keycode as u8 as char);
                true
            }
            XK_BACKSPACE if s.composing() => {
                if s.selected.pop().is_none() {
                    // 没有已选的候选:删最后一个字母。
                    s.input.pop();
                }
                true
            }
            XK_ESCAPE if s.composing() => {
                *s = Session::default();
                true
            }
            XK_RETURN if s.composing() => {
                s.commit = Some(std::mem::take(&mut s.input));
                s.selected.clear();
                true
            }
            _ => false,
        }
    }

    fn take_commit(&self, id: u64) -> Option<String> {
        self.lock().sessions.get_mut(&id).and_then(|s| s.commit.take())
    }

    fn context(&self, id: u64) -> Option<ImeContext> {
        let st = self.lock();
        let s = st.sessions.get(&id)?;
        if !s.composing() {
            return Some(ImeContext::default());
        }
        let mut preedit: String = s.selected.iter().map(|(t, _)| t.as_str()).collect();
        let sel_start = preedit.len() as u32;
        preedit.push_str(s.remaining());
        Some(ImeContext {
            cursor: preedit.len() as u32,
            sel_start,
            preedit,
            page_size: 5,
            composing: true,
            candidates: s.candidates().into_iter().map(|(t, _)| t).collect(),
        })
    }

    fn select(&self, id: u64, index: usize) -> bool {
        let mut st = self.lock();
        let Some(s) = st.sessions.get_mut(&id) else {
            return false;
        };
        if !s.composing() {
            return false;
        }
        let Some((text, consumed)) = s.candidates().into_iter().nth(index) else {
            return false;
        };
        s.selected.push((text, consumed));
        if s.remaining().is_empty() {
            let all: String = s.selected.iter().map(|(t, _)| t.as_str()).collect();
            *s = Session::default();
            s.commit = Some(all);
        }
        true
    }

    fn clear(&self, id: u64) {
        if let Some(s) = self.lock().sessions.get_mut(&id) {
            *s = Session::default();
        }
    }
}
