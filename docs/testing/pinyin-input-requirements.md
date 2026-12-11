# 拼音输入的测试要求

这份文档把"超长输入、回滚、退格、回车等各种输入情况下结果符合预期"写成可检查的要求,并指出每条由哪个测试守着。
改拼音相关代码时,先看对应的要求有没有被改变;要求变了,先改这里,再改测试。

"暂存区"指用户已经敲下、还没上屏的内容:同步路径里是 Gateway 返回的预编辑和候选页,流式分段输入(决策 0021)里是前端本地的分段列表。
"预测效果"指系统替用户做的猜测:首选候选、候选排序、流式解析给每一段选中的文字,以及输入上下文对候选的重排(决策 0022)。

## 怎么跑

| 范围 | 命令 |
| --- | --- |
| 前端核心(按键矩阵、模型、长度边界) | `cargo test -p pinshuo-frontend-core --test segmented_keys --test segmented_model --test segmented_limits` |
| 万象后端引擎层(模拟输入法,不需要 librime) | `cargo test -p pinshuo-backend-wanxiang --test engine_model` |
| Gateway 端到端(真 Gateway + 假后端,走 gRPC) | `cargo test -p pinshuo-gateway --test client_pinyin -- long_input rolling_back random_key` |
| 候选重排的性质 | `cargo test -p pinshuo-gateway --lib context` |

以上都在 `.github/workflows/rust.yml` 的整包测试里,不需要单独加进 CI。随机序列的种子固定,失败信息里带种子和到失败为止的全部操作,可以原样复现。

## 要求和对应测试

### K 按键(前端,`frontends/core/tests/segmented_keys.rs`)

| 编号 | 要求 | 测试 |
| --- | --- | --- |
| K1 | 没有组合时只有字母开始组合;退格、回车、Esc、空格、方向键、数字、标点、Tab 全部交还应用,不上屏、不画、不发请求 | `key_matrix`、`keys_without_a_composition_leave_no_trace` |
| K2 | 回车把整个组合一次上屏:有解析结果的段上屏选中的候选,没有的上屏原始字母;尾部空格只是分隔,不上屏 | `key_matrix` |
| K3 | 回车只上屏一次;组合清空后的回车、退格交还应用,输入法不能吞掉应用里的换行和退格 | `a_repeated_enter_commits_once`、`held_backspace_stops_consuming_exactly_when_the_composition_is_empty` |
| K4 | 数字 1 到 5 选当前页对应行,没有那一行就吞掉;0 和 6 到 9 吞掉,组合不变;标点先上屏整个组合再交还按键 | `key_matrix` |
| K5 | 带 Ctrl 的键只有 Ctrl+←、Ctrl+→ 在组合中被接收,其余交还应用且不重画 | `ctrl_combinations` |
| K6 | 长按退格(自动重复几百次):恰好在最后一个字母删掉时结束组合,之后每一次都交还应用 | `held_backspace_stops_consuming_exactly_when_the_composition_is_empty` |

### S 暂存区(前端,`segmented_model.rs`)

| 编号 | 要求 |
| --- | --- |
| S1 | 预编辑里的字母永远等于用户敲下、没删掉的字母,一个不多一个不少;没有解析结果的段显示原始字母 |
| S2 | 一段只要字母变了,旧的解析结果和用户选择立刻作废:界面上不会出现属于别的字母的候选 |
| S3 | 迟到、乱序、重复的解析结果不能改变画面:修订号不是当前的、快照号不更高的一律丢弃 |
| S4 | 回车上屏的文字 = 逐段"选中的候选,没有就是字母";上屏后组合为空,没有残留的请求 |
| S5 | 用户挑过的候选不会因为后到的更新消失 |
| S6 | 请求纪律:字母变了的段恰好发一个新修订的请求并取代还没回来的旧请求;没变的段不重发;段没了就取消它还没回来的请求 |
| S7 | 窗口策略只上屏最前面、已有解析、光标不在其中的段,上屏的文字等于它们显示的文字,已上屏加留在组合里的等于打过的全部 |

测试方法:随机按键序列(字母、空格、退格、Delete、方向键、Ctrl 方向键、Home、End、高亮、翻页、选词、答复、回车、Esc)对拍一个"字母加空格的扁平字符串加光标"的参考模型,
每一步检查上面的不变量。`random_key_sequences_agree_with_the_flat_model` 跑 600 个种子,`long_random_sessions_stay_consistent` 跑 12 个 4000 步的长序列。

### L 长输入

