# 0002 传输方式:gRPC

状态:提议(2026-12-06)。用最小原型验证前端到 Gateway 的延迟和 Windows 前端的集成方式后,再改为"已接受"。

## 背景

`protocol/client/` 和 `protocol/engine/` 需要一种传输方式。两份契约都有流式数据:按键流、音频流、中间结果,都是双向的;Gateway 和后端又是容器,可能在本机、局域网或远端。

## 决定

`protocol/client/` 和 `protocol/engine/` 使用 gRPC,契约用 Protocol Buffers(`.proto`)描述,放在对应目录里。`protocol/ingest/` 暂不定,等 Reducer 要做时再选。

## 理由

- 双向流式是 gRPC 的原生能力,适合按键和音频。
- `.proto` 是与语言无关的契约,能同时生成 C++(fcitx5、TSF)、Swift(macOS)和 Gateway、后端所用语言的代码。这符合"契约先于实现"。
- 持久的 HTTP/2 连接,避免每次按键重新握手。
- 已有先例:`rime-winime` 就用 gRPC 连接原生前端和后端。

## 后果与待验证

- **按键延迟。** 拼音每敲一键都要往返 Gateway。原型需要量一下本机 Unix socket 或回环 TCP 上的往返时间,确认可接受。
- **Windows TSF。** TSF 前端会被加载进每个应用的进程,不适合直接带上 gRPC 这么重的依赖。更稳的做法是 TSF 部分只做薄薄一层,通过本机进程间通信连到一个独立的原生代理进程,由代理再用 gRPC 连 Gateway。这需要原型验证,验证后再单独记录。
- **fcitx5 与 macOS。** fcitx5 插件跑在 fcitx5 进程里,macOS 的输入法本身是独立进程,都可以直接使用 gRPC 客户端,预计没有这个问题。
- **本机连接方式。** Linux 和 macOS 上前端到本机 Gateway 可走 Unix socket;Windows 上预计走回环 TCP,具体是否可行要验证。
- **向后兼容。** `.proto` 要遵守 protobuf 的演进规则(不复用字段号、新增字段可选),这一条要写进 `AGENTS.md`。
- **已有引擎封装。** 现有 `doubao-input-service` 是自定义 Unix socket 接口,封装成引擎协议时要写一层适配。
