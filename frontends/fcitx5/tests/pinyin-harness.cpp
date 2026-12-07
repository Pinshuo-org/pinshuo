// 拼音输入测试(F1):进程内加载真实构建的插件,假输入框发送按键,假 Gateway(frontends/common/tests/fake-gateway.*)按脚本应答。
// 改写自 newbe-mono/repos/taijie-ime 提交 c748d01 的 tests/plugin-entry-harness.cpp(原路径同名)。
// 保留:进程内 fcitx5 实例、假输入框记录提交与转发的做法、先注册默认加载器再加载插件。
// 改动:
//   - 不读时间脚本,每个场景是一段同步代码(按键、断言),所以没有事件循环的等待;gRPC 调用有截止时间,假服务端的延迟不超过 2 秒。
//   - 假服务端换成 C++ gRPC ClientService(可脚本化),断言的是 Gateway 收到的请求(会话、虚拟键、页内下标、快照)和输入框的状态。
//   - 不带 taijie 的英语练习、语音、候选规则和统计;环境变量前缀用 PINSHUO_。
//   - 只有 PINSHUO_GATEWAY_ADDR 的值由场景决定:正常(假服务端)、无服务端(连不上)、无效地址。
//
// 用法:pinyin-harness <场景> <构建目录>。每个场景一个进程(每个进程一个 fcitx5 实例)。
// 退出码 0 表示该场景的断言全部通过,1 表示有断言失败,2 表示用法错误。
// 场景列表见下面的 kScenarios;run-in-container.sh 逐个运行它们。
#include <fcitx-utils/key.h>
#include <fcitx-utils/keysym.h>
#include <fcitx/addonmanager.h>
#include <fcitx/candidatelist.h>
#include <fcitx/event.h>
#include <fcitx/inputcontext.h>
#include <fcitx/inputmethodgroup.h>
#include <fcitx/inputmethodmanager.h>
#include <fcitx/inputpanel.h>
#include <fcitx/instance.h>
#include <fcitx/text.h>

#include <fcntl.h>
#include <unistd.h>

#include <algorithm>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <filesystem>
#include <fstream>
#include <iostream>
#include <memory>
#include <set>
#include <sstream>
#include <string>
#include <vector>

#include "fake-gateway.h"
#include "gateway-address.h"
#include "watchdog.h"

namespace {

// 每个场景进程的测试侧上限(秒)。假服务端最长延迟 2 秒,正常场景远低于它;超过就是卡住了。
constexpr unsigned kScenarioSeconds = 60;

namespace pb = pinshuo::client::v1;
using pinshuo::test::Call;
using pinshuo::test::FakeGateway;
using pinshuo::test::Scripted;

// 假 Gateway 的候选每页 5 个(Gateway 的 PAGE_SIZE)。
constexpr uint32_t kPageSize = 5;

// "ni" 的候选,7 个:第一页 5 个,第二页 2 个。
const std::vector<std::string> kNi = {"你", "泥", "尼", "拟", "逆", "呢", "妮"};
// "n" 的候选,9 个。
const std::vector<std::string> kN = {"那", "哪", "呢", "拿", "内", "南", "男", "难", "纳"};

// 输入框:记录上屏的文字和转发给应用的按键,并声明与台阶输入法相同的能力(Wayland 客户端,自己处理失焦时的预编辑)。
struct Recorder {
    std::vector<std::string> commits;
    std::vector<std::string> forwards;
};

class FakeField : public fcitx::InputContext {
public:
    FakeField(fcitx::InputContextManager &manager, Recorder *recorder) : fcitx::InputContext(manager, "wayland"), recorder_(recorder) {
        fcitx::CapabilityFlags caps{fcitx::CapabilityFlag::Preedit, fcitx::CapabilityFlag::FormattedPreedit,
                                    fcitx::CapabilityFlag::ClientUnfocusCommit};
        setCapabilityFlags(caps);
    }
    ~FakeField() override { destroy(); }
    const char *frontend() const override { return "wayland"; }
    void commitStringImpl(const std::string &text) override { recorder_->commits.push_back(text); }
    void deleteSurroundingTextImpl(int, unsigned int) override {}
    void forwardKeyImpl(const fcitx::ForwardKeyEvent &key) override { recorder_->forwards.push_back(key.key().toString()); }
    void updatePreeditImpl() override {}

private:
    Recorder *recorder_;
};

enum class Mode {
    Fake,        // 假 Gateway 在一个 Unix socket 上
    NoServer,    // 地址有效但没有任何服务端在听
    InvalidAddr, // PINSHUO_GATEWAY_ADDR 写法无效
};

struct Context {
    fcitx::Instance *instance = nullptr;
    FakeGateway *gw = nullptr;
    std::unique_ptr<FakeField> ic;
    FakeField *active = nullptr; // 当前接收按键的输入框
    Recorder rec;
    bool addonLoaded = false;
    int failures = 0;
    // 场景中输入框显示过的每个非空预编辑和每个候选文字(任意长度),日志检查用。见 main() 的日志检查。
    std::set<std::string> shownPreedits;
    std::set<std::string> shownCandidates;

