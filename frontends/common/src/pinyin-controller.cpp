#include "pinyin-controller.h"

#include <utility>

#include "card-view.h"

namespace pinshuo {
namespace {

// Windows 虚拟键码。
constexpr uint32_t kVkBackspace = 0x08;
constexpr uint32_t kVkTab = 0x09;
constexpr uint32_t kVkReturn = 0x0D;
constexpr uint32_t kVkEscape = 0x1B;
constexpr uint32_t kVkSpace = 0x20;
constexpr uint32_t kVkPageUp = 0x21;
constexpr uint32_t kVkPageDown = 0x22;
constexpr uint32_t kVkEnd = 0x23;
constexpr uint32_t kVkHome = 0x24;
constexpr uint32_t kVkLeft = 0x25;
constexpr uint32_t kVkUp = 0x26;
constexpr uint32_t kVkRight = 0x27;
constexpr uint32_t kVkDown = 0x28;
constexpr uint32_t kVkInsert = 0x2D;
constexpr uint32_t kVkDelete = 0x2E;
constexpr uint32_t kVkNumpad0 = 0x60; // VK_NUMPAD0 到 VK_NUMPAD9

// X11 keysym(与 fcitx5 的 FcitxKey_* 和 IBus 的 IBUS_KEY_* 同值)。
constexpr uint32_t kKeyBackSpace = 0xff08;
constexpr uint32_t kKeyTab = 0xff09;
constexpr uint32_t kKeyReturn = 0xff0d;
constexpr uint32_t kKeyEscape = 0xff1b;
constexpr uint32_t kKeyHome = 0xff50;
constexpr uint32_t kKeyLeft = 0xff51;
constexpr uint32_t kKeyUp = 0xff52;
constexpr uint32_t kKeyRight = 0xff53;
constexpr uint32_t kKeyDown = 0xff54;
constexpr uint32_t kKeyPageUp = 0xff55;
constexpr uint32_t kKeyPageDown = 0xff56;
constexpr uint32_t kKeyEnd = 0xff57;
constexpr uint32_t kKeyInsert = 0xff63;
constexpr uint32_t kKeyKpEnter = 0xff8d;
constexpr uint32_t kKeyKp0 = 0xffb0;
constexpr uint32_t kKeyKp9 = 0xffb9;
constexpr uint32_t kKeyDelete = 0xffff;

// 选词数字键 1 到 5:PinyinSelect,下标是页内下标。Gateway 的页大小是 5;数字 0、6 到 9 不是选词键。
constexpr uint32_t kFirstSelectDigit = '1';
constexpr uint32_t kLastSelectDigit = '5';

bool isLetter(uint32_t virtualKey) { return virtualKey >= 'A' && virtualKey <= 'Z'; }

} // namespace

// 映射表与 Gateway 键路径(gateway/src/frontend/pinyin.rs 的 key_locked)对齐。组合中 Gateway 收到的每个键都由
// Gateway 决定结果:上下键和翻页移动高亮,0 和 6 到 9 回未处理,其余交给引擎(退格、回车、Esc、标点……)。
// 所以这里把所有有虚拟键的键都发过去,而不是只挑插件自己认识的几个。没有虚拟键的功能键(F1 到 F12、Caps Lock、
// 小键盘运算符等)不在表里:它们从来不进入 Gateway,交还应用。这是声明的范围。
uint32_t mapKeySym(uint32_t s) {
    if (s >= 'a' && s <= 'z') return s - 'a' + 'A'; // 字母:虚拟键是大写字母
    if (s >= 'A' && s <= 'Z') return s;
    if (s >= '0' && s <= '9') return s; // 主键盘数字
    if (s >= kKeyKp0 && s <= kKeyKp9) return kVkNumpad0 + (s - kKeyKp0);
    switch (s) {
    case ' ': return kVkSpace;
    case kKeyBackSpace: return kVkBackspace;
    case kKeyTab: return kVkTab;
    case kKeyReturn:
    case kKeyKpEnter: return kVkReturn;
    case kKeyEscape: return kVkEscape;
    case kKeyPageUp: return kVkPageUp;
    case kKeyPageDown: return kVkPageDown;
    case kKeyEnd: return kVkEnd;
    case kKeyHome: return kVkHome;
    case kKeyLeft: return kVkLeft;
    case kKeyUp: return kVkUp;
    case kKeyRight: return kVkRight;
    case kKeyDown: return kVkDown;
    case kKeyInsert: return kVkInsert;
    case kKeyDelete: return kVkDelete;
    // 美式键盘的标点(不带 Shift 的位置),虚拟键是 VK_OEM_*。'-' 和 '=' 在 Gateway 里不是翻页键,只是普通的键。
    case ';': return 0xBA;  // VK_OEM_1
    case '=': return 0xBB;  // VK_OEM_PLUS
    case ',': return 0xBC;  // VK_OEM_COMMA
    case '-': return 0xBD;  // VK_OEM_MINUS
    case '.': return 0xBE;  // VK_OEM_PERIOD
    case '/': return 0xBF;  // VK_OEM_2
    case '`': return 0xC0;  // VK_OEM_3
    case '[': return 0xDB;  // VK_OEM_4
    case '\\': return 0xDC; // VK_OEM_5
    case ']': return 0xDD;  // VK_OEM_6
    case '\'': return 0xDE; // VK_OEM_7
    default: return 0;
    }
}

PinyinController::PinyinController(GatewaySession &session, PinyinHost &host, UiClient *ui) : session_(session), host_(host), lease_(session) {
    if (ui) card_ = std::make_unique<CardView>(host_, ui, [this] { redraw(); });
}

PinyinController::~PinyinController() {
    releaseSession();
}

void PinyinController::ensureEvents() {
    if (events_ && eventsSession_ == session_.id()) return;
    closeEvents(); // 会话换过:旧流订阅的是不存在的会话
    const std::string sessionId = session_.id();
    std::weak_ptr<bool> alive = alive_;
    const auto post = host_.mainThreadPoster();
    events_ = std::make_unique<PinyinEventStream>(
        session_.client().connection(), sessionId,
        [this, alive, post, sessionId](const client::v1::PinyinEvent &event) {
            post([this, alive, sessionId, event] {
                if (alive.lock()) handlePinyinEvent(sessionId, event);
            });
        },
        [this, alive, post, sessionId](bool ok) {
            if (ok) return;
            post([this, alive, sessionId] {
                if (alive.lock()) host_.logWarn("pinshuo: PinyinEvents ended; composition loss is reported by the next key");
            });
        });
    eventsSession_ = sessionId;
}

void PinyinController::closeEvents() {
    events_.reset();
    eventsSession_.clear();
    lastEventSeq_ = 0;
}

void PinyinController::handlePinyinEvent(const std::string &sessionId, const client::v1::PinyinEvent &event) {
    if (session_.id() != sessionId || eventsSession_ != sessionId) return;
    if (event.seq() <= lastEventSeq_) return;
    lastEventSeq_ = event.seq();
    switch (event.event_case()) {
    case client::v1::PinyinEvent::kCompositionLost:
        // Gateway 丢弃了组合(后端断开、重连或不可用):清空预编辑和候选。
        host_.logInfo("pinshuo: composition lost on the gateway; preedit cleared");
        if (view_.composing) dropComposition();
        break;
    case client::v1::PinyinEvent::kCandidatesUpdated: {
        // 候选在后台整合后更新:只在组合中、且比正显示的更新(快照号只增不减)时替换当前页。
        // 预编辑不变;第 1 页的内容也不变,变的是页数、总数和快照号(选词回传新快照)。
        if (!view_.composing || !event.candidates_updated().has_page()) break;
        CandidatePageView page = candidatePageView(event.candidates_updated().page());
        if (page.snapshot <= view_.page.snapshot) break;
        view_.page = std::move(page);
        render();
        break;
    }
    case client::v1::PinyinEvent::kError:
        host_.logWarn("pinshuo: PinyinEvents refused with ClientError code " + std::to_string(static_cast<int>(event.error().code())));
        break;
    case client::v1::PinyinEvent::EVENT_NOT_SET: break;
    }
}

// 按键的去向。与 Gateway 键路径的分工见 README 的按键表;要点:
//   - 语音进行中:拼音键不处理(Gateway 也会拒绝),Esc 由语音一侧取消。
//   - 没有组合:只有字母开始组合(PinyinKey),其余键交还应用且不发请求。Gateway 对这些键的回答也是未处理。
//   - 组合中,空格:PinyinKey(0x20)。Gateway 选中高亮项(SelectKey::Space)。适配层不替它选。
//   - 组合中,数字 1 到 5:PinyinSelect(页内下标, 快照)。该页没有第 n 个时数字被吞掉,组合不变。
//   - 组合中,其余有虚拟键的键:PinyinKey。结果由 Gateway 决定;UNHANDLED 时交还应用。
bool PinyinController::key(uint32_t keysym) {
    if (session_.voiceActive()) return false;
    const uint32_t virtualKey = mapKeySym(keysym);
    if (virtualKey == 0) return false;

    if (!view_.composing) {
        if (!isLetter(virtualKey)) {
            if (card_) card_->endRun(); // 一轮连续输入以一个交还应用的键结束:累计行清空
            return false;
        }
        if (card_) card_->warmUp(); // 第一次组合:让辅助进程开始连接,不阻塞
        return sendKey(virtualKey);
    }
    if (virtualKey == kVkSpace) return sendKey(kVkSpace); // 空格不走 PinyinSelect,走 Gateway 的 SelectKey::Space 路径
    if (virtualKey >= kFirstSelectDigit && virtualKey <= kLastSelectDigit) {
        const uint32_t row = virtualKey - kFirstSelectDigit;
        if (row >= view_.page.texts.size()) return true; // 该页没有这个候选:数字被吞掉,组合不变
        return selectRow(row);
    }
    return sendKey(virtualKey);
}

void PinyinController::pickRow(int row) {
    if (!view_.composing || row < 0 || static_cast<size_t>(row) >= view_.page.texts.size()) return;
    selectRow(static_cast<uint32_t>(row));
}

void PinyinController::setEngineActive(bool active) {
    if (card_) card_->setToolbarActive(active);
}

void PinyinController::openSettings(const std::string &page) {
    if (card_) card_->openSettings(page);
}

void PinyinController::resetByApplication() {
    if (view_.composing && session_.isOpen()) {
        const CallResult result = session_.client().pinyinReset(session_.id());
        if (!result.ok()) host_.logWarn("pinshuo: " + result.detail);
    }
    dropComposition();
}

void PinyinController::release() {
    releaseSession();
    dropComposition();
}

void PinyinController::releaseSession() {
    if (view_.composing && session_.isOpen()) {
        const CallResult reset = session_.client().pinyinReset(session_.id());
        if (!reset.ok()) host_.logWarn("pinshuo: " + reset.detail);
    }
    closeEvents();
    session_.setPinyinComposing(false);
    lease_.reset();
}

bool PinyinController::sendKey(uint32_t virtualKey) {
    lease_.acquire(); // 先占用再打开
    if (!session_.ensureOpen()) return false;
    ensureEvents();
    PinyinReply reply;
    const CallResult result = session_.client().pinyinKey(session_.id(), virtualKey, &reply);
    if (!result.ok()) {
        failed(result);
        return false;
    }
    return apply(reply);
}

bool PinyinController::selectRow(uint32_t row) {
    PinyinReply reply;
    const CallResult result = session_.client().pinyinSelect(session_.id(), row, view_.page.snapshot, &reply);
    if (!result.ok()) {
        failed(result);
        return false;
    }
    apply(reply);
    return true;
}

bool PinyinController::apply(const PinyinReply &reply) {
    if (reply.compositionLost) {
        // 组合在 Gateway 上已丢失:清空预编辑和候选。之后用户可以继续输入。
        host_.logInfo("pinshuo: composition lost on the gateway; preedit cleared");
        dropComposition();
    }
    if (reply.outcome == client::v1::PINYIN_OUTCOME_UNHANDLED) return false; // 组合不变,按键交还应用
    std::string committed;
    if (reply.outcome == client::v1::PINYIN_OUTCOME_COMMITTED && !reply.commitText.empty()) {
        host_.commit(reply.commitText);
        committed = reply.commitText;
    }
    setComposing(!reply.preedit.empty());
    view_.preedit = reply.preedit;
    view_.cursor = reply.cursor;
    view_.page = (view_.composing && reply.hasPage) ? reply.page : CandidatePageView{};
    render(committed);
    return true;
}

void PinyinController::failed(const CallResult &result) {
    host_.logWarn("pinshuo: " + result.detail + "; the key goes to the application");
    if (result.kind == CallResult::Kind::Business && result.errorCode == client::v1::CLIENT_ERROR_CODE_UNKNOWN_SESSION) {
        session_.forget(); // Gateway 不再认得这个会话(例如它重启过):下一次按键重新打开
    }
    dropComposition();
}

void PinyinController::dropComposition() {
    setComposing(false);
    view_.preedit.clear();
    view_.cursor = 0;
    view_.page = CandidatePageView{};
    render();
}

void PinyinController::setComposing(bool value) {
    view_.composing = value;
    session_.setPinyinComposing(value);
}

void PinyinController::render(const std::string &committed) {
    session_.bumpPanelEpoch(); // 面板要重画了:语音的短提示不再有效
    if (card_) card_->show(view_, committed, host_.caretRect());
    redraw();
}

void PinyinController::redraw() {
    view_.systemUi = !(card_ && card_->helperShowing());
    host_.render(view_);
}

void PinyinController::caretMoved() {
    if (card_ && view_.composing) card_->caretMoved(host_.caretRect());
}

} // namespace pinshuo
