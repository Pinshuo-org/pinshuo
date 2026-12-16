# 引擎声明:版本、标签、注解与特性

后端用 `GetCapabilities` 声明自己是什么、能做什么。声明的写法照搬 Kubernetes 的标签(labels)和注解(annotations),
新能力加一个键就行,不用改 `engine.proto`,不用同时升级 Gateway 和所有后端。决策见 [0023](../../docs/decisions/0023-engine-declaration-annotations.md)。

## 声明的结构

`GetCapabilitiesResponse`:

| 字段 | 含义 |
| --- | --- |
| `protocol` | `ProtocolVersion{major, minor}`,后端实现的协议版本 |
| `engine_id` | 引擎标识,用于配置和日志(必填) |
| `engine_version` | 后端自己的版本,自由格式,只用于显示和排查(建议填) |
| `labels` | 身份和分类,短而稳定,例如 `pinshuo.dev/kind: ime` |
| `annotations` | 特性和参数,例如 `feature.pinshuo.dev/candidate-depth: "1"` |

声明在后端一次进程生命里保持不变;要改变就重启后端,Gateway 重连后重新读取。

## 版本

- `protocol.major`:不兼容的变化(改字段号、改语义、删 rpc)才加。Gateway 只路由给 `major` 与自己相同的后端,
  不同则记为不兼容,不路由,稍后重试(后端可能被升级)。
- `protocol.minor`:增加特性或可选字段时加一。只做记录和排查,**不参与兼容判断**。
- 具体能用什么,看注解里的特性,不看 `minor`。`minor` 回答"这个后端是按哪一版文档写的",特性回答"它现在能做什么"。

当前:`major = 1`,`minor = 4`(1:健康检查带资源占用,特性 `resource-usage`;2:批量按键,特性 `key-batch`;3:后端自己学习,特性 `self-learning`;4:Gateway 统一麦克风,特性 `audio-input`,决策 0045)。

## 键的写法

`[前缀/]名字`,和 Kubernetes 一样,但**键必须带前缀**,没有前缀的键无效。

- 前缀:小写域名(`[a-z0-9-]` 的标签用 `.` 连接,每段不超过 63 字符),总长不超过 253。
- 名字:小写字母、数字、`-`、`.`,首尾是字母或数字,最长 63。
- 值:字符串,最长 256 字节。标签和注解两张表的键值合计不超过 16 KiB。
- `pinshuo.dev` 和 `*.pinshuo.dev` 归项目保留。后端自己的扩展用自己的域名做前缀(例如 `vendor.example.com/note`)。

保留前缀的分工:

| 前缀 | 放在 | 含义 |
| --- | --- | --- |
| `pinshuo.dev/` | 标签 | 身份和分类 |
| `feature.pinshuo.dev/` | 注解 | 特性。值是**修订号**(正整数,十进制) |
| `param.pinshuo.dev/` | 注解 | 特性的参数,值的写法由对应特性规定 |
| `software.pinshuo.dev/` | 注解 | 后端驱动的输入法软件本身的信息(版本、数据版本),自由文本,只记录 |

## 读声明的规则(Gateway 和任何读声明的程序)

1. **未知的键一律忽略**,不报错,不拒绝后端。这是向前兼容的根本:旧 Gateway 能连新后端。
2. 特性只有在**修订号是自己认识的那一个**时才使用。修订号不同,当作没有声明。
3. 缺少 `protocol` 按 `major = 0` 处理,即不兼容。
4. 不得从 `engine_id`、容器名、目录名推断能力。

## 写声明的规则(后端)

1. 只声明真正实现的特性。声明了就必须实现对应的 rpc,不能返回 `UNIMPLEMENTED`。
2. 没声明的可选特性,对应 rpc 返回 gRPC `UNIMPLEMENTED`(Gateway 不会调用)。
3. 特性的依赖必须满足(见下表“要求”一列)。
4. 填写 `engine_id`、`engine_version`;标签里至少有 `pinshuo.dev/kind`。
5. 在 Rust 里用 `pinshuo_proto` 的构建器写,不要手拼键:
   `GetCapabilitiesResponse::new(id).with_engine_version(..).with_label(label::KIND, "ime").with_capability(Capability::Pinyin).with_feature(feature::CANDIDATE_DEPTH)`。

## 已登记的特性

修订号都是 `1`。键全名是 `feature.pinshuo.dev/<名字>`。

