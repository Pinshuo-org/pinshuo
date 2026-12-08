# 0015 Windows 前端:薄 TSF DLL 加代理进程

状态:已接受(2026-12-08)。第一版只含拼音;语音、界面辅助进程和 32 位 DLL 是已知的后续(见"后续")。验证记录在文末。

实现语言由 [0016](0016-windows-frontend-in-rust.md) 改为 Rust:下文的架构和行为仍然有效,但提到的 C++ 文件(`ipc.h`、`pipe-io.h`、`pinshuo_core`、`vcpkg`、`pipe-harness`)指的是已删除的 C++ 实现,在 git 历史里;现在对应的是 `frontends/tsf/` 里的 `ipc`、`proxy`、`dll` 三个 crate。

## 背景

0002 把"Windows 的 TSF 前端能不能直接带 gRPC"留作待验证,倾向"TSF 部分做薄,经本机进程间通信连到一个独立的代理进程"。0005 把"输入法插件不链接 Qt"定为硬要求,理由是 TSF 的 DLL 会被加载进每个用 TSF 的应用。0004 已经把框架无关的核心放在 `frontends/common/`(`PinyinController`、`GatewaySession` 等),fcitx5 和 IBus 都只写适配层。

TSF 的特点:文本服务(TIP)是进程内 COM 组件,在宿主应用的 UI 线程上被调用;按键走 `ITfKeyEventSink`,先 `OnTestKeyDown` 问吃不吃,再 `OnKeyDown`;改文本必须在编辑会话里;系统不提供候选窗,输入法自己画。

## 决定

1. **两个进程。** `pinshuo-tsf.dll` 是 TIP,只依赖 Windows SDK(`ole32`、`advapi32`、`user32`、`gdi32`),运行库静态链接,不含 gRPC、protobuf、线程。`pinshuo-proxy.exe` 链接 `pinshuo_core`,在里面跑 `PinyinController`,经 gRPC 连 Gateway。每个用户一个代理。
2. **DLL 与代理之间是命名管道,协议在 `frontends/tsf/src/ipc.h`。** 字节模式管道 `\\.\pipe\pinshuo-tsf-<用户 SID>`,帧是 u32 小端长度加载荷,载荷是 u8 类型加字段。管道用 DACL 限定当前用户和应用容器(商店应用里的 TSF 线程也要连),拒绝远程客户端,第一个实例带 `FILE_FLAG_FIRST_PIPE_INSTANCE` 防止别的进程抢名字。
3. **同步请求与应答。** DLL 发 `Key`(带 `probe` 标志时只问吃不吃,不产生效果),代理处理时 `PinyinController` 经 `PinyinHost` 产生的预编辑、候选、上屏先收集,应答 `KeyReply` 之前一并发出,DLL 收齐后在**一个编辑会话**里应用。同一次请求里的多次重画只留最后一次。
4. **按键翻译在 DLL。** 虚拟键翻成 X11 keysym(`PinyinController::key` 认的那一套),修饰键一并送去;带 Shift、Ctrl、Alt、Super 的键交还应用,规则与 fcitx5、IBus 一致。`OnTestKeyDown` 用 `probe` 问代理,不在 DLL 里复制分流规则;按下时吃掉的键,抬起也吃掉。
5. **候选窗画在 DLL 里(GDI),直到界面辅助进程移植到 Windows。** 不抢焦点、置顶、点击选词,位置取 `ITfContextView::GetTextExt`。组合文字用 TSF 的组合(`ITfComposition`)放进应用,所以应用看到的预编辑和上屏都是标准的。
6. **Gateway 地址沿用 `PINSHUO_GATEWAY_ADDR`。** Windows 上只用回环 TCP `127.0.0.1:端口`(0002 的预期)。代理没有环境变量时读 `%APPDATA%\pinshuo\gateway-addr` 的第一行(DLL 拉起的代理继承的是宿主应用的环境,用户级环境变量不一定到得了)。两处都没有就明确报错退出,不用默认地址。
7. **DLL 拉起代理。** 第一次按键连不上管道时,DLL 从自己所在目录启动 `pinshuo-proxy.exe`(脱离宿主的作业对象,五秒内不重复拉起),最多等两秒。连不上或超时,键交还应用,用户照常打英文。
8. **注册不等于启用。** `RegisterProfile` 的 `bEnabledByDefault` 为 `FALSE`:传 `TRUE` 时系统会把 DLL 装进该语言下所有正在运行的应用(实测进了别人的 Compass 和 Windows Terminal,直到它们退出都占着 DLL 文件)。用户在系统设置里自己添加;测试用 `TF_IPPMF_ENABLEPROFILE` 启用,但它写进用户账户,所以测试自己撤销,卸载时也清 `HKCU` 里的条目。
9. **只有 x64 的 DLL。** 注册在 `HKLM`,用 `regsvr32`(需要管理员)。32 位应用里加载不到它,这是已知缺口。
10. **`pinshuo_core` 在 Windows 上是静态库。** 0004 把它做成共享库,是因为生成的 protobuf 描述符在一个进程里只能注册一份,而 fcitx5 的两个插件在同一进程。Windows 上只有代理进程链接它,由结构保证只有一份,不必给每个类加导出标记。

## 后果

- 放弃了:DLL 里直接带 gRPC(进每个应用,体积、依赖和崩溃面都不可接受);每个应用一个代理(会话和语音状态无处共享)。
- 要付出:每个按键两次管道往返(探测加处理),在本机管道上是亚毫秒级,但代理里所有连接共用一个线程,Gateway 慢(后端超时 700 毫秒)时所有应用的输入一起慢。IBus 引擎进程也是这个模型,先接受,量出问题再拆。
- 要负责:代理的单实例、代理崩溃后的重连(DLL 下次按键重连并重新拉起)、管道的访问控制。
- `OnTestKeyDown` 说吃、`OnKeyDown` 实际交还(例如 Gateway 对某个键回未处理)时,键仍到应用,这是 TSF 允许的。

## 后续

- 语音:需要代理主动推送(`SessionEvents` 的结果、定时器),DLL 要有读线程和隐藏窗口把消息送回 UI 线程,再请求异步编辑会话。协议里 `Msg` 留了空间,`ipc.h` 顶部写明了现在没有推送。
- 界面辅助进程(0005、0006)在 Windows 上的壳:`UiClient` 在 Windows 上不拉起也不连(`uiConfigFromEnvironment` 返回假),Unix 套接字换成什么传输是待定的。
- 32 位和 ARM64 的 DLL;显示属性(组合文字的下划线,要实现 `ITfDisplayAttributeProvider`);非美式键盘上的标点;安装包和签名;系统托盘和输入法状态区的"设置…";`ITfLangBarItem` 中英文切换;`ITfThreadMgrEventSink` 之外的布局事件(应用移动光标时候选窗跟随)。
- 0002 的状态:代理经 gRPC(回环 TCP)到**假** Gateway 的整条路径在 Windows 上跑通了(见验证),但没有对真实 Gateway 测过,"延迟"一项也没有量,所以仍是"提议"。

## 验证

见 `frontends/tsf/README.md` 的"验证记录"。
