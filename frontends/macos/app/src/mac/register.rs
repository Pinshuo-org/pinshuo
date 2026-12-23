//! `--register` and `--disable`: tell the Text Input Sources service about Pinshuo.app for the current user (Carbon's TIS API).
//!
//! Must run in the user's login session, not as root: the package's postinstall runs it through `launchctl asuser`. A newly installed input method
//! appears in System Settings → Keyboard → Input Sources once registered; enabling it adds it to the input menu.

use std::ffi::c_void;
use std::process::ExitCode;

use objc2::rc::Retained;
use objc2_foundation::{NSBundle, NSDictionary, NSString, NSURL};

type CFTypeRef = *const c_void;
type OSStatus = i32;

#[link(name = "Carbon", kind = "framework")]
extern "C" {
    static kTISPropertyBundleID: CFTypeRef;
    fn TISRegisterInputSource(location: CFTypeRef) -> OSStatus;
    fn TISCreateInputSourceList(properties: CFTypeRef, include_all_installed: u8) -> CFTypeRef;
    fn TISEnableInputSource(source: CFTypeRef) -> OSStatus;
    fn TISDisableInputSource(source: CFTypeRef) -> OSStatus;
}

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFArrayGetCount(array: CFTypeRef) -> isize;
    fn CFArrayGetValueAtIndex(array: CFTypeRef, index: isize) -> CFTypeRef;
    fn CFRelease(object: CFTypeRef);
}

fn bundle_url(path: Option<&str>) -> Option<Retained<NSURL>> {
    match path {
        Some(path) => Some(NSURL::fileURLWithPath(&NSString::from_str(path))),
        None => Some(NSBundle::mainBundle().bundleURL()),
    }
}

fn bundle_id(path: Option<&str>) -> Option<Retained<NSString>> {
    let bundle = match path {
        Some(path) => NSBundle::bundleWithPath(&NSString::from_str(path))?,
        None => NSBundle::mainBundle(),
    };
    bundle.bundleIdentifier()
}

/// Calls `f` on every input source (installed or not) whose bundle id is `id`. Returns how many there were.
fn for_each_source(id: &NSString, mut f: impl FnMut(CFTypeRef)) -> usize {
    // SAFETY: kTISPropertyBundleID is a CFString constant, toll-free bridged to NSString; the list is a +1 CFArray released here.
    unsafe {
        let key = &*(kTISPropertyBundleID as *const NSString);
        let filter = NSDictionary::<NSString, NSString>::from_slices(&[key], &[id]);
        let list = TISCreateInputSourceList(Retained::as_ptr(&filter) as CFTypeRef, 1);
        if list.is_null() {
            return 0;
        }
        let count = CFArrayGetCount(list);
        for i in 0..count {
            f(CFArrayGetValueAtIndex(list, i));
        }
        CFRelease(list);
        count as usize
    }
}

pub fn register(path: Option<&str>) -> ExitCode {
    let (Some(url), Some(id)) = (bundle_url(path), bundle_id(path)) else {
        eprintln!("pinshuo-macos: --register: not a bundle (pass the path of Pinshuo.app)");
        return ExitCode::from(1);
    };
    // SAFETY: NSURL is toll-free bridged to CFURL.
    let status = unsafe { TISRegisterInputSource(Retained::as_ptr(&url) as CFTypeRef) };
    if status != 0 {
        eprintln!("pinshuo-macos: TISRegisterInputSource failed: {status}");
        return ExitCode::from(1);
    }
    let mut failed = 0;
    let found = for_each_source(&id, |source| {
        // SAFETY: a source from the list, still owned by it.
        if unsafe { TISEnableInputSource(source) } != 0 {
            failed += 1;
        }
    });
    if found == 0 || failed > 0 {
        eprintln!(
            "pinshuo-macos: registered {id}, but enabled {} of {found} input sources",
            found - failed
        );
        return ExitCode::from(1);
    }
    println!("pinshuo-macos: registered and enabled {id} ({found} input sources)");
    ExitCode::SUCCESS
}

pub fn disable() -> ExitCode {
    let Some(id) = bundle_id(None) else {
        eprintln!("pinshuo-macos: --disable: run it from inside Pinshuo.app");
        return ExitCode::from(1);
    };
    let found = for_each_source(&id, |source| {
        // SAFETY: a source from the list, still owned by it.
        let _ = unsafe { TISDisableInputSource(source) };
    });
    println!("pinshuo-macos: disabled {found} input sources of {id}");
    ExitCode::SUCCESS
}
