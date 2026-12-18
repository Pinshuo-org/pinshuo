//! FFI declarations and safe wrapper for the C++ shim (`cpp/shim.cpp`).
//! Without the libime development package (when `build.rs` does not enable `pinshuo_libime`), this file only has placeholders: [`AVAILABLE`] is false,
//! and [`Shim::open`] returns an error; the other functions are never called.

use std::ffi::{c_char, c_void};

/// Whether this build links libime.
pub const AVAILABLE: bool = cfg!(pinshuo_libime);

#[cfg(pinshuo_libime)]
extern "C" {
    fn pshm_ime_new(dict_path: *const c_char, lm_path: *const c_char) -> *mut c_void;
    fn pshm_ime_free(ime: *mut c_void);
    fn pshm_ctx_new(ime: *mut c_void) -> *mut c_void;
    fn pshm_ctx_free(ctx: *mut c_void);
    fn pshm_ctx_type(ctx: *mut c_void, s: *const c_char, len: usize) -> bool;
    fn pshm_ctx_backspace(ctx: *mut c_void) -> bool;
    fn pshm_ctx_clear(ctx: *mut c_void);
    fn pshm_ctx_empty(ctx: *mut c_void) -> bool;
    fn pshm_ctx_preedit(ctx: *mut c_void, buf: *mut c_char, cap: usize, cursor: *mut usize) -> usize;
    fn pshm_ctx_selected_len(ctx: *mut c_void) -> usize;
    fn pshm_ctx_candidate_count(ctx: *mut c_void) -> usize;
    fn pshm_ctx_candidate(ctx: *mut c_void, index: usize, buf: *mut c_char, cap: usize) -> usize;
    fn pshm_ctx_select(ctx: *mut c_void, index: usize, commit: *mut c_char, cap: usize) -> usize;
}

// Placeholders for builds without libime, so callers do not need cfg checks everywhere. They are never called (`Shim::open` fails first).
#[cfg(not(pinshuo_libime))]
mod stub {
    use std::ffi::{c_char, c_void};
    pub unsafe fn pshm_ime_new(_: *const c_char, _: *const c_char) -> *mut c_void { std::ptr::null_mut() }
    pub unsafe fn pshm_ime_free(_: *mut c_void) {}
    pub unsafe fn pshm_ctx_new(_: *mut c_void) -> *mut c_void { std::ptr::null_mut() }
    pub unsafe fn pshm_ctx_free(_: *mut c_void) {}
    pub unsafe fn pshm_ctx_type(_: *mut c_void, _: *const c_char, _: usize) -> bool { false }
    pub unsafe fn pshm_ctx_backspace(_: *mut c_void) -> bool { false }
    pub unsafe fn pshm_ctx_clear(_: *mut c_void) {}
    pub unsafe fn pshm_ctx_empty(_: *mut c_void) -> bool { true }
    pub unsafe fn pshm_ctx_preedit(_: *mut c_void, _: *mut c_char, _: usize, _: *mut usize) -> usize { 0 }
    pub unsafe fn pshm_ctx_selected_len(_: *mut c_void) -> usize { 0 }
    pub unsafe fn pshm_ctx_candidate_count(_: *mut c_void) -> usize { 0 }
    pub unsafe fn pshm_ctx_candidate(_: *mut c_void, _: usize, _: *mut c_char, _: usize) -> usize { 0 }
    pub unsafe fn pshm_ctx_select(_: *mut c_void, _: usize, _: *mut c_char, _: usize) -> usize { usize::MAX }
}
#[cfg(not(pinshuo_libime))]
use stub::*;

/// Reads a string that a C function wrote into a buffer. Tries a small buffer first, and retries with the returned length if it is too small.
fn read_string(mut call: impl FnMut(*mut c_char, usize) -> usize) -> String {
    let mut buf = vec![0u8; 256];
    let mut need = call(buf.as_mut_ptr() as *mut c_char, buf.len());
    if need > buf.len() {
        buf = vec![0u8; need];
        need = call(buf.as_mut_ptr() as *mut c_char, buf.len());
    }
    buf.truncate(need.min(buf.len()));
    String::from_utf8_lossy(&buf).into_owned()
}

/// The shared `PinyinIME` (dictionary and language model).
pub struct Shim {
    ime: *mut c_void,
}

