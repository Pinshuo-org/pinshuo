// 拼音输入的状态机,不依赖任何输入法框架(决策 0004)。
//
// 它管:按键怎么分流(字母开始组合、空格、数字 1 到 5 选词、其余有虚拟键的键交给 Gateway)、组合状态(预编辑、光标、候选页)、
// 调用失败时丢弃组合、组合在 Gateway 上丢失、会话的使用权。
// 它不管:修饰键和抬起事件(适配层先过滤)、预编辑和候选窗怎么画、文字怎么上屏。这些经 PinyinHost 交给适配层:
//   fcitx5 的适配在 pinyin-engine.cpp,IBus 的在 frontends/ibus/src/engine.cpp。
//
// 线程:全部在框架的主线程上调用。
#pragma once

#include <cstdint>
#include <memory>
#include <string>

#include "gateway-session.h"
#include "pinyin-client.h"

namespace pinshuo {

// 键符号(X11 keysym,fcitx5 和 IBus 用同一套数值)→ Windows 虚拟键码(client.proto 的 KeyEvent.virtual_key 约定)。
// 返回 0 表示没有对应的虚拟键:该键不发给 Gateway,交还应用。映射表与 Gateway 键路径对齐,见 README 的按键表。
uint32_t mapKeySym(uint32_t keysym);

// 画给用户看的拼音状态。composing 为假时,适配层清空预编辑和候选窗。
struct PinyinView {
    bool composing = false;
    std::string preedit;
    uint32_t cursor = 0; // 字节偏移,在 preedit 范围内
    CandidatePageView page; // 当前页,由 Gateway 给出;翻页和高亮都由 Gateway 决定
};

class PinyinHost {
public:
    virtual ~PinyinHost() = default;
    // 状态变了,重画。
    virtual void render(const PinyinView &view) = 0;
    virtual void commit(const std::string &text) = 0;
    virtual void logInfo(const std::string &message) = 0;
    virtual void logWarn(const std::string &message) = 0;
};

class PinyinController {
public:
    PinyinController(GatewaySession &session, PinyinHost &host);
    ~PinyinController(); // 放手会话(组合还在先 PinyinReset)

    PinyinController(const PinyinController &) = delete;
    PinyinController &operator=(const PinyinController &) = delete;

    // 一个按下的键(适配层已排除抬起和带 Shift/Ctrl/Alt/Super 的键)。返回是否消费;为假时键交还应用。
    bool key(uint32_t keysym);
    // 鼠标点中候选窗的第 row 行(页内下标),与按数字键相同。
    void pickRow(int row);
    // 应用重置了输入框:组合中就 PinyinReset 并清空;会话保留。
    void resetByApplication();
    // 失焦、切换输入法:PinyinReset(若在组合中)并放手会话,清空组合。下一次输入时重新打开。
    void release();
    // 只清本地组合并重画,不发请求。
    void dropComposition();

    const PinyinView &view() const { return view_; }
    bool composing() const { return view_.composing; }

private:
    bool sendKey(uint32_t virtualKey);
    bool selectRow(uint32_t row);
    bool apply(const PinyinReply &reply);
    void failed(const CallResult &result);
    void setComposing(bool value);
    void render();
    void releaseSession();

    GatewaySession &session_;
    PinyinHost &host_;
    SessionLease lease_;
    PinyinView view_;
};

} // namespace pinshuo