    void check(bool ok, const std::string &what) {
        std::cout << (ok ? "PASS " : "FAIL ") << what << "\n";
        if (!ok) ++failures;
    }
};

// ---------------------------------------------------------------------------
// 按键和界面
// ---------------------------------------------------------------------------

// 按下一个键。返回输入法是否处理了它(filterAndAccept);未处理的键交还应用。
bool press(Context &c, const char *keyName) {
    fcitx::Key key(keyName);
    if (key.sym() == FcitxKey_None) {
        c.check(false, std::string("test key name is known: ") + keyName);
        return false;
    }
    fcitx::KeyEvent event(c.active, key, false);
    c.active->keyEvent(event);
    const std::string shown = c.active->inputPanel().clientPreedit().toString();
    if (!shown.empty()) c.shownPreedits.insert(shown);
    if (auto list = c.active->inputPanel().candidateList()) {
        for (int i = 0; i < list->size(); ++i) c.shownCandidates.insert(list->candidate(i).text().toString());
    }
    return event.filtered();
}

std::string preedit(Context &c) { return c.active->inputPanel().clientPreedit().toString(); }

std::vector<std::string> candidates(Context &c) {
    std::vector<std::string> out;
    auto list = c.active->inputPanel().candidateList();
    if (!list) return out;
    for (int i = 0; i < list->size(); ++i) out.push_back(list->candidate(i).text().toString());
    return out;
}

std::vector<std::string> labels(Context &c) {
    std::vector<std::string> out;
    auto list = c.active->inputPanel().candidateList();
    if (!list) return out;
    for (int i = 0; i < list->size(); ++i) out.push_back(list->label(i).toString());
    return out;
}

int cursor(Context &c) {
    auto list = c.active->inputPanel().candidateList();
    return list ? list->cursorIndex() : -1;
}

std::vector<std::string> firstPage(const std::vector<std::string> &all) {
    return std::vector<std::string>(all.begin(), all.begin() + std::min<size_t>(kPageSize, all.size()));
}

// ---------------------------------------------------------------------------
// 假 Gateway 的应答(测试内的 Gateway 模型,与 gateway/src/frontend/pinyin.rs 的 CandidatePage 语义一致)
// ---------------------------------------------------------------------------

pb::CandidatePage pageOf(const std::vector<std::string> &all, uint32_t highlight, uint64_t snapshot) {
    pb::CandidatePage page;
    page.set_snapshot(snapshot);
    page.set_page_index(highlight / kPageSize);
    page.set_page_count(static_cast<uint32_t>((all.size() + kPageSize - 1) / kPageSize));
    page.set_page_size(kPageSize);
    page.set_total(static_cast<uint32_t>(all.size()));
    page.set_highlight_in_page(highlight % kPageSize);
    const size_t start = std::min<size_t>(highlight / kPageSize * kPageSize, all.size());
    const size_t end = std::min<size_t>(start + kPageSize, all.size());
    for (size_t i = start; i < end; ++i) page.add_texts(all[i]);
    return page;
}

pb::PinyinResult result(pb::PinyinOutcome code, const std::string &commit, const std::string &preedit,
                        const std::vector<std::string> &texts = {}, uint32_t highlight = 0, uint64_t snapshot = 1, bool lost = false) {
    pb::PinyinResult r;
    r.set_code(code);
    r.set_commit_text(commit);
    r.set_preedit(preedit);
    r.set_cursor(static_cast<uint32_t>(preedit.size()));
    if (!preedit.empty() && !texts.empty()) *r.mutable_page() = pageOf(texts, highlight, snapshot);
    r.set_composition_lost(lost);
    return r;
}

Scripted<pb::OpenSessionResponse> openOk(const std::string &sessionId) {
    Scripted<pb::OpenSessionResponse> s;
    s.response.mutable_result()->set_session_id(sessionId);
    s.response.mutable_result()->set_protocol_version(1);
    return s;
}

Scripted<pb::OpenSessionResponse> openDown(grpc::StatusCode code) {
    Scripted<pb::OpenSessionResponse> s;
    s.status = grpc::Status(code, "test: transport failure");
    return s;
}

Scripted<pb::CloseSessionResponse> closeOk() {
    Scripted<pb::CloseSessionResponse> s;
    s.response.mutable_result();
    return s;
}

Scripted<pb::PinyinResetResponse> resetOk() {
    Scripted<pb::PinyinResetResponse> s;
    s.response.mutable_result();
    return s;
}

Scripted<pb::PinyinKeyResponse> keyOk(const pb::PinyinResult &r) {
    Scripted<pb::PinyinKeyResponse> s;
    *s.response.mutable_result() = r;
    return s;
}

Scripted<pb::PinyinKeyResponse> keyError(pb::ClientErrorCode code) {
    Scripted<pb::PinyinKeyResponse> s;
    s.response.mutable_error()->set_code(code);
    return s;
}

Scripted<pb::PinyinSelectResponse> selectOk(const pb::PinyinResult &r) {
    Scripted<pb::PinyinSelectResponse> s;
    *s.response.mutable_result() = r;
    return s;
}

// ---------------------------------------------------------------------------
// 查询假服务端收到的请求
// ---------------------------------------------------------------------------

std::vector<Call> callsOf(Context &c, const std::string &method) {
    std::vector<Call> out;
    for (const Call &call : c.gw->calls()) {
        if (call.method == method) out.push_back(call);
    }
    return out;
}

std::vector<uint32_t> keysSent(Context &c) {
    std::vector<uint32_t> out;
    for (const Call &call : callsOf(c, "PinyinKey")) out.push_back(call.virtualKey);
    return out;
}

// 按到达顺序打印假服务端收到的请求(带序号)。只在顺序断言失败时打印,用来诊断。
void printRequests(Context &c) {
    for (const Call &call : c.gw->calls()) {
        std::cout << "  request #" << call.seq << " " << call.method << " session=" << call.sessionId << "\n";
    }
}

// 输入 "ni" 的常用前奏:打开会话,两次按键都在组合中。
void typeNi(Context &c, uint64_t snapshot = 1) {
    c.gw->openSession.push(openOk("s-1"));
    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_COMPOSING, "", "n", kN, 0, snapshot)));
    press(c, "n");
    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_COMPOSING, "", "ni", kNi, 0, snapshot)));
    press(c, "i");
}

// ---------------------------------------------------------------------------
// 场景
// ---------------------------------------------------------------------------

// 字母组合拼音:预编辑、每页 5 个候选、按键都被处理、请求带上会话。
void scenarioComposing(Context &c) {
    c.gw->openSession.push(openOk("s-1"));
    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_COMPOSING, "", "n", kN, 0, 1)));
    c.check(press(c, "n"), "the first letter is consumed (it starts a composition)");
    c.check(preedit(c) == "n", "the preedit shows the first letter");
    c.check(candidates(c) == firstPage(kN), "the candidate window shows the first page of 5 of 9 candidates");

    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_COMPOSING, "", "ni", kNi, 0, 2)));
    c.check(press(c, "i"), "the second letter is consumed");
    c.check(preedit(c) == "ni", "the preedit shows the whole pinyin");
    c.check(candidates(c) == firstPage(kNi), "the candidate window shows exactly the first page of 5 of 7 candidates");
    // fcitx5 formats a label as "1. "; the test checks the digit at its start (one label per row, digits 1 to 5 in order).
    bool labelsOk = labels(c).size() == 5;
    for (size_t i = 0; labelsOk && i < 5; ++i) {
        const std::string label = labels(c)[i];
        labelsOk = !label.empty() && label[0] == static_cast<char>('1' + i);
    }
    c.check(labelsOk, "the page shows the selection labels 1 to 5, one per row");
    c.check(cursor(c) == 0, "the first candidate is highlighted");
    c.check(keysSent(c) == std::vector<uint32_t>({0x4E, 0x49}), "each letter is sent to the gateway as its virtual key (N, I)");
    c.check(callsOf(c, "PinyinKey").back().sessionId == "s-1", "the key is sent in the session the gateway opened");
    c.check(callsOf(c, "OpenSession").size() == 1, "one session is opened for the composition");
}

// 上下键移动高亮:高亮跟随 Gateway 返回的 highlight_in_page。
void scenarioHighlight(Context &c) {
    typeNi(c);
    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_COMPOSING, "", "ni", kNi, 1, 2)));
    c.check(press(c, "Down"), "Down is consumed while composing");
    c.check(cursor(c) == 1, "Down moves the highlight to the second candidate");
    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_COMPOSING, "", "ni", kNi, 2, 2)));
    press(c, "Down");
    c.check(cursor(c) == 2, "a second Down moves the highlight to the third candidate");
    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_COMPOSING, "", "ni", kNi, 1, 2)));
    press(c, "Up");
    c.check(cursor(c) == 1, "Up moves the highlight back");
    c.check(keysSent(c) == std::vector<uint32_t>({0x4E, 0x49, 0x28, 0x28, 0x26}), "Down and Up are sent as virtual keys 0x28 and 0x26");
}

