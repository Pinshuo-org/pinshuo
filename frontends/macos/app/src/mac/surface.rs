//! [`Surface`] on top of the client (`IMKTextInput`) and the shared `IMKCandidates` panel.

use std::cell::RefCell;

use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::MainThreadMarker;
use objc2_app_kit::NSScreen;
use objc2_foundation::{NSArray, NSNotFound, NSRange, NSRect, NSString};
use objc2_input_method_kit::{kIMKLocateCandidatesBelowHint, IMKCandidates};
use pinshuo_frontend_core::host::UiHost;
use pinshuo_frontend_core::types::CaretRect;
use pinshuo_macos_logic::engine::Surface;
use pinshuo_macos_logic::marked::CandidateList;

/// "No replacement range": the client replaces its current marked text, or inserts at the selection.
fn not_found() -> NSRange {
    NSRange::new(NSNotFound as usize, 0)
}

pub struct ClientSurface {
    /// The text input client IMK gave the controller (conforms to `IMKTextInput`).
    client: Retained<AnyObject>,
    candidates: Retained<IMKCandidates>,
    /// The page last shown; `candidates:` hands it to the panel when it asks (during `updateCandidates`).
    shown: RefCell<Vec<String>>,
}

impl ClientSurface {
    pub fn new(client: Retained<AnyObject>, candidates: Retained<IMKCandidates>) -> Self {
        Self {
            client,
            candidates,
            shown: RefCell::new(Vec::new()),
        }
    }

    /// The page for `candidates:`, as the `NSArray` of `NSString` the panel expects.
    pub fn candidate_array(&self) -> Retained<NSArray> {
        let strings: Vec<Retained<NSString>> = self
            .shown
            .borrow()
            .iter()
            .map(|t| NSString::from_str(t))
            .collect();
        let array = NSArray::from_retained_slice(&strings);
        // SAFETY: an NSArray of NSString is an NSArray of objects.
        unsafe { Retained::cast_unchecked(array) }
    }

    /// The line the caret is on, in Cocoa screen coordinates.
    fn caret_line(&self) -> Option<NSRect> {
        let mut line = NSRect::ZERO;
        // SAFETY: IMKTextInput's `attributesForCharacterIndex:lineHeightRectangle:` writes the NSRect; the returned dictionary is not used.
        unsafe {
            let _: Option<Retained<AnyObject>> = msg_send![&*self.client, attributesForCharacterIndex: 0usize, lineHeightRectangle: &mut line];
        }
        (line.size.height > 0.0).then_some(line)
    }

    fn set_marked(&self, text: &str, caret_utf16: usize) {
        let text = NSString::from_str(text);
        // SAFETY: IMKTextInput's `setMarkedText:selectionRange:replacementRange:` takes an NSString or NSAttributedString and two NSRange.
        unsafe {
            let _: () = msg_send![&*self.client, setMarkedText: &*text, selectionRange: NSRange::new(caret_utf16, 0), replacementRange: not_found()];
        }
    }
}

impl Surface for ClientSurface {
    fn hold_escape(&self, on_press: Option<Box<dyn Fn()>>) {
        super::escape::hold(on_press);
    }

    fn show_mode(&self, ascii: bool, timer: &dyn UiHost) {
        super::mode_badge::show(self.caret_line(), ascii, |delay, hide| timer.start_timer(delay, hide));
    }

    fn caret_rect(&self) -> Option<CaretRect> {
        let line = self.caret_line()?;
        // Cocoa's screen origin is the bottom left of the primary screen; the helper wants the top left.
        let screens = NSScreen::screens(MainThreadMarker::new()?);
        let primary = screens.firstObject()?.frame();
        Some(CaretRect {
            x: line.origin.x as f32,
            y: (primary.size.height - line.origin.y - line.size.height) as f32,
            width: line.size.width as f32,
            height: line.size.height as f32,
        })
    }

    fn set_marked_text(&self, text: &str, caret_utf16: usize) {
        self.set_marked(text, caret_utf16);
    }

    fn clear_marked_text(&self) {
        self.set_marked("", 0);
    }

    fn insert_text(&self, text: &str) {
        let text = NSString::from_str(text);
        // SAFETY: IMKTextInput's `insertText:replacementRange:`.
        unsafe {
            let _: () = msg_send![&*self.client, insertText: &*text, replacementRange: not_found()];
        }
    }

    fn show_candidates(&self, list: &CandidateList) {
        *self.shown.borrow_mut() = list.texts.clone();
        // SAFETY: documented IMKCandidates calls on the main thread; `updateCandidates` asks the controller's `candidates:`, which only reads `shown`.
        unsafe {
            self.candidates.updateCandidates();
            self.candidates.show(kIMKLocateCandidatesBelowHint as usize);
            if let Some(row) = list.highlight {
                let id = self
                    .candidates
                    .candidateIdentifierAtLineNumber(row as isize);
                self.candidates.selectCandidateWithIdentifier(id);
            }
        }
    }

    fn hide_candidates(&self) {
        self.shown.borrow_mut().clear();
        // SAFETY: documented IMKCandidates call on the main thread.
        unsafe { self.candidates.hide() };
    }
}
