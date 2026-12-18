# 客户端协议

原生前端与 Gateway 之间的契约。

## 要解决的事

- 拼音:按键流进入,候选列表返回,选词与上屏。
- 语音:按住说话开始,音频流进入,中间结果和最终结果返回。
- 混用:拼音和语音在同一个会话里,可以合并上屏。
- 多路结果:Gateway 聚合后只给前端一份排好序的结果;结果有明显差异时,附带备选供用户选择。
- 状态:Gateway 或某个后端不可用时,前端能知道并降级,输入不中断。

## 语音引擎偏好

`SpeechPressRequest.speech_engines`(字段 2,新增、可选)是这次按下想用的语音引擎 id(即 `gateway.toml` 里 `speech_engines` 的 id)。
空表示没有偏好,Gateway 用全部配置的引擎。只在多引擎配置时生效:取配置与偏好的交集,保持配置顺序;交集为空时忽略偏好。
单引擎配置忽略它。偏好的来源和写法见 `docs/decisions/0007-multi-engine-speech.md` 的补充一节。

## 拼音后端偏好

`PinyinKeyRequest.pinyin_engines`(字段 4)和 `PinyinResolveRequest.pinyin_engines`(字段 6),新增、可选,是这一段组合想用的拼音后端 id(即 `gateway.toml` 里 `pinyin_engines` 的 id)。
规则与上面的语音偏好相同:空表示没有偏好;只在多拼音后端配置时生效,取配置与偏好的交集并保持配置顺序;交集为空时忽略偏好。
另有一条:交集里的后端都连不上、别的后端连得上时也忽略偏好,输入不能因为偏好而中断。同步组合只在一段组合的第一个按键上采纳偏好,下一段组合才用新的。见 `docs/decisions/0025-pinyin-engine-preference.md`。

## 多拼音后端的来源信息(`CandidatePage.sources`、`lanes`、`preferred`)

配置了两个以上拼音后端(`pinyin_engines`,决策 0009)时,每页候选带上来源,给界面画"谁给出了哪个候选、谁在参与、优选为什么是它"(决策 0014)。
都是新增的可选字段;单后端时全部为空,页与以前相同。

- `sources`(字段 8):与 `texts` 等长,每项 `engine_ids` 是给出该候选的引擎 id,按引擎优先级排列。长度不符一律当作没有。
- `lanes`(字段 9):每个配置的拼音后端一项,按配置顺序。`ACTIVE` 是这一段组合里在参与,`DROPPED` 是退出了(太慢、结果不一致、断开、不可用,下一段组合开始前重试)。已退出的也在列表里。
- `preferred`(字段 10):第一项的缘由。`ANCHOR` 是锚定引擎自己的第一项,`CONSENSUS` 是多数引擎一致推翻了它;只剩一路是 `UNSPECIFIED`。只在第一页有意义。
- 只含引擎 id,不含拼音和候选以外的内容;日志里不要打印候选文字。

## 个人词库(`PinyinResetRequest.retract_last_commit`、敏感输入框、补入的候选,决策 0037)

Gateway 在多拼音后端(`pinyin_engines` 两个以上)时可以学习用户明确选过的词(`lexicon = true`,缺省关),给候选重排,也可能补入一个引擎没给出的学过的词。协议上有三处和前端有关:

- `PinyinResetRequest.retract_last_commit`(字段 2),新增、可选。前端在"上屏之后紧接着的下一个键是退格、而且没有组合"时发一次带它的重置,然后照常把退格还给应用,Gateway 据此撤销刚学的那一条。这是启发式:上屏后的第一个退格就当作用户否定了这个词。Gateway 只在它仍是这个会话最近一次学习、而且不到 5 秒时才撤销,有组合时忽略;没开词库、没带或为假时与以前完全一样。
- 敏感输入框(密码等):前端在这一段组合的第一个按键里带 `InputContext{field_kind: SENSITIVE}`,**只带类型**,不带 `app_id` 和 `before_cursor`,不论是否收集上下文。Gateway 看到它,这一整段组合都不学习(`context_rerank = false` 时也认)。决策 0022 原来的"敏感输入框什么都不发"据此改成"只发类型"。
- 补入的候选:`CandidatePage.sources` 里它的 `engine_ids` 为空(没有引擎给出它)。前端画来源时不要假定每个候选都有来源;选它和选别的候选一样用 `PinyinSelect` 或数字键,Gateway 自己上屏并让各路引擎对齐到剩余拼音。

