//! librime 的真实实现:直接调用 librime 的 C API(`rime_get_api()` 返回的函数表),没有 C 代码。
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
    use std::mem::{offset_of, size_of};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, MutexGuard};

    use super::{RimeOptions, RimeStartError};
    use crate::ime::{Ime, ImeContext};

    // ---- librime 的 C 结构体(`rime_api.h`,librime 1.x 非 stdbool 变体)----
    //
    // 布局是手写的,没有 bindgen,也没有 C 垫片。正确性靠三道防线:
    // 1. 运行时:`rime_get_api()` 返回的表自带 `data_size`,不够长就拒绝启动(见 `api()`);
    // 2. 容器测试(`tests/real_rime*.rs`)真的调用了这里用到的每一个函数;
    // 3. 对照 C 头文件的 `offsetof` 核对过一次,做法记在 `backends/wanxiang/README.md`。
    // 只声明到最后一个用到的字段:librime 自己按 `data_size` 做版本协商,表后面还有更多字段。

    /// librime 的 `Bool`(`int`)。
    type Bool = c_int;
    type SessionId = usize;
    /// 不用的函数指针槽,只为占位。
    type Unused = Option<unsafe extern "C" fn()>;

    #[repr(C)]
    struct Traits {
        data_size: c_int,
        shared_data_dir: *const c_char,
        user_data_dir: *const c_char,
        distribution_name: *const c_char,
        distribution_code_name: *const c_char,
        distribution_version: *const c_char,
        app_name: *const c_char,
        modules: *const *const c_char,
        min_log_level: c_int,
        log_dir: *const c_char,
        prebuilt_data_dir: *const c_char,
        staging_dir: *const c_char,
    }

    #[repr(C)]
    struct Composition {
        length: c_int,
        cursor_pos: c_int,
        sel_start: c_int,
        sel_end: c_int,
        preedit: *mut c_char,
    }

    #[repr(C)]
    struct Candidate {
        text: *mut c_char,
        comment: *mut c_char,
        reserved: *mut c_void,
    }

    #[repr(C)]
    struct Menu {
        page_size: c_int,
        page_no: c_int,
        is_last_page: Bool,
        highlighted_candidate_index: c_int,
        num_candidates: c_int,
        candidates: *mut Candidate,
        select_keys: *mut c_char,
    }

    #[repr(C)]
    struct Commit {
        data_size: c_int,
        text: *mut c_char,
    }

    #[repr(C)]
    struct Context {
        data_size: c_int,
        composition: Composition,
        menu: Menu,
        commit_text_preview: *mut c_char,
        select_labels: *mut *mut c_char,
    }

    #[repr(C)]
    struct CandidateListIterator {
        ptr: *mut c_void,
        index: c_int,
        candidate: Candidate,
    }

    /// `RimeApi` 的前缀:到 `candidate_list_end` 为止。没用到的槽用 `Unused` 占位,个数由 C 头文件核对。
    #[repr(C)]
    struct RimeApi {
        data_size: c_int,
        setup: unsafe extern "C" fn(*mut Traits),
        _set_notification_handler: Unused,
        initialize: unsafe extern "C" fn(*mut Traits),
        finalize: unsafe extern "C" fn(),
        start_maintenance: unsafe extern "C" fn(Bool) -> Bool,
        _is_maintenance_mode: Unused,
        join_maintenance_thread: unsafe extern "C" fn(),
        // deployer_initialize、prebuild、deploy、deploy_schema、deploy_config_file、sync_user_data
        _deployment: [Unused; 6],
        create_session: unsafe extern "C" fn() -> SessionId,
        _find_session: Unused,
        destroy_session: unsafe extern "C" fn(SessionId) -> Bool,
        // cleanup_stale_sessions、cleanup_all_sessions
        _cleanup: [Unused; 2],
        process_key: unsafe extern "C" fn(SessionId, c_int, c_int) -> Bool,
        _commit_composition: Unused,
        clear_composition: unsafe extern "C" fn(SessionId),
        get_commit: unsafe extern "C" fn(SessionId, *mut Commit) -> Bool,
        free_commit: unsafe extern "C" fn(*mut Commit) -> Bool,
        get_context: unsafe extern "C" fn(SessionId, *mut Context) -> Bool,
        free_context: unsafe extern "C" fn(*mut Context) -> Bool,
        // get_status、free_status、set_option、get_option、set_property、get_property、
        // get_schema_list、free_schema_list、get_current_schema
        _status_and_options: [Unused; 9],
        select_schema: unsafe extern "C" fn(SessionId, *const c_char) -> Bool,
        // schema_open 到 get_item/list 系列、get_input、get_caret_pos(配置、模块、目录)
        _config_and_misc: [Unused; 36],
        select_candidate: unsafe extern "C" fn(SessionId, usize) -> Bool,
        // get_version、set_caret_pos、select_candidate_on_current_page
        get_version: Option<unsafe extern "C" fn() -> *const c_char>,
        _caret_and_page: [Unused; 2],
        candidate_list_begin: unsafe extern "C" fn(SessionId, *mut CandidateListIterator) -> Bool,
        candidate_list_next: unsafe extern "C" fn(*mut CandidateListIterator) -> Bool,
        candidate_list_end: unsafe extern "C" fn(*mut CandidateListIterator),
    }

    extern "C" {
        fn rime_get_api() -> *const RimeApi;
    }

    /// 取 librime 的函数表。表比我们声明的前缀短(librime 太旧)时返回 `None`。
    fn api() -> Option<&'static RimeApi> {
        // SAFETY: rime_get_api 返回指向 librime 内部静态表的指针(或空),整个进程期间有效。
        let ptr = unsafe { rime_get_api() };
        // SAFETY: 非空时指向至少含 `data_size` 的表;先只读这一个字段,够长再当整表用。
        let size = unsafe { ptr.cast::<c_int>().as_ref() }?;
        let needed = offset_of!(RimeApi, candidate_list_end) + size_of::<usize>();
        if (*size as usize).saturating_add(size_of::<c_int>()) < needed {
            return None;
        }
        // SAFETY: 表至少有 `needed` 字节,字段布局与 rime_api.h 的前缀一致,函数指针非空。
        unsafe { ptr.as_ref() }
    }

    static STARTED: AtomicBool = AtomicBool::new(false);

    pub struct RimeIme {
        api: &'static RimeApi,
        schema: CString,
        max_candidates: usize,
        /// 方案和词库的版本,启动时读一次(见 `software::rime_data_version`)。
        data_version: Option<String>,
        /// librime 的会话接口不保证并发安全,所有调用都先拿这把锁。
        lock: Mutex<()>,
    }

    /// 把 librime 返回的 C 字符串复制成 `String`;空指针得 `None`。
    ///
    /// # Safety
    /// `ptr` 为空,或指向以 NUL 结尾、在本次调用期间有效的字符串。
    unsafe fn copy_string(ptr: *const c_char) -> Option<String> {
        if ptr.is_null() {
            return None;
        }
        Some(CStr::from_ptr(ptr).to_string_lossy().into_owned())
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
            let api = api().ok_or(RimeStartError::Init)?;
            let mut traits = Traits {
                data_size: 0,
                shared_data_dir: shared.as_ptr(),
                user_data_dir: user.as_ptr(),
                distribution_name: c"Pinshuo".as_ptr(),
                distribution_code_name: c"pinshuo-wanxiang".as_ptr(),
                distribution_version: c"0.1".as_ptr(),
                app_name: c"rime.pinshuo-wanxiang".as_ptr(),
                modules: std::ptr::null(),
                min_log_level: options.log_level,
                log_dir: log_dir.as_ptr(),
                prebuilt_data_dir: std::ptr::null(),
                staging_dir: std::ptr::null(),
            };
            // 与 RIME_STRUCT_INIT 一致:data_size 是结构体大小减去 data_size 自己。
            traits.data_size = (size_of::<Traits>() - size_of::<c_int>()) as c_int;
            // SAFETY: traits 的字符串都以 NUL 结尾并活到本函数结束,librime 在 setup 和 initialize 里复制它们。
            unsafe {
                (api.setup)(&mut traits);
                (api.initialize)(&mut traits);
                // 部署:需要时阻塞到完成。返回值(是否真的部署了)这里用不上。
                if (api.start_maintenance)(Bool::from(options.full_check)) != 0 {
                    (api.join_maintenance_thread)();
                }
            }
            let ime = RimeIme {
                api,
                schema,
                max_candidates: options.max_candidates.max(1),
                data_version: crate::software::rime_data_version(
                    &options.user_data_dir,
                    &options.shared_data_dir,
                    &options.schema,
                ),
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

        /// 取全表候选的文字,最多 `max_candidates` 个。调用方持有锁。
        fn candidates(&self, id: SessionId) -> Vec<String> {
            let api = self.api;
            let mut it = CandidateListIterator {
                ptr: std::ptr::null_mut(),
                index: 0,
                candidate: Candidate {
                    text: std::ptr::null_mut(),
                    comment: std::ptr::null_mut(),
                    reserved: std::ptr::null_mut(),
                },
            };
            let mut out = Vec::new();
            // SAFETY: it 是有效的迭代器结构体;begin 成功后必须用 end 收尾,下面保证了这一点。
            unsafe {
                if (api.candidate_list_begin)(id, &mut it) == 0 {
                    return out;
                }
                while out.len() < self.max_candidates && (api.candidate_list_next)(&mut it) != 0 {
                    out.push(copy_string(it.candidate.text).unwrap_or_default());
                }
                (api.candidate_list_end)(&mut it);
            }
            out
        }
    }

    impl Ime for RimeIme {
        fn software_info(&self) -> crate::software::SoftwareInfo {
            // SAFETY: get_version 在表的前缀里(表至少到 candidate_list_end);返回 librime 内部的静态字符串,可能为空。
            let version = self
                .api
                .get_version
                .and_then(|f| unsafe { copy_string(f()) })
                .filter(|v| !v.is_empty())
                .map(|v| format!("librime {v}"));
            crate::software::SoftwareInfo {
                source: Some(
                    match (&version, &self.data_version) {
                        (Some(_), Some(_)) => "librime-api,schema-yaml",
                        (Some(_), None) => "librime-api",
                        (None, Some(_)) => "schema-yaml",
                        (None, None) => return Default::default(),
                    }
                    .to_string(),
                ),
                version,
                data_version: self.data_version.clone(),
            }
        }

        fn create_session(&self) -> Option<u64> {
            let _g = self.guard();
            // SAFETY: schema 是有效的 C 字符串;选不上方案时销毁刚建的会话。
            unsafe {
                let id = (self.api.create_session)();
                if id == 0 {
                    return None;
                }
                if (self.api.select_schema)(id, self.schema.as_ptr()) == 0 {
                    (self.api.destroy_session)(id);
                    return None;
                }
                Some(id as u64)
            }
        }

        fn destroy_session(&self, id: u64) {
            let _g = self.guard();
            // SAFETY: 销毁不存在的会话在 librime 里是无害的。
            unsafe { (self.api.destroy_session)(id as SessionId) };
        }

        fn process_key(&self, id: u64, keycode: u32, mask: u32) -> bool {
            let _g = self.guard();
            // SAFETY: 纯值参数。
            unsafe { (self.api.process_key)(id as SessionId, keycode as c_int, mask as c_int) != 0 }
        }

        fn take_commit(&self, id: u64) -> Option<String> {
            let _g = self.guard();
            let mut commit = Commit { data_size: 0, text: std::ptr::null_mut() };
            commit.data_size = (size_of::<Commit>() - size_of::<c_int>()) as c_int;
            // SAFETY: commit 是有效的输出结构体;成功时先复制文字再交还给 librime 释放。
            unsafe {
                if (self.api.get_commit)(id as SessionId, &mut commit) == 0 {
                    return None;
                }
                let text = copy_string(commit.text);
                (self.api.free_commit)(&mut commit);
                text
            }
        }

        fn context(&self, id: u64) -> Option<ImeContext> {
            let _g = self.guard();
            let id = id as SessionId;
            let mut ctx = Context {
                data_size: 0,
                composition: Composition {
                    length: 0,
                    cursor_pos: 0,
                    sel_start: 0,
                    sel_end: 0,
                    preedit: std::ptr::null_mut(),
                },
                menu: Menu {
                    page_size: 0,
                    page_no: 0,
                    is_last_page: 0,
                    highlighted_candidate_index: 0,
                    num_candidates: 0,
                    candidates: std::ptr::null_mut(),
                    select_keys: std::ptr::null_mut(),
                },
                commit_text_preview: std::ptr::null_mut(),
                select_labels: std::ptr::null_mut(),
            };
            ctx.data_size = (size_of::<Context>() - size_of::<c_int>()) as c_int;
            // SAFETY: ctx 是有效的输出结构体;成功时先复制要用的字段再交还给 librime 释放。
            let (preedit, cursor, sel_start, page_size, composing) = unsafe {
                if (self.api.get_context)(id, &mut ctx) == 0 {
                    return None;
                }
                let fields = (
                    copy_string(ctx.composition.preedit).unwrap_or_default(),
                    ctx.composition.cursor_pos,
                    ctx.composition.sel_start,
                    ctx.menu.page_size,
                    ctx.composition.length > 0,
                );
                (self.api.free_context)(&mut ctx);
                fields
            };
            let candidates = if composing { self.candidates(id) } else { Vec::new() };
            Some(ImeContext {
                preedit,
                cursor: cursor.max(0) as u32,
                sel_start: sel_start.max(0) as u32,
                page_size: page_size.max(0) as u32,
                composing,
                candidates,
            })
        }

        fn select(&self, id: u64, index: usize) -> bool {
            let _g = self.guard();
            // SAFETY: 纯值参数。
            unsafe { (self.api.select_candidate)(id as SessionId, index) != 0 }
        }

        fn clear(&self, id: u64) {
            let _g = self.guard();
            // SAFETY: 纯值参数。
            unsafe { (self.api.clear_composition)(id as SessionId) };
        }
    }

    impl Drop for RimeIme {
        fn drop(&mut self) {
            let _g = self.guard();
            // SAFETY: 进程里只有这一个实例;调用方已经销毁了自己的会话。
            unsafe { (self.api.finalize)() };
            STARTED.store(false, Ordering::SeqCst);
        }
    }

    /// 把手写布局对照 C 头文件量出来的数(x86_64,librime 1.16 的 `rime_api.h`,用 `offsetof` 和 `sizeof` 得到)。
    /// 头文件改了字段顺序或类型,这里不会自动发现:要重新量一次(做法见 README)。
    #[cfg(all(test, target_pointer_width = "64"))]
    mod layout {
        use super::*;

        #[test]
        fn structs_match_the_c_header() {
            assert_eq!(size_of::<Traits>(), 96);
            assert_eq!(offset_of!(Traits, shared_data_dir), 8);
            assert_eq!(offset_of!(Traits, app_name), 48);
            assert_eq!(offset_of!(Traits, modules), 56);
            assert_eq!(offset_of!(Traits, min_log_level), 64);
            assert_eq!(offset_of!(Traits, log_dir), 72);
            assert_eq!(offset_of!(Traits, staging_dir), 88);
            assert_eq!(size_of::<Commit>(), 16);
            assert_eq!(size_of::<Context>(), 88);
            assert_eq!(offset_of!(Context, composition), 8);
            assert_eq!(offset_of!(Context, menu), 32);
            assert_eq!(offset_of!(Context, commit_text_preview), 72);
            assert_eq!(offset_of!(Context, select_labels), 80);
            assert_eq!(size_of::<CandidateListIterator>(), 40);
            assert_eq!(offset_of!(CandidateListIterator, candidate), 16);
        }

        #[test]
        fn api_table_matches_the_c_header() {
            assert_eq!(offset_of!(RimeApi, setup), 8);
            assert_eq!(offset_of!(RimeApi, initialize), 24);
            assert_eq!(offset_of!(RimeApi, finalize), 32);
            assert_eq!(offset_of!(RimeApi, start_maintenance), 40);
            assert_eq!(offset_of!(RimeApi, join_maintenance_thread), 56);
            assert_eq!(offset_of!(RimeApi, create_session), 112);
            assert_eq!(offset_of!(RimeApi, destroy_session), 128);
            assert_eq!(offset_of!(RimeApi, process_key), 152);
            assert_eq!(offset_of!(RimeApi, clear_composition), 168);
            assert_eq!(offset_of!(RimeApi, get_commit), 176);
            assert_eq!(offset_of!(RimeApi, free_commit), 184);
            assert_eq!(offset_of!(RimeApi, get_context), 192);
            assert_eq!(offset_of!(RimeApi, free_context), 200);
            assert_eq!(offset_of!(RimeApi, select_schema), 280);
            assert_eq!(offset_of!(RimeApi, select_candidate), 576);
            assert_eq!(offset_of!(RimeApi, candidate_list_begin), 608);
            assert_eq!(offset_of!(RimeApi, candidate_list_next), 616);
            assert_eq!(offset_of!(RimeApi, candidate_list_end), 624);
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
