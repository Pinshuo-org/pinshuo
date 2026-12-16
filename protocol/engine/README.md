# 引擎协议

Gateway 与后端引擎之间的契约。它决定后端能不能替换,是整个架构的关键。契约正文是 [`engine.proto`](engine.proto)(`pinshuo.engine.v1.EngineService`,gRPC),决策见 [0002](../../docs/decisions/0002-grpc-transport.md)、[0003](../../docs/decisions/0003-language-backend-layout-and-source.md)。

## 要解决的事

- 能力声明(决策 0023):`GetCapabilities` 返回协议版本(`major` 不同即不兼容,`minor` 只记录)、`engine_id`、`engine_version`,以及仿 Kubernetes 的
  `labels` 和 `annotations`。拼音、语音、是否独占引擎、输入电平、词表、读深都是注解里的特性(`feature.pinshuo.dev/<名字>`,值是修订号)。
  未知的键一律忽略,新增能力只需登记一个键。写法和全部已登记的特性见 [`features.md`](features.md)。
- 会话与事件:拼音 `PinyinKey`、`PinyinSelect`、`PinyinReset`;语音 `SpeechPress`、`SpeechRelease`、`SpeechPoll`、`SpeechAck`、`SpeechCancel`。
- 超时与降级:后端慢或失败时,Gateway 如何得知并绕开。
- 健康检查:`GetHealth`,后端容器是否可用。声明了特性 `resource-usage` 的后端还在响应里带 `resources`(CPU 累计时间、内存、进程数、数据目录大小,由后端读自己的 cgroup 得到),Gateway 折算后经客户端协议交给托盘面板显示(决策 0026)。
- 输入电平:`SpeechLevel`,录音中的音量,只有声明了特性 `speech-level` 的后端才需要实现。
- 音频输入:`SpeechAudio`(双向流,可选),Gateway 把统一采集的麦克风音频推给声明了特性 `audio-input` 的后端,后端可以在反向流里要求从某个偏移重发;格式、偏移和缓存的约定写在 `engine.proto` 的"音频输入"一节。
- 候选的消耗长度:`CandidateList.consumed_lens`(可选),每个候选选中后消耗的拼音字母数,空表示整段预编辑。
  多个拼音后端并存时,Gateway 靠它判断相同文字的候选是否等价(决策 0009)。
- 词表:`SetVocabulary`,Gateway 整表下发热词和术语的正确写法(`phrases`,空表清空),后端用它偏向识别。只有声明了特性
  `vocabulary` 的后端才需要实现。错误写法的替换在 Gateway 本地做,不经过这份契约(决策 0008)。
- 读深:`PinyinCandidates`(可选),只读,取当前候选快照更深的几页;只有声明了特性 `candidate-depth` 的后端才需要实现。
  声明后,后端的按键结果只需要带第一页候选,更深的页由 Gateway 在按键停顿后用它逐路要来整合(决策 0018)。
  契约:不改变组合状态、不使快照失效;返回的候选表前面部分与此前返回的完全一致,只在后面追加。

## 约束

- 后端不知道别的后端,也不知道前端。它只和 Gateway 说话。
- 新增后端 = 一个新容器 + 在 Gateway 配置里登记,不改 Gateway 代码。
- 能力以后端的声明为准,Gateway 不按名字推断。声明是否合格,用 [`tools/pinshuo-probe`](../../tools/pinshuo-probe/README.md) 校验。
- 音频默认不经过这份契约:引擎自己读麦克风,Gateway 只发按下、松开,收文字和电平。例外是声明了特性 `audio-input` 的后端(决策 0045,提议中):
  Gateway 统一采集麦克风,经 `SpeechAudio` 双向流把会话音频推给它们(也缓存按下以来的音频,后端重试时用 `replay` 要回),这些后端不再自己读麦克风。

## 已有的封装

- `backends/asr`:台阶一族的识别服务(`sensevoice`、`funasr`、`azure`、`qwen`),只声明语音,不声明独占,可以同时识别(决策 0007)。
- `backends/wanxiang`:万象。只声明拼音,不声明独占(librime + 万象方案,决策 0010),可用 `pinyin_engines` 与其他拼音后端并存(决策 0009)。
- `backends/wanxiang` 的其他实例:雾凇 `rime-ice`、白霜 `rime-frost`,同一个镜像换数据目录和 `--schema`(决策 0031)。
- `backends/qingjian`:青简(原型)。只声明拼音,不声明独占;`qingjian-core` 驱动,链接了 GPL 的青简 Core,所以是独立工作区和独立镜像(决策 0031)。
- `backends/libime`:libime(fcitx5 的拼音库,经 C++ 薄壳)的原型。只声明拼音,不声明独占;动态链接 LGPL 的 libime,独立工作区(决策 0031)。
- `backends/fake`:测试用,可注入延迟与失败。
