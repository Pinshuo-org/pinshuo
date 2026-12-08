#include "text-service.h"

#include <ctffunc.h>

#include "guids.h"

namespace pinshuo::tsf {

extern LONG g_objectCount; // dllmain.cpp

using Microsoft::WRL::ComPtr;

namespace {

std::wstring widen(const std::string &utf8) {
    if (utf8.empty()) return {};
    const int n = MultiByteToWideChar(CP_UTF8, 0, utf8.data(), static_cast<int>(utf8.size()), nullptr, 0);
    std::wstring out(n, L'\0');
    MultiByteToWideChar(CP_UTF8, 0, utf8.data(), static_cast<int>(utf8.size()), out.data(), n);
    return out;
}

// UTF-8 字节偏移 → UTF-16 单元偏移。
LONG utf16Offset(const std::string &utf8, uint32_t byteOffset) {
    if (byteOffset > utf8.size()) byteOffset = static_cast<uint32_t>(utf8.size());
    return static_cast<LONG>(widen(utf8.substr(0, byteOffset)).size());
}

// 虚拟键 → X11 keysym(代理的 mapKeySym 认的那一套)。0 表示这个键拼说不处理。
// 标点按美式键盘的位置翻译;别的键盘布局上标点会不对,字母和数字不受影响。
uint32_t keysymFromKey(WPARAM wp, LPARAM lp) {
    const uint32_t vk = static_cast<uint32_t>(wp);
    const bool extended = (lp & (1 << 24)) != 0;
    if (vk >= 'A' && vk <= 'Z') return vk + 0x20;
    if (vk >= '0' && vk <= '9') return vk;
    if (vk >= VK_NUMPAD0 && vk <= VK_NUMPAD9) return 0xffb0 + (vk - VK_NUMPAD0);
    switch (vk) {
    case VK_SPACE: return ' ';
    case VK_BACK: return 0xff08;
    case VK_TAB: return 0xff09;
    case VK_RETURN: return extended ? 0xff8d : 0xff0d;
    case VK_ESCAPE: return 0xff1b;
    case VK_PRIOR: return 0xff55;
    case VK_NEXT: return 0xff56;
    case VK_END: return 0xff57;
    case VK_HOME: return 0xff50;
    case VK_LEFT: return 0xff51;
    case VK_UP: return 0xff52;
    case VK_RIGHT: return 0xff53;
    case VK_DOWN: return 0xff54;
    case VK_INSERT: return 0xff63;
    case VK_DELETE: return 0xffff;
    case VK_OEM_1: return ';';
    case VK_OEM_PLUS: return '=';
    case VK_OEM_COMMA: return ',';
    case VK_OEM_MINUS: return '-';
    case VK_OEM_PERIOD: return '.';
    case VK_OEM_2: return '/';
    case VK_OEM_3: return '`';
    case VK_OEM_4: return '[';
    case VK_OEM_5: return '\\';
    case VK_OEM_6: return ']';
    case VK_OEM_7: return '\'';
    case VK_SHIFT: return ((lp >> 16) & 0xff) == 0x36 ? 0xffe2 : 0xffe1;
    case VK_CONTROL: return extended ? 0xffe4 : 0xffe3;
    case VK_MENU: return extended ? 0xffea : 0xffe9; // 右 Alt 是语音键,语音接入后用
    case VK_LWIN: return 0xffeb;
    case VK_RWIN: return 0xffec;
    default: return 0;
    }
}

uint32_t currentMods() {
    uint32_t m = 0;
    if (GetKeyState(VK_SHIFT) & 0x8000) m |= kModShift;
    if (GetKeyState(VK_CONTROL) & 0x8000) m |= kModCtrl;
    if (GetKeyState(VK_MENU) & 0x8000) m |= kModAlt;
    if ((GetKeyState(VK_LWIN) & 0x8000) || (GetKeyState(VK_RWIN) & 0x8000)) m |= kModSuper;
    return m;
}

// 编辑会话:在 DoEditSession 里执行一个函数。
class EditSession final : public ITfEditSession {
public:
    explicit EditSession(std::function<HRESULT(TfEditCookie)> fn) : fn_(std::move(fn)) {}
    STDMETHODIMP QueryInterface(REFIID riid, void **ppv) override {
        if (riid == IID_IUnknown || riid == IID_ITfEditSession) {
            *ppv = static_cast<ITfEditSession *>(this);
            AddRef();
            return S_OK;
        }
        *ppv = nullptr;
        return E_NOINTERFACE;
    }
    STDMETHODIMP_(ULONG) AddRef() override { return static_cast<ULONG>(InterlockedIncrement(&refs_)); }
    STDMETHODIMP_(ULONG) Release() override {
        const LONG n = InterlockedDecrement(&refs_);
        if (n == 0) delete this;
        return static_cast<ULONG>(n);
    }
    STDMETHODIMP DoEditSession(TfEditCookie ec) override { return fn_(ec); }

private:
    LONG refs_ = 1;
    std::function<HRESULT(TfEditCookie)> fn_;
};

} // namespace

TextService::TextService() { InterlockedIncrement(&g_objectCount); }
TextService::~TextService() { InterlockedDecrement(&g_objectCount); }

STDMETHODIMP TextService::QueryInterface(REFIID riid, void **ppv) {
    if (!ppv) return E_INVALIDARG;
    *ppv = nullptr;
    if (riid == IID_IUnknown || riid == IID_ITfTextInputProcessor || riid == IID_ITfTextInputProcessorEx) {
        *ppv = static_cast<ITfTextInputProcessorEx *>(this);
    } else if (riid == IID_ITfThreadMgrEventSink) {
        *ppv = static_cast<ITfThreadMgrEventSink *>(this);
    } else if (riid == IID_ITfKeyEventSink) {
        *ppv = static_cast<ITfKeyEventSink *>(this);
    } else if (riid == IID_ITfCompositionSink) {
        *ppv = static_cast<ITfCompositionSink *>(this);
    }
    if (!*ppv) return E_NOINTERFACE;
    AddRef();
    return S_OK;
}
STDMETHODIMP_(ULONG) TextService::AddRef() { return static_cast<ULONG>(InterlockedIncrement(&refs_)); }
STDMETHODIMP_(ULONG) TextService::Release() {
    const LONG n = InterlockedDecrement(&refs_);
    if (n == 0) delete this;
    return static_cast<ULONG>(n);
}

STDMETHODIMP TextService::Activate(ITfThreadMgr *threadMgr, TfClientId clientId) { return ActivateEx(threadMgr, clientId, 0); }

STDMETHODIMP TextService::ActivateEx(ITfThreadMgr *threadMgr, TfClientId clientId, DWORD) {
    threadMgr_ = threadMgr;
    clientId_ = clientId;

    ComPtr<ITfSource> source;
    if (SUCCEEDED(threadMgr_.As(&source))) {
        source->AdviseSink(IID_ITfThreadMgrEventSink, static_cast<ITfThreadMgrEventSink *>(this), &threadMgrSinkCookie_);
    }
    ComPtr<ITfKeystrokeMgr> keystroke;
    if (SUCCEEDED(threadMgr_.As(&keystroke)) &&
        SUCCEEDED(keystroke->AdviseKeyEventSink(clientId_, static_cast<ITfKeyEventSink *>(this), TRUE))) {
        keySinkAdvised_ = true;
    }
    window_ = std::make_unique<CandidateWindow>([this](uint32_t row) { pickRow(row); });

    ComPtr<ITfDocumentMgr> doc;
    if (SUCCEEDED(threadMgr_->GetFocus(&doc))) focusDoc_ = doc;
    return S_OK;
}

STDMETHODIMP TextService::Deactivate() {
    cancelComposition();
    releaseFocus();
    proxy_.close();
    window_.reset();
    if (threadMgr_) {
        if (keySinkAdvised_) {
            ComPtr<ITfKeystrokeMgr> keystroke;
            if (SUCCEEDED(threadMgr_.As(&keystroke))) keystroke->UnadviseKeyEventSink(clientId_);
            keySinkAdvised_ = false;
        }
        if (threadMgrSinkCookie_ != TF_INVALID_COOKIE) {
            ComPtr<ITfSource> source;
            if (SUCCEEDED(threadMgr_.As(&source))) source->UnadviseSink(threadMgrSinkCookie_);
            threadMgrSinkCookie_ = TF_INVALID_COOKIE;
        }
    }
    focusDoc_.Reset();
    lastContext_.Reset();
    threadMgr_.Reset();
    clientId_ = TF_CLIENTID_NULL;
    return S_OK;
}

// 文档焦点换了(切窗口、切输入框):丢掉当前组合,放手会话。
STDMETHODIMP TextService::OnSetFocus(ITfDocumentMgr *focus, ITfDocumentMgr *) {
    if (focus != focusDoc_.Get()) {
        cancelComposition();
        releaseFocus();
        focusDoc_ = focus;
    }
    return S_OK;
}

STDMETHODIMP TextService::OnSetFocus(BOOL foreground) {
    if (!foreground) {
        cancelComposition();
        releaseFocus();
    }
    return S_OK;
}

STDMETHODIMP TextService::OnCompositionTerminated(TfEditCookie, ITfComposition *composition) {
    // 应用自己结束了组合(例如点了别处):本地状态作废,代理那边的组合也重置。
    if (composition == composition_.Get()) {
        composition_.Reset();
        compositionContext_.Reset();
    }
    if (window_) window_->hide();
    Reply reply;
    proxy_.reset(&reply);
    return S_OK;
}

void TextService::releaseFocus() {
    if (window_) window_->hide();
    Reply reply;
    proxy_.focus(false, &reply); // 重置组合并放手会话;失败(代理不在)就算了
}

bool TextService::processKey(ITfContext *context, WPARAM wp, LPARAM lp, bool probe) {
    const uint32_t keysym = keysymFromKey(wp, lp);
    if (keysym == 0 || (keysym >= 0xffe1 && keysym <= 0xffec)) return false; // 不认识的键和单独的修饰键(语音键接入后另议)
    // 这些键代理也会交还应用(见 Connection::onKey),在这里就挡掉,省一次管道往返:
    // 带 Shift、Ctrl、Alt、Super 的键;没有组合时除字母以外的键(只有字母开始组合)。
    const uint32_t mods = currentMods();
    if (mods & (kModShift | kModCtrl | kModAlt | kModSuper)) return false;
    if (!composition_ && !(keysym >= 'a' && keysym <= 'z')) return false;
    lastContext_ = context;
    Reply reply;
    if (!proxy_.key(keysym, mods, false, probe, &reply)) return false;
    if (!probe && !reply.effects.empty()) applyEffects(context, reply.effects, true);
    return reply.eaten;
}

STDMETHODIMP TextService::OnTestKeyDown(ITfContext *context, WPARAM wp, LPARAM lp, BOOL *eaten) {
    *eaten = processKey(context, wp, lp, true) ? TRUE : FALSE;
    return S_OK;
}

STDMETHODIMP TextService::OnKeyDown(ITfContext *context, WPARAM wp, LPARAM lp, BOOL *eaten) {
    const bool ate = processKey(context, wp, lp, false);
    if (ate) eatenKeys_.insert(wp);
    *eaten = ate ? TRUE : FALSE;
    return S_OK;
}

// 抬起:按下时吃了的键,抬起也吃掉,免得应用只看到半截按键。
STDMETHODIMP TextService::OnTestKeyUp(ITfContext *, WPARAM wp, LPARAM, BOOL *eaten) {
    *eaten = eatenKeys_.count(wp) ? TRUE : FALSE;
    return S_OK;
}
STDMETHODIMP TextService::OnKeyUp(ITfContext *, WPARAM wp, LPARAM, BOOL *eaten) {
    *eaten = eatenKeys_.erase(wp) ? TRUE : FALSE;
    return S_OK;
}

void TextService::pickRow(uint32_t row) {
    if (!lastContext_) return;
    Reply reply;
    if (!proxy_.pickRow(row, &reply)) return;
    if (!reply.effects.empty()) applyEffects(lastContext_.Get(), reply.effects, false);
}

bool TextService::applyEffects(ITfContext *context, const std::vector<Effect> &effects, bool synchronous) {
    ComPtr<ITfContext> ctx(context);
    ComPtr<ITfTextInputProcessorEx> keepAlive(static_cast<ITfTextInputProcessorEx *>(this)); // 异步会话到来时服务可能已被应用放手
    auto session = new EditSession([this, ctx, effects, keepAlive](TfEditCookie ec) { return applyInSession(ec, ctx.Get(), effects); });
    HRESULT inner = E_FAIL;
    const DWORD flags = TF_ES_READWRITE | (synchronous ? TF_ES_SYNC : TF_ES_ASYNCDONTCARE);
    const HRESULT hr = context->RequestEditSession(clientId_, session, flags, &inner);
    session->Release();
    return SUCCEEDED(hr) && (!synchronous || SUCCEEDED(inner));
}

HRESULT TextService::applyInSession(TfEditCookie ec, ITfContext *context, const std::vector<Effect> &effects) {
    for (const Effect &e : effects) {
        const HRESULT hr = e.isRender ? showComposition(ec, context, e.render) : commitText(ec, context, widen(e.commit));
        if (FAILED(hr)) return hr;
    }
    return S_OK;
}

// 上屏:有组合就把预编辑换成文字并结束组合;没有组合就在选区处插入。光标落在文字之后。
HRESULT TextService::commitText(TfEditCookie ec, ITfContext *context, const std::wstring &text) {
    if (text.empty()) return S_OK;
    ComPtr<ITfRange> range;
    if (composition_) {
        HRESULT hr = composition_->GetRange(&range);
        if (FAILED(hr)) return hr;
        hr = range->SetText(ec, 0, text.c_str(), static_cast<LONG>(text.size()));
        if (FAILED(hr)) return hr;
    } else {
        ComPtr<ITfInsertAtSelection> insert;
        HRESULT hr = context->QueryInterface(IID_PPV_ARGS(&insert));
        if (FAILED(hr)) return hr;
        hr = insert->InsertTextAtSelection(ec, 0, text.c_str(), static_cast<LONG>(text.size()), &range);
        if (FAILED(hr)) return hr;
    }
    range->Collapse(ec, TF_ANCHOR_END);
    TF_SELECTION sel{};
    sel.range = range.Get();
    sel.style.ase = TF_AE_NONE;
    sel.style.fInterimChar = FALSE;
    context->SetSelection(ec, 1, &sel);
    if (composition_) endComposition(ec, false);
    return S_OK;
}

// 显示或更新组合(预编辑)和候选窗;composing 为假就收掉。
HRESULT TextService::showComposition(TfEditCookie ec, ITfContext *context, const RenderState &state) {
    if (!state.composing) {
        if (composition_) endComposition(ec, true);
        if (window_) window_->hide();
        return S_OK;
    }
    const std::wstring preedit = widen(state.preedit);
    ComPtr<ITfRange> range;
    if (!composition_) {
        ComPtr<ITfInsertAtSelection> insert;
        HRESULT hr = context->QueryInterface(IID_PPV_ARGS(&insert));
        if (FAILED(hr)) return hr;
        ComPtr<ITfRange> at;
        hr = insert->InsertTextAtSelection(ec, TF_IAS_QUERYONLY, nullptr, 0, &at);
        if (FAILED(hr)) return hr;
        ComPtr<ITfContextComposition> contextComposition;
        hr = context->QueryInterface(IID_PPV_ARGS(&contextComposition));
        if (FAILED(hr)) return hr;
        ComPtr<ITfComposition> composition;
        hr = contextComposition->StartComposition(ec, at.Get(), static_cast<ITfCompositionSink *>(this), &composition);
        if (FAILED(hr) || !composition) return FAILED(hr) ? hr : E_FAIL;
        composition_ = composition;
        compositionContext_ = context;
    }
    HRESULT hr = composition_->GetRange(&range);
    if (FAILED(hr)) return hr;
    hr = range->SetText(ec, 0, preedit.c_str(), static_cast<LONG>(preedit.size()));
    if (FAILED(hr)) return hr;

    // 编辑光标放在预编辑里 cursor 的位置。
    ComPtr<ITfRange> caret;
    if (SUCCEEDED(range->Clone(&caret))) {
        LONG moved = 0;
        caret->Collapse(ec, TF_ANCHOR_START);
        caret->ShiftStart(ec, utf16Offset(state.preedit, state.cursor), &moved, nullptr);
        caret->Collapse(ec, TF_ANCHOR_START);
        TF_SELECTION sel{};
        sel.range = caret.Get();
        sel.style.ase = TF_AE_NONE;
        sel.style.fInterimChar = FALSE;
        context->SetSelection(ec, 1, &sel);
    }

    // 候选窗放在组合文字的下沿。取不到位置(应用不支持)就不显示,拼音仍然在预编辑里。
    if (window_) {
        std::vector<std::wstring> texts;
        for (const std::string &c : state.candidates) texts.push_back(widen(c));
        ComPtr<ITfContextView> view;
        RECT rc{};
        BOOL clipped = FALSE;
        if (SUCCEEDED(context->GetActiveView(&view)) && view && SUCCEEDED(view->GetTextExt(ec, range.Get(), &rc, &clipped))) {
            window_->show(texts, state.highlight, rc.left, rc.bottom + 2);
        } else {
            window_->hide();
        }
    }
    return S_OK;
}

HRESULT TextService::endComposition(TfEditCookie ec, bool removeText) {
    if (!composition_) return S_OK;
    if (removeText) {
        ComPtr<ITfRange> range;
        if (SUCCEEDED(composition_->GetRange(&range))) range->SetText(ec, 0, L"", 0);
    }
    const HRESULT hr = composition_->EndComposition(ec);
    composition_.Reset();
    compositionContext_.Reset();
    return hr;
}

// 失焦或停用时丢弃还在的组合:删掉预编辑文字。此刻不一定在回调里能同步请求会话,所以用异步。
void TextService::cancelComposition() {
    if (!composition_ || !compositionContext_) {
        composition_.Reset();
        compositionContext_.Reset();
        return;
    }
    ComPtr<ITfContext> ctx = compositionContext_;
    ComPtr<ITfComposition> comp = composition_;
    composition_.Reset();
    compositionContext_.Reset();
    auto session = new EditSession([comp](TfEditCookie ec) {
        ComPtr<ITfRange> range;
        if (SUCCEEDED(comp->GetRange(&range))) range->SetText(ec, 0, L"", 0);
        return comp->EndComposition(ec);
    });
    HRESULT inner = S_OK;
    ctx->RequestEditSession(clientId_, session, TF_ES_READWRITE | TF_ES_ASYNCDONTCARE, &inner);
    session->Release();
}

} // namespace pinshuo::tsf
