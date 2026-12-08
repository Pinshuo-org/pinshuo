// 管道级测试:真的 ProxyServer(含 PinyinController、GatewaySession)+ 真的 DLL 一侧客户端 ProxyClient + 假 Gateway(真 gRPC,脚本应答)。
// 不需要注册 TSF,也不需要桌面:它验证 DLL 与代理之间的协议、代理里的按键分流、效果的顺序、断线清理。
// 真正进应用的部分(组合、上屏、候选窗)由 scripts 里的桌面测试验证,见 README。
//
// 用法:pipe-harness.exe(全部场景,有一个失败就返回 1)。
#include <windows.h>

#include <chrono>
#include <functional>
#include <iostream>
#include <memory>
#include <string>
#include <thread>
#include <vector>

#include "fake-gateway.h"
#include "gateway-connection.h"
#include "pinyin-client.h"
#include "proxy-server.h"
#include "proxy-client.h"

namespace {

namespace pb = pinshuo::client::v1;
using pinshuo::test::FakeGateway;
using pinshuo::test::Scripted;
using namespace pinshuo::tsf;

int failures = 0;

void check(bool ok, const char *what) {
    std::cout << (ok ? "PASS " : "FAIL ") << what << std::endl;
    if (!ok) ++failures;
}

void pushOpenSession(FakeGateway &gw, const std::string &id) {
    Scripted<pb::OpenSessionResponse> item;
    item.response.mutable_result()->set_session_id(id);
    item.response.mutable_result()->set_protocol_version(1);
    gw.openSession.push(std::move(item));
}
void pushCloseSession(FakeGateway &gw) {
    Scripted<pb::CloseSessionResponse> item;
    item.response.mutable_result();
    gw.closeSession.push(std::move(item));
}
void pushResetOk(FakeGateway &gw) {
    Scripted<pb::PinyinResetResponse> item;
    item.response.mutable_result();
    gw.pinyinReset.push(std::move(item));
}
void pushComposing(FakeGateway &gw, const std::string &preedit, const std::vector<std::string> &texts) {
    Scripted<pb::PinyinKeyResponse> item;
    auto *res = item.response.mutable_result();
    res->set_code(pb::PINYIN_OUTCOME_COMPOSING);
    res->set_preedit(preedit);
    res->set_cursor(static_cast<uint32_t>(preedit.size()));
    auto *page = res->mutable_page();
    page->set_snapshot(1);
    page->set_page_index(0);
    page->set_page_count(1);
    page->set_page_size(5);
    page->set_total(static_cast<uint32_t>(texts.size()));
    for (const auto &t : texts) page->add_texts(t);
    gw.pinyinKey.push(std::move(item));
}
void pushSelectCommitted(FakeGateway &gw, const std::string &text) {
    Scripted<pb::PinyinSelectResponse> item;
    auto *res = item.response.mutable_result();
    res->set_code(pb::PINYIN_OUTCOME_COMMITTED);
    res->set_commit_text(text);
    gw.pinyinSelect.push(std::move(item));
}

constexpr uint32_t kKeyN = 'n';
constexpr uint32_t kKey2 = '2';
constexpr uint32_t kKeySpace = ' ';

// 一个测试环境:假 Gateway、主循环线程、代理服务端。每个场景自己一份,管道名唯一。
struct Env {
    std::unique_ptr<FakeGateway> gw = FakeGateway::StartLoopback();
    MainLoop loop;
    std::thread loopThread;
    std::unique_ptr<ProxyServer> server;
    std::wstring pipe;

