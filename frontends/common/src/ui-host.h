// 适配层里与"画在哪里"无关、但界面视图都要用的四样东西:定时器、回到主线程、日志。
// 语音(VoiceHost)和拼音(PinyinHost)的适配层都建立在它上面,所以语音视图和候选卡片视图共用同一套。框架无关。
#pragma once

#include <chrono>
#include <functional>
#include <memory>
#include <string>

namespace pinshuo {

// 定时器句柄:销毁即取消。
class UiTimer {
public:
    virtual ~UiTimer() = default;
};

class UiHost {
public:
    virtual ~UiHost() = default;

    // 一次性定时器:delay 之后在主线程上调用 fn。返回的句柄销毁时取消。
    virtual std::unique_ptr<UiTimer> startTimer(std::chrono::milliseconds delay, std::function<void()> fn) = 0;
    // 返回一个"把 fn 交到主线程执行"的函数。本方法在主线程上调用;返回的函数可从任意线程调用(事件流的后台线程用它),
    // 输入上下文已经销毁时可以丢弃 fn。框架里只能在主线程上取的东西(例如 fcitx5 的 InputContext 弱引用)在这里取。
    virtual std::function<void(std::function<void()>)> mainThreadPoster() = 0;
    // 日志:只含方法名、状态码、错误码,不含输入内容(识别文字、拼音、候选)。
    virtual void logInfo(const std::string &message) = 0;
    virtual void logWarn(const std::string &message) = 0;
};

} // namespace pinshuo
