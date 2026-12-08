// 命名管道的重叠 I/O 封装,DLL 和代理共用(仅 Windows)。
//
// 为什么重叠:同步句柄上的 ReadFile 会挡住同一句柄上的 WriteFile(I/O 管理器串行化),
// 读线程阻塞时写就发不出去。重叠句柄上读和写各用自己的事件,互不影响。
#pragma once

#ifndef _WIN32
#error "pipe-io.h is Windows-only"
#endif

#include <windows.h>

#include <sddl.h>

#include <string>

#include "ipc.h"

namespace pinshuo::tsf {

// 当前用户的 SID 字符串(取不到时是 "unknown")。
inline std::wstring currentUserSid() {
    std::wstring sid = L"unknown";
    HANDLE token = nullptr;
    if (OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &token)) {
        DWORD size = 0;
        GetTokenInformation(token, TokenUser, nullptr, 0, &size);
        std::string buf(size, '\0');
        if (size && GetTokenInformation(token, TokenUser, buf.data(), size, &size)) {
            LPWSTR text = nullptr;
            if (ConvertSidToStringSidW(reinterpret_cast<TOKEN_USER *>(buf.data())->User.Sid, &text)) {
                sid = text;
                LocalFree(text);
            }
        }
        CloseHandle(token);
    }
    return sid;
}

// 当前用户的管道名:\\.\pipe\pinshuo-tsf-<用户 SID>。每个用户一个代理。
// 环境变量 PINSHUO_TSF_PIPE 非空时用它(管道级测试用:一个测试一个管道名,不碰真正的代理)。
inline std::wstring pipeNameForCurrentUser() {
    wchar_t buf[256];
    const DWORD n = GetEnvironmentVariableW(L"PINSHUO_TSF_PIPE", buf, 256);
    if (n > 0 && n < 256) return std::wstring(buf, n);
    return L"\\\\.\\pipe\\pinshuo-tsf-" + currentUserSid();
}

enum class IoStatus { Ok, Timeout, Closed };

class PipeIo {
public:
    explicit PipeIo(HANDLE handle) : h_(handle) {
        readEvent_ = CreateEventW(nullptr, TRUE, FALSE, nullptr);
        writeEvent_ = CreateEventW(nullptr, TRUE, FALSE, nullptr);
    }
    ~PipeIo() {
        if (h_ != INVALID_HANDLE_VALUE) CloseHandle(h_);
        if (readEvent_) CloseHandle(readEvent_);
        if (writeEvent_) CloseHandle(writeEvent_);
    }
    PipeIo(const PipeIo &) = delete;
    PipeIo &operator=(const PipeIo &) = delete;

    // 唤醒并让阻塞中的读返回 Closed(另一线程调用)。
    void shutdown() {
        closing_ = true;
        if (h_ != INVALID_HANDLE_VALUE) CancelIoEx(h_, nullptr);
    }

    // 整帧写出(帧已带长度前缀)。写线程要自己串行(同一时刻一个写者)。
    bool write(const std::string &frame, DWORD timeoutMs = 2000) {
        size_t sent = 0;
        while (sent < frame.size()) {
            OVERLAPPED ov{};
            ov.hEvent = writeEvent_;
            ResetEvent(writeEvent_);
            DWORD n = 0;
            if (!WriteFile(h_, frame.data() + sent, static_cast<DWORD>(frame.size() - sent), &n, &ov)) {
                if (GetLastError() != ERROR_IO_PENDING) return false;
                if (WaitForSingleObject(writeEvent_, timeoutMs) != WAIT_OBJECT_0) {
                    CancelIoEx(h_, &ov);
                    GetOverlappedResult(h_, &ov, &n, TRUE);
                    return false;
                }
                if (!GetOverlappedResult(h_, &ov, &n, FALSE)) return false;
            }
            sent += n;
        }
        return true;
    }

    // 读一帧的载荷。timeoutMs 为 INFINITE 时一直等。Timeout 时连接仍可用(但可能读到一半,所以超时后要关连接)。
    IoStatus readFrame(std::string *payload, DWORD timeoutMs) {
        char header[4];
        IoStatus st = readExact(header, 4, timeoutMs);
        if (st != IoStatus::Ok) return st;
        uint32_t len = 0;
        for (int i = 0; i < 4; ++i) len |= static_cast<uint32_t>(static_cast<uint8_t>(header[i])) << (8 * i);
        if (len == 0 || len > kMaxFramePayload) return IoStatus::Closed; // 协议错误按断开处理
        payload->assign(len, '\0');
        return readExact(payload->data(), len, timeoutMs);
    }

    HANDLE handle() const { return h_; }

private:
    IoStatus readExact(char *dst, size_t count, DWORD timeoutMs) {
        size_t got = 0;
        while (got < count) {
            if (closing_) return IoStatus::Closed;
            OVERLAPPED ov{};
            ov.hEvent = readEvent_;
            ResetEvent(readEvent_);
            DWORD n = 0;
            if (!ReadFile(h_, dst + got, static_cast<DWORD>(count - got), &n, &ov)) {
                if (GetLastError() != ERROR_IO_PENDING) return IoStatus::Closed;
                if (WaitForSingleObject(readEvent_, timeoutMs) != WAIT_OBJECT_0) {
                    CancelIoEx(h_, &ov);
                    GetOverlappedResult(h_, &ov, &n, TRUE);
                    return closing_ ? IoStatus::Closed : IoStatus::Timeout;
                }
                if (!GetOverlappedResult(h_, &ov, &n, FALSE)) return IoStatus::Closed;
            }
            if (n == 0) return IoStatus::Closed;
            got += n;
        }
        return IoStatus::Ok;
    }

    HANDLE h_;
    HANDLE readEvent_ = nullptr;
    HANDLE writeEvent_ = nullptr;
    volatile bool closing_ = false;
};

// 客户端:连接当前用户的代理管道。失败返回 nullptr(GetLastError 保留原因)。
inline PipeIo *connectToProxy(DWORD waitMs) {
    const std::wstring name = pipeNameForCurrentUser();
    if (!WaitNamedPipeW(name.c_str(), waitMs) && GetLastError() == ERROR_FILE_NOT_FOUND) return nullptr;
    HANDLE h = CreateFileW(name.c_str(), GENERIC_READ | GENERIC_WRITE, 0, nullptr, OPEN_EXISTING, FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION, nullptr);
    if (h == INVALID_HANDLE_VALUE) return nullptr;
    DWORD mode = PIPE_READMODE_BYTE;
    SetNamedPipeHandleState(h, &mode, nullptr, nullptr);
    return new PipeIo(h);
}

} // namespace pinshuo::tsf
