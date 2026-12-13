# Gateway(`pinshuo-gateway`)

拼说的 Gateway。G1 做后端登记、能力发现、健康检查、超时与降级;G2 在其上加前端 gRPC 服务(`ClientService`):
会话、拼音按键、翻页、选词、重置、能力查询和 SessionEvents 的能力状态推送;G3 加上语音会话(按住、松开、取消)、
拼音与语音的合并上屏,以及经 SessionEvents 推送的语音事件。

它是库加二进制:`src/lib.rs` 是库 API,`src/main.rs` 是命令行入口。

## 构建和测试

```bash
cd repos/pinshuo
cargo test -p pinshuo-gateway --test backends      # G1 门禁:配置、能力发现、路由、健康(含运行中的变化)、超时、断开与恢复、句柄的连接代数
cargo test -p pinshuo-gateway --test client_pinyin  # G2 门禁:前端 gRPC 服务、拼音会话、隔离、断开释放、reset 与 orphans、传输与监听错误、二进制退出码
cargo test -p pinshuo-gateway --test client_voice   # G3 门禁:语音会话、合并上屏、引擎占用冲突、降级与不可用、静默重启、超时、取消与确认的调用顺序
cargo build -p pinshuo-gateway --bins              # 命令行二进制
```

## 容器

构建上下文是仓库根 `repos/pinshuo`,使用 rootless podman:

```bash
cd repos/pinshuo
podman build -f gateway/Containerfile -t pinshuo-gateway:local .
podman run --rm pinshuo-gateway:local --help
```

- 构建阶段用 `rust:1-bookworm`,二进制用 `--profile container` 构建(去符号、LTO,见根 `Cargo.toml`)。运行镜像从 `scratch` 起:用 `fedora:45` 的 `dnf --installroot` 只装 `glibc`、`libgcc`,以非 root 用户 `pinshuo`(uid 1000)运行,镜像约 12 MB(之前约 210 MB);里面没有 shell,`podman exec <容器> sh` 用不了。两个基础镜像可用 `--build-arg BUILDER_IMAGE=...`、`--build-arg RUNTIME_IMAGE=...` 覆盖。
- 镜像内含 `/etc/pinshuo/gateway.toml`(复制自 `deploy/gateway.example.toml`),并默认使用 `--config /etc/pinshuo/gateway.toml`。运行时挂载自己的配置与 `/run/pinshuo` 目录即可覆盖。
- 容器 `STOPSIGNAL` 为 `SIGINT`,与命令行入口的信号处理一致:正常停止时会先释放会话再删除 `gateway.sock`。
- 完整编排见 `deploy/`。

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
- `[gateway] speech_final_timeout_ms`(10000,G3):松开语音之后等待最终结果的上限。超时后推出 `speech_error`
  (`CAPABILITY_UNAVAILABLE`,说明"语音识别超时,未得到最终结果"),然后 ENDED,取消先到达引擎。
  时长校验与其他时长项相同。
- `[gateway] speech_engines`(空,决策 0007):多引擎语音。列出要同时识别的语音后端 id,顺序即优先级;
  两个以上时按住说话会同时按下这些引擎,一致就合并上屏,不一致出选择卡;一个是只用它;不写按能力声明自动选。
  id 必须是已登记的后端且不重复;列出的后端不要求有拼音。
- `[gateway] pinyin_engines`(空,决策 0009):多拼音后端。列出要同时使用的拼音后端 id,顺序即优先级;
  两个以上时每次按键同时问这些后端,候选按名次融合(RRF),第一项由第一个后端锚定;一个是只用它;
  不写按能力声明自动选。id 必须是已登记的后端且不重复。
- `[gateway] pinyin_lane_wait_ms`(150):多拼音后端里次要后端的等待时间(毫秒),必须在 1 到上限之间。
  超时的那一路退出本段组合,下一段组合开始前重置并重新加入;第一个后端不受它限制。
- `[gateway] speech_choice_wait_ms`(不写):选择卡的倒计时。不写时 3 秒加 1.4·log2(不同字数),最多 10 秒;
  写 0 不倒计时;其余值为固定毫秒数。
