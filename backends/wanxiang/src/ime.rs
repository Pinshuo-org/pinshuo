//! Abstraction of the input-method engine. The protocol layer ([`crate::engine`]) depends only on it and does not know whether librime or a test double is behind it.
//!
//! Conventions (consistent with librime's behavior):
//! - Sessions are identified by an opaque `u64`, allocated by [`Ime::create_session`].
//! - Selection ([`Ime::select`]) uses an index into the full table. A selected candidate may commit immediately, or stay in the composition waiting for the remaining part:
//!   librime's partial selection is the latter (the preedit becomes "chosen text plus remaining pinyin", and backspace can undo it); the commit appears only on the last selection.
//!   The chosen text is at the start of the preedit; its length is given by [`ImeContext::sel_start`]. The protocol layer takes it out and commits it on the spot, as the protocol requires.
//! - Committed text is taken with [`Ime::take_commit`], and cleared once taken.

/// Composition state from one query. The text in these fields is user input and must not be written to logs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ImeContext {
    /// Preedit: pinyin; after a partial selection it also contains the chosen text.
    pub preedit: String,
    /// Cursor position within the preedit, as a UTF-8 byte offset.
    pub cursor: u32,
    /// Byte length of the text already chosen at the start of the preedit (after a partial selection). 0 when there is no chosen text.
    pub sel_start: u32,
    /// Page size from the scheme.
    pub page_size: u32,
    /// Whether the composition is non-empty.
    pub composing: bool,
    /// Candidates from the full table (count is capped).
    pub candidates: Vec<String>,
}

pub trait Ime: Send + Sync {
    /// Creates a session. Returns `None` on failure.
    fn create_session(&self) -> Option<u64>;
    fn destroy_session(&self, id: u64);
    /// Handles one key press. Returns whether the engine handled it.
    fn process_key(&self, id: u64, keycode: u32, mask: u32) -> bool;
    /// Takes the committed text. `None` if there is none.
    fn take_commit(&self, id: u64) -> Option<String>;
    /// The current composition and candidates. Returns `None` if the session does not exist; when there is no composition, `composing` is false.
    fn context(&self, id: u64) -> Option<ImeContext>;
    /// Selects candidate number `index` in the full table. Returns `false` if the index is invalid.
    fn select(&self, id: u64, index: usize) -> bool;
    /// Clears the composition without committing.
    fn clear(&self, id: u64);
    /// The raw keys of the composition as the engine holds them (what was typed, not the expanded pinyin). Keys that a partial selection has already used are still in it.
    /// `None` when the engine does not expose them; keystroke replay (see `engine::ReplayMode`) then cannot be used.
    fn raw_input(&self, _id: u64) -> Option<String> {
        None
    }
    /// Information about the IME software itself (version, data version), written into the capability declaration's `software.pinshuo.dev/*`. Fields that cannot be obtained are left empty.
    fn software_info(&self) -> crate::software::SoftwareInfo {
        crate::software::SoftwareInfo::default()
    }
}
