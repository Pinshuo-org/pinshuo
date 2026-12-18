//! COM entry points: DllMain, class factory, registration and unregistration.
use std::ffi::c_void;
use std::panic::catch_unwind;
use std::sync::atomic::{AtomicI32, AtomicIsize, Ordering};

use windows::core::{implement, w, Interface, Ref, Result, BOOL, GUID, HRESULT, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::*;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Input::KeyboardAndMouse::HKL;
use windows::Win32::UI::TextServices::*;

use crate::service::TextService;

// Identifiers of the Pinshuo TSF text service. Once published, the CLSID and language profile GUID cannot change (users' input method lists are keyed by them).
// Same as the C++ version, so the existing desktop-test.exe can verify this DLL without changes.
const CLSID_PINSHUO: GUID = GUID::from_u128(0x6142a2be_64f5_45be_a3cd_5fecf13b9457);
const GUID_PROFILE: GUID = GUID::from_u128(0x93b0acec_5730_439b_b33b_4b218947f429);
const LANG_ZH_CN: u16 = 0x0804;

static MODULE: AtomicIsize = AtomicIsize::new(0);
pub static OBJECTS: AtomicI32 = AtomicI32::new(0);
static LOCKS: AtomicI32 = AtomicI32::new(0);

pub fn module_handle() -> HMODULE {
    HMODULE(MODULE.load(Ordering::SeqCst) as *mut c_void)
}

#[implement(IClassFactory)]
struct Factory;

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, outer: Ref<windows::core::IUnknown>, riid: *const GUID, ppv: *mut *mut c_void) -> Result<()> {
        if ppv.is_null() || riid.is_null() {
            return Err(E_INVALIDARG.into());
        }
        unsafe { *ppv = std::ptr::null_mut() };
        if outer.is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        catch_unwind(|| {
            let ts: ITfTextInputProcessorEx = TextService::new().into();
            unsafe { ts.query(riid, ppv).ok() }
        })
        .unwrap_or_else(|_| Err(E_FAIL.into()))
    }
    fn LockServer(&self, lock: BOOL) -> Result<()> {
        if lock.as_bool() {
            LOCKS.fetch_add(1, Ordering::SeqCst);
        } else {
            LOCKS.fetch_sub(1, Ordering::SeqCst);
        }
        Ok(())
    }
}

#[no_mangle]
pub extern "system" fn DllMain(module: HMODULE, reason: u32, _: *mut c_void) -> BOOL {
    if reason == 1 {
        // DLL_PROCESS_ATTACH
        MODULE.store(module.0 as isize, Ordering::SeqCst);
        unsafe {
            let _ = DisableThreadLibraryCalls(module);
        }
    }
    BOOL(1)
}

#[no_mangle]
pub unsafe extern "system" fn DllGetClassObject(clsid: *const GUID, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    catch_unwind(|| {
        if ppv.is_null() || clsid.is_null() || riid.is_null() {
            return E_INVALIDARG;
        }
        *ppv = std::ptr::null_mut();
        if *clsid != CLSID_PINSHUO {
            return CLASS_E_CLASSNOTAVAILABLE;
        }
        let f: IClassFactory = Factory.into();
        f.query(riid, ppv)
    })
    .unwrap_or(E_FAIL)
}

