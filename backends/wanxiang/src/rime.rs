//! librime 的真实实现:经 C 垫片(`csrc/pw_rime.c`)调用。
//!
//! 构建时找不到 librime 头文件(没有 `pinshuo_rime` 这个 cfg)就只有一个会报错的占位:
//! [`RimeIme::start`] 返回 [`RimeStartError::NotCompiledIn`],服务据此报告缺少依赖。
//!
//! librime 在一个进程里只能启动一次(它有全局状态),所以 [`RimeIme::start`] 第二次调用会失败。
//! 会话接口不保证并发安全,所有调用经同一把锁串行。
//!
//! 隐私:librime 自己的日志级别默认只留错误(`log_level` 2),并写到标准错误,不落盘。
//! 本文件不记录拼音、预编辑或候选。

use std::fmt;
use std::path::PathBuf;

/// 启动选项。
#[derive(Debug, Clone)]
pub struct RimeOptions {
    /// 共享数据目录(只读也行)。librime 先找用户目录,再找这里。
    pub shared_data_dir: PathBuf,
    /// 用户数据目录,必须可写:部署产物(`build/`)、用户词库(`*.userdb`)都在这里。
    pub user_data_dir: PathBuf,
    /// 方案标识,例如 `wanxiang`。
    pub schema: String,
    /// 每次查询最多取多少个候选。
    pub max_candidates: usize,
    /// librime 的日志级别:0 信息、1 警告、2 错误、3 致命。
    pub log_level: i32,
    /// 部署时做完整检查(重新编译全部方案),而不是只在配置有变化时重编。
    pub full_check: bool,
}

#[derive(Debug)]
pub enum RimeStartError {
    /// 构建时没有 librime 头文件。
    NotCompiledIn,
    /// 进程里已经启动过一次。
    AlreadyStarted,
    /// 路径含有 NUL 字符。
    BadPath,
    /// librime 初始化失败。
    Init,
    /// 选不上方案(没有部署成功,或方案标识不对)。
    Schema(String),
}

impl fmt::Display for RimeStartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RimeStartError::NotCompiledIn => {
                write!(f, "构建时没有 librime(需要 librime-devel),这个后端不带输入法引擎")
            }
            RimeStartError::AlreadyStarted => write!(f, "librime 在一个进程里只能启动一次"),
            RimeStartError::BadPath => write!(f, "目录路径含有无效字符"),
            RimeStartError::Init => write!(f, "librime 初始化失败"),
            RimeStartError::Schema(id) => {
                write!(f, "选不上方案 {id}(部署可能失败了,或方案标识不对)")
            }
        }
    }
}

impl std::error::Error for RimeStartError {}

