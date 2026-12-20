//! The real librime implementation: calls librime's C API directly (the function table returned by `rime_get_api()`); there is no C code.
//!
//! If the librime header is not found at build time (so the `pinshuo_rime` cfg is absent), only a placeholder is built, and it reports an error:
//! [`RimeIme::start`] returns [`RimeStartError::NotCompiledIn`], and the service reports the missing dependency based on it.
//!
//! librime can only be started once per process (it has global state), so a second call to [`RimeIme::start`] fails.
//! The session interface is not guaranteed to be concurrency-safe, so all calls are serialized through the same lock.
//!
//! Privacy: librime's own log level defaults to errors only (`log_level` 2), written to standard error, not to disk.
//! This file does not record pinyin, preedit or candidates.

use std::fmt;
use std::path::PathBuf;

/// Startup options.
#[derive(Debug, Clone)]
pub struct RimeOptions {
    /// Shared data directory (read-only is fine). librime looks in the user directory first, then here.
    pub shared_data_dir: PathBuf,
    /// User data directory; must be writable: deployment output (`build/`) and the user dictionary (`*.userdb`) live here.
    pub user_data_dir: PathBuf,
    /// Scheme identifier, e.g. `wanxiang`.
    pub schema: String,
    /// Maximum number of candidates taken per query.
    pub max_candidates: usize,
    /// librime log level: 0 info, 1 warning, 2 error, 3 fatal.
    pub log_level: i32,
    /// Full check at deploy time (recompile all schemes), rather than recompiling only when the configuration has changed.
    pub full_check: bool,
    /// Built-in check of the scheme before the engine counts as ready. `None`: the scheme is not checked.
    pub canary: Option<Canary>,
}

/// A synthetic composition that the scheme must turn into an expected candidate before the engine counts as ready.
///
/// librime does not report a scheme that was built with errors: deploy and select still return success, and the errors (for example a missing
/// `punctuator` in `default.yaml`) go only to standard error. The check is the one thing the backend can see from its side. The text is a fixed
/// example word, not user input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Canary {
    /// Keys to type, such as `nihao` for full pinyin or `nihc` for flypy.
    pub keys: &'static str,
    /// Candidate that must appear on the first page.
    pub text: &'static str,
}

#[derive(Debug)]
pub enum RimeStartError {
    /// No librime header at build time.
    NotCompiledIn,
    /// Already started once in this process.
    AlreadyStarted,
    /// Path contains a NUL character.
    BadPath,
    /// librime initialization failed.
    Init,
    /// Cannot select the scheme (deployment did not succeed, or the scheme identifier is wrong).
    Schema(String),
    /// The scheme can be selected, but its built-in check failed: it was built with errors or has no usable dictionary.
    Canary,
}