// PgDn、PgUp 翻页:发 PinyinKey(0x22)、PinyinKey(0x21),结果里的新页由 Gateway 给出,候选窗跟着换页。
// '='(0xBB)和 '-'(0xBD)不是翻页键(Gateway 的键路径不认它们):原样发给 Gateway,Gateway 说未处理时交还应用、组合不变。
void scenarioPaging(Context &c) {
    typeNi(c);
    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_COMPOSING, "", "ni", kNi, 5, 2)));
    c.check(press(c, "Page_Down"), "PgDn is consumed while composing");
    c.check(candidates(c) == std::vector<std::string>({"呢", "妮"}), "PgDn shows the second page (2 candidates)");
    c.check(cursor(c) == 0, "the highlight is on the first candidate of the new page");

    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_COMPOSING, "", "ni", kNi, 0, 2)));
    press(c, "Page_Up");
    c.check(candidates(c) == firstPage(kNi), "PgUp returns to the first page");

    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_UNHANDLED, "", "ni", kNi, 0, 2)));
    c.check(!press(c, "equal"), "'=' is not a page key: the gateway's unhandled answer sends it to the application");
    c.check(preedit(c) == "ni" && candidates(c) == firstPage(kNi), "'=' leaves the composition and the page as they were");

    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_UNHANDLED, "", "ni", kNi, 0, 2)));
    c.check(!press(c, "minus"), "'-' is not a page key: the gateway's unhandled answer sends it to the application");
    c.check(preedit(c) == "ni" && candidates(c) == firstPage(kNi), "'-' leaves the composition and the page as they were");

    c.check(keysSent(c) == std::vector<uint32_t>({0x4E, 0x49, 0x22, 0x21, 0xBB, 0xBD}),
            "PgDn, PgUp, '=' and '-' are sent to the gateway as virtual keys 0x22, 0x21, 0xBB and 0xBD");
    c.check(c.gw->count("PinyinPage") == 0 && c.gw->count("PinyinSelect") == 0, "page keys send neither PinyinPage nor PinyinSelect");
}

// 空格上屏高亮项:发 PinyinKey(0x20),不发 PinyinSelect。Gateway 选中高亮项(SelectKey::Space)并回上屏结果。
void scenarioSpace(Context &c) {
    typeNi(c, 2);
    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_COMPOSING, "", "ni", kNi, 1, 2)));
    press(c, "Down");
    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_COMPOSING, "", "ni", kNi, 2, 2)));
    press(c, "Down");
    c.check(cursor(c) == 2, "the highlight is on the third candidate (尼) before Space");
    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_COMMITTED, "尼", "")));
    c.check(press(c, "space"), "Space is consumed while composing");
    c.check(c.rec.commits == std::vector<std::string>({"尼"}), "Space commits the text the gateway answers for the highlighted candidate (尼)");
    c.check(preedit(c).empty(), "the preedit is empty after a full commit");
    c.check(candidates(c).empty(), "the candidate window is hidden after a full commit");
    c.check(keysSent(c) == std::vector<uint32_t>({0x4E, 0x49, 0x28, 0x28, 0x20}), "Space is sent to the gateway as virtual key 0x20");
    c.check(callsOf(c, "PinyinSelect").empty(), "Space sends no PinyinSelect: the gateway picks the highlighted candidate (SelectKey::Space)");
    c.check(callsOf(c, "PinyinKey").back().sessionId == "s-1", "Space uses the open session (s-1)");
}

// 跨页高亮后空格:翻到第二页,高亮第二页的第二个候选(妮),空格仍发 PinyinKey(0x20),上屏 Gateway 给的文字。
void scenarioSpacePaged(Context &c) {
    typeNi(c);
    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_COMPOSING, "", "ni", kNi, 5, 2)));
    press(c, "Page_Down");
    c.check(candidates(c) == std::vector<std::string>({"呢", "妮"}), "PgDn shows the second page before Space");
    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_COMPOSING, "", "ni", kNi, 6, 2)));
    press(c, "Down");
    c.check(cursor(c) == 1, "the highlight is on the second candidate of the second page (妮)");
    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_COMMITTED, "妮", "")));
    c.check(press(c, "space"), "Space is consumed after a cross-page highlight");
    c.check(c.rec.commits == std::vector<std::string>({"妮"}), "Space commits 妮, the candidate highlighted on the second page");
    c.check(keysSent(c) == std::vector<uint32_t>({0x4E, 0x49, 0x22, 0x28, 0x20}), "the Space is sent as virtual key 0x20 after PgDn and Down");
    c.check(callsOf(c, "PinyinSelect").empty(), "the cross-page Space sends no PinyinSelect");
}

// 数字键:该页有的候选才上屏;该页没有的数字被吞掉,不发请求,组合不变。
void scenarioDigit(Context &c) {
    c.gw->openSession.push(openOk("s-1"));
    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_COMPOSING, "", "n", {"那", "哪", "呢"}, 0, 1)));
    press(c, "n");
    c.check(press(c, "5"), "digit 5 is consumed although the page has no 5th candidate");
    c.check(preedit(c) == "n", "the composition is unchanged by a digit with no candidate");
    c.check(candidates(c) == std::vector<std::string>({"那", "哪", "呢"}), "the candidates are unchanged by that digit");
    c.check(callsOf(c, "PinyinSelect").empty(), "a digit with no candidate sends no PinyinSelect");

    c.gw->pinyinSelect.push(selectOk(result(pb::PINYIN_OUTCOME_COMMITTED, "哪", "")));
    c.check(press(c, "2"), "digit 2 is consumed");
    c.check(c.rec.commits == std::vector<std::string>({"哪"}), "digit 2 commits the second candidate (哪)");
    const auto selects = callsOf(c, "PinyinSelect");
    c.check(selects.size() == 1 && selects[0].indexInPage == 1, "digit 2 sends PinyinSelect with index 1");
    c.check(selects.size() == 1 && selects[0].snapshot == 1, "digit 2 sends the page's snapshot (1)");
    c.check(keysSent(c) == std::vector<uint32_t>({0x4E}), "digits 5 and 2 are never sent as PinyinKey (only the letter n is)");
}

// 部分上屏后空格:剩余拼音留在预编辑,候选重新生成;两次空格都发 PinyinKey(0x20),第二次上屏完成。
void scenarioPartial(Context &c) {
    typeNi(c, 1);
    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_COMMITTED, "你", "hao", {"好", "号", "毫"}, 0, 2)));
    press(c, "space");
    c.check(c.rec.commits == std::vector<std::string>({"你"}), "the first Space commits 你");
    c.check(preedit(c) == "hao", "the remaining pinyin stays in the preedit");
    c.check(candidates(c) == std::vector<std::string>({"好", "号", "毫"}), "the candidates are regenerated for the remaining pinyin");

    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_COMMITTED, "好", "")));
    press(c, "space");
    c.check(c.rec.commits == std::vector<std::string>({"你", "好"}), "the second Space commits 好");
    c.check(preedit(c).empty() && candidates(c).empty(), "nothing is left after the second commit");
    c.check(keysSent(c) == std::vector<uint32_t>({0x4E, 0x49, 0x20, 0x20}), "both Spaces after the partial commit are sent as virtual key 0x20");
    c.check(callsOf(c, "PinyinSelect").empty(), "no Space after a partial commit sends PinyinSelect");
}

