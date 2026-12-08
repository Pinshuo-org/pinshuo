#include "card-view.h"

#include <utility>

#include "candidate-ui.h"

namespace pinshuo {

CardView::CardView(UiHost &host, UiClient *ui, std::function<void()> systemUiChanged)
    : host_(host), ui_(ui), systemUiChanged_(std::move(systemUiChanged)) {}

CardView::~CardView() {
    if (ui_ && subscription_) {
        ui_->hide(subscription_, ui::v1::EXIT_STYLE_IMMEDIATE); // 输入上下文销毁时不留下孤立的卡片
        ui_->unsubscribe(subscription_);
    }
}

void CardView::ensureSubscribed() {
    if (!ui_ || subscription_) return;
    const std::weak_ptr<bool> alive = alive_;
    UiHandlers handlers;
    handlers.sceneResult = [this, alive](uint64_t seq, ui::v1::DisplayState state, ui::v1::DisplayFailure failure) {
        if (alive.lock()) onSceneResult(seq, state, failure);
    };
    // 卡片没有取消按钮:cancelRequested 留空。
    handlers.linkLost = [this, alive](const std::string &reason) {
        if (alive.lock()) onLinkLost(reason);
    };
    subscription_ = ui_->subscribe(std::move(handlers), host_.mainThreadPoster());
}

void CardView::warmUp() {
    if (!ui_) return;
    ensureSubscribed();
    ui_->warmUp();
}

void CardView::setToolbarActive(bool active) {
    if (!ui_) return;
    if (active) {
        ensureSubscribed();
        ui_->warmUp();
    }
    if (subscription_) ui_->setToolbarActive(subscription_, active);
}

void CardView::openSettings(const std::string &page) {
    if (ui_) ui_->openSettings(page);
}

bool CardView::locatorMode() const { return ui_ && ui_->platform() == ui::v1::PLATFORM_LINUX_WAYLAND; }

bool CardView::eligible() const {
    if (!ui_ || !subscription_) return false;
    // 设置里选了"系统自带":不发卡片,系统预编辑和候选窗照常画(每次重读,改了下一次按键就生效)。
    if (!customCandidatesEnabled()) return false;
    // X11:光标矩形是全局坐标,直接交给辅助进程。
    if (ui_->platform() == ui::v1::PLATFORM_LINUX_X11) return caret_ && ui_->canFollowCaret();
    // Wayland:框架给的矩形是相对应用窗口的,不能当全局位置用。但辅助进程若能自己找到系统候选窗的位置(KWin),就可以发;
    // 此时不看光标。其他情况不发,系统候选窗照旧。
    if (locatorMode()) return ui_->canReplaceSystemUi() && ui_->locatesSystemPopup();
    return false;
}

ui::v1::Placement CardView::placement() const {
    ui::v1::Placement where;
    // Wayland:光标矩形是相对应用窗口的,不发。辅助进程按系统候选窗的位置摆放。
    if (locatorMode()) {
        where.set_caret_known(false);
        return where;
    }
    where.set_caret_known(caret_.has_value());
    if (caret_) {
        ui::v1::Rect *rect = where.mutable_caret();
        rect->set_x(caret_->x);
        rect->set_y(caret_->y);
        rect->set_width(caret_->width);
        rect->set_height(caret_->height);
    }
    return where;
}

void CardView::show(const PinyinView &view, const std::string &committed, const std::optional<CaretRect> &caret) {
    caret_ = caret;
    if (!committed.empty()) runText_ += committed;
    const bool betweenWords = !view.composing && !committed.empty();
    if (!view.composing && !betweenWords) {
        // 组合结束又没有上屏(Esc、退格到空、组合丢失):这一轮结束。
        endRun(true);
        return;
    }
    ensureSubscribed();
    Content content;
    content.betweenWords = betweenWords;
    if (view.composing) {
        content.preedit = view.preedit;
        content.cursor = view.cursor;
        content.page = view.page;
        idleTimer_.reset(); // 又开始了新的词,这一轮没有空闲
    } else {
        const std::weak_ptr<bool> alive = alive_;
        idleTimer_ = host_.startTimer(kRunIdle, [this, alive] {
            if (alive.lock()) endRun(false);
        });
    }
    content_ = std::move(content);
    send(false);
}

void CardView::send(bool notify) {
    if (!content_) return;
    if (!eligible()) {
        retire(notify);
        return;
    }
    ui::v1::Scene scene;
    ui::v1::CandidateCard *card = scene.mutable_card();
    card->set_preedit(content_->preedit);
    card->set_cursor(content_->cursor);
    card->set_run_text(runText_);
    if (!content_->page.texts.empty()) {
        client::v1::CandidatePage *page = card->mutable_page();
        page->set_snapshot(content_->page.snapshot);
        page->set_page_index(content_->page.pageIndex);
        page->set_page_count(content_->page.pageCount);
        page->set_page_size(content_->page.pageSize);
        page->set_total(content_->page.total);
        page->set_highlight_in_page(content_->page.highlightInPage);
        for (const std::string &text : content_->page.texts) page->add_texts(text);
        // 多拼音后端的来源信息原样转给辅助进程(只有引擎标识,不含拼音和候选文字)。
        if (content_->page.sources.size() == content_->page.texts.size()) {
            for (const std::vector<std::string> &ids : content_->page.sources) {
                client::v1::CandidateSources *one = page->add_sources();
                for (const std::string &id : ids) one->add_engine_ids(id);
            }
        }
        for (const CandidatePageView::Lane &lane : content_->page.lanes) {
            client::v1::PinyinLane *out = page->add_lanes();
            out->set_engine_id(lane.engineId);
            out->set_state(lane.active ? client::v1::PINYIN_LANE_STATE_ACTIVE : client::v1::PINYIN_LANE_STATE_DROPPED);
        }
        page->set_preferred(content_->page.preferred);
    }
    if (content_->betweenWords) scene.set_exit(ui::v1::EXIT_STYLE_LINGER);
    const ui::v1::Placement where = placement();
    lastSentCaret_ = caret_;
    const uint64_t seq = ui_->show(subscription_, std::move(scene), &where);
    if (seq != 0) {
        latestSeq_ = seq;
        outstanding_ = true;
        resultTimer_ = host_.startTimer(kSceneResultTimeout, [this] { onResultTimeout(); });
    } else {
        latestSeq_ = 0;
        resultTimer_.reset();
        outstanding_ = false;
        setShown(false, notify);
    }
}

// 条件不再满足(光标丢了、辅助进程变得不能跟随):收起已经发出去的卡片,系统界面接手。
void CardView::retire(bool notify) {
    resultTimer_.reset();
    latestSeq_ = 0;
    if (outstanding_ && ui_ && subscription_) ui_->hide(subscription_, ui::v1::EXIT_STYLE_IMMEDIATE);
    outstanding_ = false;
    setShown(false, notify);
}

void CardView::setShown(bool shown, bool notify) {
    if (helperShown_ == shown) return;
    helperShown_ = shown;
    if (notify && systemUiChanged_) systemUiChanged_();
}

void CardView::caretMoved(const std::optional<CaretRect> &caret) {
    const bool same = caret.has_value() == lastSentCaret_.has_value() &&
                      (!caret || (caret->x == lastSentCaret_->x && caret->y == lastSentCaret_->y && caret->width == lastSentCaret_->width &&
                                  caret->height == lastSentCaret_->height));
    caret_ = caret;
    // Wayland:位置由辅助进程盯着系统候选窗,光标变化与它无关。
    if (!content_ || same || locatorMode()) return;
    if (eligible() && outstanding_) {
        lastSentCaret_ = caret_;
        ui_->place(subscription_, placement());
    } else {
        send(true); // 条件变了:要么现在可以发了,要么该收起了
    }
}

void CardView::endRun(bool immediate) {
    runText_.clear();
    idleTimer_.reset();
    content_.reset();
    lastSentCaret_.reset();
    resultTimer_.reset();
    latestSeq_ = 0;
    if (outstanding_ && ui_ && subscription_) ui_->hide(subscription_, immediate ? ui::v1::EXIT_STYLE_IMMEDIATE : ui::v1::EXIT_STYLE_LINGER);
    outstanding_ = false;
    // 没有卡片了:系统界面本来也没有东西要画,但状态要还原,下一轮从"没确认"开始。
    setShown(false, false); // 同步调用:控制器接着会重画
}

void CardView::onSceneResult(uint64_t seq, ui::v1::DisplayState state, ui::v1::DisplayFailure failure) {
    if (seq == 0 || seq != latestSeq_) return; // 旧 Scene 的结果:以最新的为准
    resultTimer_.reset();
    if (state == ui::v1::DISPLAY_STATE_SHOWN) {
        if (!ui_->canReplaceSystemUi()) return; // 预览模式等:它显示它的,系统界面照旧
        // Wayland:系统候选窗是辅助进程定位的依据,必须继续画。辅助进程自己在定位成功后让它透明,
        // 它不见了或停止回话,系统候选窗自动恢复(契约 locates_system_popup)。所以这里不收起系统界面。
        if (locatorMode()) return;
        setShown(true, true);
        return;
    }
    host_.logWarn("pinshuo: candidate card not shown by helper (failure " + std::to_string(static_cast<int>(failure)) + "); using system candidates");
    fallBack();
}

void CardView::onResultTimeout() {
    host_.logWarn("pinshuo: candidate card got no scene result in time; using system candidates");
    fallBack();
}

void CardView::onLinkLost(const std::string &reason) {
    host_.logInfo("pinshuo: candidate card helper unavailable (" + reason + "); using system candidates");
    latestSeq_ = 0;
    resultTimer_.reset();
    outstanding_ = false;
    fallBack();
}

void CardView::fallBack() { setShown(false, true); }

} // namespace pinshuo
