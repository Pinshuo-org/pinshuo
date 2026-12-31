//! The "中" / "英" badge shown for a moment by the caret after the mode is switched. Drawn by the input method itself, so it needs no UI helper.

use std::cell::RefCell;
use std::time::Duration;

use objc2::rc::Retained;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBackingStoreType, NSColor, NSEvent, NSFont, NSPanel, NSPopUpMenuWindowLevel, NSTextAlignment, NSTextField,
    NSWindowCollectionBehavior, NSWindowStyleMask,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use pinshuo_frontend_core::host::TimerHandle;

const SIDE: f64 = 34.0;
const GAP: f64 = 4.0;
const SHOWN_FOR: Duration = Duration::from_millis(900);

struct Badge {
    panel: Retained<NSPanel>,
    label: Retained<NSTextField>,
    /// Replacing it cancels the earlier hide.
    hide: Option<TimerHandle>,
}

thread_local! {
    static BADGE: RefCell<Option<Badge>> = const { RefCell::new(None) };
}

fn create(mtm: MainThreadMarker) -> Badge {
    let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(SIDE, SIDE));
    let panel = NSPanel::initWithContentRect_styleMask_backing_defer(
        NSPanel::alloc(mtm),
        frame,
        NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
        NSBackingStoreType::Buffered,
        false,
    );
    // SAFETY: the panel is owned by `BADGE` for the life of the process and never closed.
    unsafe { panel.setReleasedWhenClosed(false) };
    panel.setLevel(NSPopUpMenuWindowLevel);
    panel.setIgnoresMouseEvents(true);
    panel.setHidesOnDeactivate(false);
    panel.setCollectionBehavior(NSWindowCollectionBehavior::CanJoinAllSpaces | NSWindowCollectionBehavior::FullScreenAuxiliary);
    panel.setBackgroundColor(Some(&NSColor::windowBackgroundColor()));

    let label = NSTextField::labelWithString(&NSString::from_str(""), mtm);
    label.setFont(Some(&NSFont::systemFontOfSize(20.0)));
    label.setAlignment(NSTextAlignment::Center);
    label.setFrame(NSRect::new(NSPoint::new(0.0, 4.0), NSSize::new(SIDE, 26.0)));
    if let Some(content) = panel.contentView() {
        content.addSubview(&label);
    }
    Badge { panel, label, hide: None }
}

/// `line` is the caret's line in Cocoa screen coordinates (origin bottom left); without one the badge goes by the mouse pointer.
/// `timer` runs the closure on the main thread after the delay.
pub fn show(line: Option<NSRect>, ascii: bool, timer: impl FnOnce(Duration, Box<dyn FnOnce()>) -> TimerHandle) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    let origin = match line {
        Some(line) => NSPoint::new(line.origin.x, line.origin.y - SIDE - GAP),
        None => {
            let mouse = NSEvent::mouseLocation();
            NSPoint::new(mouse.x + GAP, mouse.y - SIDE - GAP)
        }
    };
    BADGE.with_borrow_mut(|slot| {
        let badge = slot.get_or_insert_with(|| create(mtm));
        badge.label.setStringValue(&NSString::from_str(if ascii { "英" } else { "中" }));
        badge.panel.setFrameOrigin(origin);
        badge.panel.orderFrontRegardless();
        badge.hide = Some(timer(
            SHOWN_FOR,
            Box::new(|| {
                BADGE.with_borrow(|slot| {
                    if let Some(badge) = slot {
                        badge.panel.orderOut(None);
                    }
                })
            }),
        ));
    });
}