// 退格:交给 Gateway(VK_BACK 0x08);组合为空后退格交还应用。
void scenarioBackspace(Context &c) {
    typeNi(c);
    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_COMPOSING, "", "n", kN, 0, 3)));
    c.check(press(c, "BackSpace"), "BackSpace is consumed while composing");
    c.check(preedit(c) == "n", "BackSpace removes the last letter");
    c.check(candidates(c) == firstPage(kN), "the candidates follow the shorter pinyin");

    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_CANCELLED, "", "")));
    c.check(press(c, "BackSpace"), "the BackSpace that empties the composition is consumed");
    c.check(preedit(c).empty() && candidates(c).empty(), "an empty composition shows nothing");

    const size_t before = keysSent(c).size();
    c.check(!press(c, "BackSpace"), "BackSpace with no composition goes to the application");
    c.check(keysSent(c).size() == before, "BackSpace with no composition sends no request");
}

// Esc:发 PinyinKey(0x1B),由 Gateway 清空组合(与 Gateway 键路径一致),键被吞掉;没有组合时交还应用,不发请求。
// 插件不在本地清空,也不发 PinyinReset。
void scenarioEscape(Context &c) {
    typeNi(c);
    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_CANCELLED, "", "")));
    c.check(press(c, "Escape"), "Escape is consumed while composing");
    c.check(preedit(c).empty() && candidates(c).empty(), "the gateway's cancelled answer clears the preedit and the candidates");
    c.check(keysSent(c) == std::vector<uint32_t>({0x4E, 0x49, 0x1B}), "Escape is sent to the gateway as virtual key 0x1B");
    c.check(callsOf(c, "PinyinReset").empty(), "Escape sends no PinyinReset: the gateway clears the composition itself");
    c.check(callsOf(c, "PinyinKey").back().sessionId == "s-1", "Escape uses the open session (s-1)");

    const size_t before = keysSent(c).size();
    c.check(!press(c, "Escape"), "Escape with no composition goes to the application");
    c.check(keysSent(c).size() == before && callsOf(c, "PinyinReset").empty(), "Escape with no composition sends no request");
}

// 未处理的键:没有组合时的无关键不发请求;组合中 Gateway 说未处理时交还应用且组合不变。
void scenarioUnhandled(Context &c) {
    c.check(!press(c, "Tab"), "Tab with no composition goes to the application");
    c.check(!press(c, "1"), "digit 1 with no composition goes to the application");
    c.check(!press(c, "equal"), "'=' with no composition goes to the application");
    c.check(!press(c, "Shift+N"), "a shifted letter with no composition goes to the application");
    c.check(callsOf(c, "OpenSession").empty() && c.gw->count("PinyinKey") == 0,
            "none of those keys opens a session or reaches the gateway");

    typeNi(c);
    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_UNHANDLED, "", "ni", kNi, 0, 2)));
    c.check(!press(c, "7"), "digit 7 is unhandled by the gateway, so it goes to the application");
    c.check(preedit(c) == "ni", "an unhandled key leaves the preedit as it was");
    c.check(candidates(c) == firstPage(kNi), "an unhandled key leaves the candidates as they were");

    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_UNHANDLED, "", "ni", kNi, 0, 2)));
    c.check(!press(c, "0"), "digit 0 is unhandled while composing, so it goes to the application");

    // Tab 在组合中有虚拟键(0x09),按 Gateway 的键路径发给 Gateway;Gateway 说未处理时交还应用。
    const size_t before = keysSent(c).size();
    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_UNHANDLED, "", "ni", kNi, 0, 2)));
    c.check(!press(c, "Tab"), "Tab while composing goes to the application when the gateway answers unhandled");
    c.check(keysSent(c).size() == before + 1 && keysSent(c).back() == 0x09, "Tab is sent to the gateway as virtual key 0x09");
    c.check(!press(c, "Shift+A"), "a shifted letter while composing goes to the application");
    c.check(keysSent(c).size() == before + 1, "a shifted letter sends no request");
    c.check(preedit(c) == "ni", "the preedit survives those keys");
    c.check(!press(c, "Shift+B") && !press(c, "Control+N"), "shifted and ctrl letters are not filtered either (the frontend forwards them)");
}

// 按键路由表(与 frontends/fcitx5/src/pinyin-engine.cpp 的 mapKey、Gateway 的键路径一致):
// 组合中表里的键都以下面的虚拟键发给 Gateway,Gateway 说未处理时交还应用、组合不变。没有组合时这些键都不发请求。
// 表外的键(F1、Caps Lock、小键盘运算符)没有虚拟键,从不发给 Gateway,交还应用。
struct KeyRoute {
    const char *name;
    uint32_t virtualKey;
};

const std::vector<KeyRoute> kForwardedKeys = {
    {"BackSpace", 0x08},   {"Tab", 0x09},         {"Return", 0x0D},      {"KP_Enter", 0x0D},    {"Escape", 0x1B},
    {"Page_Up", 0x21},     {"Page_Down", 0x22},   {"End", 0x23},         {"Home", 0x24},        {"Left", 0x25},
    {"Up", 0x26},          {"Right", 0x27},       {"Down", 0x28},        {"Insert", 0x2D},      {"Delete", 0x2E},
    {"0", 0x30},           {"7", 0x37},           {"9", 0x39},           {"KP_0", 0x60},        {"KP_1", 0x61},
    {"semicolon", 0xBA},   {"equal", 0xBB},       {"comma", 0xBC},       {"minus", 0xBD},       {"period", 0xBE},
    {"slash", 0xBF},       {"grave", 0xC0},       {"bracketleft", 0xDB}, {"backslash", 0xDC},   {"bracketright", 0xDD},
    {"apostrophe", 0xDE},
};

void scenarioKeys(Context &c) {
    // 没有组合:表里的键都交还应用,不开会话、不发请求。
    bool passedWithoutComposition = true;
    for (const KeyRoute &k : kForwardedKeys) passedWithoutComposition = passedWithoutComposition && !press(c, k.name);
    c.check(passedWithoutComposition, "without a composition, every key in the table goes to the application");
    c.check(callsOf(c, "OpenSession").empty() && c.gw->count("PinyinKey") == 0,
            "without a composition, none of those keys opens a session or reaches the gateway");

    // 组合中:每个键都发给 Gateway,虚拟键与表一致,顺序一致;Gateway 说未处理,所以交还应用。
    typeNi(c);
    const size_t before = keysSent(c).size();
    bool passedWhileComposing = true;
    std::vector<uint32_t> expected;
    for (const KeyRoute &k : kForwardedKeys) {
        c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_UNHANDLED, "", "ni", kNi, 0, 2)));
        passedWhileComposing = passedWhileComposing && !press(c, k.name);
        expected.push_back(k.virtualKey);
    }
    const std::vector<uint32_t> sent = keysSent(c);
    const std::vector<uint32_t> tail(sent.begin() + static_cast<std::ptrdiff_t>(before), sent.end());
    c.check(tail == expected, "while composing, each key in the table reaches the gateway with its virtual key, in table order");
    c.check(passedWhileComposing, "the gateway's unhandled answer sends each of those keys to the application");
    c.check(preedit(c) == "ni" && candidates(c) == firstPage(kNi), "those unhandled keys leave the composition as it was");

    // 表外的键:组合中也不发给 Gateway,交还应用。
    const size_t outside = keysSent(c).size();
    bool passedOutside = true;
    for (const char *name : {"F1", "Caps_Lock", "KP_Add"}) passedOutside = passedOutside && !press(c, name);
    c.check(passedOutside, "F1, Caps Lock and KP_Add go to the application while composing");
    c.check(keysSent(c).size() == outside, "keys outside the table send no request, even while composing");
    c.check(preedit(c) == "ni", "the composition survives the keys outside the table");
}