// libime is not thread-safe; its user (`LibimeIme`) serializes all access with one lock, so it only needs to be movable across threads.
unsafe impl Send for Shim {}

impl Shim {
    pub fn open(dict_path: &str, lm_path: &str) -> Result<Self, String> {
        if !AVAILABLE {
            return Err("this build was not linked with libime (libime-devel and fcitx5-devel are missing)".into());
        }
        let dict = std::ffi::CString::new(dict_path).map_err(|_| "dictionary path contains a NUL character".to_string())?;
        let lm = std::ffi::CString::new(lm_path).map_err(|_| "language model path contains a NUL character".to_string())?;
        // SAFETY: both pointers are valid NUL-terminated C strings that stay alive for the duration of the call.
        let ime = unsafe { pshm_ime_new(dict.as_ptr(), lm.as_ptr()) };
        if ime.is_null() {
            return Err(format!("failed to load libime (dictionary {dict_path}, language model {lm_path})"));
        }
        Ok(Self { ime })
    }

    pub fn new_context(&self) -> Option<Context> {
        // SAFETY: `self.ime` is valid for as long as the `Shim` lives.
        let ctx = unsafe { pshm_ctx_new(self.ime) };
        (!ctx.is_null()).then_some(Context { ctx })
    }
}

impl Drop for Shim {
    fn drop(&mut self) {
        // SAFETY: freed exactly once, here; contexts must already have been freed first (guaranteed by the field order of `LibimeIme`).
        unsafe { pshm_ime_free(self.ime) }
    }
}

/// One session's `PinyinContext`. Must be freed before the [`Shim`] that created it.
pub struct Context {
    ctx: *mut c_void,
}

unsafe impl Send for Context {}

impl Context {
    pub fn type_text(&mut self, s: &str) -> bool {
        // SAFETY: the pointer and length come from the same `&str`.
        unsafe { pshm_ctx_type(self.ctx, s.as_ptr() as *const c_char, s.len()) }
    }
    pub fn backspace(&mut self) -> bool {
        unsafe { pshm_ctx_backspace(self.ctx) }
    }
    pub fn clear(&mut self) {
        unsafe { pshm_ctx_clear(self.ctx) }
    }
    pub fn is_empty(&mut self) -> bool {
        unsafe { pshm_ctx_empty(self.ctx) }
    }
    /// Preedit (selected text plus remaining pinyin, syllables separated by spaces) and cursor (UTF-8 byte offset).
    pub fn preedit(&mut self) -> (String, usize) {
        let mut cursor = 0usize;
        let ctx = self.ctx;
        let text = read_string(|buf, cap| unsafe { pshm_ctx_preedit(ctx, buf, cap, &mut cursor) });
        (text, cursor)
    }
    pub fn selected_len(&mut self) -> usize {
        unsafe { pshm_ctx_selected_len(self.ctx) }
    }
    /// Text of up to `limit` candidates.
    pub fn candidates(&mut self, limit: usize) -> Vec<String> {
        let ctx = self.ctx;
        let count = unsafe { pshm_ctx_candidate_count(ctx) }.min(limit);
        (0..count)
            .map(|i| read_string(|buf, cap| unsafe { pshm_ctx_candidate(ctx, i, buf, cap) }))
            .collect()
    }
    /// Selects candidate `index`. `None` means the index is invalid; `Some(None)` is a partial selection (the selected part stays in the context);
    /// `Some(Some(text))` means the whole text is selected, and `text` is the committed text (already learned and cleared).
    pub fn select(&mut self, index: usize) -> Option<Option<String>> {
        let ctx = self.ctx;
        let mut buf = vec![0u8; 256];
        let mut need = unsafe { pshm_ctx_select(ctx, index, buf.as_mut_ptr() as *mut c_char, buf.len()) };
        if need == usize::MAX {
            return None;
        }
        if need == 0 {
            return Some(None);
        }
        if need > buf.len() {
            // Once the whole text is selected it is cleared and cannot be read again: the buffer is sized to be enough (256 bytes hold 80 CJK characters); beyond that it can only be truncated.
            // In practice the text of one whole-text selection is never this long (libime's default sentence length limit is 20 words).
            need = buf.len();
        }
        buf.truncate(need);
        Some(Some(String::from_utf8_lossy(&buf).into_owned()))
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        unsafe { pshm_ctx_free(self.ctx) }
    }
}