- `[gateway] speech_straggler_wait_ms`(4000):多引擎语音里,第一个引擎给出最终结果后,再等其余引擎的时间。
  到点还没出结果的那一路记为失败,其余照常汇总,免得一个卡住的引擎把选择卡拖到 `speech_final_timeout_ms`;
  写 0 则一直等到所有引擎都有结果或总超时。
- `[gateway] speech_history`(不写):多引擎选择记录文件,界面"选中率 近 90 天"条的数据来源。人在选择卡上确认一项
  (数字键、回车、点击;倒计时自动选用不算)就追加一行,记下卡上每个有最终文字的引擎有没有被选中;**只有次数和类别,
  没有识别出的文字**。条里只列这一段里按下成功(已启动)的引擎,没启动的不列。读取时只数最近 90 天,文件超过 256 KiB 时追加会顺带整理掉窗口外和读不懂的行。
  不写:`$XDG_DATA_HOME/pinshuo/speech-history.jsonl`(没有就用 `$HOME/.local/share/pinshuo/...`);写 `"off"` 关闭。
  文件缺失、行损坏、别的版本的行一律跳过;写失败只在日志里记一句,不影响语音。结果以 `EngineRecord` 放进每份
  `SpeechLanes` 和 `SpeechChoice`(每个配置的引擎一项;一次记录都没有时为空)。

- `[gateway] vocabulary_dir`(不写,决策 0008):词表目录,里面 `voice-terms/*.txt`(每行 `正确写法 | 误识别写法`)和
  `hotwords/*.txt`(每行 `词 拼音`)。不写:`$XDG_DATA_HOME/pinshuo/vocabulary`(没有就用 `$HOME/.local/share/pinshuo/vocabulary`),
  它不存在而台阶输入法的 `…/taijie-ime/vocabulary` 存在时读台阶的;写 `"off"` 关闭。文件改了下一段语音就生效。
  Gateway 用它做两件事:识别结果的本地替换(见 `voice_correction`),和把词表整表下发给声明了特性 `feature.pinshuo.dev/vocabulary` 的后端
  (`SetVocabulary`;连接上先发一次,之后内容变了再发,发失败 10 秒后再试)。日志只记数量,不记词表内容。
- `[gateway] voice_correction`(true):识别结果出来后,按词表把误识别写法替换成正确写法,并让含术语的结果在选择卡上靠前。
  只作用在最终文字上,草稿不动;只在本地,不向引擎提交;自动选用的规则不变。设为 `false` 只关这一项,词表仍会下发给后端。

规则:必填项缺失、地址格式错、取值越界、后端 id 重复、没有后端、未知字段,都报明确错误。
调节项缺省时使用上面的默认值。

退出码:`0` 正常退出(Ctrl-C,会先释放全部会话);`1` 启动失败(前端地址被占用或 socket 路径已存在、后端声明冲突、服务异常);`2` 命令行或配置无效,未启动。

## 后端登记与能力发现

启动时对每个后端调用 `GetCapabilities`,建立“能力 → 后端”路由表:

- 一个后端可以声明多种能力(例如同时声明拼音和语音),两种都路由到它。
- 每种能力只路由到一个后端。两个后端声明同一能力时,`Gateway::start` 返回 `GatewayError::Conflict`,不静默选一个。
- 启动后某后端才上线并声明了已被占用的能力:两个后端都不路由该能力,状态为冲突(原因 `Conflict`)。
- 协议版本与 Gateway 不兼容(`ENGINE_PROTOCOL_MAJOR` 为 1,只比较主版本):该后端标为不可用,原因 `ProtocolMismatch`,说明里写出它的版本。
  Gateway 照常启动,之后按退避时间重试发现。
- 后端的声明(`engine_id`、`engine_version`、协议版本、标签、注解;`BackendStatus` 里原样保留,包括 Gateway 不认识的键)保存在登记表里,断开后仍保留。
  用到的只有已登记的特性;不认识的键和修订号忽略,不拒绝后端(Gateway 对声明宽松,严格检查是 `tools/pinshuo-probe` 的事)。