impl fmt::Display for RimeStartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RimeStartError::NotCompiledIn => {
                write!(f, "built without librime (librime-devel is required); this backend does not include an IME engine")
            }
            RimeStartError::AlreadyStarted => write!(f, "librime can only be started once per process"),
            RimeStartError::BadPath => write!(f, "the directory path contains invalid characters"),
            RimeStartError::Init => write!(f, "librime initialization failed"),
            RimeStartError::Schema(id) => {
                write!(f, "cannot select scheme {id} (deployment may have failed, or the scheme identifier is wrong)")
            }
            RimeStartError::Canary => write!(
                f,
                "the scheme was selected but its built-in check failed: it may have been built with errors (see librime's errors in the log)"
            ),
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

    use super::{Canary, RimeOptions, RimeStartError};
    use crate::engine::DEFAULT_PAGE_SIZE;
    use crate::ime::{Ime, ImeContext};

    // ---- librime's C structs (`rime_api.h`, the librime 1.x non-stdbool variant) ----
    //
    // The layout is hand-written; there is no bindgen and no C shim. Correctness rests on three lines of defense:
    // 1. Runtime: the table returned by `rime_get_api()` carries its own `data_size`; if it is too short, startup is refused (see `api()`);
    // 2. Container tests (`tests/real_rime*.rs`) really call every function used here;
    // 3. Checked once against the C header's `offsetof`; the method is recorded in `backends/wanxiang/README.md`.
    // Only fields up to the last one used are declared: librime itself negotiates the version by `data_size`, and the table has more fields after that.

    /// librime's `Bool` (`int`).
    type Bool = c_int;
    type SessionId = usize;
    /// Unused function-pointer slot, a placeholder only.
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

    /// Prefix of `RimeApi`: up to `candidate_list_end`. Unused slots are filled with `Unused` placeholders; the count is checked against the C header.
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
        // From schema_open through the get_item/list family (config, module and directory functions)
        _config_and_misc: [Unused; 34],
        /// Raw input: every key of the composition. A partial selection does not remove the keys it used (checked on librime 1.16).
        get_input: unsafe extern "C" fn(SessionId) -> *const c_char,
        _get_caret_pos: Unused,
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

    /// Gets librime's function table. Returns `None` if the table is shorter than the prefix we declare (librime too old).
    fn api() -> Option<&'static RimeApi> {
        // SAFETY: rime_get_api returns a pointer to librime's internal static table (or null), valid for the whole process.
        let ptr = unsafe { rime_get_api() };
        // SAFETY: when non-null it points to a table containing at least `data_size`; read only that field first, and use the whole table only if it is long enough.
        let size = unsafe { ptr.cast::<c_int>().as_ref() }?;
        let needed = offset_of!(RimeApi, candidate_list_end) + size_of::<usize>();
        if (*size as usize).saturating_add(size_of::<c_int>()) < needed {
            return None;
        }
        // SAFETY: the table has at least `needed` bytes, the field layout matches the prefix of rime_api.h, and the function pointers are non-null.
        unsafe { ptr.as_ref() }
    }

    static STARTED: AtomicBool = AtomicBool::new(false);

    pub struct RimeIme {
        api: &'static RimeApi,
        schema: CString,
        max_candidates: usize,
        /// Scheme and dictionary versions, read once at startup (see `software::rime_data_version`).
        data_version: Option<String>,
        /// librime's session interface is not guaranteed to be concurrency-safe, so all calls take this lock first.
        lock: Mutex<()>,
    }

    /// Copies a C string returned by librime into a `String`; a null pointer gives `None`.
    ///
    /// # Safety
    /// `ptr` is null, or points to a NUL-terminated string valid for the duration of this call.
    unsafe fn copy_string(ptr: *const c_char) -> Option<String> {
        if ptr.is_null() {
            return None;
        }
        Some(CStr::from_ptr(ptr).to_string_lossy().into_owned())
    }

    impl RimeIme {
        /// Initializes librime and deploys it (compiles the scheme and dictionaries, which can take over ten seconds), and confirms the scheme can be selected. Blocking call.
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
            // Empty log directory: write to standard error only; no log file is written in the user directory.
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
            // Consistent with RIME_STRUCT_INIT: data_size is the struct size minus data_size itself.
            traits.data_size = (size_of::<Traits>() - size_of::<c_int>()) as c_int;
            // SAFETY: the traits strings are NUL-terminated and live until the end of this function; librime copies them in setup and initialize.
            unsafe {
                (api.setup)(&mut traits);
                (api.initialize)(&mut traits);
                // Deploy: blocks until done when needed. The return value (whether a deploy actually happened) is not used here.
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
            // Create a trial session and destroy it: if deployment failed, the scheme cannot be selected here, so the failure is caught at startup.
            // Then the built-in check (see `Canary`): a scheme built with errors selects fine and is only caught by what it produces.
            match ime.create_session() {
                Some(id) => {
                    let passed = options.canary.as_ref().is_none_or(|canary| ime.passes_canary(id, canary));
                    ime.destroy_session(id);
                    if passed {
                        Ok(ime)
                    } else {
                        Err(RimeStartError::Canary)
                    }
                }
                None => Err(RimeStartError::Schema(options.schema.clone())),
            }
        }

        /// Types the canary keys into the session and checks that its text is on the first page. The composition is cleared afterwards.
        fn passes_canary(&self, id: u64, canary: &Canary) -> bool {
            for ch in canary.keys.chars() {
                self.process_key(id, ch as u32, 0);
            }
            let _ = self.take_commit(id);
            let passed = self
                .context(id)
                .is_some_and(|ctx| ctx.composing && ctx.candidates.iter().take(DEFAULT_PAGE_SIZE as usize).any(|t| t == canary.text));
            self.clear(id);
            passed
        }

        fn guard(&self) -> MutexGuard<'_, ()> {
            self.lock.lock().unwrap_or_else(|e| e.into_inner())
        }

        /// Gets the text of candidates from the full table, up to `max_candidates`. The caller holds the lock.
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
            // SAFETY: it is a valid iterator struct; after a successful begin it must be finished with end, which the code below guarantees.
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
            // SAFETY: get_version is in the table's prefix (the table reaches at least candidate_list_end); it returns librime's internal static string, which may be empty.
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
            // SAFETY: schema is a valid C string; if the scheme cannot be selected, destroy the session just created.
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
            // SAFETY: destroying a nonexistent session is harmless in librime.
            unsafe { (self.api.destroy_session)(id as SessionId) };
        }

        fn process_key(&self, id: u64, keycode: u32, mask: u32) -> bool {
            let _g = self.guard();
            // SAFETY: plain value arguments.
            unsafe { (self.api.process_key)(id as SessionId, keycode as c_int, mask as c_int) != 0 }
        }

        fn take_commit(&self, id: u64) -> Option<String> {
            let _g = self.guard();
            let mut commit = Commit { data_size: 0, text: std::ptr::null_mut() };
            commit.data_size = (size_of::<Commit>() - size_of::<c_int>()) as c_int;
            // SAFETY: commit is a valid output struct; on success the text is copied first, then handed back to librime to free.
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
            // SAFETY: ctx is a valid output struct; on success the needed fields are copied first, then handed back to librime to free.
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
            // SAFETY: plain value arguments.
            unsafe { (self.api.select_candidate)(id as SessionId, index) != 0 }
        }

        fn clear(&self, id: u64) {
            let _g = self.guard();
            // SAFETY: plain value arguments.
            unsafe { (self.api.clear_composition)(id as SessionId) };
        }

        fn raw_input(&self, id: u64) -> Option<String> {
            let _g = self.guard();
            // SAFETY: plain value argument. librime returns its own buffer (null when the session does not exist); it is copied before the lock is released.
            unsafe { copy_string((self.api.get_input)(id as SessionId)) }
        }
    }

    impl Drop for RimeIme {
        fn drop(&mut self) {
            let _g = self.guard();
            // SAFETY: there is only this one instance in the process; the caller has already destroyed its own session.
            unsafe { (self.api.finalize)() };
            STARTED.store(false, Ordering::SeqCst);
        }
    }

    /// Numbers obtained by checking the hand-written layout against the C header (x86_64, librime 1.16's `rime_api.h`, using `offsetof` and `sizeof`).
    /// If the header changes field order or types, this will not be detected automatically: measure again (see README for the method).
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
            assert_eq!(offset_of!(RimeApi, get_input), 560);
            assert_eq!(offset_of!(RimeApi, select_candidate), 576);
            assert_eq!(offset_of!(RimeApi, candidate_list_begin), 608);
            assert_eq!(offset_of!(RimeApi, candidate_list_next), 616);
            assert_eq!(offset_of!(RimeApi, candidate_list_end), 624);
        }
    }
}

#[cfg(pinshuo_rime)]
pub use real::RimeIme;

/// Placeholder used when there is no librime: cannot start.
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