| 名字 | 含义 | 要求 | 门控的 rpc |
| --- | --- | --- | --- |
| `pinyin` | 拼音输入 | | `PinyinKey`、`PinyinSelect`、`PinyinReset` |
| `speech` | 语音输入(按住说话) | | `SpeechPress`、`SpeechRelease`、`SpeechPoll`、`SpeechAck`、`SpeechCancel` |
| `exclusive` | 拼音与语音共用一个引擎,同一时间只有一个会话占用;冲突返回 `ENGINE_HELD_BY_*` | `pinyin` 和 `speech` | |
| `speech-level` | 录音中报告输入电平 | `speech` | `SpeechLevel` |
| `audio-input` | 接收 Gateway 统一采集、经 `SpeechAudio` 推来的音频(16 kHz s16le 单声道),不再自己读麦克风;后端自己的识别连接失败重试时,可以用反向流的 `replay` 要回按下以来的音频(决策 0045)。没声明的后端照旧自己读麦克风 | `speech` | `SpeechAudio` |
| `vocabulary` | 接受 Gateway 下发的词表(决策 0008) | `speech` | `SetVocabulary` |
| `candidate-depth` | 接受读深(决策 0018) | `pinyin` | `PinyinCandidates` |
| `key-batch` | 接受批量按键:`PinyinKeyRequest.more_keys`(决策 0033) | `pinyin` | 无新 rpc;读 `PinyinKeyRequest.more_keys` |
| `self-learning` | 后端自己会从用户的选词里学习:Gateway 的个人词库(决策 0037)不给它独自给出的候选加分,免得同一个选词被两边各学一遍。不声明就当它不学习。Gateway 配置里的 `lexicon_self_learning` 列表有同样的作用 | `pinyin` | 无新 rpc |
| `resource-usage` | 在 `GetHealth` 的响应里带 `resources`(CPU、内存、进程数、数据目录大小),给托盘面板显示(决策 0026) | | 无新 rpc;填 `GetHealthResponse.resources` |

至少要声明 `pinyin` 或 `speech` 其中一项。

## 已登记的参数

参数是 `param.pinshuo.dev/<名字>` 注解,属于某个特性,值的写法由参数自己规定。读的一方不认识或值写错就忽略,不拒绝后端。

| 名字 | 属于 | 值 | 含义 |
| --- | --- | --- | --- |
| `pinyin-priority` | `pinyin` | 0 到 10000 的整数,越小越优先 | Gateway 自动登记后端时(`gateway.discover`,决策 0029)用它排 `pinyin_engines`,最小的当锚定首选。不写按 100;并列按后端 id 的字母序 |
| `speech-priority` | `speech` | 同上 | 同上,用来排 `speech_engines`,最小的是倒计时到点自动选用的首选 |

只有 Gateway 没有写 `pinyin_engines`、`speech_engines` 时优先级才起作用;配置里写了列表,列表的顺序就是优先级。

## 已登记的软件信息

软件信息是 `software.pinshuo.dev/<名字>` 注解,报告后端**驱动的那个输入法软件**是什么版本。它和 `engine_version` 不同:`engine_version` 是适配程序(后端自己)的版本,通常是 crate 版本;输入法软件的版本只有后端在启动时从安装的程序、包数据库或方案文件里读,Gateway 和评测程序没法从外面知道。值是自由文本,**只记录和排查,不参与兼容判断**,读的一方不认识或没有就忽略。后端取不到就不写,不要写猜的值。

| 名字 | 值 | 含义 |
| --- | --- | --- |
| `version` | 自由文本,最长 256 字节 | 输入法软件的版本:Windows 程序的文件版本(`14.8.0.0`)、deb 包版本、发行版包版本(`1.1.18-1.fc45`) |
| `data-version` | 同上 | 输入法所用数据的版本或指纹:Rime 方案的 `version`、词库文件的 sha256 前缀 |
| `source` | 同上 | 版本是怎么取得的,例如 `pe-version-info`、`dpkg`、`build-time`、`schema-yaml`、`file-sha256` |

## 已登记的标签

| 键 | 取值 | 含义 |
| --- | --- | --- |
| `pinshuo.dev/kind` | `ime`、`asr`、`fake` | 输入法后端、语音识别适配后端、测试用 |

## 怎么加一个新特性

1. 在这里登记名字、含义、要求、门控的 rpc。需要新 rpc 或新消息时,先改 `engine.proto`(只增不改),并把 `protocol.minor` 加一。
2. 在 `crates/pinshuo-proto/src/declaration.rs` 的 `feature` 模块加常量,进 `KNOWN` 表,必要时在 `validate` 里加依赖规则。
3. 声明了它的后端实现 rpc;Gateway 用 `feature_enabled` 决定是否调用;`pinshuo-probe` 在 `tools/pinshuo-probe/src/checks.rs` 加行为检查。
4. 特性的用法发生不兼容变化时,**不要改旧修订号的含义**:加一个新修订号。Gateway 认识新修订号之前会忽略它,旧后端照常工作。

## 校验

`tools/pinshuo-probe` 按这份文档校验一个后端,见它的 [README](../../tools/pinshuo-probe/README.md)。
`GetCapabilitiesResponse::validate()`(`pinshuo-proto`)检查声明本身:键值写法、修订号、特性依赖、保留域名下的拼写。