- 每次连上后端,日志里记一行:后端 id、引擎、版本、协议、标签和特性;声明不合规范或可疑(没有前缀的键、保留域名下拼错的键、特性依赖不满足)时再各记一行。
  日志里只有标识、版本和键,没有识别文字和输入内容。声明的规范见 `protocol/engine/features.md`。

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
- **语音(G3)**:`SpeechPress`、`SpeechRelease`、`SpeechCancel` 是一元 RPC,只返回能否接受。草稿、最终结果、
  无语音、阶段(`LISTENING`、`RECOGNIZING`、`ENDED`)和语音错误都经 SessionEvents 推送,序号与其他事件连续。
  - **按住**:同一会话已在语音中返回 `SPEECH_IN_PROGRESS`;拼音组合非空返回 `PINYIN_COMPOSING`,组合保留;
    没有事件流返回 `INVALID_REQUEST`;引擎被占用返回 `ENGINE_BUSY`。失败时双方的状态都不变。
  - **松开**:没有进行中的语音返回 `NOT_IN_SPEECH`。松开前先经 GetHealth 探测一次,让静默重启的连接先重建。
    连接已变则返回 `CAPABILITY_UNAVAILABLE`("语音会话已丢失,请重新按下"),段以 ENDED 结束。
  - **识别**:松开后后台轮询后端。草稿去重后推送。最终结果只推一次,然后经 SpeechAck 确认,再经收尾(见下面)推 ENDED。
    无语音推出 `no_speech` 然后经收尾推 ENDED(后端已结束会话,收尾的取消答复为会话不存在,按已释放处理)。
    超时见上面的 `speech_final_timeout_ms`。轮询回复为空(没有结果)时,段以 `INTERNAL` 错误
    "后端没有返回结果" 结束,同样经收尾。
  - **取消**:幂等。没有语音时直接成功;进行中的段以 ENDED 结束,引擎释放。
  - **重新打开上一次的选择卡**(`SpeechReopenChoice`,决策 0030):Gateway 保存最近一次各引擎的原始结果(`Core::last_choice`,跨会话,一路一项不合并,各路一致也保存);只有一路有结果时清除。重新打开先结束进行中的段(推 ENDED),再推新的 `SpeechChoice`(没有倒计时,`SessionState::reopened`,不碰引擎);确认只推 `SpeechFinal` 和 ENDED,不写选中率记录。没有可打开的返回 `NO_PREVIOUS_CHOICE`。
  - **拼音与语音互斥(合并上屏)**:语音段进行中,拼音按键、翻页、选词返回 `SPEECH_IN_PROGRESS`;重置允许,不结束语音。
    段结束(ENDED)之后拼音恢复。同一会话内拼音和语音交替进行,组合不会被语音丢弃。
  - **释放**:CloseSession、前端连接断开时,语音段随之释放(取消到达引擎)。CloseSession 与收尾共用同一个后端步骤。
  - **前端断开事件流**(连接还在,会话还在):没有接收方的段无法完成,事件流断开时段结束并取消(经收尾);
    此后要重新打开事件流才能再按下(没有事件流时按下返回 `INVALID_REQUEST`)。
  - **连接丢失**(后端断开、重启、换代):语音段丢失,推 `speech_error`(`CAPABILITY_UNAVAILABLE`)然后 ENDED。
    与拼音组合丢失同一套机制:事件流在能力快照变化时检查,不依赖前端的下一次调用。
- **多拼音后端(`pinyin_engines` 两个以上)**:`frontend/pinyin_multi.rs` 和 `frontend/pinyin_merge.rs`,单后端路径不受影响。
  - 字母、退格、Esc 并发发给组合里的每一路;空格、数字、翻页、上下键只在 Gateway 里处理,规则与单后端相同。
  - 融合是加权 RRF 加首位锚定(规则写在 `pinyin_merge.rs` 的文件头和决策 0009);前端看到的快照号由 Gateway 分配。
  - 选词在来源后端上执行,没有这个候选的后端重置并重放剩余拼音;某一路断开、超时或不一致时退出,其余继续,
    一路也不剩才丢弃组合(`CAPABILITY_UNAVAILABLE`)。
  - 各后端的预编辑写法可以不同(带撇号或不带):比对只看字母,`consumed_lens` 换算成字母数,重放只发字母;
    展示给前端的预编辑是锚定后端自己的写法。
  - 事件流不检查多拼音后端的连接,组合丢失在下一次调用时发现。
