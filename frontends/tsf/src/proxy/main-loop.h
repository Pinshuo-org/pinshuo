// 代理进程的主循环。输入法核心(PinyinController 等)要求"全部在主线程上调用"(见 pinyin-controller.h),
// 代理里有管道读线程、gRPC 的事件流线程,它们都把工作投递到这里,由一个线程顺序执行。
#pragma once

#include <atomic>
#include <chrono>
#include <condition_variable>
#include <deque>
#include <functional>
#include <map>
#include <memory>
#include <mutex>

namespace pinshuo::tsf {

class MainLoop {
public:
    struct Timer {
        std::atomic<bool> cancelled{false};
    };

    void post(std::function<void()> fn) {
        {
            std::lock_guard<std::mutex> lock(mu_);
            queue_.push_back(std::move(fn));
        }
        cv_.notify_one();
    }

    std::shared_ptr<Timer> postAfter(std::chrono::milliseconds delay, std::function<void()> fn) {
        auto timer = std::make_shared<Timer>();
        {
            std::lock_guard<std::mutex> lock(mu_);
            timers_.emplace(std::chrono::steady_clock::now() + delay, Entry{timer, std::move(fn)});
        }
        cv_.notify_one();
        return timer;
    }

    // 在调用线程上运行,直到 quit()。
    void run() {
        std::unique_lock<std::mutex> lock(mu_);
        while (!quit_) {
            const auto now = std::chrono::steady_clock::now();
            if (!timers_.empty() && timers_.begin()->first <= now) {
                Entry e = std::move(timers_.begin()->second);
                timers_.erase(timers_.begin());
                if (!e.timer->cancelled) {
                    lock.unlock();
                    e.fn();
                    lock.lock();
                }
                continue;
            }
            if (!queue_.empty()) {
                auto fn = std::move(queue_.front());
                queue_.pop_front();
                lock.unlock();
                fn();
                lock.lock();
                continue;
            }
            if (timers_.empty()) {
                cv_.wait(lock);
            } else {
                cv_.wait_until(lock, timers_.begin()->first);
            }
        }
    }

    void quit() {
        {
            std::lock_guard<std::mutex> lock(mu_);
            quit_ = true;
        }
        cv_.notify_all();
    }

private:
    struct Entry {
        std::shared_ptr<Timer> timer;
        std::function<void()> fn;
    };
    std::mutex mu_;
    std::condition_variable cv_;
    std::deque<std::function<void()>> queue_;
    std::multimap<std::chrono::steady_clock::time_point, Entry> timers_;
    bool quit_ = false;
};

} // namespace pinshuo::tsf
