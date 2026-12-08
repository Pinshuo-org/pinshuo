#include "voice-controller.h"

#include <utility>

#include "speech-engines.h"
#include "voice-view.h"

namespace pinshuo {
namespace {

const std::string kHintUnavailable = "语音不可用";
const std::string kHintFailed = "语音识别失败";
const std::string kHintNoSpeech = "没听清";

// X11 keysym(fcitx5 的 FcitxKey_* 和 IBus 的 IBUS_KEY_* 与它同值)。
constexpr uint32_t kKeyDigit1 = 0x31;
constexpr uint32_t kKeyDigit9 = 0x39;
constexpr uint32_t kKeyLeft = 0xff51;
constexpr uint32_t kKeyUp = 0xff52;
constexpr uint32_t kKeyRight = 0xff53;
constexpr uint32_t kKeyDown = 0xff54;
constexpr uint32_t kKeyEscape = 0xff1b;
constexpr uint32_t kKeyTab = 0xff09;
constexpr uint32_t kKeyIsoLeftTab = 0xfe20;
constexpr uint32_t kKeyReturn = 0xff0d;
constexpr uint32_t kKeyKpEnter = 0xff8d;
constexpr uint32_t kKeyKp1 = 0xffb1;
constexpr uint32_t kKeyKp9 = 0xffb9;
constexpr uint32_t kKeyShiftL = 0xffe1;
constexpr uint32_t kKeyHyperR = 0xffee;
constexpr uint32_t kKeyIsoLevel3Shift = 0xfe03;

bool isModifierKeysym(uint32_t sym) {
    return (sym >= kKeyShiftL && sym <= kKeyHyperR) || sym == kKeyIsoLevel3Shift;
}

// 界面和预编辑里引擎的显示名。不认识的引擎原样显示它的标识。
std::string engineLabel(const std::string &id) {
    if (id == "doubao") return "豆包";
    if (id == "xunfei") return "讯飞";
    return id;
}

// 一项里说出这种文字的所有引擎,用 + 连起来。
std::string itemEngines(const client::v1::SpeechChoiceItem &item) {
    std::string names;
    for (const auto &id : item.engine_ids()) {
        if (!names.empty()) names += "+";
        names += engineLabel(id);
    }
    return names;
}

// 预编辑里的选择行:"1 豆包:你好  [2 讯飞:你号]",高亮项用方括号括起来。
std::string choiceLine(const client::v1::SpeechChoice &choice) {
    std::string line;
    for (int i = 0; i < choice.items_size(); ++i) {
        const client::v1::SpeechChoiceItem &item = choice.items(i);
        std::string entry = std::to_string(i + 1) + " " + itemEngines(item) + ":" + item.text();
        if (static_cast<uint32_t>(i) == choice.highlight()) entry = "[" + entry + "]";
        if (!line.empty()) line += "  ";
        line += entry;
    }
    if (choice.differences() > 0) line += "  (" + std::to_string(choice.differences()) + " 处不同)";
    return line;
}

// 预编辑里的通道行:"豆包:你好  讯飞:没听清"。没有文字的通道显示它的状态。
std::string laneLine(const std::vector<client::v1::SpeechLane> &lanes) {
    std::string line;
    for (const client::v1::SpeechLane &lane : lanes) {
        std::string word = lane.text();
        if (word.empty()) {
            if (lane.state() == client::v1::LANE_STATE_NO_SPEECH) {
                word = "没听清";
            } else if (lane.state() == client::v1::LANE_STATE_FAILED) {
                word = "失败";
            } else {
                word = "…";
            }
        }
        if (!line.empty()) line += "  ";
        line += engineLabel(lane.engine_id()) + ":" + word;
    }
    return line;
}

} // namespace

ChoiceKey choiceKeyFromKeysym(uint32_t sym, bool shift, bool chord) {
    ChoiceKey key;
    if (isModifierKeysym(sym)) {
        key.kind = ChoiceKey::Kind::Modifier;
        return key;
    }
    if (chord) return key; // Ctrl、Alt、Super 组合键:吞掉,不当作选择
    if (sym >= kKeyDigit1 && sym <= kKeyDigit9) {
        key.kind = ChoiceKey::Kind::Digit;
        key.digit = static_cast<int>(sym - kKeyDigit1) + 1;
    } else if (sym >= kKeyKp1 && sym <= kKeyKp9) {
        key.kind = ChoiceKey::Kind::Digit;
        key.digit = static_cast<int>(sym - kKeyKp1) + 1;
    } else if (sym == kKeyDown || sym == kKeyRight) {
        key.kind = ChoiceKey::Kind::Next;
    } else if (sym == kKeyUp || sym == kKeyLeft) {
        key.kind = ChoiceKey::Kind::Previous;
    } else if (sym == kKeyTab) {
        key.kind = shift ? ChoiceKey::Kind::Previous : ChoiceKey::Kind::Next;
    } else if (sym == kKeyIsoLeftTab) {
        key.kind = ChoiceKey::Kind::Previous;
    } else if (sym == kKeyReturn || sym == kKeyKpEnter) {
        key.kind = ChoiceKey::Kind::Confirm;
    } else if (sym == kKeyEscape) {
        key.kind = ChoiceKey::Kind::Cancel;
    }
    return key;
}

VoiceController::VoiceController(GatewaySession &session, VoiceHost &host, UiClient *ui)
    : session_(session),
      host_(host),
      view_(std::make_unique<VoiceView>(
          host, ui,
          [this] {
              // 面板上的取消(鼠标):和按 Esc 一样取消语音。只在语音进行中有意义。
              if (active_) cancel();
          },
          [this](uint32_t index) { pickChoice(index); })),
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

void VoiceController::setEngineActive(bool active) {
    if (view_) view_->setToolbarActive(active);
}

void VoiceController::openSettings(const std::string &page) {
    if (view_) view_->openSettings(page);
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
    clearChoice();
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
    // 引擎偏好每次按下都重读,设置改了下一次按下就生效。
    const std::vector<std::string> engines = readSpeechEnginePreference();
    CallResult res = session_.client().speechPress(session_.id(), engines);
    if (!res.ok() && res.kind == CallResult::Kind::Business && res.errorCode == client::v1::CLIENT_ERROR_CODE_UNKNOWN_SESSION) {
        closeEventStream();
        session_.forget();
        if (!session_.ensureOpen() || !ensureEventStream()) return false;
        res = session_.client().speechPress(session_.id(), engines);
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
    lastChoiceId_ = 0; // choice_id 按会话计数:会话换了,旧的编号不再适用
}

void VoiceController::clearChoice() {
    choice_.reset();
    lanes_.clear();
    record_.clear();
    choicePending_ = false;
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
            clearChoice(); // 选择的结果已经给出(SpeechFinal),选择卡到此结束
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
        clearChoice();
        endWithoutResultShown(shown_, kHintNoSpeech);
        break;
    case client::v1::SessionEvent::kSpeechError:
        host_.logWarn("pinshuo: speech error code " + std::to_string(static_cast<int>(event.speech_error().code())));
        draft_.clear();
        clearChoice();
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
    case client::v1::SessionEvent::kSpeechLanes:
        handleLanes(event.speech_lanes());
        break;
    case client::v1::SessionEvent::kSpeechChoice:
        handleChoice(event.speech_choice());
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
    // 预编辑里的退回文字:选择卡优先,其次通道,最后才是草稿或指示。
    if (choice_) {
        shown = choiceLine(*choice_);
    } else if (multiLanes()) {
        shown = laneLine(lanes_);
    }
    showPanel(recognizing ? client::v1::SPEECH_PHASE_RECOGNIZING : client::v1::SPEECH_PHASE_LISTENING, shown);
}

void VoiceController::showPanel(client::v1::SpeechPhase phase, const std::string &text) {
    VoiceViewContent content;
    content.phase = phase;
    content.draft = draft_;
    content.level = phase == client::v1::SPEECH_PHASE_LISTENING ? level_ : 0;
    content.text = text;
    // 选择卡取代通道视图:打开时只给选择卡。
    if (choice_) {
        content.choice = choice_;
        content.record = record_;
    } else if (multiLanes()) {
        content.lanes = lanes_;
        content.record = record_;
    }
    view_->show(content);
}

void VoiceController::endLocal() {
    keyDown_ = false;
    setActive(false);
    shown_ = false;
    draft_.clear();
    level_ = 0;
    timer_.reset();
    clearChoice();
}

void VoiceController::handleLanes(const client::v1::SpeechLanes &lanes) {
    // 选择卡打开时通道已经定了,之后的通道快照不再改变画面;不在语音中的快照(迟到)也忽略。
    if (!active_ || choice_) return;
    lanes_.assign(lanes.lanes().begin(), lanes.lanes().end());
    record_.assign(lanes.record().begin(), lanes.record().end());
    if (host_.pinyinComposing()) return;
    shown_ = true; // 真的有人在说话(通道有文字或状态变化),不再等延迟
    timer_.reset();
    renderUi(keyDown_, !keyDown_);
}

void VoiceController::handleChoice(const client::v1::SpeechChoice &choice) {
    if (!active_ || choice.items_size() == 0) return;
    // 每次出现选择递增;更小的是旧选择,忽略。相同编号时只接受仍然打开、尚未确认的选择的更新(高亮、倒计时的回推)。
    if (choice.choice_id() < lastChoiceId_) return;
    if (choice.choice_id() == lastChoiceId_ && (!choice_ || choicePending_)) return;
    lastChoiceId_ = choice.choice_id();
    choice_ = choice;
    if (choice.record_size() > 0) record_.assign(choice.record().begin(), choice.record().end()); // 没带就沿用通道快照的
    choicePending_ = false;
    // 选择可能在语音键还按着的时候出现(Gateway 在通道全部结束后推来)。之后键盘归选择卡,语音键的抬起不再送到
    // pressed/released,所以这里先放下"按住"标记:否则下一次按下会被当成自动重复。
    keyDown_ = false;
    shown_ = true;
    timer_.reset();
    if (!host_.pinyinComposing()) renderUi(false, true);
}

bool VoiceController::handleChoiceKey(const ChoiceKey &key) {
    if (!choice_ || key.kind == ChoiceKey::Kind::Modifier) return false;
    const uint32_t count = static_cast<uint32_t>(choice_->items_size());
    switch (key.kind) {
    case ChoiceKey::Kind::Digit:
        if (key.digit >= 1 && static_cast<uint32_t>(key.digit) <= count) confirmChoice(static_cast<uint32_t>(key.digit - 1));
        break;
    case ChoiceKey::Kind::Next:
        if (count > 0) moveHighlight((choice_->highlight() + 1) % count);
        break;
    case ChoiceKey::Kind::Previous:
        if (count > 0) moveHighlight((choice_->highlight() + count - 1) % count);
        break;
    case ChoiceKey::Kind::Confirm:
        confirmChoice(choice_->highlight());
        break;
    case ChoiceKey::Kind::Cancel:
        cancel();
        break;
    case ChoiceKey::Kind::Other:
    case ChoiceKey::Kind::Modifier:
        break; // 其余键吞掉,什么也不做
    }
    return true;
}

void VoiceController::pickChoice(uint32_t index) {
    if (!choice_ || choicePending_) return;
    confirmChoice(index);
}

void VoiceController::moveHighlight(uint32_t index) {
    if (!choice_ || choicePending_ || index >= static_cast<uint32_t>(choice_->items_size())) return;
    // 本地立即移动高亮、停止倒计时;Gateway 随后推来的 SpeechChoice 会确认这一状态。
    choice_->set_highlight(index);
    choice_->set_countdown_ms(0);
    sendChoose(client::v1::CHOOSE_ACTION_MOVE, index);
    if (choice_) renderUi(false, true); // 选择已结束时 sendChoose 已经清掉了面板
}

void VoiceController::confirmChoice(uint32_t index) {
    if (!choice_ || choicePending_ || index >= static_cast<uint32_t>(choice_->items_size())) return;
    choicePending_ = true;
    if (sendChoose(client::v1::CHOOSE_ACTION_CONFIRM, index)) return; // 之后 Gateway 推 SpeechFinal,由它结束
    if (choice_) choicePending_ = false; // 调用失败但选择还在:允许再选一次
}

bool VoiceController::sendChoose(client::v1::ChooseAction action, uint32_t index) {
    const CallResult res = session_.client().speechChoose(session_.id(), choice_->choice_id(), action, index);
    if (res.ok()) return true;
    host_.logWarn("pinshuo: " + res.detail);
    if (res.kind == CallResult::Kind::Business && res.errorCode == client::v1::CLIENT_ERROR_CODE_UNKNOWN_SESSION) {
        // 这次选择已经结束(或会话不认识了):与语音的 UNKNOWN_SESSION 同样处理,面板直接收起。
        closeEventStream();
        session_.forget();
        endLocal();
        clearPanel();
    }
    return false;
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
