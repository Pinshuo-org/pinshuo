//! Wiring from `CardView` (the candidate card in the UI helper process) to the pinyin controller's `CardSink`.
//! In the core, `CardView` does not implement `CardSink` directly (`end_run` takes an extra `immediate` argument), so a thin adapter sits here;
//! when the controller says a run has ended, the card is hidden at once, matching the C++ version's default `endRun()` with `immediate = true`.

use pinshuo_frontend_core::card_view::CardView;
use pinshuo_frontend_core::pinyin::{CardSink, ModeFn};
use pinshuo_frontend_core::types::{CaretRect, PinyinView};

pub struct Card(pub CardView);

impl CardSink for Card {
    fn warm_up(&self) {
        self.0.warm_up();
    }
    fn end_run(&self) {
        self.0.end_run(true);
    }
    fn show(&self, view: &PinyinView, committed: &str, caret: Option<CaretRect>) {
        self.0.show(view, committed, caret);
    }
    fn helper_showing(&self) -> bool {
        self.0.helper_showing()
    }
    fn caret_moved(&self, caret: Option<CaretRect>) {
        self.0.caret_moved(caret);
    }
    fn set_toolbar_active(&self, active: bool) {
        self.0.set_toolbar_active(active);
    }
    fn open_settings(&self, page: &str) {
        self.0.open_settings(page);
    }
    fn set_mode_handler(&self, pick: ModeFn) {
        self.0.set_mode_handler(pick);
    }
    fn mode_changed(&self) {
        self.0.mode_changed();
    }
}