// Gateway 返回 CAPABILITY_UNAVAILABLE:按键交还应用,组合丢弃;下一次按键重试;会话不重开。
void scenarioUnavailable(Context &c) {
    c.gw->openSession.push(openOk("s-1"));
    c.gw->pinyinKey.push(keyError(pb::CLIENT_ERROR_CODE_CAPABILITY_UNAVAILABLE));
    c.check(!press(c, "n"), "a key the gateway cannot serve goes to the application");
    c.check(preedit(c).empty() && candidates(c).empty(), "nothing is shown after the gateway refused the key");

    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_COMPOSING, "", "n", kN, 0, 1)));
    c.check(press(c, "n"), "the next key retries and is consumed");
    c.check(preedit(c) == "n", "the retried key starts a composition");

    c.gw->pinyinKey.push(keyError(pb::CLIENT_ERROR_CODE_CAPABILITY_UNAVAILABLE));
    c.check(!press(c, "i"), "a key during a composition the gateway refuses goes to the application");
    c.check(preedit(c).empty() && candidates(c).empty(), "the composition is dropped on the frontend too");

    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_COMPOSING, "", "i", {"一", "衣", "医"}, 0, 3)));
    c.check(press(c, "i"), "typing continues after the refusal");
    c.check(callsOf(c, "OpenSession").size() == 1, "the session is kept, not reopened, after a refusal");
    c.check(c.gw->count("PinyinKey") == 4, "every key was sent to the gateway (4 keys)");
}

// 传输失败(OpenSession 失败):按键交还应用;下一次按键重新打开会话。
void scenarioTransport(Context &c) {
    c.gw->openSession.push(openDown(grpc::StatusCode::UNAVAILABLE));
    c.check(!press(c, "n"), "a key with no gateway connection goes to the application");
    c.check(callsOf(c, "OpenSession").size() == 1 && c.gw->count("PinyinKey") == 0, "no key is sent when the session cannot open");

    c.gw->openSession.push(openOk("s-2"));
    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_COMPOSING, "", "n", kN, 0, 1)));
    c.check(press(c, "n"), "the next key retries the session and is consumed");
    c.check(callsOf(c, "OpenSession").size() == 2, "the failed session is retried on the next key");
    c.check(callsOf(c, "PinyinKey").back().sessionId == "s-2", "the key uses the newly opened session (s-2)");
}

// 没有服务端(地址有效):插件照常加载,按键交还应用,不崩溃,每次按键都在有限时间内返回。
void scenarioNoServer(Context &c) {
    using clock = std::chrono::steady_clock;
    for (int i = 0; i < 2; ++i) {
        const auto start = clock::now();
        const bool filtered = press(c, "n");
        const auto elapsed = std::chrono::duration_cast<std::chrono::milliseconds>(clock::now() - start).count();
        c.check(!filtered, "key " + std::to_string(i + 1) + " with no server goes to the application");
        c.check(elapsed < 1500, "key " + std::to_string(i + 1) + " returns in bounded time (" + std::to_string(elapsed) + " ms)");
    }
    c.check(preedit(c).empty(), "no preedit is shown when the gateway is down");
    c.check(c.addonLoaded, "the plugin stays loaded while the gateway is down");
}

// 无效地址:插件拒绝加载,按键不由它处理。
void scenarioInvalidAddress(Context &c) {
    c.check(!c.addonLoaded, "the plugin is not loaded with an invalid address");
    c.check(!press(c, "n"), "with no plugin, the key goes to the application");
}

// Gateway 不在时间内回答:同步调用有截止时间,按键交还应用,主线程不会卡死。
void scenarioTimeout(Context &c) {
    c.gw->openSession.push(openOk("s-1"));
    Scripted<pb::PinyinKeyResponse> slow = keyOk(result(pb::PINYIN_OUTCOME_COMPOSING, "", "n", kN, 0, 1));
    slow.delay = std::chrono::milliseconds(2000);
    c.gw->pinyinKey.push(slow);
    const auto start = std::chrono::steady_clock::now();
    const bool filtered = press(c, "n");
    const auto elapsed = std::chrono::duration_cast<std::chrono::milliseconds>(std::chrono::steady_clock::now() - start).count();
    c.check(!filtered, "a key the gateway answers too late goes to the application");
    c.check(elapsed < 1500, "the key returns at its deadline, not when the gateway answers (" + std::to_string(elapsed) + " ms)");
    c.check(preedit(c).empty(), "no preedit is shown for a timed-out key");
}

// 组合在 Gateway 上丢失:UNHANDLED 结果带 composition_lost 时清空预编辑;之后用户能继续输入;
// PgDn(PinyinKey 0x22)得到业务错误 STALE_CANDIDATES 时清空组合并交还按键。
void scenarioLost(Context &c) {
    typeNi(c);
    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_UNHANDLED, "", "", {}, 0, 0, true)));
    c.check(!press(c, "7"), "the key that reports the lost composition goes to the application");
    c.check(preedit(c).empty() && candidates(c).empty(), "composition_lost clears the preedit and the candidates");

    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_COMPOSING, "", "i", {"一", "衣", "医"}, 0, 3)));
    c.check(press(c, "i"), "the user can continue typing after the loss");
    c.check(preedit(c) == "i" && candidates(c) == std::vector<std::string>({"一", "衣", "医"}), "the new composition is shown");

    c.gw->pinyinKey.push(keyError(pb::CLIENT_ERROR_CODE_STALE_CANDIDATES));
    c.check(!press(c, "Page_Down"), "a page key the gateway rejects goes to the application");
    c.check(preedit(c).empty() && candidates(c).empty(), "a refused page key clears the composition");
}