## 流式分段输入(`PinyinResolve`、`PinyinResolveCancel`、`PinyinEvents.segment_resolved`,决策 0021)

前端自己保管分段、光标和选择,Gateway 只回答"这串字母有哪些候选"。流程:

1. 先开 `PinyinEvents`(没开时 `PinyinResolve` 返回 `INVALID_REQUEST`;流在 Gateway 一侧登记有延迟,前端对这个错误稍等再试)。
2. `PinyinResolve(session_id, segment_id, revision, letters, supersedes)`:`letters` 只含 a 到 z,长度 1 到 64。立刻返回"已收到",不等后端。同一段更高的修订会中止还在处理的旧修订;`PinyinResolveCancel` 取消一个修订。
3. 结果经 `PinyinEvents` 的 `segment_resolved` 到达,同一个 (段, 修订) 可能推送多次:先答的后端先给出候选,其余后端到了再融合出更好的,`done` 为真的是最后一次。`snapshot` 在整个 Gateway 内单调递增,前端对同一修订只采用快照更高的结果。`texts` 里整段对上这串字母的候选排在只吃一个前缀的候选之前,两种都会出现;`consumed`(字段 7,可选)与 `texts` 等长,每项是选中该候选后消耗的字母数,小于这一段的字母数的就是只吃前缀,剩下的字母前端要接着解析(决策 0047);长度不符、缺失或某项为 0、超过字母数,一律当整段。`lanes` 说明谁给出了结果、谁没赶上。
4. 与同步组合(`PinyinKey`、`PinyinSelect` 等)互不相干,同一会话不要混用。

Gateway 对每个后端排队、一次只做一个任务,次要后端按 `pinyin_segment_deadline_ms` 限时,连续赶不上的被淘汰出队(`pinyin_evict_*`,见 `deploy/gateway.example.toml`)。日志不含拼音和候选文字。

## 选中率记录(`EngineRecord`)

多引擎配置下,`SpeechLanes.record`(字段 2)和 `SpeechChoice.record`(字段 8)带近 90 天每个引擎的文字在选择卡上被人选中的情况,
给界面画"选中率"条:每个已启动的引擎一项(`engine_id`、`picks`、`won`),顺序与配置里的 `speech_engines` 相同;这一段里没连上、不可用或按下失败的引擎不列。

- 只算人工选择:停在选择卡上、用 `SpeechChoose` 的 `CONFIRM` 确认并上屏。倒计时自动选用不算,取消不算。
- `picks` 是这个引擎有最终文字、并出现在被人回答过的选择卡上的次数;`won` 是其中它的文字被选中(合并的一项里每个引擎都算)的次数。
  `picks` 为 0 表示还没有记录,界面写"无记录",不写 0%。一次记录都没有时 `record` 整个为空。
- 只有次数,没有识别出的文字。数据由 Gateway 记在 `gateway.speech_history` 指定的文件里(见 `gateway/README.md`),前端不记、不改。
- 一段语音开始时读一次,这一段的 `SpeechLanes` 和 `SpeechChoice` 都带同一份;下一段才反映这一段的选择。

## 重新打开上一次的选择卡(`SpeechReopenChoice`,决策 0030)

前端在录音键**双击**时不录音,而是请 Gateway 把上一次的对比再推一遍,从里面再选一次。