    Env() {
        pipe = L"\\\\.\\pipe\\pinshuo-tsf-test-" + std::to_wstring(GetCurrentProcessId()) + L"-" + std::to_wstring(GetTickCount64());
        SetEnvironmentVariableW(L"PINSHUO_TSF_PIPE", pipe.c_str());
        pinshuo::GatewayAddress address;
        address.target = gw->target();
        auto client = std::make_shared<pinshuo::PinyinClient>(pinshuo::GatewayConnection(address), std::chrono::milliseconds(700),
                                                              std::chrono::milliseconds(1500));
        server = std::make_unique<ProxyServer>(loop, client, pipe);
        std::string error;
        if (!server->start(&error)) std::cerr << "server start failed: " << error << std::endl;
        loopThread = std::thread([this] { loop.run(); });
    }
    ~Env() {
        server->stop();
        loop.quit();
        loopThread.join();
    }
};

bool waitFor(const std::function<bool()> &pred, int ms = 3000) {
    const auto until = std::chrono::steady_clock::now() + std::chrono::milliseconds(ms);
    while (std::chrono::steady_clock::now() < until) {
        if (pred()) return true;
        Sleep(10);
    }
    return pred();
}

const Effect *findRender(const Reply &r) {
    const Effect *last = nullptr;
    for (const Effect &e : r.effects)
        if (e.isRender) last = &e;
    return last;
}
std::vector<std::string> commits(const Reply &r) {
    std::vector<std::string> out;
    for (const Effect &e : r.effects)
        if (!e.isRender) out.push_back(e.commit);
    return out;
}

// 字母开始组合,数字选词上屏。
void compose(Env &env) {
    pushOpenSession(*env.gw, "tsf-py");
    pushComposing(*env.gw, "n", {"那", "哪", "呢", "拿", "内"});
    pushSelectCommitted(*env.gw, "哪");
    pushCloseSession(*env.gw);
    ProxyClient dll;
    Reply r;

    check(dll.key(kKeyN, 0, false, true, &r) && r.eaten, "probe: letter n would be eaten");
    check(env.gw->count("OpenSession") == 0 && env.gw->count("PinyinKey") == 0, "a probe sends nothing to the Gateway");

    check(dll.key(kKeyN, 0, false, false, &r) && r.eaten, "letter n starts a composition and is eaten");
    const Effect *render = findRender(r);
    check(render && render->render.composing && render->render.preedit == "n", "the preedit shows n");
    check(render && render->render.candidates == std::vector<std::string>({"那", "哪", "呢", "拿", "内"}), "the candidates are the Gateway's page");
    check(env.gw->count("OpenSession") == 1 && env.gw->count("PinyinKey") == 1, "one session opened, one PinyinKey sent");

    check(dll.key(kKey2, 0, false, true, &r) && r.eaten, "probe: digit 2 is eaten while composing");
    check(dll.key(kKey2, 0, false, false, &r) && r.eaten, "digit 2 selects the second candidate");
    check(commits(r) == std::vector<std::string>{"哪"}, "the selected candidate is committed");
    render = findRender(r);
    check(render && !render->render.composing, "the composition is cleared");
    check(env.gw->count("PinyinSelect") == 1, "PinyinSelect is called once");

    check(dll.key(kKeySpace, 0, false, true, &r) && !r.eaten, "probe: with no composition, space goes to the application");
    check(dll.key(kKey2, 0, false, false, &r) && !r.eaten, "with no composition, a digit goes to the application");
}

// 带 Ctrl、Alt、Shift、Super 的键和抬起事件交还应用,不发请求。
void modifiersAndRelease(Env &env) {
    ProxyClient dll;
    Reply r;
    check(dll.key(kKeyN, kModCtrl, false, false, &r) && !r.eaten, "Ctrl+n goes to the application");
    check(dll.key(kKeyN, kModAlt, false, false, &r) && !r.eaten, "Alt+n goes to the application");
    check(dll.key(kKeyN, kModShift, false, false, &r) && !r.eaten, "Shift+n goes to the application");
    check(dll.key(kKeyN, kModSuper, false, true, &r) && !r.eaten, "probe: Super+n goes to the application");
    check(dll.key(kKeyN, 0, true, false, &r) && !r.eaten, "a key release is not eaten");
    check(env.gw->count("OpenSession") == 0 && env.gw->count("PinyinKey") == 0, "none of them reaches the Gateway");
}

// 失焦:组合先 PinyinReset,再 CloseSession(按到达先后)。
void focusOut(Env &env) {
    pushOpenSession(*env.gw, "tsf-focus");
    pushComposing(*env.gw, "n", {"那"});
    pushResetOk(*env.gw);
    pushCloseSession(*env.gw);
    ProxyClient dll;
    Reply r;
    check(dll.key(kKeyN, 0, false, false, &r) && r.eaten, "a composition is open");
    check(dll.focus(false, &r), "focus out is acknowledged");
    uint64_t resetSeq = 0, closeSeq = 0;
    for (const auto &c : env.gw->calls()) {
        if (c.method == "PinyinReset") resetSeq = c.seq;
        if (c.method == "CloseSession") closeSeq = c.seq;
    }
    check(resetSeq != 0 && closeSeq != 0 && resetSeq < closeSeq, "PinyinReset comes before CloseSession");
}

// 鼠标点候选:与按数字键相同。
void pickRow(Env &env) {
    pushOpenSession(*env.gw, "tsf-pick");
    pushComposing(*env.gw, "n", {"那", "哪", "呢"});
    pushSelectCommitted(*env.gw, "呢");
    pushCloseSession(*env.gw);
    ProxyClient dll;
    Reply r;
    check(dll.key(kKeyN, 0, false, false, &r) && r.eaten, "a composition is open");
    check(dll.pickRow(2, &r), "PickRow is answered");
    check(commits(r) == std::vector<std::string>{"呢"}, "the clicked candidate is committed");
    auto calls = env.gw->calls();
    uint32_t index = 99;
    for (const auto &c : calls)
        if (c.method == "PinyinSelect") index = c.indexInPage;
    check(index == 2, "the in-page index reaches the Gateway");
}

// DLL 一侧突然断开(应用崩溃):代理替它清理,组合先 PinyinReset 再 CloseSession。
void disconnectCleansUp(Env &env) {
    pushOpenSession(*env.gw, "tsf-drop");
    pushComposing(*env.gw, "n", {"那"});
    pushResetOk(*env.gw);
    pushCloseSession(*env.gw);
    {
        ProxyClient dll;
        Reply r;
        check(dll.key(kKeyN, 0, false, false, &r) && r.eaten, "a composition is open");
        // 不发 Bye:析构只是丢掉连接。ProxyClient 的析构不关,这里直接丢。
    }
    check(waitFor([&] { return env.gw->count("CloseSession") == 1; }), "the proxy closes the session after the connection drops");
    check(env.gw->count("PinyinReset") == 1, "the open composition is reset first");
}

// 两条连接各有各的会话,互不干扰。
void twoConnections(Env &env) {
    pushOpenSession(*env.gw, "tsf-a");
    pushOpenSession(*env.gw, "tsf-b");
    pushComposing(*env.gw, "a", {"啊"});
    pushComposing(*env.gw, "b", {"不"});
    ProxyClient a, b;
    Reply ra, rb;
    check(a.key('a', 0, false, false, &ra) && ra.eaten, "connection A composes");
    check(b.key('b', 0, false, false, &rb) && rb.eaten, "connection B composes");
    const Effect *x = findRender(ra);
    const Effect *y = findRender(rb);
    check(x && y && x->render.preedit == "a" && y->render.preedit == "b", "each connection gets its own preedit");
    check(env.gw->count("OpenSession") == 2, "two sessions are opened");
}

// Gateway 不认识这个调用(队列空):键交还应用,代理不崩,下一次照常。
void gatewayFailure(Env &env) {
    pushOpenSession(*env.gw, "tsf-fail");
    ProxyClient dll;
    Reply r;
    check(dll.key(kKeyN, 0, false, false, &r) && !r.eaten, "a failed Gateway call hands the key back");
    check(dll.key(kKeySpace, 0, false, true, &r), "the proxy still answers afterwards");
}

struct Scenario {
    const char *name;
    void (*run)(Env &);
};

} // namespace

int main(int argc, char **argv) {
    const Scenario scenarios[] = {{"compose", compose},
                                  {"modifiers-and-release", modifiersAndRelease},
                                  {"focus-out", focusOut},
                                  {"pick-row", pickRow},
                                  {"disconnect-cleans-up", disconnectCleansUp},
                                  {"two-connections", twoConnections},
                                  {"gateway-failure", gatewayFailure}};
    const std::string only = argc > 1 ? argv[1] : "";
    for (const Scenario &s : scenarios) {
        if (!only.empty() && only != s.name) continue;
        std::cout << "== " << s.name << std::endl;
        Env env;
        if (!env.gw) {
            std::cout << "FAIL fake gateway did not start" << std::endl;
            ++failures;
            continue;
        }
        s.run(env);
    }
    std::cout << (failures == 0 ? "ALL PASS" : "FAILURES: " + std::to_string(failures)) << std::endl;
    return failures == 0 ? 0 : 1;
}