// 失焦:重置组合(PinyinReset)并关闭会话(CloseSession),先后顺序如此;再次输入时开新会话。
void scenarioFocusOut(Context &c) {
    typeNi(c);
    c.gw->pinyinReset.push(resetOk());
    c.gw->closeSession.push(closeOk());
    c.ic->focusOut();
    c.check(preedit(c).empty() && candidates(c).empty(), "focus out clears the preedit and the candidates");
    const auto resets = callsOf(c, "PinyinReset");
    const auto closes = callsOf(c, "CloseSession");
    c.check(resets.size() == 1 && resets[0].sessionId == "s-1", "focus out resets the composition in session s-1");
    c.check(closes.size() == 1 && closes[0].sessionId == "s-1", "focus out closes session s-1");
    const bool ordered = resets.size() == 1 && closes.size() == 1 && resets[0].seq < closes[0].seq;
    c.check(ordered, "focus out sends PinyinReset before CloseSession (by request sequence number)");
    if (!ordered) printRequests(c);

    c.ic->focusIn();
    c.gw->openSession.push(openOk("s-2"));
    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_COMPOSING, "", "n", kN, 0, 1)));
    c.check(press(c, "n"), "typing after focus returns works");
    c.check(callsOf(c, "OpenSession").size() == 2 && callsOf(c, "PinyinKey").back().sessionId == "s-2",
            "a new session is opened after focus returns");
}

// 应用重置输入框:组合清空(PinyinReset),会话保留(不 CloseSession)。
void scenarioAppReset(Context &c) {
    typeNi(c);
    c.gw->pinyinReset.push(resetOk());
    c.ic->reset();
    c.check(preedit(c).empty() && candidates(c).empty(), "an application reset clears the preedit and the candidates");
    c.check(callsOf(c, "PinyinReset").size() == 1 && callsOf(c, "CloseSession").empty(),
            "an application reset resets the composition and keeps the session");
    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_COMPOSING, "", "n", kN, 0, 1)));
    press(c, "n");
    c.check(callsOf(c, "OpenSession").size() == 1 && callsOf(c, "PinyinKey").back().sessionId == "s-1",
            "after the reset, typing uses the same session (s-1)");
}

// 输入上下文销毁:组合重置并关闭会话。
void scenarioDestroy(Context &c) {
    auto second = std::make_unique<FakeField>(c.instance->inputContextManager(), &c.rec);
    c.active = second.get();
    second->focusIn();
    c.gw->openSession.push(openOk("s-1"));
    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_COMPOSING, "", "n", kN, 0, 1)));
    press(c, "n");
    c.gw->pinyinReset.push(resetOk());
    c.gw->closeSession.push(closeOk());
    second.reset();
    c.active = c.ic.get();
    const auto resets = callsOf(c, "PinyinReset");
    const auto closes = callsOf(c, "CloseSession");
    c.check(resets.size() == 1 && resets[0].sessionId == "s-1", "destroying the input context resets its composition");
    c.check(closes.size() == 1 && closes[0].sessionId == "s-1", "destroying the input context closes its session");
    const bool ordered = resets.size() == 1 && closes.size() == 1 && resets[0].seq < closes[0].seq;
    c.check(ordered, "destroying the input context sends PinyinReset before CloseSession (by request sequence number)");
    if (!ordered) printRequests(c);
}

// 点击候选窗的一行:与按数字键相同,上屏该行。
void scenarioClick(Context &c) {
    typeNi(c);
    c.gw->pinyinSelect.push(selectOk(result(pb::PINYIN_OUTCOME_COMMITTED, "泥", "")));
    auto list = c.active->inputPanel().candidateList();
    c.check(list != nullptr && list->size() == 5, "the candidate window is shown before the click");
    if (list) list->candidate(1).select(c.active);
    c.check(c.rec.commits == std::vector<std::string>({"泥"}), "a click on row 2 commits 泥");
    const auto selects = callsOf(c, "PinyinSelect");
    c.check(selects.size() == 1 && selects[0].indexInPage == 1, "the click sends PinyinSelect with index 1");
}

// Enter:组合中发 PinyinKey(VK_RETURN 0x0D)。结果带上屏文字则上屏、组合清空;结果是未处理则交还应用、组合不变。
// 没有组合时 Enter 原样交还,不开会话、不发请求。
void scenarioEnter(Context &c) {
    c.check(!press(c, "Return"), "Return with no composition goes to the application");
    c.check(callsOf(c, "OpenSession").empty() && c.gw->count("PinyinKey") == 0,
            "Return with no composition opens no session and sends no request");

    c.gw->openSession.push(openOk("s-1"));
    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_COMPOSING, "", "n", kN, 0, 1)));
    press(c, "n");
    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_COMMITTED, "你", "")));
    c.check(press(c, "Return"), "Return during a composition is consumed");
    c.check(c.rec.commits == std::vector<std::string>({"你"}), "Return commits the text the gateway answers (你)");
    c.check(preedit(c).empty() && candidates(c).empty(), "the composition is empty after Return commits");
    c.check(keysSent(c) == std::vector<uint32_t>({0x4E, 0x0D}), "Return is sent to the gateway as virtual key 0x0D");
    c.check(callsOf(c, "PinyinKey").back().sessionId == "s-1", "Return uses the open session (s-1)");

    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_COMPOSING, "", "n", kN, 0, 2)));
    press(c, "n");
    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_UNHANDLED, "", "n", kN, 0, 2)));
    c.check(!press(c, "Return"), "a Return the gateway does not handle goes to the application");
    c.check(preedit(c) == "n" && candidates(c) == firstPage(kN), "an unhandled Return leaves the composition as it was");
    c.check(c.rec.commits.size() == 1, "an unhandled Return commits nothing");
    c.check(keysSent(c) == std::vector<uint32_t>({0x4E, 0x0D, 0x4E, 0x0D}), "the unhandled Return was also sent to the gateway (0x0D)");
}

// UNKNOWN_SESSION:Gateway 不再认得这个会话(例如它重启过)。按键交还应用,本地组合丢弃;
// 下一次按键重新 OpenSession,之后正常工作。
void scenarioUnknownSession(Context &c) {
    typeNi(c);
    c.gw->pinyinKey.push(keyError(pb::CLIENT_ERROR_CODE_UNKNOWN_SESSION));
    c.check(!press(c, "k"), "a key the gateway no longer knows the session for goes to the application");
    c.check(preedit(c).empty() && candidates(c).empty(), "the local composition is dropped");
    c.check(callsOf(c, "OpenSession").size() == 1, "the failing key does not reopen the session by itself");

    c.gw->openSession.push(openOk("s-2"));
    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_COMPOSING, "", "n", kN, 0, 3)));
    c.check(press(c, "n"), "the next key is consumed after the session is reopened");
    c.check(callsOf(c, "OpenSession").size() == 2, "the next key reopens the session (OpenSession count is 2)");
    c.check(callsOf(c, "PinyinKey").back().sessionId == "s-2", "the next key uses the new session (s-2)");
    c.check(preedit(c) == "n" && candidates(c) == firstPage(kN), "typing works again after the reopen");
}

// composition_lost 随 COMPOSING 结果一起到达:先清空旧预编辑和候选,再显示新结果的预编辑和候选。
// 最终状态必须等于新结果;如果清空放在应用新结果之后,预编辑会变成空的。
void scenarioLostComposing(Context &c) {
    typeNi(c);
    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_COMPOSING, "", "i", {"一", "衣", "医"}, 1, 3, true)));
    c.check(press(c, "i"), "a key that reports a lost composition with a new composing result is consumed");
    c.check(preedit(c) == "i", "the final preedit is the new result's preedit (i), not the old one (ni) and not empty");
    c.check(candidates(c) == std::vector<std::string>({"一", "衣", "医"}), "the final candidates are the new result's candidates");
    c.check(cursor(c) == 1, "the new result's highlight is applied (row 2)");
}

