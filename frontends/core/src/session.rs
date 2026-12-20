//! A session on the Gateway for one input context: opening, forgetting and closing the session id, and the flags that pinyin and voice need to know about each other.
//! Corresponds to the C++ `gateway-session.*`.
//!
//! This layer does not depend on any input method framework (fcitx5 and IBus both use it). Pinyin and voice share one [`GatewaySession`]: the Gateway's pinyin/voice mutual exclusion
//! happens inside a single session (decision 0004 / ADR 0004), so two capabilities in the same input context cannot each open their own session.
//!
//! Pinyin and voice are two independent controllers with no other channel between them, so the facts that their mutual exclusion needs ("pinyin has a composition", "voice is in progress") live here too.
//! Both controllers get the same object per input context through [`SessionTable`].
//!
//! Threading: all methods are called on the framework's main thread (`Rc`, `Cell`, not `Send`).

use std::cell::{Cell, Ref, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::time::Instant;

use pinshuo_proto::client::InputFieldKind;

use crate::client::Client;
use crate::commit_ledger::{CommitKind, CommitLedger};

/// What is received is a short description containing only the method name and status code (no recognized text or pinyin); the adapter writes it to the framework's own log.
pub type WarnFn = Rc<dyn Fn(&str)>;

pub struct GatewaySession {
    client: Rc<Client>,
    warn: WarnFn,
    /// An empty table means there is no open session.
    id: RefCell<String>,
    users: Cell<i32>,
    pinyin_composing: Cell<bool>,
    voice_active: Cell<bool>,
    panel_epoch: Cell<u64>,
    /// What this input context committed recently (ADR 0062). Memory only; cleared when the session ends and on focus out, reset and caret move (the callers clear it).
    ledger: RefCell<CommitLedger>,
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
            ledger: RefCell::new(CommitLedger::new()),
        }
    }

    pub fn client(&self) -> &Rc<Client> {
        &self.client
    }

    /// Current session id; an empty string when there is no session.
    pub fn id(&self) -> String {
        self.id.borrow().clone()
    }

    pub fn is_open(&self) -> bool {
        !self.id.borrow().is_empty()
    }

    /// Opens a session if there is none. Returns `false` on failure (already recorded via `warn`).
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

    /// The Gateway no longer recognizes this session (`UNKNOWN_SESSION`): only the id is forgotten, no request is sent. The next `ensure_open` reopens it.
    pub fn forget(&self) {
        self.clear_ledger(); // the Gateway no longer knows this session: nothing it recorded is kept
        self.id.borrow_mut().clear();
    }

    /// Closes the session. If `reset_pinyin_first` is true, sends `PinyinReset` first (the composition is still there), then `CloseSession`; the Gateway releases voice as well.
    /// Does nothing when there is no session. With only one user, it is used directly; with several users, [`SessionLease`] is used, so the last one to release closes it.
    pub fn close(&self, reset_pinyin_first: bool) {
        self.clear_ledger();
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

    /// User count. [`SessionLease`] is its RAII wrapper: the session is closed when the last user releases it (without `PinyinReset`,
    /// the pinyin side resets its own composition before releasing).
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

    /// Pinyin composition in progress. Written by the pinyin side, read by the voice side: while composing, a voice key passes the key back to the application (the Gateway also rejects it: `PINYIN_COMPOSING`).
    pub fn pinyin_composing(&self) -> bool {
        self.pinyin_composing.get()
    }

    pub fn set_pinyin_composing(&self, composing: bool) {
        self.pinyin_composing.set(composing);
    }

    /// Voice segment in progress. Written by the voice side, read by the pinyin side: during voice, pinyin keys are not handled (the Gateway also rejects them: `SPEECH_IN_PROGRESS`).
    pub fn voice_active(&self) -> bool {
        self.voice_active.get()
    }

    pub fn set_voice_active(&self, active: bool) {
        self.voice_active.set(active);
    }

    /// The "version" of the input panel: pinyin increments it every time it redraws the panel. Voice records the version when it draws its short hint; if the version has changed, the panel was redrawn by pinyin,
    /// and the hint is no longer valid.
    pub fn panel_epoch(&self) -> u64 {
        self.panel_epoch.get()
    }

    pub fn bump_panel_epoch(&self) {
        self.panel_epoch.set(self.panel_epoch.get() + 1);
    }

    /// Read access to the commit ledger (ADR 0062). Nothing in the core reads it yet; later phases will.
    pub fn ledger(&self) -> Ref<'_, CommitLedger> {
        self.ledger.borrow()
    }

    /// Clears the commit ledger. Called on focus out, application reset, caret move and session close.
    pub fn clear_ledger(&self) {
        self.ledger.borrow_mut().clear();
    }

    /// Records a commit (see [`crate::commit_ledger::commit_text`], the only caller).
    pub(crate) fn record_commit(&self, kind: CommitKind, field: InputFieldKind, text: &str) {
        self.ledger.borrow_mut().record(kind, field, text, Instant::now());
    }
}

/// One user's occupancy of the session. `acquire()` is idempotent; `reset()` or drop releases it, and the last release closes the session.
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

/// Sessions are shared per input context. `key` is a value given by the framework that is unique for the lifetime of the input context (fcitx5 uses the address of `InputContext`,
/// IBus uses the address of the engine object). All users with the same key get the same `GatewaySession`; once all users have released and been dropped, the entries in the table simply become invalid.
///
/// The table lives in a main-thread thread-local: all framework callbacks run on the same main thread, so the two controllers of the core in one process see the same table.
pub struct SessionTable;

impl SessionTable {
    /// Gets the session for this `key`; if there is none yet, creates one (not opened) with `client` and `warn`. When a session already exists, `client` and `warn` are ignored.
    pub fn acquire(key: usize, client: &Rc<Client>, warn: &WarnFn) -> Rc<GatewaySession> {
        SESSIONS.with(|table| {
            let mut table = table.borrow_mut();
            // Opportunistically removes entries that are already invalid, so the table does not grow without bound; a key reused by a new input context does not get the old session either.
            table.retain(|_, weak| weak.strong_count() > 0);
            if let Some(existing) = table.get(&key).and_then(Weak::upgrade) {
                return existing;
            }
            let created = Rc::new(GatewaySession::new(client.clone(), warn.clone()));
            table.insert(key, Rc::downgrade(&created));
            created
        })
    }

    /// Number of live sessions in the table (for tests and diagnostics).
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
