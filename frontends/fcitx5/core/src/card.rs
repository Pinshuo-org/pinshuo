//! `CardView`(界面辅助进程里的候选卡片)到拼音控制器的 `CardSink` 的接线。
//! 核心里 `CardView` 没有直接实现 `CardSink`(`end_run` 多一个 `immediate` 参数),所以这里放一层薄适配;
//! 控制器说"一轮结束"时要立刻收起,对应 C++ 版 `endRun()` 的默认值 `immediate = true`。

use pinshuo_frontend_core::card_view::CardView;
use pinshuo_frontend_core::pinyin::CardSink;
use pinshuo_frontend_core::types::{CardPick, CaretRect, PinyinView};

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
    fn set_picker(&self, picker: Box<dyn Fn(CardPick)>) {
        self.0.set_picker(picker);
    }
}
