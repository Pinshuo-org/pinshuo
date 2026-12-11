//! C++ 薄壳(`cpp/shim.cpp`)的 FFI 声明和安全封装。
//! 没有 libime 开发包时(`build.rs` 没打开 `pinshuo_libime`),这里只有占位:[`AVAILABLE`] 为假,
//! [`Shim::open`] 返回错误,其余函数不会被调用。

use std::ffi::{c_char, c_void};

/// 本次构建是否链接了 libime。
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

// 没有 libime 时的占位,让上层代码不用到处写 cfg。它们永远不会被调用到(`Shim::open` 先失败)。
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

/// 读一个由 C 函数写进缓冲区的字符串。先用小缓冲区,不够按返回的长度重试。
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

/// 共享的 `PinyinIME`(词库和语言模型)。
pub struct Shim {
    ime: *mut c_void,
}

// libime 不是线程安全的;使用方(`LibimeIme`)用一把锁把所有访问串行化,所以只需要能跨线程移动。
unsafe impl Send for Shim {}

impl Shim {
    pub fn open(dict_path: &str, lm_path: &str) -> Result<Self, String> {
        if !AVAILABLE {
            return Err("本次构建没有链接 libime(缺 libime-devel、fcitx5-devel)".into());
        }
        let dict = std::ffi::CString::new(dict_path).map_err(|_| "词库路径含空字符".to_string())?;
        let lm = std::ffi::CString::new(lm_path).map_err(|_| "语言模型路径含空字符".to_string())?;
        // SAFETY: 两个指针都是有效的、以 0 结尾的 C 字符串,调用期间存活。
        let ime = unsafe { pshm_ime_new(dict.as_ptr(), lm.as_ptr()) };
        if ime.is_null() {
            return Err(format!("libime 载入失败(词库 {dict_path},语言模型 {lm_path})"));
        }
        Ok(Self { ime })
    }

    pub fn new_context(&self) -> Option<Context> {
        // SAFETY: `self.ime` 在 `Shim` 存活期间有效。
        let ctx = unsafe { pshm_ctx_new(self.ime) };
        (!ctx.is_null()).then_some(Context { ctx })
    }
}

impl Drop for Shim {
    fn drop(&mut self) {
        // SAFETY: 只在这里释放一次;上下文必须已先于它释放(`LibimeIme` 的字段顺序保证)。
        unsafe { pshm_ime_free(self.ime) }
    }
}

/// 一个会话的 `PinyinContext`。必须先于创建它的 [`Shim`] 释放。
pub struct Context {
    ctx: *mut c_void,
}

unsafe impl Send for Context {}

impl Context {
    pub fn type_text(&mut self, s: &str) -> bool {
        // SAFETY: 指针和长度来自同一个 `&str`。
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
    /// 预编辑(已选文字加剩余拼音,音节以空格分开)和光标(UTF-8 字节偏移)。
    pub fn preedit(&mut self) -> (String, usize) {
        let mut cursor = 0usize;
        let ctx = self.ctx;
        let text = read_string(|buf, cap| unsafe { pshm_ctx_preedit(ctx, buf, cap, &mut cursor) });
        (text, cursor)
    }
    pub fn selected_len(&mut self) -> usize {
        unsafe { pshm_ctx_selected_len(self.ctx) }
    }
    /// 最多 `limit` 个候选的文字。
    pub fn candidates(&mut self, limit: usize) -> Vec<String> {
        let ctx = self.ctx;
        let count = unsafe { pshm_ctx_candidate_count(ctx) }.min(limit);
        (0..count)
            .map(|i| read_string(|buf, cap| unsafe { pshm_ctx_candidate(ctx, i, buf, cap) }))
            .collect()
    }
    /// 选第 `index` 个候选。`None` 表示下标无效;`Some(None)` 是部分选词(已选部分留在上下文里);
    /// `Some(Some(text))` 是整段选完,`text` 是上屏文字(已学习并清空)。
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
            // 整段已经选完并清空,没法重读:缓冲区按"够用"设计(256 字节放得下 80 个汉字),超出时只能截断。
            // 实际上一次整段选词的文字不会这么长(libime 的句子长度上限默认 20 个词)。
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
