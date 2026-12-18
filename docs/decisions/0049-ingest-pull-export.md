# 0049 决策事件导出:Gateway 内存缓冲加拉取服务,收集服务在另一个容器里来取

状态:已接受(2026-12-17)。改写 0001 第 5 条(外发出口由"推"改为"拉")和 0002 里"`protocol/ingest/` 暂不定"(定为 gRPC)。
0001、0002 的正文不动。补充 0022、0032、0037 里"外发出口不得默认带上……"的几句:外发出口现在存在了,默认关闭,开启后的内容范围见第 5 条。

## 背景

0001 预留了一个外发出口:Gateway 把数据异步、单向发给以后的 Reducer,再发给历史汇总、AI 学习、数据统计等记录中心。现在要做这条链路的前半段:
先定数据协议(拼音部分、语音部分、最后的选取结果和选取内容),再由一个收集服务把数据收下来,交给另一个容器里的处理流程和页面。

0001 写的是 Gateway "发出去"。发出去意味着 Gateway 要知道下游在哪、要处理下游不在线时的重试和积压,而 `AGENTS.md` 的约定是下游慢或不在线不能拖慢候选返回。
让 Gateway 只在自己的内存里放一个小缓冲,由收集服务来取,这些问题就不属于 Gateway 了。

## 决定

1. **拉取,不推送。** Gateway 只提供一个服务 `pinshuo.ingest.v1.ExportService`,不主动连任何下游。收集服务自己记游标、自己决定多久来取一次。
   Gateway 不等确认,也不关心有没有人来取。
2. **事件先进内存里的有界环形缓冲。** 条数(`export_buffer_events`,缺省 5000,范围 100 到 1000000)和字节数(`export_buffer_bytes`,缺省 16 MiB,范围 1 MiB 到 1 GiB)任一超限,就覆盖最旧的,累计覆盖数记在 `dropped_total`。
   写入是一把短持有的互斥锁加一次追加,不阻塞、不失败,所以不会拖慢输入。读取不删除事件。
3. **协议 `protocol/ingest/ingest.proto`,gRPC。** 只有一个一元 RPC `Pull(boot_id, after_seq, max_events, wait_ms)`,支持长轮询(没有新事件时最多等 `wait_ms`,上限 30 秒;一次最多 1000 条)。
   没有选服务端流:一元调用没有连接状态,游标显式、重试就是再调一次,收集服务重启或慢了都不需要 Gateway 配合。
   演进规则同 `client.proto`;冻结清单测试 `crates/pinshuo-proto/tests/ingest_contract.rs`。
4. **粒度是"一次决策",不记逐键事件。** 事件是 `DecisionEvent`(`seq`、`time_unix_ms` 加一个 `oneof` 载荷):
   - `PinyinDecision`:选词时的预编辑字母、上屏的文字、消耗的字母数、名次、给出它的拼音后端、是不是个人词库补入的、候选列表里的前 10 项(含被选中的)、参与融合的后端数。
   - `SpeechDecision`:各引擎自己的最终文字、上屏的文字、被选中的是哪些引擎、选定方式、人在选择卡上考虑的毫秒数。选定方式 `SpeechSelection`:
     `HUMAN_CONFIRM`(人在选择卡上确认,**这是可信的标签**,0007 第 7 条)、`AUTO_AGREED`(各路一致直接合并)、`AUTO_COUNTDOWN`(倒计时自动选用)、`PICK_LANE`(识别中点了某一路)、`SINGLE_ENGINE`(只有一路结果或只配了一个引擎)。
   - `Correction`:对更早一条决策的补充,有两种:`UNDONE_BY_BACKSPACE`(上屏后紧接着的退格撤销了选词,与个人词库的撤销是同一个判断,0037);`RECHOSEN`(重新打开上一次的选择卡 `SpeechReopenChoice` 并确认了一项,带改选后的文字 `text` 和来源 `chosen_engines`,它替换原决策里上屏的文字)。
     事件写入后不再修改,更正另记一条,指向被更正的 `seq`;下游自己合并。
5. **开启即视为同意,内容不分级。** 配置里写了 `export_listen` 才绑定导出服务、才往缓冲里记事件;不写则一个事件也不产生,行为与没有这个功能时完全相同。写了就视为用户同意收集上面各消息里的全部内容,不再分"元数据"和"内容"两级。
   唯一的例外:输入框类型为 `INPUT_FIELD_KIND_SENSITIVE`(密码框等)的拼音组合不产生事件。这不是隐私分级,是为了不让密码进入收集库;语音没有输入框类型,不受它影响。
   **不在事件里的:** 输入上下文(应用标识、光标前文字,0022)、音频、个人词库的内容(事件只标明某个候选是词库补入的)、会话 id。日志仍然不出现事件内容(只记状态和数量)。
6. **一致性。** 每次 Gateway 启动生成随机的 `boot_id`,`seq` 在其内从 1 起单调递增,`(boot_id, seq)` 是事件的唯一键,收集服务据此去重,至少一次即可。
   请求带来的 `boot_id` 与当前不同(Gateway 重启过,或第一次拉取),Gateway 忽略 `after_seq`,从缓冲最旧的一条开始给,`boot_changed = true`,即使缓冲是空的也立即返回,让收集服务尽快拿到新的 `boot_id`。
   `after_seq` 之前的事件已被覆盖时,`gap` 是漏掉的条数。重启前没取走的事件丢了:这是内存缓冲的代价,0049 接受它。