- Gateway 保存最近一次出现的选择(跨会话,只存在内存里)(各引擎的原始结果,一路一项、不合并,即使当时各路一致没有弹选择卡也保存;另有"N 处不同"、选中率记录、当时选用的那一路)。只有一路有结果时清除;无语音、失败和取消不动它。Gateway 重启就没有了。
- 成功时结果经 `SessionEvents` 推来,仍是 `SpeechChoice`:`choice_id` 比之前的都大,`highlight` 在上次选用的那一项,`countdown_ms`、`countdown_total_ms` 为 0。若有进行中的语音段(双击的第一下点按开的),Gateway 先结束它并推 `ENDED`,所以 `ENDED` 总在这条 `SpeechChoice` 之前。
- 之后同选择卡:`SpeechChoose` 的 `MOVE`、`CONFIRM` 带新的 `choice_id`;`CONFIRM` 推 `SpeechFinal` 再推 `ENDED`;Esc 用 `SpeechCancel`。前端只把选中的文字上屏,**不删除**上一次已经上屏的文字。
- 不计入选中率记录(同一段语音的第一次选择可能已经记过)。
- 错误:`NO_PREVIOUS_CHOICE`(没有可打开的,前端按普通按下处理);`PINYIN_COMPOSING`;`INVALID_REQUEST`(没有开事件流);`UNKNOWN_SESSION`。出错时进行中的语音段不受影响。

## 后端状态与状态监视(`BackendStatus`、`WatchStatus`)

能力状态(`CapabilityStatus`)只说"拼音、语音能不能用",不说哪个后端在跑。托盘等状态展示需要后者:

- `BackendStatus`:Gateway 登记表里每个后端一条(`backend_id`、`engine_id`、`capabilities`、`connected`、`state`、`reason`、`detail`、`hosting`、`location`)。
  只用于展示,前端不据此路由。`resources`(字段 10,`BackendResources`,决策 0026)是后端自报的资源占用,Gateway 已折算并取整、每 5 秒才更新一次;每项带 `has_*`,没读到的项不要当成 0。`traffic`(字段 11,`BackendTraffic`,决策 0034)是 Gateway 自己量的调用统计(最近 30 秒的吞吐、延迟中位数和 P95、出错、超时、放弃、在途数,以及累计调用数),每 5 秒才更新一次;后端还没被调用过时不带,延迟没有成功的调用时 `has_latency` 为假,不要当成 0。同一条消息里还有拼音每键平均耗时(`has_per_key`、`per_key_micros`)和语音实时率(`speech_segments`、`has_realtime_factor`、`realtime_factor_milli` 是实时率的一千倍,`final_wait_p50_ms` 是松开到拿到最终文字的等待中位数),语音这一组统计最近 10 分钟的语音段,`speech_segments` 为 0 时后两项无效。`hosting`(字段 8,容器或进程)和 `location`(字段 9,本地或远程)是新增的可选字段,只来自 Gateway 配置里的声明:
  托管方式从地址推不出来(容器与 Gateway 共享挂载目录时也是 unix 地址),所以没声明就是 `UNSPECIFIED`,展示为"未知",不猜;
  位置没声明时,unix 地址和回环地址推为本地,其余也是 `UNSPECIFIED`。旧的 Gateway 不带这两个字段,按 `UNSPECIFIED` 处理。
  `GetCapabilitiesResponse.backends`(字段 3,新增、可选)带它;旧的 Gateway 不带,前端按"没有后端信息"处理。
- `WatchStatus`:服务端流,**不需要会话**。开流先推一次完整的 `StatusOverview`(全部能力加全部后端),之后每次有变化再推一次完整的,不推增量。
  `SessionEvents` 只在有输入会话时才开,空闲时看不到状态;`WatchStatus` 让前端常驻一条流就够。
  `StatusOverview.export`(字段 4,`ExportStatus`,决策 0049,新增的可选字段)只在 Gateway 开了决策事件导出时带:缓冲占用、累计条数、累计丢弃数、收集服务是否在拉,每 5 秒才更新一次,字节数取整到 1 KiB;不含事件内容。没开导出和旧的 Gateway 不带,前端按"没有这一项"处理。
- Gateway 是否在线由流本身说明:连不上或流断开就是不在线,前端自己重连。Gateway 不会"报告自己不在线"。
- 日志只记数量和状态,`detail` 不含识别文字和拼音内容。

## 待定

- 传输方式提议用 gRPC(见决策 0002),`.proto` 待写。
- 会话、取消和超时的语义。
- 前端需要多少原生能力,例如预编辑区、候选窗位置。

这里只是范围说明,契约正文在 `.proto` 写好后补。