// 切换输入法:拼说失去输入焦点,组合重置并关闭会话(先 PinyinReset 后 CloseSession);切回拼说后开新会话。
// 第二个条目 pinshuo-alt(同一个插件,只在测试里登记)承担"另一个输入法"。
void scenarioSwitchIm(Context &c) {
    typeNi(c);
    c.gw->pinyinReset.push(resetOk());
    c.gw->closeSession.push(closeOk());
    c.instance->setCurrentInputMethod("pinshuo-alt");
    c.check(preedit(c).empty() && candidates(c).empty(), "switching the input method clears the preedit and the candidates");
    const auto resets = callsOf(c, "PinyinReset");
    const auto closes = callsOf(c, "CloseSession");
    const bool shaped = resets.size() == 1 && closes.size() == 1;
    c.check(shaped && resets[0].sessionId == "s-1" && closes[0].sessionId == "s-1", "switching away resets and closes session s-1");
    const bool ordered = shaped && resets[0].seq < closes[0].seq;
    c.check(ordered, "switching away sends PinyinReset before CloseSession (by request sequence number)");
    if (!ordered) printRequests(c);

    c.instance->setCurrentInputMethod("pinshuo");
    c.gw->openSession.push(openOk("s-2"));
    c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_COMPOSING, "", "n", kN, 0, 1)));
    c.check(press(c, "n"), "typing after switching back to pinshuo works");
    c.check(callsOf(c, "OpenSession").size() == 2 && callsOf(c, "PinyinKey").back().sessionId == "s-2",
            "switching back opens a new session (s-2)");
}

// 日志不得含拼音字母:用 zqxv 这个不像任何拼音、也不会出现在日志普通文字里的序列组合,预编辑显示它。
// main() 对所有场景显示过的每个预编辑(任意长度)做日志检查;这里确认探测序列真的显示过,检查不会空转。
void scenarioLog(Context &c) {
    c.gw->openSession.push(openOk("s-1"));
    std::string pinyin;
    for (const char *letter : {"z", "q", "x", "v"}) {
        pinyin += letter;
        c.gw->pinyinKey.push(keyOk(result(pb::PINYIN_OUTCOME_COMPOSING, "", pinyin, {"咋"}, 0, 1)));
        press(c, letter);
    }
    c.check(preedit(c) == "zqxv", "the probe sequence zqxv is shown as the preedit");
}

struct Scenario {
    const char *name;
    void (*run)(Context &);
    Mode mode;
};

const std::vector<Scenario> kScenarios = {
    {"composing", scenarioComposing, Mode::Fake},
    {"highlight", scenarioHighlight, Mode::Fake},
    {"paging", scenarioPaging, Mode::Fake},
    {"space", scenarioSpace, Mode::Fake},
    {"space-paged", scenarioSpacePaged, Mode::Fake},
    {"digit", scenarioDigit, Mode::Fake},
    {"partial", scenarioPartial, Mode::Fake},
    {"backspace", scenarioBackspace, Mode::Fake},
    {"escape", scenarioEscape, Mode::Fake},
    {"unhandled", scenarioUnhandled, Mode::Fake},
    {"keys", scenarioKeys, Mode::Fake},
    {"unavailable", scenarioUnavailable, Mode::Fake},
    {"transport", scenarioTransport, Mode::Fake},
    {"gateway-down", scenarioNoServer, Mode::NoServer},
    {"timeout", scenarioTimeout, Mode::Fake},
    {"lost", scenarioLost, Mode::Fake},
    {"focus-out", scenarioFocusOut, Mode::Fake},
    {"app-reset", scenarioAppReset, Mode::Fake},
    {"destroy", scenarioDestroy, Mode::Fake},
    {"click", scenarioClick, Mode::Fake},
    {"enter", scenarioEnter, Mode::Fake},
    {"unknown-session", scenarioUnknownSession, Mode::Fake},
    {"lost-composing", scenarioLostComposing, Mode::Fake},
    {"switch-im", scenarioSwitchIm, Mode::Fake},
    {"log", scenarioLog, Mode::Fake},
    {"invalid-address", scenarioInvalidAddress, Mode::InvalidAddr},
};

// ---------------------------------------------------------------------------
// 进程内运行
// ---------------------------------------------------------------------------

std::string readFile(const std::string &path) {
    std::ifstream in(path);
    std::stringstream text;
    text << in.rdbuf();
    return text.str();
}

bool contains(const std::string &text, const std::string &needle) { return text.find(needle) != std::string::npos; }

bool isAsciiLetter(char ch) { return (ch >= 'a' && ch <= 'z') || (ch >= 'A' && ch <= 'Z'); }

// word 是否作为一个完整的字母串出现在 text 里:前后都不是 ASCII 字母(或到了文本的头尾)。空串不算出现。
// 这样 fcitx5 自己的日志里偶然含有的 "ni"(如 "unicode")不算泄漏,而 "pinshuo: preedit ni" 里的 ni 算泄漏。
bool containsWord(const std::string &text, const std::string &word) {
    if (word.empty()) return false;
    for (size_t at = text.find(word); at != std::string::npos; at = text.find(word, at + 1)) {
        const bool startsWord = at == 0 || !isAsciiLetter(text[at - 1]);
        const size_t end = at + word.size();
        const bool endsWord = end >= text.size() || !isAsciiLetter(text[end]);
        if (startsWord && endsWord) return true;
    }
    return false;
}

// fcitx5 写日志到 stderr。运行期间把 fd 2 指向文件,之后由本进程读取检查。
class StderrCapture {
public:
    explicit StderrCapture(const std::string &path) {
        std::fflush(stderr);
        saved_ = dup(STDERR_FILENO);
        const int fd = open(path.c_str(), O_WRONLY | O_CREAT | O_TRUNC, 0600);
        if (fd >= 0) {
            dup2(fd, STDERR_FILENO);
            close(fd);
        }
    }
    ~StderrCapture() { restore(); }
    void restore() {
        if (saved_ < 0) return;
        std::fflush(stderr);
        dup2(saved_, STDERR_FILENO);
        close(saved_);
        saved_ = -1;
    }

private:
    int saved_ = -1;
};

void setInputMethodGroup(fcitx::Instance &instance) {
    // 组里只有拼说一个输入法(键盘布局是本机装不上的静态插件,与 taijie 的 harness 相同)。
    instance.inputMethodManager().reset([](fcitx::InputMethodManager &m) {
        fcitx::InputMethodGroup group("Default");
        group.inputMethodList().push_back(fcitx::InputMethodGroupItem("pinshuo"));
        // 测试专用的第二个条目(同一个插件,见 main() 里写的 pinshuo-alt.conf),只给切换输入法的场景当"另一个输入法"用。
        group.inputMethodList().push_back(fcitx::InputMethodGroupItem("pinshuo-alt"));
        group.setDefaultInputMethod("pinshuo");
        m.addEmptyGroup("Default");
        m.setGroup(group);
        m.setGroupOrder({"Default"});
    });
    instance.inputMethodManager().setCurrentGroup("Default");
}

} // namespace

