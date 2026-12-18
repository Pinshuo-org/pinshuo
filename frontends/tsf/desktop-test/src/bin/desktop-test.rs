//! Desktop test: in a real Windows desktop session, the real TSF sends keys into the real DLL, which talks through the real proxy to a fake Gateway.
//!
//! This process opens a window with an edit box and activates the Pinshuo IME only for this process (TF_IPPMF_FORPROCESS, does not change the user's default IME),
//! types n i h a o and 1 with SendInput, reads back the edit box text, and asserts the composition (buffer is empty during composition), candidate window and commit. The DLL must be registered first (regsvr32, administrator),
//! and a fake Gateway must be running (fake-gateway.exe, see scripts/desktop-test.ps1).
//!
//! Usage: desktop-test.exe <Gateway address 127.0.0.1:port> [screenshot.bmp]
//! Run in an interactive desktop session (session 0 over SSH cannot see the desktop, and SendInput has no effect).
//! PASS / FAIL lines, the last line `ALL PASS` or `FAILURES: n`, and the exit code (0 all passed, 1 failures, 2 usage, 3 COM initialization failed, 99 watchdog)
//! Byte-for-byte identical to the C++ version.

#[cfg(not(windows))]
fn main() {
    eprintln!("desktop-test only runs on Windows, in an interactive desktop session");
    std::process::exit(2);
}

