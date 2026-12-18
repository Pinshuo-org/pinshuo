//! Candidate window: a non-focus-stealing topmost pop-up window, drawn with GDI, horizontal candidate layout, click to pick.
use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::sync::Once;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const CLASS_NAME: PCWSTR = w!("PinshuoCandidateWindow");
const PAD_X: i32 = 10;
const PAD_Y: i32 = 6;
const GAP: i32 = 14;

static REGISTER: Once = Once::new();

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}

struct Inner {
    hwnd: Cell<HWND>,
    font: Cell<HFONT>,
    labels: RefCell<Vec<Vec<u16>>>,
    highlight: Cell<usize>,
    cells: RefCell<Vec<RECT>>,
    size: Cell<SIZE>,
    on_pick: Box<dyn Fn(u32)>,
}

pub struct CandidateWindow {
    // Box: the window procedure gets a raw pointer via GWLP_USERDATA, so the address must be stable.
    inner: Box<Inner>,
}

impl CandidateWindow {
    pub fn new(on_pick: Box<dyn Fn(u32)>) -> Self {
        CandidateWindow {
            inner: Box::new(Inner {
                hwnd: Cell::new(HWND::default()),
                font: Cell::new(HFONT::default()),
                labels: RefCell::new(Vec::new()),
                highlight: Cell::new(0),
                cells: RefCell::new(Vec::new()),
                size: Cell::new(SIZE::default()),
                on_pick,
            }),
        }
    }

    fn ensure_window(&self) -> bool {
        let inner = &*self.inner;
        if !inner.hwnd.get().is_invalid() {
            return true;
        }
        let module = crate::com::module_handle();
        REGISTER.call_once(|| unsafe {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(wnd_proc),
                hInstance: HINSTANCE(module.0),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: CLASS_NAME,
                style: CS_DROPSHADOW,
                ..Default::default()
            };
            RegisterClassExW(&wc);
        });
        unsafe {
            // Each monitor scales separately: the window is created DPI-aware per monitor, and coordinates use the screen pixels given by TSF directly.
            let old = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                CLASS_NAME,
                w!(""),
                WS_POPUP,
                0,
                0,
                10,
                10,
                None,
                None,
                Some(HINSTANCE(module.0)),
                Some(inner as *const Inner as *const c_void),
            );
            if !old.is_invalid() {
                SetThreadDpiAwarenessContext(old);
            }
            match hwnd {
                Ok(h) => {
                    inner.hwnd.set(h);
                    true
                }
                Err(_) => false,
            }
        }
    }

    pub fn show(&self, texts: &[String], highlight: u32, x: i32, y: i32) {
        if texts.is_empty() {
            self.hide();
            return;
        }
        if !self.ensure_window() {
            return;
        }
        let inner = &*self.inner;
        {
            let mut labels = inner.labels.borrow_mut();
            labels.clear();
            for (i, t) in texts.iter().enumerate() {
                labels.push(format!("{} {}", i + 1, t).encode_utf16().collect());
            }
        }
        inner.highlight.set(if (highlight as usize) < texts.len() { highlight as usize } else { 0 });
        let hwnd = inner.hwnd.get();
        unsafe {
            let dpi = GetDpiForWindow(hwnd) as i32;
            let font_px = -(18 * dpi + 48) / 96; // Rounded value of MulDiv(18, dpi, 96)
            let old_font = inner.font.replace(CreateFontW(
                font_px,
                0,
                0,
                0,
                FW_NORMAL.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
                w!("Microsoft YaHei UI"),
            ));
            if !old_font.is_invalid() {
                let _ = DeleteObject(old_font.into());
            }
            let dc = GetDC(Some(hwnd));
            inner.layout_and_paint(dc, false);
            ReleaseDC(Some(hwnd), dc);

            // If it does not fit, pull it back: do not exceed the work area of the monitor the caret is on.
            let size = inner.size.get();
            let mut x = x;
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            if GetMonitorInfoW(MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool() {
                if x + size.cx > mi.rcWork.right {
                    x = mi.rcWork.right - size.cx;
                }
                if x < mi.rcWork.left {
                    x = mi.rcWork.left;
                }
            }
            let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), x, y, size.cx, size.cy, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            let _ = InvalidateRect(Some(hwnd), None, true);
        }
    }

    pub fn hide(&self) {
        let hwnd = self.inner.hwnd.get();
        if !hwnd.is_invalid() {
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        }
    }
}