| 编号 | 要求 | 测试 |
| --- | --- | --- |
| L1 | 一段里连续打 1、2、63、64、65、200、1000 个字母,回显、回车上屏、退格到空、Esc 都不丢字母,回到空时没有残留请求 | `segmented_keys.rs` 的 `one_long_segment_commits_every_letter_and_leaves_nothing_behind`;`engine_model.rs` 的 `very_long_input_is_kept_letter_for_letter_and_backspaces_down_to_empty`;`client_pinyin.rs` 的 `long_input_keeps_every_letter_and_backspaces_to_empty_exactly` |
| L2 | 很多短段(最多 250 段)按序上屏;窗口策略下边打边上屏,合起来等于打过的全部 | `many_short_segments_commit_in_order`、`window_policy_conserves_everything_while_typing_a_very_long_text` |
| L3 | 在长段中间插入和删除,其余字母不动,旧候选作废 | `long_input_in_the_middle_of_a_segment_edits_in_place` |
| L4 | Gateway 一段最多接受 64 个字母。前端不发超过 64 个字母的解析请求(那一段保持显示字母),也不能因为被拒绝而重试把后台队列堵住;删回 64 以内重新解析 | `segmented_limits.rs` |
| L5 | 每个键的耗时不随组合变长而跳变(1000 个字母时每键平均小于 12 毫秒) | `client_pinyin.rs` 的 `long_input_keeps_every_letter_and_backspaces_to_empty_exactly` |
| L6 | 5000 个字母本地输入在十秒内完成,没有二次方爆炸 | `typing_five_thousand_letters_is_fast` |

### B 后端引擎(`backends/wanxiang/tests/engine_model.rs`)

| 编号 | 要求 |
| --- | --- |
| B1 | 预编辑里的拼音(去掉分隔符)永远等于还没被选走、没被删掉的字母 |
| B2 | 退格删最后一个字母,删空那一次是 `CANCELLED`,没有组合时 `UNHANDLED`;Esc 同理;回车上屏原始拼音 |
| B3 | 部分选词当场上屏所选文字,剩余拼音留在预编辑,候选按剩余拼音重新生成;选完最后一段结束组合 |
| B4 | 字母守恒:敲下的 = 退格删掉的 + Esc 或重置丢弃的 + 回车上屏的 + 选词消耗的 + 还在预编辑里的 |
| B5 | 每次返回候选的结果都换更大的快照号;旧快照选词一律 `STALE_SNAPSHOT` 且状态不变;越界下标 `INVALID_CANDIDATE` |
| B6 | 回滚:退格 k 次再敲回去,预编辑和候选与之前完全一致;重置加重放与全新会话完全一致(脏状态包括打错的字母、更长的残留、已退格、已部分选词) |
| B7 | 两个会话交错输入,互不影响 |

### G Gateway 端到端(`gateway/tests/client_pinyin.rs`)

| 编号 | 要求 | 测试 |
| --- | --- | --- |
| G1 | 超长输入经过 Gateway 一个字母不丢;逐个退格恰好在最后一个字母时结束组合,再退一次交还应用 | `long_input_keeps_every_letter_and_backspaces_to_empty_exactly` |
| G2 | 回滚:退格再敲回去、翻页之后回滚、重置加重放,页、候选、总数、高亮都和全新输入一致,快照号换新,旧快照被拒绝 | `rolling_back_by_backspace_or_reset_gives_the_same_page_as_typing_fresh` |
| G3 | 随机按键序列(字母、退格、Esc、翻页、数字选词、重置)对拍参考模型,每一步预编辑、候选页、上屏文字一致;内置覆盖计数,序列偏离时测试自己失败,不会空转 | `random_key_sequences_agree_with_the_reference_model` |

### P 预测:候选重排(`gateway/src/frontend/context.rs` 的单元测试)

| 编号 | 要求 |
| --- | --- |
| P1 | 重排是一个排列:不丢、不重、不改每个候选的内容和来源 |
| P2 | 只在组内换序:每个位置的组(消耗字母数、是否 ASCII)不变,覆盖度优先不被破坏 |
| P3 | 返回值诚实:有候选换了位置才返回真 |
| P4 | 组内:加分不低于 0.2 的按加分降序排前面,同分保持原顺序;其余保持原顺序排后面;没有够强的信号就一个不动 |
| P5 | 幂等:重排两次等于一次(翻页时重排不会让候选跳来跳去) |
| P6 | 首项只可能被同组、信号够强且比它更强的候选取代 |
| P7 | 一百万字的上下文只留最后 256 字,两千个候选重排在两秒内 |
| P8 | 信号只看光标附近:256 字之外出现过的词不是信号 |