- **多引擎语音(`speech_engines` 两个以上)**:`frontend/speech_multi.rs`,单引擎路径不受影响。
  - 按住对每个引擎同时发 SpeechPress,失败的那一路标为 `FAILED`,其余照常(全部失败才返回错误);
    松开同时发 SpeechRelease;每路各有一个轮询任务,录音期间读草稿,松开后读最终结果。
  - `SessionEvents` 多出 `speech_lanes`(各路状态与文字的全量快照,有变化才推)和 `speech_choice`。
  - 全部通道结束后:没有文字推 `no_speech`(或全部失败时推语音错误);归并后只有一种文字,直接推 `final_result`
    (合并规则见 `frontend/speech_merge.rs` 和决策 0007);两种以上推 `speech_choice`(含高亮、倒计时、不同处数量)。
  - `SpeechChoose` RPC:`MOVE` 移动高亮并停止倒计时(Gateway 回推 `speech_choice`),`CONFIRM` 确认一项并推 `final_result`;
    `index` 越界返回 `INVALID_REQUEST`;没有这次选择或 `choice_id` 过期返回 `UNKNOWN_SESSION`。
    倒计时到点没有操作,Gateway 自动选 `auto_index`(优先级最高的引擎的那一项)。Esc 用 `SpeechCancel`。
  - 收尾对每一路各取消一次;取消失败的那一路记入待取消清单,下次调用前补做。
  - 能力状态:列出的引擎全部可用为 `AVAILABLE`,部分可用为 `DEGRADED`,都不可用为 `UNAVAILABLE`。
  - 每次按下的引擎偏好(`SpeechPressRequest.speech_engines`):取配置与偏好的交集,保持配置顺序;本段只用这些引擎。
    交集为空时忽略偏好、用全部配置的引擎(stderr 记一行警告);单引擎配置忽略偏好。规则见决策 0007 的补充一节。
  - 测试:`cargo test -p pinshuo-gateway --test client_multi_speech`(合并、选择、MOVE、倒计时、失败的一路、取消,
    以及偏好收窄、单个引擎、交集为空回退、无偏好、自动选用)。
- **收尾与 ENDED 的语义(G3 调优 1)**:
  - 所有结束语音段的路径都经过同一个函数 `speech::end_segment`:正常结束、超时、取消、无语音、连接变化
    (能力快照或松开时的探测)、轮询回复为空、前端断开事件流,以及 CloseSession 的释放(共用 `release_on_engine`)。
  - 收尾在推 ENDED 之前对引擎做一次取消,用当前连接取得句柄(经 `backend_for`)。等后端可达的上限是 1 秒
    (覆盖静默重启时的重连)。在这 1 秒之内,调用没有到达后端(比如连接刚断开、网关还拿着旧句柄)时会重试;
    后端明确拒绝时不重试。取消的调用本身受后端的请求超时限制。
  - 取消成功,或后端明确报告会话不存在(`UNKNOWN_SESSION`),都算已释放。正常结束时确认之后的取消就是后一种情况。
  - **ENDED 的语义:后端可达时 ENDED 之后引擎已释放。** 客户端收到 ENDED 就可以在另一会话按下。
  - 取消失败或超时(比如后端真的不可用)时记为待取消,段仍然结束,前端不会卡在语音状态。
    **后端不可用时 ENDED 可能先于引擎释放,下一次调用前补做取消。** "下一次调用"包括语音的按下、取消、释放,
    以及拼音的任何调用(拼音经 `live` 补做,不等后端重连)。
  - 拼音的 RPC 进入 `live` 时对拼音后端发一次 GetHealth 探测(确认传输连接,与 G2 相同)。语音中拼音按键仍会发出
    这次 GetHealth,但按键、翻页、选词本身不转发给引擎(它们返回 `SPEECH_IN_PROGRESS`)。这一点是 master 接受的,
    测试 `pinyin_key_during_speech_is_rejected_before_the_engine_is_asked` 检查的是按键没有到达引擎。
  - **引擎占用冲突**:`ENGINE_HELD_BY_PINYIN` 和 `ENGINE_HELD_BY_SPEECH` 都转为 `ENGINE_BUSY`,冲突的一方的组合和段不变,
    另一会话的组合和段也不受影响。