int main(int argc, char **argv) {
    if (argc != 3) {
        std::cerr << "usage: pinyin-harness <scenario> <build-dir>\n";
        return 2;
    }
    const std::string name = argv[1];
    const std::string buildDir = argv[2];
    const Scenario *scenario = nullptr;
    for (const Scenario &s : kScenarios) {
        if (name == s.name) scenario = &s;
    }
    if (scenario == nullptr) {
        std::cerr << "unknown scenario: " << name << "\n";
        return 2;
    }

    char tmpl[] = "/tmp/pinshuo-pinyin.XXXXXX";
    if (mkdtemp(tmpl) == nullptr) {
        std::perror("mkdtemp");
        return 2;
    }
    const std::filesystem::path scratch = tmpl;
    const auto home = scratch / "home";
    const auto data = scratch / "data";
    const auto config = scratch / "config";
    const auto cache = scratch / "cache";
    const auto runtime = scratch / "run";
    for (const auto &dir : {home, data / "fcitx5" / "addon", data / "fcitx5" / "inputmethod", config, cache, runtime}) {
        std::filesystem::create_directories(dir);
    }
    std::filesystem::permissions(runtime, std::filesystem::perms::owner_all);
    // 只让 fcitx5 看到本次测试的插件和输入法条目,不读用户自己的 fcitx5 设置。
    std::filesystem::copy_file(std::filesystem::path(buildDir) / "pinshuo.conf", data / "fcitx5" / "addon" / "pinshuo.conf");
    std::filesystem::copy_file(std::filesystem::path(buildDir) / "inputmethod" / "pinshuo.conf", data / "fcitx5" / "inputmethod" / "pinshuo.conf");
    // 测试专用的第二个输入法条目:同一个插件(Addon=pinshuo),名字不同。只写进本次测试的临时目录,不进安装包。
    std::ofstream(data / "fcitx5" / "inputmethod" / "pinshuo-alt.conf")
        << "[InputMethod]\nName=PinshuoAlt\nLangCode=zh_CN\nAddon=pinshuo\nConfigurable=False\n";
    setenv("HOME", home.c_str(), 1);
    setenv("XDG_CONFIG_HOME", config.c_str(), 1);
    setenv("XDG_DATA_HOME", data.c_str(), 1);
    setenv("XDG_CACHE_HOME", cache.c_str(), 1);
    setenv("XDG_RUNTIME_DIR", runtime.c_str(), 1);

    std::unique_ptr<FakeGateway> gateway;
    if (scenario->mode == Mode::Fake) {
        gateway = FakeGateway::StartUnix((scratch / "gateway.sock").string());
        if (!gateway) {
            std::cout << "FAIL fake Gateway did not start\n";
            return 1;
        }
        setenv(pinshuo::kGatewayAddrEnv, gateway->target().c_str(), 1);
    } else if (scenario->mode == Mode::NoServer) {
        setenv(pinshuo::kGatewayAddrEnv, ("unix:" + (scratch / "nobody-listens.sock").string()).c_str(), 1);
    } else {
        setenv(pinshuo::kGatewayAddrEnv, "localhost:50051", 1);
    }

    const std::string logPath = (scratch / "fcitx.log").string();
    Context ctx;
    ctx.gw = gateway.get();
    bool ranScenario = false;
    {
        StderrCapture capture(logPath);
        char program[] = "pinyin-harness";
        char daemon[] = "-D";
        char *args[] = {program, daemon, nullptr};
        fcitx::Instance instance(2, args);
        ctx.instance = &instance;
        // 宿主必须先注册默认加载器,插件才会被加载(与 taijie-ime 的 harness 相同)。
        instance.addonManager().registerDefaultLoader(nullptr);
        instance.eventDispatcher().schedule([&]() {
            setInputMethodGroup(instance);
            ctx.addonLoaded = instance.addonManager().addon("pinshuo", false) != nullptr;
            ctx.ic = std::make_unique<FakeField>(instance.inputContextManager(), &ctx.rec);
            ctx.active = ctx.ic.get();
            ctx.active->focusIn();
            scenario->run(ctx);
            ranScenario = true;
            ctx.active = nullptr;
            ctx.ic.reset(); // 销毁输入框:会话在这里关闭(若还开着)
            instance.exit();
        });
        pinshuo::test::armWatchdog(kScenarioSeconds); // 事件循环有上限,卡住时报 FAIL 并退出
        instance.exec();
        pinshuo::test::disarmWatchdog();
    }
    if (!ranScenario) {
        std::cout << "FAIL the scenario did not run\n";
        return 1;
    }

    const std::string log = readFile(logPath);
    // 日志检查:插件加载状态和地址错误;无论什么场景,日志里都不得有识别文字(候选文字)。
    if (scenario->mode == Mode::InvalidAddr) {
        ctx.check(contains(log, "pinshuo: not loaded:") && contains(log, pinshuo::kGatewayAddrEnv),
                  "the load error names PINSHUO_GATEWAY_ADDR");
    } else {
        ctx.check(ctx.addonLoaded, "fcitx5 loaded the pinshuo addon");
        ctx.check(contains(log, "pinshuo: loaded"), "the addon's initialisation ran (log line)");
    }
    // 日志检查没有长度门槛:场景中输入框显示过的每个候选文字和每个预编辑(任意长度)都不得作为完整字母串出现在日志里。
    // 匹配按词边界(containsWord),所以 fcitx5 固定文字里偶然的子串(如 "unicode" 里的 ni)不会误报。
    bool leakedCandidate = false;
    for (const std::string &text : ctx.shownCandidates) leakedCandidate = leakedCandidate || containsWord(log, text);
    ctx.check(!leakedCandidate, "the log holds no candidate text (every candidate shown, any length)");
    bool leakedPinyin = false;
    for (const std::string &shown : ctx.shownPreedits) leakedPinyin = leakedPinyin || containsWord(log, shown);
    ctx.check(!leakedPinyin, "the log holds no pinyin letters of the preedit (every preedit shown, any length)");
    // 自检:词边界匹配找得到完整的词,忽略藏在别的词里的子串。否则上面两条要么空转,要么误报。
    ctx.check(containsWord("pinshuo: preedit ni", "ni") && containsWord("x:n", "n") && !containsWord("Loaded addon unicode", "ni") &&
                  !containsWord("ning", "n"),
              "the log word matcher finds a whole word and ignores it inside another word");

    if (ctx.failures > 0) {
        std::cout << "--- fcitx5 log ---\n" << log << "--- end of log ---\n";
    }
    gateway.reset(); // 关闭假服务端:有截止时间,不会挂死
    std::error_code ignored;
    std::filesystem::remove_all(scratch, ignored);
    std::cout << (ctx.failures == 0 ? "scenario " + name + ": passed" : "scenario " + name + ": " + std::to_string(ctx.failures) + " failure(s)") << "\n";
    return ctx.failures == 0 ? 0 : 1;
}