#[cfg(windows)]
fn main() {
    std::process::exit(imp::run());
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::io::Write;
    use std::sync::atomic::{AtomicI32, AtomicIsize, Ordering};
    use std::sync::OnceLock;
    use std::time::Duration;

    use windows::core::{w, Interface, GUID};
    use windows::Win32::Foundation::*;
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::System::Com::*;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::SystemInformation::GetTickCount64;
    use windows::Win32::System::Threading::{ExitProcess, GetCurrentProcessId};
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    use windows::Win32::UI::TextServices::*;
    use windows::Win32::UI::WindowsAndMessaging::*;

    // Same as CLSID_PINSHUO / GUID_PROFILE in the dll (the C++ version's guids.h).
    const CLSID_PINSHUO: GUID = GUID::from_u128(0x6142a2be_64f5_45be_a3cd_5fecf13b9457);
    const GUID_PROFILE: GUID = GUID::from_u128(0x93b0acec_5730_439b_b33b_4b218947f429);
    const LANG_ID: u16 = 0x0804;

    static FAILURES: AtomicI32 = AtomicI32::new(0);
    static EDIT: AtomicIsize = AtomicIsize::new(0);
    /// Appends one line per step and flushes it immediately: if the test hangs, the last line shows where it is stuck.
    static TRACE_PATH: OnceLock<String> = OnceLock::new();

    fn edit() -> HWND {
        HWND(EDIT.load(Ordering::SeqCst) as *mut c_void)
    }

    fn out(line: &str) {
        let mut so = std::io::stdout();
        let _ = writeln!(so, "{line}");
        let _ = so.flush();
    }

    fn step(what: &str) {
        out(&format!("STEP {what}"));
        if let Some(path) = TRACE_PATH.get() {
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                let _ = writeln!(f, "{} {}", unsafe { GetTickCount64() }, what);
            }
        }
    }

    fn check(ok: bool, what: &str) {
        out(&format!("{} {}", if ok { "PASS" } else { "FAIL" }, what));
        if !ok {
            FAILURES.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn pump(ms: u64) {
        use std::sync::atomic::AtomicU32;
        static TRACED: AtomicU32 = AtomicU32::new(0); // Only records the first few hundred messages: the last line shows which message it got stuck in
        let trace = TRACE_PATH.get().is_some();
        let until = unsafe { GetTickCount64() } + ms;
        if trace && TRACED.load(Ordering::Relaxed) < 300 {
            step(&format!("pump enter {ms} ms"));
        }
        while unsafe { GetTickCount64() } < until {
            let mut msg = MSG::default();
            while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                if trace && TRACED.load(Ordering::Relaxed) < 300 {
                    TRACED.fetch_add(1, Ordering::Relaxed);
                    step(&format!("dispatch msg 0x{:04x} hwnd={:016X}", msg.message, msg.hwnd.0 as usize));
                }
                unsafe {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        if trace && TRACED.load(Ordering::Relaxed) < 300 {
            step("pump exit");
        }
    }

    fn edit_text() -> Vec<u16> {
        unsafe {
            let n = GetWindowTextLengthW(edit()).max(0) as usize;
            let mut buf = vec![0u16; n + 1];
            let got = GetWindowTextW(edit(), &mut buf).max(0) as usize;
            buf.truncate(got);
            buf
        }
    }

    /// On failure, prints the read-back text as UTF-16 code units: differences that look identical on screen but are not equal (extra zero-width characters, newlines) become visible.
    fn units(s: &[u16]) -> String {
        let mut out = format!("[{} units:", s.len());
        for c in s {
            out.push_str(&format!(" {c:04x}"));
        }
        out.push(']');
        out
    }

    fn utf16(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    fn tap_key(vk: u16) {
        unsafe {
            let scan = MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) as u16;
            let down = INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: scan, dwFlags: KEYBD_EVENT_FLAGS(0), time: 0, dwExtraInfo: 0 } },
            };
            let mut up = down;
            up.Anonymous.ki.dwFlags = KEYEVENTF_KEYUP;
            SendInput(&[down, up], std::mem::size_of::<INPUT>() as i32);
        }
        pump(250); // Give TSF, the proxy and the Gateway one round trip per key
    }

    unsafe extern "system" fn wnd_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if m == WM_DESTROY {
            PostQuitMessage(0);
        }
        // The Alt tap simulated when stealing the foreground makes DefWindowProc enter the system menu's modal loop; DispatchMessage then never returns and the whole test hangs. Do not enter menu mode.
        const SC_KEYMENU: usize = 0xF100;
        if m == WM_SYSCOMMAND && (w.0 & 0xFFF0) == SC_KEYMENU {
            return LRESULT(0);
        }
        DefWindowProcW(h, m, w, l)
    }

    /// Captures the whole primary screen as a BMP (24-bit), for visual inspection.
    fn save_screenshot(path: &str) {
        unsafe {
            let w = GetSystemMetrics(SM_CXSCREEN);
            let h = GetSystemMetrics(SM_CYSCREEN);
            let screen = GetDC(None);
            let mem = CreateCompatibleDC(Some(screen));
            let bmp = CreateCompatibleBitmap(screen, w, h);
            SelectObject(mem, bmp.into());
            let _ = BitBlt(mem, 0, 0, w, h, Some(screen), 0, 0, SRCCOPY | CAPTUREBLT);
            let mut bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 24,
                    ..Default::default()
                },
                ..Default::default()
            };
            let stride = ((w as usize * 3 + 3) / 4) * 4;
            let mut pixels = vec![0u8; stride * h as usize];
            GetDIBits(mem, bmp, 0, h as u32, Some(pixels.as_mut_ptr() as *mut c_void), &mut bi, DIB_RGB_COLORS);
            // BITMAPFILEHEADER (14 bytes, little-endian) + BITMAPINFOHEADER (40 bytes) + pixels.
            let off_bits = 14u32 + 40;
            let mut file = Vec::with_capacity(off_bits as usize + pixels.len());
            file.extend_from_slice(&0x4d42u16.to_le_bytes());
            file.extend_from_slice(&(off_bits + pixels.len() as u32).to_le_bytes());
            file.extend_from_slice(&0u32.to_le_bytes());
            file.extend_from_slice(&off_bits.to_le_bytes());
            let hd = &bi.bmiHeader;
            file.extend_from_slice(&hd.biSize.to_le_bytes());
            file.extend_from_slice(&hd.biWidth.to_le_bytes());
            file.extend_from_slice(&hd.biHeight.to_le_bytes());
            file.extend_from_slice(&hd.biPlanes.to_le_bytes());
            file.extend_from_slice(&hd.biBitCount.to_le_bytes());
            file.extend_from_slice(&hd.biCompression.to_le_bytes());
            file.extend_from_slice(&hd.biSizeImage.to_le_bytes());
            file.extend_from_slice(&hd.biXPelsPerMeter.to_le_bytes());
            file.extend_from_slice(&hd.biYPelsPerMeter.to_le_bytes());
            file.extend_from_slice(&hd.biClrUsed.to_le_bytes());
            file.extend_from_slice(&hd.biClrImportant.to_le_bytes());
            file.extend_from_slice(&pixels);
            let _ = std::fs::write(path, file);
            let _ = DeleteObject(bmp.into());
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
        }
    }

    /// Watchdog: if the whole test exceeds the time limit, take a screenshot, record the last step, and exit with 99, so a window is not left hanging on the desktop forever.
    fn start_watchdog(shot: String, seconds: u64) {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(seconds));
            step(&format!("WATCHDOG: the test did not finish in {seconds} s"));
            if !shot.is_empty() {
                save_screenshot(&format!("{shot}.hang.bmp"));
            }
            unsafe { ExitProcess(99) };
        });
    }

    fn candidate_window_visible() -> bool {
        unsafe { FindWindowW(w!("PinshuoCandidateWindow"), None).map(|h| IsWindowVisible(h).as_bool()).unwrap_or(false) }
    }

    /// Visible top-level window rectangle (screen physical pixels) of the UI helper process (pinshuo-ui.exe). The candidate card is the one with the click-through style.
    fn helper_windows() -> Vec<(RECT, u32)> {
        use windows::core::BOOL;
        use windows::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION};
        unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let found = &mut *(lparam.0 as *mut Vec<(RECT, u32)>);
            if !IsWindowVisible(hwnd).as_bool() {
                return BOOL(1);
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return BOOL(1) };
            let mut buf = [0u16; 512];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_FORMAT(0), windows::core::PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
            let _ = CloseHandle(process);
            if ok && String::from_utf16_lossy(&buf[..len as usize]).to_lowercase().ends_with("pinshuo-ui.exe") {
                let mut rc = RECT::default();
                if GetWindowRect(hwnd, &mut rc).is_ok() {
                    found.push((rc, GetWindowLongW(hwnd, GWL_EXSTYLE) as u32));
                }
            }
            BOOL(1)
        }
        let mut found: Vec<(RECT, u32)> = Vec::new();
        unsafe {
            let _ = EnumWindows(Some(each), LPARAM(&mut found as *mut _ as isize));
        }
        found
    }

    /// Candidate card: the window that is click-through (WS_EX_TRANSPARENT), topmost and non-activating.
    fn card_window() -> Option<RECT> {
        const WS_EX_TRANSPARENT: u32 = 0x20;
        const WS_EX_TOPMOST: u32 = 0x8;
        const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
        helper_windows().into_iter().find(|(_, ex)| ex & (WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE) == (WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE)).map(|(rc, _)| rc)
    }

    pub fn run() -> i32 {
        let args: Vec<String> = std::env::args_os().skip(1).map(|a| a.to_string_lossy().into_owned()).collect();
        if args.is_empty() {
            eprintln!("usage: desktop-test <gateway 127.0.0.1:port> [screenshot.bmp]");
            return 2;
        }
        let gateway = args[0].clone();
        let shot = args.get(1).cloned().unwrap_or_default();
        if !shot.is_empty() {
            let _ = TRACE_PATH.set(format!("{shot}.trace.txt"));
        }
        step("start");
        start_watchdog(shot.clone(), 60);
        // The proxy is started by the DLL on the first keypress and inherits this process's environment: it points to the fake Gateway and uses a separate pipe name, so it does not touch the user's own proxy.
        std::env::set_var("PINSHUO_GATEWAY_ADDR", &gateway);
        std::env::set_var("PINSHUO_TSF_PIPE", format!("\\\\.\\pipe\\pinshuo-tsf-desktop-test-{}", unsafe { GetCurrentProcessId() }));
        // Card mode: the candidate card and tray are drawn by the real helper process (PINSHUO_UI_BIN points to it), using a separate pipe name; otherwise the helper process is turned off and only the system candidate window is tested.
        let card_mode = std::env::var_os("PINSHUO_DESKTOP_CARD").is_some();
        if card_mode && std::env::var_os("PINSHUO_UI_SOCKET").is_none() {
            std::env::set_var("PINSHUO_UI_SOCKET", format!("\\\\.\\pipe\\pinshuo-ui-desktop-test-{}", unsafe { GetCurrentProcessId() }));
        } else if !card_mode {
            std::env::set_var("PINSHUO_UI", "off");
        }

        step("CoInitializeEx");
        if unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_err() {
            return 3;
        }

        unsafe {
            let instance = GetModuleHandleW(None).unwrap_or_default();
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wnd_proc),
                hInstance: instance.into(),
                lpszClassName: w!("PinshuoDesktopTest"),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as usize as *mut c_void),
                ..Default::default()
            };
            RegisterClassW(&wc);
            step("CreateWindow");
            let top = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("PinshuoDesktopTest"),
                w!("Pinshuo TSF desktop test"),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                200,
                200,
                640,
                220,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .unwrap_or_default();
            let edit_hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("EDIT"),
                w!(""),
                WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                20,
                20,
                580,
                40,
                Some(top),
                None,
                Some(instance.into()),
                None,
            )
            .unwrap_or_default();
            EDIT.store(edit_hwnd.0 as isize, Ordering::SeqCst);
            let font = CreateFontW(-28, 0, 0, 0, FW_NORMAL.0 as i32, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Microsoft YaHei UI"));
            SendMessageW(edit_hwnd, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));
            step("ShowWindow");
            let _ = ShowWindow(top, SW_SHOW);
            // Gain the foreground: simulate an Alt tap to release the foreground lock, then set focus.
            keybd_event(VK_MENU.0 as u8, 0, KEYBD_EVENT_FLAGS(0), 0);
            keybd_event(VK_MENU.0 as u8, 0, KEYEVENTF_KEYUP, 0);
            let _ = SetForegroundWindow(top);
            let _ = SetFocus(Some(edit_hwnd));
            step("foreground");
            pump(500);
            check(GetForegroundWindow() == top, "the test window is in the foreground");

            step("CoCreateInstance profile manager");
            let profiles = CoCreateInstance::<_, ITfInputProcessorProfileMgr>(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER);
            check(profiles.is_ok(), "TSF profile manager is available");
            let Ok(profiles) = profiles else { return 1 };
            step("ActivateProfile");
            let hr = profiles.ActivateProfile(TF_PROFILETYPE_INPUTPROCESSOR, LANG_ID, &CLSID_PINSHUO, &GUID_PROFILE, HKL::default(), TF_IPPMF_FORPROCESS | TF_IPPMF_ENABLEPROFILE);
            let code = match &hr {
                Ok(()) => 0,
                Err(e) => e.code().0,
            };
            check(hr.is_ok(), &format!("ActivateProfile for this process succeeds (hr={code})"));
            pump(1500); // TIP loads and the app hands focus to it

            step("typing nihao");
            for c in "nihao".bytes() {
                tap_key((c - b'a' + b'A') as u16);
            }
            pump(300);
            // In Win32, EDIT only draws the composition string on screen during TSF composition; the GetWindowText buffer only has content after commit.
            // So what is verified here is "the preedit went through the TSF composition and was not inserted directly into the text"; the visible preedit content is supported by the screenshot and is not asserted automatically here.
            let t = edit_text();
            check(t.is_empty(), &format!("while composing, the edit buffer is still empty (the preedit is a TSF composition), got {}", units(&t)));
            if card_mode {
                // The system candidate window briefly appears on the first keypress; the helper process confirms it is displayed, then yields: wait for it to settle.
                // The helper process may have been started by this keypress (Qt cold start plus handshake), so wait up to 12 seconds.
                let mut card = None;
                for _ in 0..24 {
                    pump(500);
                    card = card_window();
                    if card.is_some() {
                        break;
                    }
                }
                pump(1000);
                let card = card.and_then(|_| card_window());
                check(card.is_some(), "the helper's candidate card is showing (topmost, click-through, no-activate)");
                check(!candidate_window_visible(), "the GDI candidate window gives way to the card");
                // Floating toolbar: when the IME gets focus, the helper process shows it (topmost, non-activating, not click-through).
                const WS_EX_TRANSPARENT: u32 = 0x20;
                const WS_EX_TOPMOST: u32 = 0x8;
                for (rc, ex) in helper_windows() {
                    out(&format!("INFO helper window {},{},{},{} ex={ex:#x}", rc.left, rc.top, rc.right, rc.bottom));
                }
                let toolbar = helper_windows().into_iter().find(|(_, ex)| ex & WS_EX_TRANSPARENT == 0 && ex & WS_EX_TOPMOST != 0);
                check(toolbar.is_some(), "the helper's floating toolbar is showing (topmost, clickable)");
                if let Some((rc, _)) = toolbar {
                    out(&format!("INFO toolbar {},{},{},{}", rc.left, rc.top, rc.right, rc.bottom));
                }
                if let Some(rc) = card {
                    let mut edit_rc = RECT::default();
                    let _ = GetWindowRect(edit(), &mut edit_rc);
                    out(&format!("INFO card {},{},{},{} edit {},{},{},{}", rc.left, rc.top, rc.right, rc.bottom, edit_rc.left, edit_rc.top, edit_rc.right, edit_rc.bottom));
                    // Card placed near the caret (in the edit box, toward the left): top edge a little below the edit box's top edge, left edge close to the edit box's left edge.
                    let near = rc.top >= edit_rc.top && rc.top <= edit_rc.bottom + 200 && (rc.left - edit_rc.left).abs() <= 500;
                    check(near, "the card is placed next to the caret in the edit box");
                }
            } else {
                check(candidate_window_visible(), "the candidate window is visible while composing");
            }
            if !shot.is_empty() {
                save_screenshot(&shot);
            }

            step("typing 1");
            tap_key(b'1' as u16);
            pump(300);
            let t = edit_text();
            check(t == utf16("你好"), &format!("digit 1 commits \"你好\" into the edit box, got {}", units(&t)));
            check(!candidate_window_visible(), "the candidate window is hidden after the commit");
            if card_mode {
                pump(3500); // After the cumulative line's linger (LINGER), collapse
                check(card_window().is_none(), "the card is gone after the run ends");
            }

            // With no composition, the space is handed back to the application: one extra space in the edit box.
            step("typing space");
            tap_key(VK_SPACE.0);
            check(edit_text() == utf16("你好 "), "with no composition, space reaches the application");

            // ActivateProfile(FORPROCESS | ENABLEPROFILE) limits only the "activation" to this process, but "enabling" is written to the user's account: if not undone,
            // other applications launched later would also load this IME. Undo the enabling this test did when the test ends.
            if let Ok(legacy) = profiles.cast::<ITfInputProcessorProfiles>() {
                let off = legacy.EnableLanguageProfile(&CLSID_PINSHUO, LANG_ID, &GUID_PROFILE, false);
                let code = match &off {
                    Ok(()) => 0,
                    Err(e) => e.code().0,
                };
                check(off.is_ok(), &format!("the profile enabled by this test is disabled again (hr={code})"));
            }
            let _ = DestroyWindow(top);
            pump(100);
            CoUninitialize();
        }
        let failures = FAILURES.load(Ordering::SeqCst);
        out(&if failures == 0 { "ALL PASS".to_string() } else { format!("FAILURES: {failures}") });
        if failures == 0 {
            0
        } else {
            1
        }
    }
}
