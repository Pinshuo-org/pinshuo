//! Connects Qingjian's `Engine` to the Pinshuo [`Ime`] interface.
//!
//! - Only one `Engine` per process (one copy of the dictionary and learning data); each Pinshuo session is one `EngineSession`;
//!   every operation first swaps the session in with `swap_session`, and swaps it out when done. `Engine` is `Send` but not `Sync`, so the whole thing sits behind one lock.
//! - Selection turns off `hold_selections`: when the candidate is shorter than the input (for example, `kaifazhe` selecting "开发"), Qingjian returns the selected text at once,
//!   and the remaining pinyin stays in its buffer. This is exactly what the Pinshuo protocol wants ("commit the selected text on the spot, the remaining pinyin stays in the composition"),
//!   so `ImeContext::sel_start` is always 0, and the protocol layer does not need the "take out the selected text and replay" path.
//! - Privacy: the preedit, candidates and committed text are not written to logs.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use pinshuo_backend_wanxiang::keymap::{XK_BACKSPACE, XK_ESCAPE, XK_RETURN};
use pinshuo_backend_wanxiang::{Ime, ImeContext, SoftwareInfo};
use qingjian_core::{Backspace, Engine, EngineSession};

/// Maximum candidates handed to the protocol layer each time. Qingjian's own queries return up to 500; Pinshuo's page size is 5, so 100 is more than enough.
const MAX_CANDIDATES: usize = 100;
/// Qingjian's page size is decided by the front end; here the Pinshuo protocol's default is reported.
const PAGE_SIZE: u32 = 5;

struct Slot {
    session: EngineSession,
    /// Committed text not yet taken by `take_commit`.
    commit: Option<String>,
}

struct Inner {
    engine: Engine,
    next_id: u64,
    sessions: HashMap<u64, Slot>,
}

pub struct QingjianIme {
    inner: Mutex<Inner>,
    /// Software information for the input method (the Qingjian source commit and the dictionary file), written into the capability declaration.
    software: SoftwareInfo,
}

impl QingjianIme {
    pub fn new(mut engine: Engine) -> Self {
        // See the module notes: after a selection the remaining pinyin stays in the buffer and the selected text returns at once.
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

    /// Attaches software information, written into the capability declaration as `software.pinshuo.dev/*`.
    pub fn with_software(mut self, software: SoftwareInfo) -> Self {
        self.software = software;
        self
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Inner {
    /// Swaps session `id` into the engine, runs `f`, and swaps it back out. Returns `None` if the session does not exist.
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
                // Lowercase letters enter the composition. Qingjian has its own rules for uppercase and other printable characters (direct English input, punctuation); the Pinshuo backend protocol sends only letters.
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
                // Enter: commits the raw pinyin as is (consistent with librime).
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
                // Parsing failed (for example, all letters are unrecognized): no candidates, but the composition remains so the user can backspace.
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
                    // For a partial selection this is the text selected this time; when the whole text is selected it includes what was held before (hold is off, so it is just this time's).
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
