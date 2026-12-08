# Windows 前端(TSF)

Windows 上的拼说输入法前端,决策 0015。第一版只含拼音;语音、界面辅助进程、32 位 DLL 见决策的"后续"。

```
应用(任意)                      pinshuo-proxy.exe(每个用户一个)
┌────────────────────┐  命名管道  ┌─────────────────────────────────┐   gRPC     ┌─────────┐
│ pinshuo-tsf.dll    │ ─────────▶ │ ProxyServer → Connection        │ ─────────▶ │ Gateway │
│ TIP:按键、组合、   │ ◀───────── │   PinyinController(common)    │  127.0.0.1 └─────────┘
│ 上屏、候选窗(GDI)│            │   GatewaySession(common)      │
└────────────────────┘            └─────────────────────────────────┘
```

DLL 会被加载进每个用 TSF 的应用,所以它只依赖 Windows SDK(`ole32`、`advapi32`、`user32`、`gdi32`),静态链接运行库,不含 gRPC、protobuf 和线程。输入逻辑全在代理进程里,复用 `frontends/common/` 的 `PinyinController` 和 `GatewaySession`。

## 文件

| 文件 | 作用 |
| --- | --- |
| `src/ipc.h` | DLL 与代理之间的线协议(帧、消息、编码与解码)。不依赖 Windows,`tests/ipc-test.cpp` 在任何平台上测它 |
| `src/pipe-io.h` | 命名管道的重叠 I/O(读和写各用自己的事件,互不阻塞)、用户 SID、管道名 |
| `src/dll/dllmain.cpp` | COM 类工厂和 `DllRegisterServer`(COM 类、输入法语言配置、TSF 类别) |
| `src/dll/text-service.*` | TIP:`ITfTextInputProcessorEx`、`ITfKeyEventSink`、`ITfThreadMgrEventSink`、`ITfCompositionSink`。按键翻 keysym、在一个编辑会话里应用代理给的效果 |
| `src/dll/candidate-window.*` | GDI 候选窗:不抢焦点、置顶、点击选词、不超出显示器 |
| `src/dll/proxy-client.*` | DLL 一侧的代理客户端:连管道、拉起 `pinshuo-proxy.exe`、同步请求与应答、失败后冷却 |
| `src/proxy/proxy-server.*` | 管道服务端和 `Connection`(实现 `PinyinHost`,把效果收集后随应答发出) |
| `src/proxy/main-loop.h` | 代理的主循环:所有控制器调用在一个线程上,管道读线程和定时器把工作投递进来 |
| `src/proxy/proxy-main.cpp` | `pinshuo-proxy.exe`:单实例、读 Gateway 地址、跑主循环 |
| `tests/ipc-test.cpp` | 协议编码和解码 |
| `tests/pipe-harness.cpp` | 管道级测试:真代理 + 真的 DLL 一侧客户端 + 假 Gateway,不需要桌面和注册 |
| `tests/fake-gateway-main.cpp`、`tests/desktop-test.cpp` | 桌面测试:独立的假 Gateway;带编辑框的窗口,只对本进程激活拼说,用 `SendInput` 敲键并读回文字 |
| `scripts/build.ps1`、`register.ps1`、`desktop-test.ps1` | 构建、注册与卸载(管理员)、桌面测试 |

## 构建

工具链:Visual Studio 2022 或更新(带"使用 C++ 的桌面开发"和 CMake 工具),代理还需要 vcpkg 的 gRPC。

```powershell
# 只构建 DLL 和 desktop-test(不需要 vcpkg):
.\scripts\build.ps1 -DllOnly

# 全部:先装 gRPC(只构建 Release 的 triplet 比标准的快一倍,见下),再构建
vcpkg install grpc:x64-windows-static-md-rel --overlay-triplets=<triplets 目录> --host-triplet=x64-windows-static-md-rel
.\scripts\build.ps1 -Vcpkg C:\vcpkg -OverlayTriplets <triplets 目录>
```

