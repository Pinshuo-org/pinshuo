#include "voice-view.h"

#include <utility>

namespace pinshuo {

VoiceView::VoiceView(VoiceHost &host, UiClient *ui, std::function<void()> cancelRequested)
    : host_(host), ui_(ui), cancelRequested_(std::move(cancelRequested)) {}

VoiceView::~VoiceView() {
    if (ui_ && subscription_) {
        ui_->hide(subscription_, ui::v1::EXIT_STYLE_IMMEDIATE); // 输入上下文销毁时不留下孤立的面板
        ui_->unsubscribe(subscription_);
    }
}

void VoiceView::ensureSubscribed() {
    if (!ui_ || subscription_) return;
    const std::weak_ptr<bool> alive = alive_;
    UiHandlers handlers;
    handlers.sceneResult = [this, alive](uint64_t seq, ui::v1::DisplayState state, ui::v1::DisplayFailure failure) {
        if (alive.lock()) onSceneResult(seq, state, failure);
    };
    handlers.cancelRequested = [this, alive] {
        if (alive.lock() && cancelRequested_) cancelRequested_();
    };
    handlers.linkLost = [this, alive](const std::string &reason) {
        if (alive.lock()) onLinkLost(reason);
    };
    subscription_ = ui_->subscribe(std::move(handlers), host_.mainThreadPoster());
}

void VoiceView::warmUp() {
    if (!ui_) return;
    ensureSubscribed();
    ui_->warmUp();
}

void VoiceView::drawPreedit(const std::string &text) {
    host_.showPreedit(text);
    preeditDrawn_ = true;
}

void VoiceView::show(const VoiceViewContent &content) {
    current_ = content;
    uint64_t seq = 0;
    if (ui_ && subscription_) {
        ui::v1::Scene scene;
        ui::v1::VoicePanel *panel = scene.mutable_voice();
        panel->set_phase(content.phase);
        panel->set_draft(content.draft);
        if (content.phase == client::v1::SPEECH_PHASE_LISTENING) panel->set_level(content.level);
        if (content.phase == client::v1::SPEECH_PHASE_ENDED) panel->set_outcome(content.outcome);
        seq = ui_->show(subscription_, std::move(scene)); // 0:辅助进程此刻不可用
    }
    if (seq != 0) {
        latestSeq_ = seq;
        resultTimer_ = host_.startTimer(kSceneResultTimeout, [this] { onResultTimeout(); });
    } else {
        latestSeq_ = 0;
        resultTimer_.reset();
        helperShown_ = false;
    }
    // 辅助进程没确认显示(或不可用)就画预编辑;确认过的,预编辑保持收起,辅助进程更新自己的面板。
    if (!helperShown_) drawPreedit(content.text);
}

void VoiceView::setLevel(float level) {
    if (!current_ || !helperShown_ || current_->phase != client::v1::SPEECH_PHASE_LISTENING) return;
    current_->level = level;
    show(*current_); // helperShown_ 为真,所以 show 不会碰预编辑
}

void VoiceView::clear(bool immediate) {
    current_.reset();
    resultTimer_.reset();
    latestSeq_ = 0;
    if (ui_ && subscription_) ui_->hide(subscription_, immediate ? ui::v1::EXIT_STYLE_IMMEDIATE : ui::v1::EXIT_STYLE_LINGER);
    // 只清我们自己画的预编辑。没画过(点按、辅助进程在显示、已经清过一次)就不碰:那里可能是应用或别的输入法的预编辑。
    const bool wipe = preeditDrawn_;
    helperShown_ = false;
    preeditDrawn_ = false;
    if (wipe) host_.clearPreedit();
}

void VoiceView::finish(const std::string &draft, const std::string &finalText) {
    if (ui_ && subscription_ && helperShown_ && !finalText.empty()) {
        ui::v1::Scene scene;
        ui::v1::VoicePanel *panel = scene.mutable_voice();
        panel->set_phase(client::v1::SPEECH_PHASE_ENDED);
        panel->set_draft(draft);
        panel->set_outcome(ui::v1::VOICE_OUTCOME_FINAL);
        panel->set_final_text(finalText);
        ui_->show(subscription_, std::move(scene)); // 结果不用等:紧接着的 clear() 把它当作旧 Scene
    }
    clear(false);
}

void VoiceView::dismiss() {
    current_.reset();
    resultTimer_.reset();
    latestSeq_ = 0;
    if (ui_ && subscription_) ui_->hide(subscription_, ui::v1::EXIT_STYLE_IMMEDIATE);
    helperShown_ = false;
    preeditDrawn_ = false;
}

void VoiceView::fallBack() {
    helperShown_ = false;
    if (current_ && !preeditDrawn_) drawPreedit(current_->text);
}

void VoiceView::onSceneResult(uint64_t seq, ui::v1::DisplayState state, ui::v1::DisplayFailure failure) {
    if (seq == 0 || seq != latestSeq_) return; // 旧 Scene 的结果:以最新的为准
    resultTimer_.reset();
    if (state == ui::v1::DISPLAY_STATE_SHOWN) {
        // 预览模式(辅助进程不能覆盖):它显示它的,系统界面照旧。
        if (!ui_->canReplaceSystemUi()) return;
        helperShown_ = true;
        if (preeditDrawn_) {
            preeditDrawn_ = false;
            if (!host_.pinyinComposing()) host_.clearPreedit(); // 拼音接管了预编辑就不能清
        }
        return;
    }
    // HIDDEN(带面板的 Scene 却被收起)和 FAILED:辅助进程没有显示它,系统界面接手。
    host_.logWarn("pinshuo: voice view not shown by helper (failure " + std::to_string(static_cast<int>(failure)) + "); using preedit");
    fallBack();
}

void VoiceView::onResultTimeout() {
    host_.logWarn("pinshuo: voice view got no scene result in time; using preedit");
    fallBack();
}

void VoiceView::onLinkLost(const std::string &reason) {
    host_.logInfo("pinshuo: voice view helper unavailable (" + reason + "); using preedit");
    latestSeq_ = 0;
    resultTimer_.reset();
    fallBack();
}

} // namespace pinshuo
