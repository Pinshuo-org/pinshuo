# Gateway(`pinshuo-gateway`)

拼说的 Gateway。G1 做后端登记、能力发现、健康检查、超时与降级;G2 在其上加前端 gRPC 服务(`ClientService`):
会话、拼音按键、翻页、选词、重置、能力查询和 SessionEvents 的能力状态推送。语音 RPC 由 G3 替换。

它是库加二进制:`src/lib.rs` 是库 API,`src/main.rs` 是命令行入口。

## 构建和测试

```bash
cd repos/pinshuo
cargo test -p pinshuo-gateway --test backends      # G1 门禁:配置、能力发现、路由、健康(含运行中的变化)、超时、断开与恢复、句柄的连接代数
cargo test -p pinshuo-gateway --test client_pinyin  # G2 门禁:前端 gRPC 服务、拼音会话、隔离、断开释放、reset 与 orphans、传输与监听错误、二进制退出码
cargo build -p pinshuo-gateway --bins              # 命令行二进制
```

测试对象是进程内真的 gRPC 后端:大部分是 `pinshuo-backend-fake` 的库 API(`dev-dependency`),
协议版本不兼容和慢调用用 `tests/backends.rs` 里的最小桩。所有等待都有上限。

## 配置

用 TOML 描述,示例见 `deploy/gateway.example.toml`(每个调节项都写出,与代码里的默认值一致)。

```bash
target/debug/pinshuo-gateway --config deploy/gateway.example.toml
```

- `[gateway] listen`:前端监听地址,`unix:/绝对路径` 或 `tcp:127.0.0.1:端口`(端口不能为 0)。Gateway 在此提供前端 gRPC 服务。
- `[[backend]]`:每个后端一项,`id`(唯一)、`address`(`unix:/绝对路径` 或 `tcp:主机:端口`)、
  以及调节项 `request_timeout_ms`(500)、`connect_timeout_ms`(1000)、`health_interval_ms`(1000)、
  `retry_initial_ms`(200)、`retry_max_ms`(5000)。

规则:必填项缺失、地址格式错、取值越界、后端 id 重复、没有后端、未知字段,都报明确错误。
调节项缺省时使用上面的默认值。

退出码:`0` 正常退出(Ctrl-C,会先释放全部会话);`1` 启动失败(前端地址被占用或 socket 路径已存在、后端声明冲突、服务异常);`2` 命令行或配置无效,未启动。

## 后端登记与能力发现

启动时对每个后端调用 `GetCapabilities`,建立“能力 → 后端”路由表:

- 一个后端可以声明多种能力(豆包后端同时声明拼音和语音),两种都路由到它。
- 每种能力只路由到一个后端。两个后端声明同一能力时,`Gateway::start` 返回 `GatewayError::Conflict`,不静默选一个。
- 启动后某后端才上线并声明了已被占用的能力:两个后端都不路由该能力,状态为冲突(原因 `Conflict`)。
- 协议版本与 Gateway 不兼容(`ENGINE_PROTOCOL_VERSION` 为 1):该后端标为不可用,原因 `ProtocolMismatch`,说明里写出它的版本。
  Gateway 照常启动,之后按退避时间重试发现。
- 后端的声明(`engine_id`、`protocol_version`、`capabilities`、`engine_exclusive`)保存在登记表里,断开后仍保留,供 G2、G3 使用。

## 健康与降级

- 每个后端一个后台任务。连接后周期性调用 `GetHealth`(间隔 `health_interval_ms`)。
- 健康为就绪:能力可用。为降级:能力降级但仍可用(`usable()` 为真),原因来自后端。为不可用:能力不可用。
- 连接、`GetCapabilities`、`GetHealth` 和会话请求都有超时。超时即视为失败(原因 `Timeout`),不无限等待。
- 传输中断、后端不可用时,能力标为不可用(原因 `Unreachable`),后台任务按退避重连,重连后重新发现能力并回到可用。
- 启动时后端不在线,Gateway 仍然启动,该后端的能力显示为不可用,后端上线后自动恢复。
- 这些失败都不会让 Gateway 退出或挂起。

状态的取值与 `protocol/client/client.proto` 的 `ServiceState` 一致(可用、降级、不可用)。
`Capability` 也是按能力分开报告的。`CapabilityStatus::to_client_proto()` 直接转成客户端协议的消息。

## 库 API

