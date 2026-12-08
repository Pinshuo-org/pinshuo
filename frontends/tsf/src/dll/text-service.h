// 拼说的 TSF 文本服务(TIP)。一个实例对应宿主应用里的一个线程管理器(ITfThreadMgr),在应用的 UI 线程上被调用。
//
// 它不含输入逻辑:按键翻成 X11 keysym 交给代理进程(proxy-client),代理里的 PinyinController 决定吃不吃、预编辑和候选是什么;
// 这里只负责把结果画进应用:组合(预编辑)、上屏、候选窗。
#pragma once

#include <msctf.h>
#include <windows.h>
#include <wrl/client.h>

#include <memory>
#include <set>
#include <string>

#include "candidate-window.h"
#include "proxy-client.h"

namespace pinshuo::tsf {

class TextService final : public ITfTextInputProcessorEx,
                          public ITfThreadMgrEventSink,
                          public ITfKeyEventSink,
                          public ITfCompositionSink {
public:
    TextService();

    // IUnknown
    STDMETHODIMP QueryInterface(REFIID riid, void **ppv) override;
    STDMETHODIMP_(ULONG) AddRef() override;
    STDMETHODIMP_(ULONG) Release() override;

    // ITfTextInputProcessor / Ex
    STDMETHODIMP Activate(ITfThreadMgr *threadMgr, TfClientId clientId) override;
    STDMETHODIMP ActivateEx(ITfThreadMgr *threadMgr, TfClientId clientId, DWORD flags) override;
    STDMETHODIMP Deactivate() override;

    // ITfThreadMgrEventSink
    STDMETHODIMP OnInitDocumentMgr(ITfDocumentMgr *) override { return S_OK; }
    STDMETHODIMP OnUninitDocumentMgr(ITfDocumentMgr *) override { return S_OK; }
    STDMETHODIMP OnSetFocus(ITfDocumentMgr *focus, ITfDocumentMgr *prevFocus) override;
    STDMETHODIMP OnPushContext(ITfContext *) override { return S_OK; }
    STDMETHODIMP OnPopContext(ITfContext *) override { return S_OK; }

    // ITfKeyEventSink
    STDMETHODIMP OnSetFocus(BOOL foreground) override;
    STDMETHODIMP OnTestKeyDown(ITfContext *context, WPARAM wp, LPARAM lp, BOOL *eaten) override;
    STDMETHODIMP OnKeyDown(ITfContext *context, WPARAM wp, LPARAM lp, BOOL *eaten) override;
    STDMETHODIMP OnTestKeyUp(ITfContext *context, WPARAM wp, LPARAM lp, BOOL *eaten) override;
    STDMETHODIMP OnKeyUp(ITfContext *context, WPARAM wp, LPARAM lp, BOOL *eaten) override;
    STDMETHODIMP OnPreservedKey(ITfContext *, REFGUID, BOOL *eaten) override {
        *eaten = FALSE;
        return S_OK;
    }

    // ITfCompositionSink
    STDMETHODIMP OnCompositionTerminated(TfEditCookie ec, ITfComposition *composition) override;

private:
    ~TextService();

    bool processKey(ITfContext *context, WPARAM wp, LPARAM lp, bool probe);
    bool applyEffects(ITfContext *context, const std::vector<Effect> &effects, bool synchronous);
    HRESULT applyInSession(TfEditCookie ec, ITfContext *context, const std::vector<Effect> &effects);
    HRESULT commitText(TfEditCookie ec, ITfContext *context, const std::wstring &text);
    HRESULT showComposition(TfEditCookie ec, ITfContext *context, const RenderState &state);
    HRESULT endComposition(TfEditCookie ec, bool removeText);
    void cancelComposition();
    void releaseFocus();
    void pickRow(uint32_t row);

    LONG refs_ = 1;
    Microsoft::WRL::ComPtr<ITfThreadMgr> threadMgr_;
    TfClientId clientId_ = TF_CLIENTID_NULL;
    DWORD threadMgrSinkCookie_ = TF_INVALID_COOKIE;
    bool keySinkAdvised_ = false;
    Microsoft::WRL::ComPtr<ITfDocumentMgr> focusDoc_;

    Microsoft::WRL::ComPtr<ITfComposition> composition_;
    Microsoft::WRL::ComPtr<ITfContext> compositionContext_;
    Microsoft::WRL::ComPtr<ITfContext> lastContext_; // 最近一次按键的上下文,鼠标点候选时用

    ProxyClient proxy_;
    std::unique_ptr<CandidateWindow> window_;
    std::set<WPARAM> eatenKeys_; // 按下时吃掉的键:抬起时也要吃掉
};

} // namespace pinshuo::tsf
