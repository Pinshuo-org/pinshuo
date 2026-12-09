# 假后端(`pinshuo-backend-fake`)

实现 `protocol/engine/engine.proto` 的 `EngineService`。拼音和语音都是确定性的假引擎,
可注入延迟、失败和断开。供 Gateway、探测工具、容器端到端测试和 fcitx5 测试使用。

它不连接真实输入法,也不做任何识别。所有结果由固定词表和配置决定,同样的输入永远得到同样的输出。

## 构建和测试

```bash
cd repos/pinshuo
cargo test -p pinshuo-backend-fake --test contract   # 契约测试(门禁)
cargo build -p pinshuo-backend-fake --bins           # 命令行二进制
```

契约测试通过进程内 gRPC 客户端对真的服务调用,经回环 TCP 和 Unix socket 两种传输,
并且通过二进制的命令行运行。

## 库 API

```rust
use pinshuo_backend_fake::{start, FakeConfig, Faults, ListenAddr};

let mut config = FakeConfig::default();          // 拼音和语音都声明,健康就绪
config.faults = Faults {
    delay: std::time::Duration::from_millis(30), // 每个 RPC 先等 30 毫秒
    ..Faults::default()
};
let server = start("tcp:127.0.0.1:0".parse::<ListenAddr>()?, config).await?;
let actual = server.addr().clone();              // 端口 0 时这里是系统分配的端口
server.shutdown().await?;                        // 关闭并等待结束;Unix socket 文件被删除
```

- `start` 只在当前 tokio 运行时里启动服务,返回 `FakeServer`。丢弃句柄会请求关闭。
- `wait_closed` 等服务自行结束,例如故障注入的断开时间到了。
- 配置无效(没有能力、最终文字为空、监听地址不合法、Unix socket 路径已存在)时 `start` 直接返回错误。

## 命令行

```bash
pinshuo-backend-fake --listen unix:/run/pinshuo/fake.sock
pinshuo-backend-fake --listen tcp:127.0.0.1:50051 --capability speech --delay-ms 20
```

| 参数 | 含义 | 缺省 |
| --- | --- | --- |
| `--listen ADDR` | 必填。`unix:/绝对路径` 或 `tcp:127.0.0.1:端口`(只允许回环地址) | 无 |
| `--engine-id ID` | 引擎标识 | `fake` |
| `--capability CAP` | `pinyin`、`speech`,逗号分隔或重复给出 | 两项都声明 |
| `--health STATE` | `ready`、`degraded`、`unavailable` | `ready` |
| `--health-detail TEXT` | 健康状态的简短说明 | 空 |
| `--delay-ms MS` | 每个 RPC 固定延迟 | 0 |
| `--fail-after-calls N` | 第 N 次调用之后的调用返回 gRPC `UNAVAILABLE` | 不失败 |
| `--engine-unavailable` | 会话类 RPC 返回 `ENGINE_UNAVAILABLE`,健康报告不可用 | 关 |
| `--disconnect-after-ms MS` | 启动后经过这么久就关闭监听和全部连接 | 不断开 |
| `--speech-final-text TEXT` | 松开后最终返回的文字(固定不变) | `你好` |
| `--speech-no-speech` | 无语音:松开后直接返回 `no_speech` | 关 |
| `--speech-pending-polls N` | 松开前后先返回 pending 的轮询次数 | 1 |
| `--speech-draft-count N` | pending 之后返回的草稿次数 | 2 |

退出码:`0` 正常结束(Ctrl-C,或按配置断开);`2` 参数或取值无效,未启动;`1` 启动或运行失败。
取值无效时直接报错,不静默改用默认值,也不回退到别的传输。

## 监听地址

- `unix:/路径`:路径必须是绝对路径,父目录必须存在,路径本身必须不存在。
  关闭时删除 socket 文件。已存在的路径不会被覆盖。
- `tcp:127.0.0.1:端口`:只接受回环地址。端口 0 由系统分配。

## 能力与互斥

- 能力声明含所选的能力(`feature.pinshuo.dev/pinyin`、`feature.pinshuo.dev/speech`);两项都声明时再声明 `feature.pinshuo.dev/exclusive`;`--speech-level`、`--vocabulary`、读深分别对应 `speech-level`、`vocabulary`、`candidate-depth`;标签 `pinshuo.dev/kind` 为 `fake`;`protocol.major` 为 1。
- 拼音和语音共用一个引擎:同一时间只有一个拼音组合或一个语音会话。
  冲突返回协议里的业务错误码(`ENGINE_HELD_BY_PINYIN`、`ENGINE_HELD_BY_SPEECH`、
  `SESSION_SPEECH_IN_PROGRESS`),不是 gRPC 传输错误。
- 未声明的能力被调用时返回 gRPC `UNIMPLEMENTED`。

## 拼音