## 变异检验

这些测试在写完之后用故意改坏被测代码的办法检验过,确认它们抓得到:

- 状态机:编辑后不清旧结果、不检查修订号、快照不比较、段末 Delete 不并段、回车丢最后一段、删空段不取消请求、锁定的候选被覆盖,共 7 种,全部被抓到。
- 按键层:KP_Enter 不上屏、数字 0 交还应用、空组合退格被吞、Esc 变成上屏、Ctrl+Home 放行,共 5 种,全部被抓到。
- 引擎层:退格撤销已选而不是删字母、旧快照也能选、回车丢最后一个字母,3 种被抓到;"Esc 不清已选"没被抓到,它是等价变异(后端当场上屏部分选词,模拟输入法里的已选列表在引擎使用时始终为空)。
- Gateway:数字键行号错位、假后端退格不刷新候选(这一种最初漏掉了,原因是随机输入拼出来的拼音几乎都不在词表里;改成粘住一个词逐字母打并加覆盖计数之后被抓到)。
- 重排:组界忽略 ASCII、弱信号也参与排序、同分反序、重排丢候选,4 种全部被抓到。

## 测试发现并已修复的问题

1. **超过 64 个字母的段把后台队列堵住。** Gateway 对超长的 `PinyinResolve` 回 `INVALID_REQUEST`,前端的解析器把这个错误当作"事件流还没登记好"重试 20 次(约 1 秒),
   每多一个字母堵一秒,同一队列里别的段和取消请求都被拖住。修复:`frontends/core/src/segment_resolver.rs` 里超过 `MAX_RESOLVE_LETTERS`(64)的段不发请求。
   没有改的是产品行为:超长的段仍然只显示字母、不解析,要不要在 64 个字母处自动拆段,是产品决定,见下。
2. **后端的 TCP 服务端没关 Nagle。** 组合超过几百个字母后,每个键固定多出 20 多毫秒(假后端上 1000 个字母的测试要 60 多秒,关掉之后几秒)。
   Gateway 自己的监听和连后端的连接早已关了 `TCP_NODELAY`(`gateway/src/frontend/transport.rs`、`gateway/src/backend.rs` 里有说明),
   假后端(`backends/fake/src/server.rs`)和万象后端(`backends/wanxiang/src/server.rs`)的 TCP 监听没有。已补上。
   通过 Unix socket 连的后端不受影响。
3. 测试用的假 Gateway(`frontends/core/tests/common/fake_gateway.rs`)现在像真 Gateway 一样校验解析请求的字母(1 到 64 个 a-z),否则上面第 1 条在测试里永远碰不到。

## 还没覆盖的

- **真实 librime。** `backends/wanxiang/tests/real_rime*.rs` 需要 librime-devel,宿主机没有,这一轮没有在容器里跑,也没有扩展。
  引擎层的模型测试用的是 `MockIme`,它复刻了 librime 的会话语义,但长输入、随机序列在真 librime 上的表现(比如超长拼音的候选数、耗时)没有验证。
- **输入法适配层的端到端。** IBus、fcitx5、TSF 的场景测试里退格、回车、Esc 和长输入仍然很少(IBus 只有一个拼音场景,TSF 的代理测试里没有),
  键从框架 keysym 变成核心按键这一层的映射没有按键矩阵守着。
- **同步路径的前端。** `PinyinController` 在同步路径(默认路径)里用脚本化的假 Gateway,测的是路由,不是结果;结果由 Gateway 层的 G3 间接守着。
- **多拼音后端路径的随机对拍。** `client_multi_pinyin.rs` 仍是示例式测试。多后端合并、慢后端淘汰的组合在随机序列下没有对拍。
- **`backends/asr` 的 TCP 监听。** 同样没有关 Nagle(`backends/asr/src/main.rs`),这一轮没有改:语音路径不是逐键请求,影响小,而且没有测试量过它。要不要改,等有语音侧的延迟数据再定。
- **产品决定:** 流式分段输入里,同一段超过 64 个字母时是自动拆段、提示用户,还是保持现状(只显示字母)。流式模式目前只能由代码打开(`PinyinController::set_streaming`),适配层还没接,所以这个问题现在只影响开了流式的前端。
- **第 2、3 档预测**(决策 0022 暂不做的下发后端和本地语言模型)没有测试,因为没有实现。

