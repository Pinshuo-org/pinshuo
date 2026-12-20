//! Test double for the IME: deterministic and synchronous, behaves according to librime's session semantics, and does not depend on librime or Wanxiang data.
//!
//! Reproduced librime behavior (each measured on real librime with Wanxiang):
//! - Partial selection does not commit: the chosen candidate stays in the composition, and the preedit becomes "chosen text plus remaining pinyin"; only the last selection commits all the text.
//! - Backspace after a partial selection undoes the most recent selection.
//! - Enter commits the raw pinyin (not a candidate).
//! - Esc clears the composition without committing; when there is no composition, the key is not handled.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use crate::ime::{Ime, ImeContext};
use crate::keymap::{XK_BACKSPACE, XK_ESCAPE, XK_RETURN};

/// Small lexicon: (pinyin, candidates). Full-string matches come first, followed by those with the longest proper prefix.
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
    /// All letters the user has typed.
    input: String,
    /// Chosen candidates: (text, number of letters it consumes).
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

    /// Candidates for the remaining pinyin: (text, letters consumed).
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
    /// When true, `create_session` fails; used to test "cannot create a session".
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

    /// Makes later `create_session` calls fail (`true`) or return to normal (`false`).
    pub fn set_fail_create(&self, fail: bool) {
        self.lock().fail_create = fail;
    }

    /// Number of existing sessions; tests use it to check eviction and destruction.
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
                    // No chosen candidate: delete the last letter.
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

    /// The mock's letters are its keys, and they keep every letter typed, including those a partial selection consumed (as librime does).
    fn raw_input(&self, id: u64) -> Option<String> {
        self.lock().sessions.get(&id).map(|s| s.input.clone())
    }
}
