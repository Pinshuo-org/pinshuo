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

#include <optional>

#include "gateway-session.h"
#include "pinyin-client.h"
#include "pinyin-view.h"
#include "ui-host.h"

namespace pinshuo {

// 键符号(X11 keysym,fcitx5 和 IBus 用同一套数值)→ Windows 虚拟键码(client.proto 的 KeyEvent.virtual_key 约定)。
// 返回 0 表示没有对应的虚拟键:该键不发给 Gateway,交还应用。映射表与 Gateway 键路径对齐,见 README 的按键表。
uint32_t mapKeySym(uint32_t keysym);

class CardView;
class UiClient;

// 框架适配层。定时器、回到主线程和日志来自 UiHost,与语音的适配层共用。
class PinyinHost : public UiHost {
public:
    // 状态变了,重画。composing 为假时,适配层清空预编辑和候选窗;systemUi 为假时,composing 为真也不画
    // (界面辅助进程的候选卡片在画,见 card-view.h)。
    virtual void render(const PinyinView &view) = 0;
    virtual void commit(const std::string &text) = 0;
    // 光标矩形,全局逻辑像素;框架没给或不可信时返回空。是不是全局坐标由 CardView 按平台判断,适配层原样给。
    virtual std::optional<CaretRect> caretRect() const { return std::nullopt; }
};

class PinyinController {
public:
    // ui 不为空时,候选卡片在条件满足时画在界面辅助进程里(CardView);其余情况画在系统自带的预编辑和候选窗里,与 ui 为空一样。
    PinyinController(GatewaySession &session, PinyinHost &host, UiClient *ui = nullptr);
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
    // 拼说成为/不再是当前输入法:悬浮工具栏随之显示或收起(没有界面辅助进程时什么也不做)。
    void setEngineActive(bool active);
    // 输入法状态区的"设置…":请求界面辅助进程打开设置面板。
    void openSettings(const std::string &page = std::string());
    // 框架报告光标动了(适配层调用)。组合中且卡片在显示时,把新位置交给辅助进程。
    void caretMoved();

    const PinyinView &view() const { return view_; }
    bool composing() const { return view_.composing; }

private:
    bool sendKey(uint32_t virtualKey);
    bool selectRow(uint32_t row);
    bool apply(const PinyinReply &reply);
    // 拼音事件流(PinyinEvents,与语音的 SessionEvents 分开):会话打开后开一条,同一会话只开一次;
    // 事件在后台线程到达,经主线程投递后在 handlePinyinEvent 里处理。
    void ensureEvents();
    void closeEvents();
    void handlePinyinEvent(const std::string &sessionId, const client::v1::PinyinEvent &event);
    void failed(const CallResult &result);
    void setComposing(bool value);
    // committed:这次结果上屏的文字(没有就空),交给候选卡片接到累计行。
    void render(const std::string &committed = std::string());
    // 只按当前状态重画系统界面(辅助进程的显示状态变了)。
    void redraw();
    void releaseSession();

    GatewaySession &session_;
    PinyinHost &host_;
    SessionLease lease_;
    PinyinView view_;
    std::unique_ptr<CardView> card_; // ui 为空时没有
    std::unique_ptr<PinyinEventStream> events_;
    std::string eventsSession_;                       // events_ 订阅的会话;换了会话就重开
    uint64_t lastEventSeq_ = 0;                       // 已处理的最大事件序号,防止重复或乱序
    std::shared_ptr<bool> alive_ = std::make_shared<bool>(true); // 投递到主线程的回调据此判断控制器是否还在
};

} // namespace pinshuo