固定词表在 `src/lexicon.rs`。`shi` 有 14 个候选,用于测试每页 5 个的翻页;`nihao` 等多音节词条和
前缀词条(`ni`)让部分上屏可测。

按键(Windows 虚拟键码):

| 按键 | 结果 |
| --- | --- |
| 字母 `A`–`Z`(`0x41`–`0x5A`) | 追加小写字母到组合,重新生成候选,返回 `COMPOSING` |
| 退格 `0x08` | 删除最后一个字母;删空后组合结束,返回 `CANCELLED` |
| Esc `0x1B` | 清空组合,返回 `CANCELLED`,不提交文本 |
| 空格 `0x20`、数字 `0x31`–`0x39`、PgUp `0x21`、PgDn `0x22` | 组合中返回 `UNHANDLED`:选词走 `PinyinSelect`,翻页由 Gateway 做 |
| 其他键,或带 Ctrl、Alt、Meta 修饰的键 | `UNHANDLED` |

约定(Gateway 必须遵守):

- 候选是全表(`CandidateList.texts`),`page_size` 默认 5。引擎不记页,第二页的第一个候选下标是 5。
- 选词用 `PinyinSelect`:`snapshot` 取最近一次候选的快照,`index` 是全表下标,`select_key` 说明是空格还是数字。
  快照过期返回 `STALE_SNAPSHOT`,下标越界返回 `INVALID_CANDIDATE`。
- 部分上屏:`code` 为 `COMMITTED`,`commit_text` 是上屏的文字,`preedit` 是剩余拼音,
  候选按剩余拼音重新生成,并带新的快照。整段上屏后 `preedit` 为空,没有候选。
- `PinyinReset` 清空该会话的组合并使其快照失效。其他会话的组合不受影响。
- 候选页大小只允许 0(默认 5)到 9,其他值返回 `INVALID_REQUEST`。键码不在 1 到 254 返回 `INVALID_KEY`。

## 语音

按住说话的状态机:

1. `SpeechPress`:开始录音。同一会话的拼音组合被清空;其他会话的拼音组合返回 `ENGINE_HELD_BY_PINYIN`。
2. `SpeechPoll`(录音中):返回 `pending`。
3. `SpeechRelease`:松开,开始等待识别。
4. `SpeechPoll`(松开后):先返回 `pending_polls` 次 `pending`;之后返回 `draft_count` 次草稿,
   每次是最终文字更长的前缀;之后返回 `final`,可以重复返回。
5. `SpeechAck`:只有在 `final` 之后才能确认(否则 `FINAL_NOT_READY`),确认后会话结束,引擎释放。

其他情形:

- `no_speech`(`--speech-no-speech`):pending 之后直接返回 `no_speech`,会话在这次轮询后结束,不需要 ack。
- `SpeechCancel`:随时可以取消,丢弃草稿和结果,引擎释放。会话不存在时返回 `UNKNOWN_SESSION`。
- 不属于该会话的请求一律返回 `UNKNOWN_SESSION`。

识别文字不写入日志。引擎不打日志;`SpeechConfig` 的调试输出只给出字数,不给出文字。

## 健康

- `--health ready`:`READY`,原因 `NONE`。
- `--health degraded`:`DEGRADED`,原因 `SLOW_RESPONSE`。
- `--health unavailable`:`UNAVAILABLE`,原因 `FAILED`。
- `--engine-unavailable` 时健康也报告 `UNAVAILABLE`(原因 `FAILED`),与会话类 RPC 的行为一致。
- 说明文字来自 `--health-detail`,不含识别文字。

## 故障注入

| 注入 | 行为 | 测试 |
| --- | --- | --- |
| 固定延迟 | 每个 RPC 处理前等待 `delay`,测得延迟不小于注入值 | `fixed_delay_is_applied_to_every_rpc` |
| 第 N 次后失败 | 计数针对**所有** RPC,从 1 开始。第 1 到 N 次正常,之后的每次返回 gRPC `UNAVAILABLE` | `failure_after_n_calls_returns_unavailable_from_call_n_plus_one` |
| 引擎不可用 | 会话类 RPC 返回业务错误 `ENGINE_UNAVAILABLE`,能力声明和健康检查仍可调用 | `engine_unavailable_is_a_business_error_and_health_reports_unavailable` |
| 启动后断开 | 到时间后关闭监听和全部连接,之后新连接失败 | `service_disconnects_after_configured_time` |

库 API 用 `Faults` 结构体设置,命令行用上面的参数设置,两者等价。

## 目录

- `src/config.rs`:配置结构体和校验。
- `src/engine.rs`:拼音组合和语音会话的状态机(同步、确定,不做 I/O)。
- `src/lexicon.rs`:固定词表和候选生成。
- `src/service.rs`:gRPC 服务层和故障注入的执行点。
- `src/server.rs`:监听地址、启动、关闭和断开。
- `src/main.rs`:命令行。
- `tests/contract.rs`:契约测试。
