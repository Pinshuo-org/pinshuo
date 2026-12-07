# fcitx5 前端

原生 fcitx5 插件(C++),链接 gRPC,经 `protocol/client/client.proto` 与 Gateway 通信(决策 0002、0003)。
这是独立的 CMake 工程,不进 Cargo 工作区。宿主不装任何开发包,全部在 podman 容器里构建和测试。

## 目录

```
frontends/fcitx5/
  CMakeLists.txt        工程:生成 gRPC 代码、两个库、插件、测试 harness、安装规则
  Containerfile         构建和测试镜像 pinshuo-fcitx5-test(fedora:45)
  src/
    pinshuo-addon.cpp   fcitx5 插件入口:读配置、连 Gateway、做一次能力查询
    gateway-address.*   PINSHUO_GATEWAY_ADDR 的解析(纯 C++,不依赖 fcitx5)
    gateway-connection.* 前端到 Gateway 的唯一连接:channel + ClientService stub
    pinshuo.conf.in     fcitx5 addon 配置模板
  tests/
    run-in-container.sh 容器里运行一个测试目标(load / pinyin / voice)
    plugin-load-harness.cpp  进程内 fcitx5 加载真实插件的测试
    fake-gateway.*      测试用假 Gateway(C++ gRPC ClientService,计数请求)
```

构建产物只在容器内 `/work/build` 里,不写入宿主的仓库目录。

## 运行

```
bash frontends/fcitx5/tests/run-in-container.sh load
```

目标:

| 目标 | 状态 | 说明 |
| --- | --- | --- |
| `load` | 已实现 | 插件加载、地址解析、一次能力查询 |
| `pinyin` | 未实现(F1) | 退出码 3 |
| `voice` | 未实现(F2) | 退出码 3 |

测试进程的退出码原样返回。`load` 依次运行 `parse`、`unix`、`tcp`、`missing`、`invalid` 五个模式,遇到第一个失败就停止。

## 插件行为

- 环境变量 `PINSHUO_GATEWAY_ADDR` 是唯一的 Gateway 地址入口,只接受两种写法:
  - `unix:/绝对路径`(Unix socket)
  - `127.0.0.1:端口`(回环 TCP)
- 缺失或写法无效时,插件**拒绝加载**,并在 fcitx5 日志里写 `pinshuo: not loaded: ...`。不回退到默认地址,也不换用别的传输。
- 加载成功时写 `pinshuo: loaded`,然后发起一次 `GetCapabilities`(超时 2 秒)。
  - 成功:写出每种能力的状态。
  - 失败:写 `pinshuo: gateway capabilities unknown`,插件仍然加载。Gateway 暂时不可用不能中断输入;重连和降级留给 F1、F2。
- 日志只记录配置、状态码和能力名,不记录识别文字或拼音内容。

## 结构约定(给 F1、F2 追加用)

- `pinshuo_core`(共享库)与 Gateway 通信,不依赖 fcitx5。F1、F2 的输入逻辑放在它之上。
- `pinshuo`(插件)链接 `pinshuo_core` 和 Fcitx5Core。F1 加输入法时:
  - 把 `src/pinshuo.conf.in` 的 `Category` 改为 `InputMethod`,并补 `inputmethod/` 配置;
  - 在 `CMakeLists.txt` 的 `add_library(pinshuo ...)` 里加源文件。
- 测试:新测试在 `tests/` 里加源文件,在 `CMakeLists.txt` 里加 `add_executable`;在 `run-in-container.sh` 的 `case` 里把 `pinyin` 或 `voice` 换成真正的运行逻辑。假 Gateway 可在 `fake-gateway.*` 里追加其他 rpc 的应答。

## 设计决定和原因

- **`pinshuo_core` 是共享库,不是静态库。** 生成的 `client.proto` 在加载时注册到 protobuf 的全局描述符池。如果插件和测试进程各自静态链接一份,同一个文件会被注册两次,进程直接中止。
- **`Category=Module`(F0 阶段)。** 设成 `InputMethod` 时,fcitx5 会走输入法加载流程,而这个骨架还没有输入法,于是在 `loadDynamicEntries` 里段错误。F1 加输入法后再改。
- **protobuf 用 3.19.x(`protobuf3-*`)。** Fedora 45 的 `grpc-devel`、`grpc-plugins` 是 1.48.4,与 protobuf 3 绑定,和现行 protobuf 33.x 装不进同一个事务。gRPC 本身不变(决策 0002)。
- **`--network=none` 运行测试。** 测试只走 unix socket 和回环地址,运行时不需要网络。

## 容器

镜像 `pinshuo-fcitx5-test` 由 `Containerfile` 构建,`run-in-container.sh` 每次都调用 `podman build`,靠层缓存加速。
首次构建要下载 Fedora 包。