#[no_mangle]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    if OBJECTS.load(Ordering::SeqCst) == 0 && LOCKS.load(Ordering::SeqCst) == 0 {
        S_OK
    } else {
        S_FALSE
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn clsid_string() -> String {
    format!("{{{:?}}}", CLSID_PINSHUO).to_uppercase()
}

fn module_path() -> Vec<u16> {
    let mut buf = [0u16; 520];
    let n = unsafe { GetModuleFileNameW(Some(module_handle()), &mut buf) } as usize;
    let mut v = buf[..n].to_vec();
    v.push(0);
    v
}

fn set_string(key: &str, name: PCWSTR, value: &[u16]) -> bool {
    let k = wide(key);
    let bytes = unsafe { std::slice::from_raw_parts(value.as_ptr() as *const u8, value.len() * 2) };
    unsafe { RegSetKeyValueW(HKEY_LOCAL_MACHINE, PCWSTR(k.as_ptr()), name, REG_SZ.0, Some(bytes.as_ptr() as *const c_void), bytes.len() as u32) == ERROR_SUCCESS }
}

const DISPLAY_NAME: &str = "拼说";
const CATEGORIES: [GUID; 3] = [GUID_TFCAT_TIP_KEYBOARD, GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT, GUID_TFCAT_TIPCAP_SYSTRAYSUPPORT];

/// Registration: COM class (HKLM, requires administrator), input method language profile, TSF categories.
fn register() -> Result<()> {
    let key = format!("SOFTWARE\\Classes\\CLSID\\{}", clsid_string());
    let name = wide(DISPLAY_NAME);
    if !set_string(&key, PCWSTR::null(), &name) {
        return Err(E_FAIL.into());
    }
    let server = format!("{key}\\InprocServer32");
    if !set_string(&server, PCWSTR::null(), &module_path()) || !set_string(&server, w!("ThreadingModel"), &wide("Apartment")) {
        return Err(E_FAIL.into());
    }
    unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let r = (|| -> Result<()> {
            let profiles: ITfInputProcessorProfileMgr = CoCreateInstance(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER)?;
            // bEnabledByDefault = FALSE: registering does not mean enabling. TRUE would make the system load it into every running application in that language;
            // the user adds it themselves in Settings > Language, and tests use TF_IPPMF_ENABLEPROFILE to enable it only for this process (decision 0015).
            profiles.RegisterProfile(&CLSID_PINSHUO, LANG_ZH_CN, &GUID_PROFILE, &name[..name.len() - 1], &[], 0, HKL::default(), 0, false, 0)?;
            let cats: ITfCategoryMgr = CoCreateInstance(&CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER)?;
            for c in CATEGORIES {
                cats.RegisterCategory(&CLSID_PINSHUO, &c, &CLSID_PINSHUO)?;
            }
            Ok(())
        })();
        if init.is_ok() {
            CoUninitialize();
        }
        r
    }
}

fn unregister() {
    unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        if let Ok(p) = CoCreateInstance::<_, ITfInputProcessorProfileMgr>(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER) {
            let _ = p.UnregisterProfile(&CLSID_PINSHUO, LANG_ZH_CN, &GUID_PROFILE, 0);
        }
        // UnregisterProfile only removes one language profile; the whole HKLM\SOFTWARE\Microsoft\CTF\TIP\{CLSID} must be deleted by Unregister,
        // otherwise the system is left with an input method entry pointing to the deleted DLL.
        if let Ok(p) = CoCreateInstance::<_, ITfInputProcessorProfiles>(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER) {
            let _ = p.Unregister(&CLSID_PINSHUO);
        }
        if let Ok(c) = CoCreateInstance::<_, ITfCategoryMgr>(&CLSID_TF_CategoryMgr, None, CLSCTX_INPROC_SERVER) {
            for cat in CATEGORIES {
                let _ = c.UnregisterCategory(&CLSID_PINSHUO, &cat, &CLSID_PINSHUO);
            }
        }
        if init.is_ok() {
            CoUninitialize();
        }
        let k = wide(&format!("SOFTWARE\\Classes\\CLSID\\{}", clsid_string()));
        let _ = RegDeleteTreeW(HKEY_LOCAL_MACHINE, PCWSTR(k.as_ptr()));
    }
}

#[no_mangle]
pub extern "system" fn DllRegisterServer() -> HRESULT {
    catch_unwind(|| match register() {
        Ok(()) => S_OK,
        Err(e) => e.code(),
    })
    .unwrap_or(E_FAIL)
}

#[no_mangle]
pub extern "system" fn DllUnregisterServer() -> HRESULT {
    let _ = catch_unwind(unregister);
    S_OK
}