impl Drop for CandidateWindow {
    fn drop(&mut self) {
        let inner = &*self.inner;
        unsafe {
            let hwnd = inner.hwnd.get();
            if !hwnd.is_invalid() {
                let _ = DestroyWindow(hwnd);
            }
            let font = inner.font.get();
            if !font.is_invalid() {
                let _ = DeleteObject(font.into());
            }
        }
    }
}

impl Inner {
    /// Layout (when paint is false, only computes the size and each cell's rectangle).
    unsafe fn layout_and_paint(&self, dc: HDC, paint: bool) {
        let old = SelectObject(dc, self.font.get().into());
        let labels = self.labels.borrow();
        let mut cells = self.cells.borrow_mut();
        cells.clear();
        let mut x = PAD_X;
        let mut height = 0;
        for label in labels.iter() {
            let mut s = SIZE::default();
            let _ = GetTextExtentPoint32W(dc, label, &mut s);
            cells.push(RECT { left: x - 4, top: PAD_Y - 2, right: x + s.cx + 4, bottom: PAD_Y + s.cy + 2 });
            x += s.cx + GAP;
            height = height.max(s.cy);
        }
        let size = SIZE { cx: x - GAP + PAD_X, cy: height + PAD_Y * 2 };
        self.size.set(size);
        if paint {
            let all = RECT { left: 0, top: 0, right: size.cx, bottom: size.cy };
            let bg = CreateSolidBrush(rgb(250, 250, 250));
            FillRect(dc, &all, bg);
            let _ = DeleteObject(bg.into());
            FrameRect(dc, &all, HBRUSH(GetStockObject(GRAY_BRUSH).0));
            SetBkMode(dc, TRANSPARENT);
            for (i, label) in labels.iter().enumerate() {
                let hot = i == self.highlight.get();
                if hot {
                    let sel = CreateSolidBrush(rgb(0, 120, 215));
                    FillRect(dc, &cells[i], sel);
                    let _ = DeleteObject(sel.into());
                }
                SetTextColor(dc, if hot { rgb(255, 255, 255) } else { rgb(20, 20, 20) });
                let _ = TextOutW(dc, cells[i].left + 4, PAD_Y, label);
            }
        }
        SelectObject(dc, old);
    }

    unsafe fn handle(&self, hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        match msg {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize), // Clicking a candidate must not steal the application's focus
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut ps);
                self.layout_and_paint(dc, true);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let pt = POINT { x: (lp.0 & 0xffff) as i16 as i32, y: ((lp.0 >> 16) & 0xffff) as i16 as i32 };
                // First compute which cell was hit, then release the borrow: on_pick comes back into the text service, which may call show again.
                let hit = self.cells.borrow().iter().position(|c| PtInRect(c, pt).as_bool());
                if let Some(i) = hit {
                    (self.on_pick)(i as u32);
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let mut inner = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as usize as *const Inner;
    if msg == WM_NCCREATE {
        inner = (*(lp.0 as *const CREATESTRUCTW)).lpCreateParams as *const Inner;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, inner as usize as _); // On 32-bit this is i32, on 64-bit isize
        if let Some(i) = inner.as_ref() {
            i.hwnd.set(hwnd); // CreateWindowEx has not returned yet, but the window procedure needs it first
        }
    }
    if let Some(i) = inner.as_ref() {
        if msg == WM_NCDESTROY {
            i.hwnd.set(HWND::default());
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        } else {
            // A panic must not cross the window procedure.
            return std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| i.handle(hwnd, msg, wp, lp))).unwrap_or(LRESULT(0));
        }
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}
