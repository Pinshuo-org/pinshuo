// pinshuo-tsf.dll 的 COM 入口和注册。
// 这个 DLL 会被加载进每个用 TSF 的应用,所以:静态链接运行库、不链接 gRPC 和 protobuf、不开后台线程、异常不跨出边界。
#include <windows.h>

#include <msctf.h>
#include <olectl.h>
#include <wrl/client.h>

#include <string>

#include "guids.h"
#include "text-service.h"

namespace pinshuo::tsf {
LONG g_objectCount = 0;
}

namespace {

using Microsoft::WRL::ComPtr;

LONG g_lockCount = 0;
HMODULE g_module = nullptr;

class ClassFactory final : public IClassFactory {
public:
    STDMETHODIMP QueryInterface(REFIID riid, void **ppv) override {
        if (riid == IID_IUnknown || riid == IID_IClassFactory) {
            *ppv = static_cast<IClassFactory *>(this);
            return S_OK; // 工厂是静态对象,不计数
        }
        *ppv = nullptr;
        return E_NOINTERFACE;
    }
    STDMETHODIMP_(ULONG) AddRef() override { return 2; }
    STDMETHODIMP_(ULONG) Release() override { return 1; }
    STDMETHODIMP CreateInstance(IUnknown *outer, REFIID riid, void **ppv) override {
        if (outer) return CLASS_E_NOAGGREGATION;
        auto *service = new (std::nothrow) pinshuo::tsf::TextService();
        if (!service) return E_OUTOFMEMORY;
        const HRESULT hr = service->QueryInterface(riid, ppv);
        service->Release();
        return hr;
    }
    STDMETHODIMP LockServer(BOOL lock) override {
        if (lock) {
            InterlockedIncrement(&g_lockCount);
        } else {
            InterlockedDecrement(&g_lockCount);
        }
        return S_OK;
    }
};

ClassFactory g_factory;

std::wstring clsidString() {
    wchar_t buf[64];
    StringFromGUID2(CLSID_PinshuoTextService, buf, 64);
    return buf;
}

std::wstring modulePath() {
    wchar_t buf[MAX_PATH];
    const DWORD n = GetModuleFileNameW(g_module, buf, MAX_PATH);
    return std::wstring(buf, n);
}

LSTATUS setString(HKEY root, const std::wstring &key, const wchar_t *name, const std::wstring &value) {
    return RegSetKeyValueW(root, key.c_str(), name, REG_SZ, value.c_str(), static_cast<DWORD>((value.size() + 1) * sizeof(wchar_t)));
}

const wchar_t kDisplayName[] = L"拼说";

} // namespace

BOOL APIENTRY DllMain(HMODULE module, DWORD reason, LPVOID) {
    if (reason == DLL_PROCESS_ATTACH) {
        g_module = module;
        DisableThreadLibraryCalls(module);
    }
    return TRUE;
}

STDAPI DllGetClassObject(REFCLSID clsid, REFIID riid, void **ppv) {
    if (!ppv) return E_INVALIDARG;
    *ppv = nullptr;
    if (clsid != CLSID_PinshuoTextService) return CLASS_E_CLASSNOTAVAILABLE;
    return g_factory.QueryInterface(riid, ppv);
}

STDAPI DllCanUnloadNow() { return (pinshuo::tsf::g_objectCount == 0 && g_lockCount == 0) ? S_OK : S_FALSE; }

// 注册:COM 类(HKLM,需要管理员)、输入法语言配置、TSF 类别。
STDAPI DllRegisterServer() {
    const std::wstring clsidKey = L"SOFTWARE\\Classes\\CLSID\\" + clsidString();
    if (setString(HKEY_LOCAL_MACHINE, clsidKey, nullptr, kDisplayName) != ERROR_SUCCESS) return SELFREG_E_CLASS;
    const std::wstring server = clsidKey + L"\\InprocServer32";
    if (setString(HKEY_LOCAL_MACHINE, server, nullptr, modulePath()) != ERROR_SUCCESS) return SELFREG_E_CLASS;
    if (setString(HKEY_LOCAL_MACHINE, server, L"ThreadingModel", L"Apartment") != ERROR_SUCCESS) return SELFREG_E_CLASS;

    const HRESULT initHr = CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED);
    const bool uninit = SUCCEEDED(initHr);
    HRESULT hr = S_OK;
    {
        ComPtr<ITfInputProcessorProfileMgr> profiles;
        hr = CoCreateInstance(CLSID_TF_InputProcessorProfiles, nullptr, CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&profiles));
        if (SUCCEEDED(hr)) {
            hr = profiles->RegisterProfile(CLSID_PinshuoTextService, kPinshuoLangId, GUID_PinshuoProfile, kDisplayName,
                                           static_cast<ULONG>(wcslen(kDisplayName)), nullptr, 0, 0, nullptr, 0, TRUE, 0);
        }
    }
    if (SUCCEEDED(hr)) {
        ComPtr<ITfCategoryMgr> categories;
        hr = CoCreateInstance(CLSID_TF_CategoryMgr, nullptr, CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&categories));
        if (SUCCEEDED(hr)) {
            // 键盘类输入法;支持沉浸式应用(商店应用、开始菜单搜索框);支持系统托盘。
            const GUID *cats[] = {&GUID_TFCAT_TIP_KEYBOARD, &GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT, &GUID_TFCAT_TIPCAP_SYSTRAYSUPPORT};
            for (const GUID *cat : cats) {
                const HRESULT r = categories->RegisterCategory(CLSID_PinshuoTextService, *cat, CLSID_PinshuoTextService);
                if (FAILED(r)) hr = r;
            }
        }
    }
    if (uninit) CoUninitialize();
    return SUCCEEDED(hr) ? S_OK : SELFREG_E_CLASS;
}

STDAPI DllUnregisterServer() {
    const HRESULT initHr = CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED);
    const bool uninit = SUCCEEDED(initHr);
    {
        ComPtr<ITfInputProcessorProfileMgr> profiles;
        if (SUCCEEDED(CoCreateInstance(CLSID_TF_InputProcessorProfiles, nullptr, CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&profiles)))) {
            profiles->UnregisterProfile(CLSID_PinshuoTextService, kPinshuoLangId, GUID_PinshuoProfile, 0);
        }
    }
    {
        ComPtr<ITfCategoryMgr> categories;
        if (SUCCEEDED(CoCreateInstance(CLSID_TF_CategoryMgr, nullptr, CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&categories)))) {
            const GUID *cats[] = {&GUID_TFCAT_TIP_KEYBOARD, &GUID_TFCAT_TIPCAP_IMMERSIVESUPPORT, &GUID_TFCAT_TIPCAP_SYSTRAYSUPPORT};
            for (const GUID *cat : cats) categories->UnregisterCategory(CLSID_PinshuoTextService, *cat, CLSID_PinshuoTextService);
        }
    }
    if (uninit) CoUninitialize();
    RegDeleteTreeW(HKEY_LOCAL_MACHINE, (L"SOFTWARE\\Classes\\CLSID\\" + clsidString()).c_str());
    return S_OK;
}
