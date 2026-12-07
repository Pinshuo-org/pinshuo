#include "voice-controller.h"

#include <utility>

#include "voice-view.h"

namespace pinshuo {
namespace {

const std::string kHintUnavailable = "语音不可用";
const std::string kHintFailed = "语音识别失败";
const std::string kHintNoSpeech = "没听清";

} // namespace

VoiceController::VoiceController(GatewaySession &session, VoiceHost &host, UiClient *ui)
    : session_(session),
      host_(host),
      view_(std::make_unique<VoiceView>(host, ui, [this] {
          // 面板上的取消(鼠标):和按 Esc 一样取消语音。只在语音进行中有意义。
          if (active_) cancel();
      })),
      lease_(session) {}

VoiceController::~VoiceController() { shutdown(); }

bool VoiceController::pressed() {
    if (keyDown_) return true; // 自动重复:吞掉
    if (failDown_) return false; // 失败后仍按住:自动重复不再重试,也不再多等一次超时
    if (host_.pinyinComposing()) return false;
    if (active_) return true;
    if (start()) return true;
    // SpeechPress 没成功,键交还应用。按住超过 kVoiceShowDelay 才提示,点按(打大写)不打扰。
    failDown_ = true;
    scheduleTimer([this] {
        if (failDown_ && !host_.pinyinComposing()) showHint(kHintUnavailable);
    });
    return false;
}

bool VoiceController::released() {
    if (failDown_) {
        // SpeechPress 没成功,键早已交还应用:松开时只清按住标记,不要再吞它的抬起。
        failDown_ = false;
        timer_.reset();
        return false;
    }
    if (!keyDown_) return false;
    keyDown_ = false;
    timer_.reset(); // 延迟浮层还没到点就松开:点按,永远不画
    if (!active_ || !session_.isOpen()) return true;
    const CallResult res = session_.client().speechRelease(session_.id());
    if (!res.ok()) {
        host_.logWarn("pinshuo: " + res.detail);
        if (res.kind == CallResult::Kind::Business && res.errorCode == client::v1::CLIENT_ERROR_CODE_UNKNOWN_SESSION) {
            closeEventStream();
            session_.forget();
        }
        const bool shown = shown_;
        endLocal();
        endWithoutResultShown(shown, kHintUnavailable);
        return true;
    }
    // 点按(浮层还没画出):不画"正在识别",等 Gateway 回无语音。
    if (!host_.pinyinComposing() && shown_) renderUi(false, true);
    return true;
}

bool VoiceController::cancel() {
    if (!session_.isOpen()) return false;
    const CallResult res = session_.client().speechCancel(session_.id());
    if (!res.ok()) host_.logWarn("pinshuo: " + res.detail);
    endLocal();
    clearPanel(true);
    return true;
}

void VoiceController::resetByApplication() {
    if (!active_ || !session_.isOpen()) return;
    const CallResult res = session_.client().speechCancel(session_.id());
    if (!res.ok()) host_.logWarn("pinshuo: " + res.detail);
    endLocal();
}

void VoiceController::shutdown() {
    closeEventStream();
    keyDown_ = false;
    setActive(false);
    shown_ = false;
    failDown_ = false;
    hintActive_ = false;
    timer_.reset();
    hintTimer_.reset();
    draft_.clear();
    view_->dismiss(); // 辅助进程的面板收起;预编辑不碰(应用自己会处理)
    lease_.reset(); // 最后一个使用者放手时,会话在这里关闭
}

void VoiceController::setActive(bool active) {
    active_ = active;
    session_.setVoiceActive(active);
}

bool VoiceController::hintShown() {
    if (hintActive_ && hintEpoch_ != session_.panelEpoch()) {
        // 拼音重画过面板,提示已经不在了:预编辑归拼音,辅助进程里的提示面板要收起。
        hintActive_ = false;
        view_->dismiss();
    }
    return hintActive_;
}

void VoiceController::clearPanel(bool immediate) {
    hintActive_ = false;
    view_->clear(immediate);
}

bool VoiceController::start() {
    view_->warmUp(); // 第一次激活时拉起辅助进程;后台连接,不等它
    lease_.acquire(); // 先占用再打开:之后即使拼音一侧放手,会话也不会在语音脚下关闭
    if (!session_.ensureOpen() || !ensureEventStream()) return false;
    CallResult res = session_.client().speechPress(session_.id());
    if (!res.ok() && res.kind == CallResult::Kind::Business && res.errorCode == client::v1::CLIENT_ERROR_CODE_UNKNOWN_SESSION) {
        closeEventStream();
        session_.forget();
        if (!session_.ensureOpen() || !ensureEventStream()) return false;
        res = session_.client().speechPress(session_.id());
    }
    if (!res.ok()) {
        host_.logWarn("pinshuo: " + res.detail);
        return false;
    }
    keyDown_ = true;
    setActive(true);
    shown_ = false;
    draft_.clear();
    // 录音马上开始(SpeechPress 已发出),但浮层延迟 kVoiceShowDelay:期间松开就是点按,不闪。
    scheduleTimer([this] {
        if (!active_ || !keyDown_ || host_.pinyinComposing()) return;
        shown_ = true;
        renderUi(true, false);
    });
    return true;
}

bool VoiceController::ensureEventStream() {
    if (stream_ && streamSessionId_ == session_.id()) return true;
    closeEventStream(); // 会话已经换过:旧流订阅的是不存在的会话,作废
    const std::string sessionId = session_.id();
    std::weak_ptr<bool> alive = alive_;
    const auto post = host_.mainThreadPoster();
    auto stream = std::make_unique<SessionEventStream>(
        session_.client().connection(), sessionId,
        [this, alive, post, sessionId](const client::v1::SessionEvent &event) {
            post([this, alive, sessionId, event] {
                if (alive.lock()) handleEvent(sessionId, event);
            });
        },
        [this, alive, post, sessionId](bool ok) {
            post([this, alive, sessionId, ok] {
                if (alive.lock()) handleStreamEnded(sessionId, ok);
            });
        });
    if (!stream->waitReady(kStreamReadyTimeout)) {
        host_.logWarn("pinshuo: SessionEvents failed to become ready");
        stream->stop();
        return false;
    }
    stream_ = std::move(stream);
    streamSessionId_ = sessionId;
    return true;
}

void VoiceController::closeEventStream() {
    stream_.reset();
    streamSessionId_.clear();
    lastEventSeq_ = 0;
}

void VoiceController::handleEvent(const std::string &sessionId, const client::v1::SessionEvent &event) {
    if (session_.id() != sessionId) return;
    if (event.seq() <= lastEventSeq_) return;
    lastEventSeq_ = event.seq();

    switch (event.event_case()) {
    case client::v1::SessionEvent::kStatus:
        host_.logInfo("pinshuo: capability " + client::v1::Capability_Name(event.status().capability()) + "=" +
                      client::v1::ServiceState_Name(event.status().state()));
        break;
    case client::v1::SessionEvent::kSpeechPhase:
        switch (event.speech_phase()) {
        case client::v1::SPEECH_PHASE_LISTENING:
            setActive(true);
            // 浮层是否画由延迟定时器决定:点按时这个事件不能让它闪出来。
            if (!host_.pinyinComposing() && shown_) renderUi(true, false);
            break;
        case client::v1::SPEECH_PHASE_RECOGNIZING:
            setActive(true);
            if (!host_.pinyinComposing() && shown_) renderUi(false, true);
            break;
        case client::v1::SPEECH_PHASE_ENDED:
            endLocal();
            // 刚给出的短提示("没听清"等)留着,由 hintTimer_ 清除。
            if (!host_.pinyinComposing() && !hintShown()) clearPanel();
            break;
        default:
            break;
        }
        break;
    case client::v1::SessionEvent::kDraft:
        if (active_ && !host_.pinyinComposing()) {
            draft_ = event.draft().text();
            shown_ = true; // 真的有人在说话,不再等延迟
            timer_.reset();
            renderUi(false, !keyDown_);
        }
        break;
    case client::v1::SessionEvent::kSpeechLevel:
        // 只在按住、浮层已画出时更新音量条;没有这类事件(后端不能提供)就一直是 0。
        if (active_ && keyDown_ && shown_ && !host_.pinyinComposing()) {
            level_ = event.speech_level().level();
            view_->setLevel(level_);
        }
        break;
    case client::v1::SessionEvent::kFinalResult:
        {
            const std::string lastDraft = draft_;
            draft_.clear();
            if (!host_.pinyinComposing()) {
                hintActive_ = false;
                view_->finish(lastDraft, event.final_result().text());
            }
        }
        if (!event.final_result().text().empty()) host_.commit(event.final_result().text());
        break;
    case client::v1::SessionEvent::kNoSpeech:
        draft_.clear();
        endWithoutResultShown(shown_, kHintNoSpeech);
        break;
    case client::v1::SessionEvent::kSpeechError:
        host_.logWarn("pinshuo: speech error code " + std::to_string(static_cast<int>(event.speech_error().code())));
        draft_.clear();
        if (event.speech_error().code() == client::v1::CLIENT_ERROR_CODE_UNKNOWN_SESSION) {
            closeEventStream();
            session_.forget();
        }
        if (!host_.pinyinComposing()) {
            // 出错总是要让人知道(点按时 Gateway 报无语音而不是错误,所以不会打扰打大写)。
            const bool unavailable = event.speech_error().code() == client::v1::CLIENT_ERROR_CODE_CAPABILITY_UNAVAILABLE;
            showHint(unavailable ? kHintUnavailable : kHintFailed);
        }
        break;
    case client::v1::SessionEvent::kPinyinCompositionLost:
        host_.logInfo("pinshuo: composition lost on the gateway; preedit cleared");
        if (host_.pinyinComposing()) host_.pinyinCompositionLost();
        break;
    default:
        break;
    }
}

void VoiceController::handleStreamEnded(const std::string &sessionId, bool ok) {
    if (session_.id() != sessionId) return;
    if (!ok) host_.logWarn("pinshuo: SessionEvents ended abnormally");
    closeEventStream();
    if (active_) {
        const bool shown = shown_;
        endLocal();
        endWithoutResultShown(shown, kHintUnavailable);
    }
}

void VoiceController::renderUi(bool listening, bool recognizing) {
    std::string shown = draft_;
    if (shown.empty()) {
        if (listening) {
            shown = "正在聆听...";
        } else if (recognizing) {
            shown = "正在识别...";
        }
    }
    showPanel(recognizing ? client::v1::SPEECH_PHASE_RECOGNIZING : client::v1::SPEECH_PHASE_LISTENING, shown);
}

void VoiceController::showPanel(client::v1::SpeechPhase phase, const std::string &text) {
    VoiceViewContent content;
    content.phase = phase;
    content.draft = draft_;
    content.level = phase == client::v1::SPEECH_PHASE_LISTENING ? level_ : 0;
    content.text = text;
    view_->show(content);
}

void VoiceController::endLocal() {
    keyDown_ = false;
    setActive(false);
    shown_ = false;
    draft_.clear();
    level_ = 0;
    timer_.reset();
}

void VoiceController::showHint(const std::string &text) {
    draft_.clear();
    VoiceViewContent content;
    content.phase = client::v1::SPEECH_PHASE_ENDED;
    content.outcome = text == kHintNoSpeech ? ui::v1::VOICE_OUTCOME_NO_SPEECH : ui::v1::VOICE_OUTCOME_FAILED;
    content.text = text;
    view_->show(content);
    hintActive_ = true;
    hintEpoch_ = session_.panelEpoch();
    hintTimer_ = host_.startTimer(kHintDuration, [this] {
        if (!hintShown()) return;
        // 期间用户已经开始拼音或新的语音时,面板归它们所有,这里只清标记。
        const bool ownsPanel = !host_.pinyinComposing() && !active_;
        hintActive_ = false;
        if (ownsPanel) {
            view_->clear();
        } else if (!active_) {
            view_->dismiss(); // 拼音接管了:只收辅助进程里的提示
        }
    });
}

void VoiceController::endWithoutResultShown(bool shown, const std::string &hint) {
    if (host_.pinyinComposing()) return;
    if (shown) {
        showHint(hint);
    } else {
        clearPanel();
    }
}

void VoiceController::scheduleTimer(std::function<void()> action) { timer_ = host_.startTimer(kVoiceShowDelay, std::move(action)); }

} // namespace pinshuo