`x64-windows-static-md-rel.cmake`(放在 triplets 目录里):

```cmake
set(VCPKG_TARGET_ARCHITECTURE x64)
set(VCPKG_CRT_LINKAGE dynamic)
set(VCPKG_LIBRARY_LINKAGE static)
set(VCPKG_BUILD_TYPE release)
```

产物在 `build\Release\`:`pinshuo-tsf.dll`、`pinshuo-proxy.exe`、`pipe-harness.exe`、`fake-gateway.exe`、`desktop-test.exe`、`ipc-test.exe`。

`pinshuo-proxy.exe` 要放在 `pinshuo-tsf.dll` 同一目录:DLL 从自己所在目录拉起它。

## 配置

- `PINSHUO_GATEWAY_ADDR`:代理连 Gateway 的地址,只接受 `127.0.0.1:端口`(和 `unix:/…`,但 Windows 上用不上)。没有环境变量时读 `%APPDATA%\pinshuo\gateway-addr` 的第一行。都没有时代理明确报错退出,不用默认地址。
- `%APPDATA%\pinshuo\`:其余设置文件(`candidate-ui`、`speech-engines`、`voice-key`)与 Linux 上的 `~/.config/pinshuo/` 同名。目前只有 `gateway-addr` 在 Windows 上有作用。
- `PINSHUO_TSF_PIPE`:覆盖管道名,**只给测试用**(一个测试一个管道,不碰用户自己的代理)。

## 安装与使用

```powershell
# 管理员
.\scripts\register.ps1 -Dir .\build\Release              # 注册:COM 类(HKLM)、输入法语言配置、TSF 类别
.\scripts\register.ps1 -Dir .\build\Release -Unregister  # 卸载
```

注册是就地的:COM 类指向 `-Dir` 里的 DLL,所以之后不能移动或删除那个目录(正式安装包不做这件事)。注册之后在"设置 > 时间和语言 > 语言和区域 > 中文(简体,中国) > 语言选项 > 键盘"里添加"拼说"。

## 测试

```powershell
.\build\Release\ipc-test.exe        # 协议,不需要任何东西
.\build\Release\pipe-harness.exe    # 管道级:代理 + DLL 客户端 + 假 Gateway,不需要桌面和注册;带场景名只跑一个
# 桌面级(要管理员注册过 DLL,并在交互式桌面会话里运行;窗口会出现几秒并自动敲键,期间不要碰键盘):
.\scripts\desktop-test.ps1 -Dir .\build\Release -Out C:\temp\pinshuo-desktop
```

桌面测试在真实的 TSF 里验证:组合(预编辑)进了应用的编辑框、候选窗可见、数字键上屏、没有组合时空格交还应用。它只对测试进程激活拼说(`TF_IPPMF_FORPROCESS`),不改用户的默认输入法。

## 行为和已知限制

- 键:字母开始组合;组合中空格、1 到 5 选词、其余有虚拟键的键交给 Gateway 决定;带 Shift、Ctrl、Alt、Super 的键交还应用;抬起事件按下时吃了的键也吃掉。与 fcitx5、IBus 一致。
- 代理不在、连不上、超时:键交还应用,用户照常输入英文;连接失败后五秒内不再尝试,不会每个按键都等。失焦和重置只在已连着代理时才发,没用过拼说的应用不会为它拉起代理。
- 标点按美式键盘的位置翻译,别的键盘布局上标点会不对;字母和数字不受影响。
- 组合文字没有下划线(没实现 `ITfDisplayAttributeProvider`)。
- DLL 只有 x64:32 位应用里加载不到。
- 代理里所有连接共用一个线程,Gateway 慢时所有应用的输入一起慢(IBus 引擎进程也是这样)。
- 候选窗用 GDI 画,不跟随应用移动光标后的位置(下一次按键才更新),没有深色模式。
- 没有语音。语音需要代理主动推送,协议现在没有(`ipc.h` 顶部写明)。

## 验证记录

(见下一节,实测后填写。)