#[cfg(pinshuo_rime)]
mod real {
    use std::ffi::{c_char, c_int, c_void, CStr, CString};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, MutexGuard};

    use super::{RimeOptions, RimeStartError};
    use crate::ime::{Ime, ImeContext};

    #[repr(C)]
    struct PwContext {
        preedit: *mut c_char,
        cursor: c_int,
        sel_start: c_int,
        page_size: c_int,
        composing: c_int,
    }

    extern "C" {
        fn pw_init(
            shared_dir: *const c_char,
            user_dir: *const c_char,
            log_dir: *const c_char,
            min_log_level: c_int,
        ) -> c_int;
        fn pw_deploy(full_check: c_int) -> c_int;
        fn pw_session_create(schema_id: *const c_char) -> usize;
        fn pw_session_destroy(id: usize);
        fn pw_process_key(id: usize, keycode: c_int, mask: c_int) -> c_int;
        fn pw_take_commit(id: usize) -> *mut c_char;
        fn pw_context_get(id: usize, out: *mut PwContext) -> c_int;
        fn pw_candidates(id: usize, max: c_int, buf: *mut *mut c_char, len: *mut usize) -> c_int;
        fn pw_select(id: usize, index: usize) -> c_int;
        fn pw_clear(id: usize);
        fn pw_free(p: *mut c_void);
        fn pw_finalize();
    }

    static STARTED: AtomicBool = AtomicBool::new(false);

    pub struct RimeIme {
        schema: CString,
        max_candidates: usize,
        /// librime 的会话接口不保证并发安全,所有调用都先拿这把锁。
        lock: Mutex<()>,
    }

    /// 把 C 字符串复制成 `String` 并释放原指针。
    ///
    /// # Safety
    /// `ptr` 为空,或指向 `pw_*` 用 malloc 分配的、以 NUL 结尾的字符串。
    unsafe fn take_string(ptr: *mut c_char) -> Option<String> {
        if ptr.is_null() {
            return None;
        }
        let text = CStr::from_ptr(ptr).to_string_lossy().into_owned();
        pw_free(ptr.cast());
        Some(text)
    }

    impl RimeIme {
        /// 初始化 librime、部署(编译方案和词典,可能要十几秒),并确认能选上方案。阻塞调用。
        pub fn start(options: &RimeOptions) -> Result<Self, RimeStartError> {
            if STARTED.swap(true, Ordering::SeqCst) {
                return Err(RimeStartError::AlreadyStarted);
            }
            let as_c = |p: &std::path::Path| {
                CString::new(p.to_string_lossy().as_bytes()).map_err(|_| RimeStartError::BadPath)
            };
            let shared = as_c(&options.shared_data_dir)?;
            let user = as_c(&options.user_data_dir)?;
            let schema = CString::new(options.schema.as_bytes()).map_err(|_| RimeStartError::BadPath)?;
            // 日志目录给空串:只写标准错误,不在用户目录里落日志文件。
            let log_dir = CString::default();
            // SAFETY: 参数都是以 NUL 结尾的有效字符串,librime 在 setup 里复制它们。
            unsafe {
                if pw_init(shared.as_ptr(), user.as_ptr(), log_dir.as_ptr(), options.log_level) != 0 {
                    return Err(RimeStartError::Init);
                }
                pw_deploy(c_int::from(options.full_check));
            }
            let ime = RimeIme {
                schema,
                max_candidates: options.max_candidates.max(1),
                lock: Mutex::new(()),
            };
            // 试建一个会话再销毁:部署失败时这里选不上方案,启动阶段就能发现。
            match ime.create_session() {
                Some(id) => {
                    ime.destroy_session(id);
                    Ok(ime)
                }
                None => Err(RimeStartError::Schema(options.schema.clone())),
            }
        }

        fn guard(&self) -> MutexGuard<'_, ()> {
            self.lock.lock().unwrap_or_else(|e| e.into_inner())
        }
    }

    impl Ime for RimeIme {
        fn create_session(&self) -> Option<u64> {
            let _g = self.guard();
            // SAFETY: schema 是有效的 C 字符串。
            let id = unsafe { pw_session_create(self.schema.as_ptr()) };
            (id != 0).then_some(id as u64)
        }

        fn destroy_session(&self, id: u64) {
            let _g = self.guard();
            // SAFETY: 销毁不存在的会话在 librime 里是无害的。
            unsafe { pw_session_destroy(id as usize) };
        }

        fn process_key(&self, id: u64, keycode: u32, mask: u32) -> bool {
            let _g = self.guard();
            // SAFETY: 纯值参数。
            unsafe { pw_process_key(id as usize, keycode as c_int, mask as c_int) != 0 }
        }

        fn take_commit(&self, id: u64) -> Option<String> {
            let _g = self.guard();
            // SAFETY: 返回空或 malloc 的字符串,take_string 负责释放。
            unsafe { take_string(pw_take_commit(id as usize)) }
        }

        fn context(&self, id: u64) -> Option<ImeContext> {
            let _g = self.guard();
            let mut raw = PwContext {
                preedit: std::ptr::null_mut(),
                cursor: 0,
                sel_start: 0,
                page_size: 0,
                composing: 0,
            };
            // SAFETY: raw 是有效的输出结构体;preedit 之后由 take_string 释放。
            let found = unsafe { pw_context_get(id as usize, &mut raw) };
            if found == 0 {
                return None;
            }
            // SAFETY: 同上。
            let preedit = unsafe { take_string(raw.preedit) }.unwrap_or_default();
            let composing = raw.composing != 0;
            let mut candidates = Vec::new();
            if composing {
                let mut buf: *mut c_char = std::ptr::null_mut();
                let mut len: usize = 0;
                // SAFETY: buf 和 len 是有效的输出位置;成功时 buf 指向 len 字节,之后用 pw_free 释放。
                let count = unsafe {
                    pw_candidates(id as usize, self.max_candidates as c_int, &mut buf, &mut len)
                };
                if count > 0 && !buf.is_null() {
                    // SAFETY: 垫片保证 buf 里有 count 个相接的、NUL 结尾的字符串,共 len 字节。
                    let bytes = unsafe { std::slice::from_raw_parts(buf.cast::<u8>(), len) };
                    candidates = bytes
                        .split(|b| *b == 0)
                        .take(count as usize)
                        .map(|s| String::from_utf8_lossy(s).into_owned())
                        .collect();
                }
                if !buf.is_null() {
                    // SAFETY: buf 来自 pw_candidates 的 malloc。
                    unsafe { pw_free(buf.cast()) };
                }
            }
            Some(ImeContext {
                preedit,
                cursor: raw.cursor.max(0) as u32,
                sel_start: raw.sel_start.max(0) as u32,
                page_size: raw.page_size.max(0) as u32,
                composing,
                candidates,
            })
        }

        fn select(&self, id: u64, index: usize) -> bool {
            let _g = self.guard();
            // SAFETY: 纯值参数。
            unsafe { pw_select(id as usize, index) != 0 }
        }

        fn clear(&self, id: u64) {
            let _g = self.guard();
            // SAFETY: 纯值参数。
            unsafe { pw_clear(id as usize) };
        }
    }

    impl Drop for RimeIme {
        fn drop(&mut self) {
            let _g = self.guard();
            // SAFETY: 进程里只有这一个实例;调用方已经销毁了自己的会话。
            unsafe { pw_finalize() };
            STARTED.store(false, Ordering::SeqCst);
        }
    }
}

#[cfg(pinshuo_rime)]
pub use real::RimeIme;

/// 没有 librime 时的占位:不能启动。
#[cfg(not(pinshuo_rime))]
pub struct RimeIme {
    _private: (),
}

#[cfg(not(pinshuo_rime))]
impl RimeIme {
    pub fn start(_options: &RimeOptions) -> Result<Self, RimeStartError> {
        Err(RimeStartError::NotCompiledIn)
    }
}

#[cfg(not(pinshuo_rime))]
impl crate::ime::Ime for RimeIme {
    fn create_session(&self) -> Option<u64> {
        None
    }
    fn destroy_session(&self, _id: u64) {}
    fn process_key(&self, _id: u64, _keycode: u32, _mask: u32) -> bool {
        false
    }
    fn take_commit(&self, _id: u64) -> Option<String> {
        None
    }
    fn context(&self, _id: u64) -> Option<crate::ime::ImeContext> {
        None
    }
    fn select(&self, _id: u64, _index: usize) -> bool {
        false
    }
    fn clear(&self, _id: u64) {}
}