- **G3 的声明选择**(列在这里,master 可以改):
  - 开始语音要求事件流已打开(结果只经 SessionEvents 送达)。没有流时返回 `INVALID_REQUEST`。
  - Cancel 在本地段已结束时即成功,即使后端拒绝取消。失败的取消记为待取消,在下一次语音、取消、释放或拼音调用之前补做。
  - 正常结束也在 ENDED 之前取消一次(确认之后的取消答复为会话不存在,按已释放处理)。这是为了让所有结束路径走同一个收尾;
    代价是多一次本地的 RPC。G3 初版是正常结束不取消,调优 1 改为现在的做法。
  - 后端不可用时 ENDED 可能先于引擎释放,下一次调用前补做取消(见"收尾与 ENDED 的语义")。
  - 松开时探测发现连接已变,RPC 返回 `CAPABILITY_UNAVAILABLE`,ENDED 随后推出,不另推 `speech_error`(RPC 已告知)。
  - 识别中丢失时,事件流的说明可能是"语音会话已丢失"或"语音能力不可用",取决于识别轮询和能力快照变化谁先发现。
    错误码都是 `CAPABILITY_UNAVAILABLE`,段都以 ENDED 结束。
  - 拼音按键、翻页、选词在语音中返回 `SPEECH_IN_PROGRESS`(客户端协议对该码的注释是"拼音请求被拒绝"),不返回 `UNHANDLED`。
  - 重置在语音中允许。
  - 语音错误的说明都是固定文字,不含识别文字。后端返回的说明文字不转发,只映射为上面的错误码。
- **协议的一处扩展**:`CandidatePage.highlight_in_page`(字段 7,高亮项在当前页内的下标)。
  这是 G2 经 master 批准加入的可选字段,契约测试 `FROZEN_FIELDS` 已登记。

## 隐私

日志和错误信息只包含状态、地址、能力名、错误码和后端标识,不包含识别文字或拼音内容。
后端返回的 gRPC 消息文字不被记录,只保留状态码。语音的识别文字只在内存中传递和推送,不写日志;
语音错误的说明都是固定文字。

## 目录

- `src/config.rs`:TOML 配置、默认值和校验。
- `src/status.rs`:对外的状态模型(能力、状态、原因、快照)和到客户端协议的转换。
- `src/route.rs`:路由和能力状态的计算(纯函数,规则见文件头注释)。
- `src/backend.rs`:单个后端的连接、能力发现、健康检查和退避重连。
- `src/gateway.rs`:`Gateway` 句柄、登记表、`BackendHandle`。
- `src/error.rs`:错误类型。
- `src/frontend/`:前端 gRPC 服务。`transport.rs` 绑定和接受连接,`service.rs` 实现 `ClientService`,
  `session.rs` 会话表与释放,`pinyin.rs` 拼音组合与翻页,`speech.rs` 语音段(按住、松开、识别、取消、连接丢失),
  `events.rs` SessionEvents 流,`error.rs` 业务错误。
- `src/main.rs`:命令行入口。
- `tests/backends.rs`:G1 门禁测试。
- `tests/client_pinyin.rs`:G2 门禁测试,包括两个桩引擎测试(needs_reset、orphans)和三个二进制测试。
  G3 改动了一条 G2 测试:`speech_rpcs_are_unimplemented_until_g3` 断言语音 RPC 返回 UNIMPLEMENTED,G3 替换为
  `speech_rpcs_reject_unknown_sessions_with_client_errors`,断言未知会话返回业务错误(`UNKNOWN_SESSION`),空会话标识返回
  `INVALID_REQUEST`,且两者都不是 gRPC 错误。
- `tests/client_voice.rs`:G3 门禁测试。假后端的完整流程(事件顺序、引擎释放、无语音)、合并上屏、拼音与语音交替、
  两会话争用、语音后端缺失和降级、聆听中与识别中的静默重启;语音桩的调用记录(确认在 ENDED 之前、取消幂等、关闭释放、
  超时后取消先于下一次按下、被拒绝的取消之后补做、松开时连接已变返回丢失)。所有等待都有上限。