7. **传输。** 导出服务单独一个监听(`export_listen`),写法同 `listen`:`unix:/绝对路径`(权限 0600)或 `tcp:127.0.0.1:端口`,不能和 `listen` 相同。不和 `ClientService`、`AdminService` 共用监听,权限和暴露面分开。
   绑定失败(被占用、路径已存在、父目录缺失)同前端监听:直接退出,不换地址;失败时撤销已绑定的前端 socket。没有认证,够用的前提是 socket 的 0600 和本机。
8. **部署:这一期收集服务与 Gateway 在同一台机器上。** 同机时用共享目录里的 Unix socket(与 `deploy/` 里其他 socket 同一个目录,`unix:/run/pinshuo/export.sock`),收集服务容器挂同一个目录。
   以后跨机时再改协议和部署(加认证、TLS 或隧道);协议本身是一元拉取,改起来很小。收集服务放在另一个容器里:本仓库只带一个最小的参考实现 `tools/pinshuo-collector/`(拉取、按天写 JSON Lines、记游标,见下面的"收集服务"),处理流程(Reducer)和页面**不在本仓库**,也不建 `reducer/` 目录。收集服务的协议是公开的,换成别的实现不需要改 Gateway。

## 采集点

拼音:`gateway/src/frontend/decision_log.rs` 的 `PinyinSnapshot`,选词前拍快照,上屏成功(`COMMITTED`)后才记。多拼音后端在 `pinyin_multi::select_on_lanes`(数字键、空格、回车选词都经过它,包括词库补入的候选),单后端在 `pinyin::select_on_engine`。
语音:`speech_multi` 里各路一致(`AUTO_AGREED` 或 `SINGLE_ENGINE`)、倒计时到点(`AUTO_COUNTDOWN`)、`SpeechChoose` 确认(`HUMAN_CONFIRM`)、`pick_lane`(`PICK_LANE`);`speech.rs` 里单引擎(`SINGLE_ENGINE`)。重新打开的选择卡上确认(`choose_reopened`)记一条 `RECHOSEN` 更正:每次决策把它的 `seq` 记在 `LastChoice.decision_seq` 上,更正靠它指回原决策;原决策没记下来(导出当时没开)时不记更正。只移动高亮不记。
各处只调用 `decision_log`,没开导出时第一步就返回,连载荷也不构造。

## 收集服务(参考实现)

`tools/pinshuo-collector/`(`pinshuo-collector` 二进制,`Containerfile`,`deploy/compose.yaml` 里 `--profile collector`):
- 长轮询 `Pull`(默认一次 500 条、最多等 20 秒),把事件转成 JSON,追加进 `events-YYYY-MM-DD.jsonl`(按事件时间的 UTC 日期分文件,目录 0700、文件 0600),再把 `{boot_id, after_seq}` 原子写进 `cursor.json`。
- **至少一次**:先写事件并落盘,再写游标。在两步之间崩溃,重启后最后一批会重复,下游按 `(boot_id, seq)` 去重。
- Gateway 重启(`boot_changed`)和缓冲被覆盖(`gap`)各写一行标记(`type` 为 `boot_changed`、`gap`),下游能看见断档。
- 连不上或出错就退避重试(1 秒起,翻倍,最多 30 秒);游标文件损坏或数据目录写不了则退出,不去猜。日志只记条数和状态,不记事件内容。
- 存储选了"按天的 JSONL 文件":没有额外的服务和依赖,后续的处理和页面读文件或自行导入数据库都行。它不做去重、不做查询,那是处理流程的事。

## 状态面板

开了导出,Gateway 的状态流(`WatchStatus` 的 `StatusOverview`)多带一项 `export`(`ExportStatus`,客户端协议新增的可选字段,没开导出和旧的 Gateway 不带):缓冲现存条数和上限、字节数(取整到 1 KiB)和上限、自启动累计记下的条数、累计被覆盖的条数、收集服务有没有拉过、最近 90 秒内有没有拉。
- Gateway 在 `watch_status` 里每 5 秒看一次缓冲(和后端调用统计同一个节拍),内容变了才重发;字节数取整是为了不让每条事件都触发一次重发。收集服务是否"在线"由最近一次 `Pull` 的时刻判断,不需要它做任何事。
- 一路传下去:`client.proto` 的 `StatusOverview.export` → 前端核心的 `status_watcher` 原样放进 `ui.proto` 的 `ServiceOverview.export` → 界面辅助进程 `overview.rs` 在 Gateway 那一行加一句"决策导出 缓冲 123 / 5000 条 · 212 KiB / 16 MiB · 累计 480 条 · 丢弃 3 条 · 收集服务在线" → 面板 `StatusPanelView.qml` 在 Gateway 一站下画出来,托盘提示读到同样的文字。只是展示,不影响整体状态的颜色。
- 丢弃数大于 0 本身不告警:没有收集服务时缓冲写满覆盖旧的是预期行为;看"收集服务在线"和"丢弃"两项一起读。