## 后端长输入实测(2026-12-10,本机正在运行的后端)

两个探针都在 `gateway/examples/`:`long_input_probe` 直连后端 socket,逐键输入同一句 190 个字母的测试句,量每键耗时和首选候选;
`long_resolve_probe` 经 Gateway 发 `PinyinResolve`,量首个结果、全部返回的时间和各路是否被放弃。流式分段的解析是"重置、逐键重放整段、读候选",
所以一段 n 个字母的解析耗时约等于 n 个按键耗时之和。测量时机器负载约 4,数字只作量级参考。

| 后端 | 每键 p50 | 预编辑上限 | 超过上限时 |
| --- | --- | --- | --- |
| doubao | 5 到 7 ms | 64 | 候选停在 64 个字母处,后面的字母被吞 |
| wanxiang | 48 ms | 无(测到 190) | 正常,但每键成本不随长度下降 |
| sogou | 19 到 39 ms | 63 | 第 64 个字母起只剩原始字母一个候选,不再转换 |
| xunfei | 24 ms | 60 | 后面的字母被吞 |
| qqpinyin | 16 到 21 ms | 64 | 后面的字母被吞 |
| baidu | 15 ms | 63 | 之后每个键固定 600 ms(后端等一个不会来的变化),190 个字母要 76 秒 |
| wetype | 7 ms | 60 | 后面的字母被吞;个别轮在 128 个字母后有 170 ms 的尖峰 |

经 Gateway 的 `PinyinResolve`(默认 7 个后端、`pinyin_segment_deadline_ms` = 600):

| 字母数 | 还在的后端 |
| --- | --- |
| 8 | 7 个全在 |
| 16 | wanxiang、sogou 被放弃,剩 5 个 |
| 24 | 加上 xunfei,剩 4 个 |
| 32 | 加上 qqpinyin,剩 3 个 |
| 40 到 56 | 加上 baidu,剩 2 个(doubao、wetype) |
| 64 | 只剩 doubao,候选只有 2 个 |

结论:64 不是各后端各自的瓶颈(它们自己的上限就是 60 到 64,wanxiang 之外的后端放宽也没有用),
真正限制多后端融合的是"重放整段 × 600 ms 期限":段长超过约 16 个字母,融合就开始少后端。

### 增量追加之后(同一天,本机 7 个拼音后端,逐字母打字)

`long_resolve_probe --typing`:同一段,每次多一个字母,等到上一次 `done` 再发下一个。旧 Gateway(整段重放)和新 Gateway(增量追加)各跑 2 轮:

| 字母数 | 旧:还在的后端 | 新:还在的后端 | 新:全部返回 |
| --- | --- | --- | --- |
| 8 | 2 到 6 个 | 7 个 | 约 150 ms |
| 16 | 2 到 5 个 | 7 个 | 约 150 ms |
| 32 | 3 个 | 7 个 | 约 150 ms |
| 48 | 2 个 | 7 个 | 约 150 ms |
| 56 | 2 个 | 7 个 | 约 170 ms |
| 64 | 1 个(只剩 doubao) | 4 个 | 600 ms |

64 个字母时 `xunfei`、`wetype`(预编辑上限 60)和 `baidu`(63)自己吞字母,预编辑对不上,所以仍会掉;这是后端自己的上限,不是期限。
首结果约 10 ms(原先 80 到 520 ms):先到的是锚定后端,其余后端在 150 ms 内陆续并入。
一次测量里 `doubao` 在第一轮的 8 到 32 个字母处被放弃过,之后重跑 20 多次没有再出现,原因没有查清(可能当时它被语音占着)。

对应测试(`gateway/tests/client_multi_pinyin.rs`):逐字母打一个词每个后端只收到 5 个键(整段重放是 15 个);增量结果与全新整段重放逐项相同;
中间编辑、删字母、换会话、被中止的任务之后都重放;空闲、取消、关会话后保留的组合被放掉;同步按键不被保留的组合挡住;
60 步随机编辑序列(追加、删末尾、中间插入、换整段、换段、别的会话插入)每一步都和全新后端上的整段重放对拍,并断言增量和重放都真的发生过。
故意改坏的检查:不检查前缀、同步按键前不放掉、不重置前一个主人、空闲不放、取消不放、关会话不放,6 种全部被抓到;
"键在途中不标不确定"没有被抓到:假后端的延迟发生在处理之前,中止总落在"键还没生效"的一侧,造不出"键已生效但回复没收到"的状态,所以这条保护没有测试守着。
