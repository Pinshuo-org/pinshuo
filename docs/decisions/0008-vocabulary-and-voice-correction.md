# 0008 词表:热词和语音修正与引擎无关,Gateway 本地替换,再下发给能用的后端

状态:已接受(2026-12-07)。不推翻前面的决定;给 0001 的"后端只通过引擎协议交互"加一个可选调用。读音模糊匹配见 0036。

## 背景

台阶输入法有两份用户词表,放在 `~/.local/share/taijie-ime/vocabulary/`:

- `voice-terms/*.txt`:每行 `正确写法 | 误识别写法 [| 另一种误识别]`,"语音修正"。
- `hotwords/*.txt`:每行 `词 拼音`,"热词"。

台阶对它们做三件事:(1)识别结果出来后,按 voice-terms 在本地把误识别写法替换成正确写法,含术语的结果在选择卡上靠前;(2)通过 `doubao-input-service vocabulary` 把热词教给豆包、把纠错对上传给豆包,这会改变远端状态,要用户同意,没有回滚;(3)从用户亲自选择的记录里学出纠错候选。

拼说原来只有一小块:Azure 识别服务自己读词表目录当短语提示。其余引擎和 Gateway 都不知道词表,所以换一个引擎、或多引擎同时识别时,词表就用不上。

## 决定

1. **词表与引擎无关,放在 Gateway。** 词表目录由 `[gateway] vocabulary_dir` 指定。不写时用 `$XDG_DATA_HOME/pinshuo/vocabulary`;它不存在而台阶的目录存在时读台阶的,两个输入法共用同一份词表。写 `"off"` 关闭。格式与台阶完全相同,所以已有的词表不用改。
2. **本地替换(`gateway/src/vocabulary.rs`)。** 每一路的**最终**文字(单引擎在 `frontend/speech.rs`,多引擎在 `frontend/speech_multi.rs` 的通道拿到最终结果时)按 voice-terms 替换。规则搬自台阶的 `speech-correction.h`:误识别写法长的先匹配;ASCII 字母不分大小写,ASCII 单词的边缘不能落在更长的 ASCII 单词里;文字里已有的正确写法保留,不会被它内部的较短误识别写法再改一遍;同一个误识别写法映射到两个不同的正确写法时有歧义,整条丢弃。**草稿不替换**,保持引擎原样,界面据此显示"已校正"。替换只在内存里,不向任何引擎提交,不改词表文件。`[gateway] voice_correction = false` 关闭这一项。
3. **排序。** 选择卡的各项仍先按"说出它的引擎数"排,引擎数相同时词表分高的在前,再相同保持引擎顺序(`speech_merge::group_scored`)。词表分:文字里每个正确写法,引擎自己说对的加 300,靠词表改对的加 100。**只调顺序,自动选用的规则不变**(仍是配置里最靠前的引擎所在的项)。替换之后几路文字相同,就合并成一项直接上屏,不出选择卡。
4. **词表热重载。** 词表文件只在修改时间或大小变化时重新读(检查间隔至少 500 毫秒),改了词表下一段语音就生效,不用重启。读不了的文件跳过,目录不存在就是空词表;词表问题不会让识别失败。
5. **向后端下发(引擎协议新增,可选)。** `GetCapabilitiesResponse.supports_vocabulary`(字段 6)和 `SetVocabulary(phrases)`。`phrases` 是整张表(术语的正确写法在前、其次是热词,去重,最多 1000 条),空表表示清空。Gateway 在每条后端连接上先发一次、之后词表内容变了再发;连接重建就重新发。没有声明的后端不会被调用;发失败只记一行不含词表内容的日志,10 秒后再试,不影响连接和健康状态。**这不是替换规则**:后端拿到的只是"这些词要认对",错误写法不下发。
6. **哪些后端接收。** 适配后端 `backends/asr` 用 `--vocabulary` 声明,并把词表用 `vocabulary.set` 转给识别服务;目前只有 `azure` 开(入口脚本 `entrypoint.sh`),它把下发的词表当短语提示,下一次识别起生效,收到过 Gateway 的词表之后以它为准(空表也算),没收到过时仍读词表目录。`sensevoice`、`funasr`、`qwen` 的识别服务没有热词接口,没有声明;`xunfei` 同样没有;`doubao` 不声明。它们仍受益于第 2、3 条的本地替换。
7. **豆包的热词和纠错对不进自动路径。** 向豆包教热词、上传纠错对会改变远端状态,要用户同意、没有回滚,所以仍只走 `doubao-input-service vocabulary`(先预览、再确认、再提交),不放进 Gateway。
8. **学习不做。** 台阶会从用户亲自选择的记录里学纠错候选(`taijie-correction-candidates`)。拼说这一期不做:这需要保存识别文字,而现有的选中率记录(决策 0007 第 8 条)刻意不保存文字。要做的话必须是单独的、默认关闭的、用户能看到并能删的记录,并且只从 `CONFIRM` 学,倒计时自动选用不算。

## 后果

- 放弃了:台阶的同音字、同义词归并之外的词级校验(`jieba` 分词);台阶的纠错候选学习。
- 要付出:词表目录要让 Gateway 读到,容器部署时要只读挂进来(`deploy/pinshuo.sh`、`deploy/compose.yaml` 已加,Gateway 容器挂在 `/vocabulary`);Gateway 配置多两个键。
- 隐私:日志只记数量和状态,不记词表内容和识别文字。词表内容本身是用户的数据,会下发给声明了词表能力的后端;Azure 是云服务,下发的词会进入它的识别请求。
- 验证情况:`cargo test -p pinshuo-gateway`(含 `vocabulary_push` 和 `client_multi_speech` 里的词表用例)、`cargo test -p pinshuo-backend-asr`、`cargo test -p pinshuo-proto` 通过;Azure 服务的 `vocabulary.set` 用一段脚本直接验过(优先级、空表清空、非法参数、条数上限)。
- **真机验证(2026-12-07,本机容器部署):** Gateway 容器读到词表(281 条),azure 报告采用 281 条,其余四个识别服务没有任何词表痕迹。用 `espeak-ng` 经临时虚拟声卡说一句英文,六路引擎同时识别:加入一条把观察到的误识别映射到 `HagiCode` 的临时词条后(未重启 Gateway),同一次运行里 doubao 的草稿 `Hugging Face code`、sensevoice 的 `Ho code`、azure 的 `hobby code` 在最终结果里都变成 `HagiCode`;没有词条的上一轮,这些最终文字里没有 `HagiCode`。临时词条随后删除。这验证了本地替换对豆包同样生效、热重载有效、草稿保持原样。
- **没有验证:** 下发给 azure 的词表是否让识别更准(两轮 azure 的原始草稿都没有出现 `HagiCode`,TTS 的发音不能代表真人);容器里 `--vocabulary` 之外的识别服务(它们不声明);真实桌面上"已校正 N 处"的动画。
- **豆包的热词和纠错对:** 拼说的豆包后端用拼说专用的运行时前缀(`$XDG_DATA_HOME/pinshuo/prefix`),`doubao-input-service vocabulary … apply` 教的是它自己的前缀(`~/.local/share/doubao-input-service/runtime/pfx`)。所以现在对 `doubao-input-service` 做 `apply` 不会让拼说的豆包引擎学到东西,除非两边共用同一个豆包账号的云端学习状态,这一点没有验证。要让拼说的豆包引擎学习,得有单独的、要用户同意的提交路径(例如对拼说前缀的提交),这一期没有做。