## 本机部署

`deploy/pinshuo.sh` 管收集服务的生命周期:`gateway.toml` 里写了 `export_listen` 且镜像在(`build collector`)才在 Gateway 之后启动,`down` 先停它。导出 socket 约定叫 `export.sock`,和前端 socket、各后端 socket 在同一个共享目录。自动登记(决策 0029)扫的正是这个目录,所以扫描要和跳过 Gateway 自己的前端 socket 一样跳过导出 socket,否则它会被当成一个后端去探测(`discovery::own_sockets`)。

## 没有做的


- **面板输入(0021、0046、0047)的分段选词没有接采集点,而且在 Gateway 里接不了。** 分段、光标、选择和上屏都由前端保管,Gateway 只回答"这串字母有哪些候选",永远不知道用户最后选了哪个、上屏了什么。要记只能由前端在上屏时报告,即给客户端协议加一个 RPC。
  `ClientService` 有 7 处实现(Gateway 和 fcitx5、TSF 两份假 Gateway、前端核心的测试桩、契约测试),加 RPC 要它们全部同步,其中 TSF 在 Windows 上编译;还要先定"一段"和"整句上屏"哪个算一次决策。这是一次跨前端的协议改动,不适合顺手做,单独立项。
- **取消、没听到、识别失败的语音和被取消的拼音组合没有记。** 只记有结果的决策。
- **架构图已更新,但还没同步到 `Pinshuo.Docs`。** `docs/architecture/pinshuo-architecture.svg`、`.png` 改好了(决策导出、ingest 协议、收集服务画成已实现);`Pinshuo.Docs` 的 `src/assets/architecture/` 要在那个仓库里复制。
- **评测语料(0032)仍然是它自己的一份本机文件。** 收集服务稳定后可以由事件流取代,现在不动。
- **多个收集服务同时拉取没有专门设计。** 游标由每个消费者自己保管,所以能工作,但缓冲容量要按最慢的算。

## 后果

- Gateway 多了一个依赖 `prost`(只用来算事件的编码长度),和一个条件启动的第二个 gRPC 监听。
- 开了导出,用户的拼音输入和语音识别文字就会出现在缓冲里并能被本机进程读走。0600 的 socket 是唯一的访问控制;`AdminService` 的限制一样。
- 收集服务不在线时,缓冲写满就覆盖旧的,Gateway 的行为不变。长时间没人来取的数据会丢,这是预期的。
- `Core` 多了 `export` 字段,`SessionState` 多了 `last_decision_seq`(给退格撤销记更正),`Choice` 多了 `shown_at`(算人考虑了多久)。

## 验证

- 收集服务:`tools/pinshuo-collector` 的单元测试(地址、JSON、日期、游标、文件权限)和 `tests/collector.rs`(对进程内的假导出服务:按天分文件、断点续拉、Gateway 重启和缺口标记、Gateway 晚起重试、游标损坏退出)。另外手工端到端跑过一遍:真 Gateway(Unix socket 导出)加假拼音后端加收集服务二进制,选词、Gateway 重启(写 `boot_changed` 标记、新 `boot_id` 从 seq 1 起)、Gateway 不在时退避重试、SIGTERM 干净退出;收集服务镜像(11.8 MB)构建成功,容器里用同一个运行目录拉到事件,0600 权限和 `podman stop` 的干净退出都符合预期。镜像构建时 Fedora 镜像站偶尔下载失败,重试或 `--build-arg FEDORA_CACHE=off` 即可。
- 单元测试:`gateway/src/export.rs`(seq 连续、读不删、`boot_id` 变了从头给、覆盖和 `gap`、字节上限、超大事件被丢、长轮询到点返回和有事件立即返回),`config.rs`(默认关闭、取值范围、不能和 `listen` 相同)。
- 契约测试:`crates/pinshuo-proto/tests/ingest_contract.rs`;`client_contract.rs` 冻结了 `ExportStatus` 和 `StatusOverview.export`,`ui_contract.rs` 检查 `ServiceOverview.export` 的往返。
- 状态:`gateway/src/export.rs` 的 `status_reports_occupancy_…`,`gateway/tests/client_status.rs` 的 `export_status`(没开导出不带、开了带占用、收集服务来拉之后变在线),`frontends/core` 的 `status_watcher`(原样传递),界面辅助进程 `overview.rs` 的文字,`tray_tests.rs` 里面板读到同样的文字(只在容器里跑)。
- 集成测试(真 Gateway、真 Unix socket、假后端):`gateway/tests/client_multi_pinyin.rs` 的 `export_rpc`(选词成一条事件、敏感输入框不记且不占 `seq`、退格只记一次更正、游标和 `boot_id`、非法请求回错误分支、长轮询、socket 权限和关闭时删除),
  `gateway/tests/client_multi_speech.rs` 的 `export_rpc`(人确认带各路原文和考虑时间、倒计时标为自动、各路一致标为自动一致、重开选择卡改选记 `RECHOSEN` 更正并指回原决策)。