```rust
use pinshuo_gateway::{Capability, CallError, Gateway, GatewayConfig};

let config = GatewayConfig::load(path)?;                 // 读取并校验配置
let gateway = Gateway::start(config).await?;             // 登记后端,等每个后端完成第一次尝试

let snapshot = gateway.snapshot();                       // 当前全部状态
let pinyin = snapshot.capability(Capability::Pinyin);    // 状态、原因、说明、路由
let mut updates = gateway.subscribe();                   // tokio watch,changed() 等待变化

let handle = gateway.backend_for(Capability::Pinyin)?;   // 不可用时返回 Err
let mut client = handle.client();                        // 生成的 gRPC 客户端(副本)
let reply = handle.call(client.pinyin_key(request)).await; // 带超时调用;超时或断开会把能力标为不可用
```

- `Gateway` 被丢弃时停止全部后台任务。
- `BackendHandle::call` 对传输层失败(不可用、连接中断、超时)报告给 Gateway,由它标记状态并重连。
  业务错误(例如引擎返回的 `ENGINE_UNAVAILABLE`)在响应里,由调用方解释。
- 句柄只属于取得它时的那一次连接。后端重连后,旧句柄的失败只会影响它自己的那一代连接,不会把新连接标为不可用。

## 前端服务(G2)

`FrontendListener::bind` 绑定 `listen` 地址(回环 TCP 或 Unix socket),`serve(Arc<Gateway>)` 开始提供
`pinshuo.client.v1.ClientService`。`FrontendServer::shutdown()` 先释放全部会话(拼音组合在后端 reset),
再停止服务,宽限期 2 秒,之后删除 socket 文件。

- **会话**:`OpenSession` 分配 32 个十六进制字符的会话标识(读取 `/dev/urandom`),同时作为后端的会话标识。
  会话绑定到打开它的连接:连接断开时,这条连接上的全部会话被释放。`CloseSession` 与之走同一条释放路径。
- **拼音**:`PinyinKey`、`PinyinPage`、`PinyinSelect`、`PinyinReset`。每页 5 个候选(`PAGE_SIZE`),由 Gateway 决定并回显。
  - 高亮不循环:上下越过页边界翻页;翻页后高亮落在新页第一项。PgDn 在末页不变。
  - 数字 1 到 5 选中当前页对应行;该行为空时数字被吞掉,组合不变。数字 0 和 6 到 9 不交给引擎,交还应用。
  - Shift、Ctrl、Alt、Meta 组合键交还应用,不改变组合。没有组合时只有字母开始组合。
  - 候选快照与组合一一对应:快照不一致返回 `STALE_CANDIDATES`,页内下标越界返回 `INVALID_CANDIDATE`。
- **失败**:业务错误放在响应的 error 分支(`ClientError`),不变成 gRPC 状态。传输失败、超时、后端不可用返回
  `CAPABILITY_UNAVAILABLE`,并丢弃该会话的组合。之后的拼音调用前先 reset 后端(`needs_reset`);
  reset 失败的会话进入 orphans,在下一次任何拼音后端调用之前重试。
- **能力查询**:`GetCapabilities` 返回 Gateway 当前的全部能力状态。
- **SessionEvents**:开流时推送两种能力的全量状态,之后只推变化;序号从 1 开始、同一流内连续。
  会话释放时流结束。未知或已关闭的会话:流里只推一个 `speech_error`(`UNKNOWN_SESSION`),然后结束
  (协议没有通用错误分支,这是 master 接受的约定)。
- **语音**:`SpeechPress`、`SpeechRelease`、`SpeechCancel` 返回 gRPC `UNIMPLEMENTED`,由 G3 替换。
- **协议的一处扩展**:`CandidatePage.highlight_in_page`(字段 7,高亮项在当前页内的下标)。
  这是 G2 经 master 批准加入的可选字段,契约测试 `FROZEN_FIELDS` 已登记。

## 隐私

日志和错误信息只包含状态、地址、能力名、错误码和后端标识,不包含识别文字或拼音内容。
后端返回的 gRPC 消息文字不被记录,只保留状态码。

## 目录

- `src/config.rs`:TOML 配置、默认值和校验。
- `src/status.rs`:对外的状态模型(能力、状态、原因、快照)和到客户端协议的转换。
- `src/route.rs`:路由和能力状态的计算(纯函数,规则见文件头注释)。
- `src/backend.rs`:单个后端的连接、能力发现、健康检查和退避重连。
- `src/gateway.rs`:`Gateway` 句柄、登记表、`BackendHandle`。
- `src/error.rs`:错误类型。
- `src/frontend/`:前端 gRPC 服务。`transport.rs` 绑定和接受连接,`service.rs` 实现 `ClientService`,
  `session.rs` 会话表与释放,`pinyin.rs` 拼音组合与翻页,`events.rs` SessionEvents 流,`error.rs` 业务错误。
- `src/main.rs`:命令行入口。
- `tests/backends.rs`:G1 门禁测试。
- `tests/client_pinyin.rs`:G2 门禁测试,包括两个桩引擎测试(needs_reset、orphans)和三个二进制测试。
