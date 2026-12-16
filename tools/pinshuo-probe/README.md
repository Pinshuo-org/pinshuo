# pinshuo-probe

后端校验程序。连上一个拼音或语音后端,按它自己的声明检查声明和行为是否符合引擎协议
([`protocol/engine/`](../../protocol/engine/README.md) 和 [`features.md`](../../protocol/engine/features.md))。
不需要 Gateway,不需要麦克风。新写一个后端、升级一个后端之后,先用它量一遍。

```sh
cargo run -p pinshuo-probe -- unix:/run/pinshuo/wanxiang.sock
cargo run -p pinshuo-probe -- tcp:127.0.0.1:50051 --profile pinyin --strict
cargo run -p pinshuo-probe -- tcp:127.0.0.1:50051 --format json \
  --require feature.pinshuo.dev/candidate-depth=1 --expect-candidate nihao=你好
```

## 对部署里的所有后端跑

`bash deploy/pinshuo.sh probe [后端 id ...] [-- 校验程序选项]`:读 Gateway 配置里 `[[backend]]` 登记的后端,把容器内的 `/run/pinshuo/*.sock`
换成宿主机的 `PINSHUO_RUN_DIR`,逐个校验;socket 不存在的跳过。按后端类型带上期望的特性(同时声明拼音和语音并互斥的后端:拼音、语音、`exclusive`;wanxiang:拼音;
sensevoice、funasr、qwen:语音;azure:语音和词表)。语音检查会按下并松开录音键,真实引擎会开一下麦克风,请在没人用输入法时跑。
退出码:0 全部通过,1 有失败,2 参数无效。校验程序的选项写在 `--` 之后,例如 `-- --strict --format json`。

## 检查什么

按后端声明的能力展开:声明了什么就查什么,没声明的只查“没有乱用”。每项检查有稳定的编号。

| 编号 | 等级 | 内容 |
| --- | --- | --- |
| D1 到 D4 | MUST、SHOULD | `GetCapabilities` 有应答;协议主版本相同;声明符合规范(键值写法、修订号、特性依赖);没有可疑之处(保留域名下的拼写、缺 `engine_version`) |
| D5、D6 | MUST | `--profile` 要求的能力确实声明了 |
| D7 | MUST | `--require` 的每一项:声明里有这个注解或标签(给了值还要相等) |
| D8、D9 | SHOULD | 没声明词表、读深时,对应 rpc 返回 `UNIMPLEMENTED` |
| H1、H2 | MUST、SHOULD | `GetHealth` 返回合法状态;就绪时原因是 `NONE`。后端不可用时跳过后面的行为检查(P0) |
| H3 | SHOULD | 声明了 `resource-usage`:`GetHealth` 带 `resources`,读数时刻和内存都不是 0 |
| P1 到 P11 | MUST、SHOULD | 拼音:空 `session_id`、越界按键、组词、预编辑、候选表结构、页大小、越界下标、过期快照、选词到上屏、重置 |
| P12、P13 | MUST | 读深(声明了才查):快照号不变、候选表只在后面追加、未知快照返回 `STALE_SNAPSHOT` |
| P14 | SHOULD | 内容:输入拼音后,候选里有预期的词(缺省 `nihao` → `你好`,可用 `--expect-candidate` 增加) |
| S1 到 S12 | MUST、SHOULD | 语音状态机:按下、电平、未松键确认、松开、轮询到 final 或 no_speech、确认、取消、词表 |
| S13、S14 | MUST、SHOULD | 音频输入(决策 0045):声明了 `audio-input` 就推一段静音(open、chunk、end),流不报错;没声明则 `SpeechAudio` 应是 UNIMPLEMENTED |
| X1 到 X3 | MUST、SHOULD | 声明了拼音和语音:声明了 `exclusive` 就查 `ENGINE_HELD_BY_*` 和 `SESSION_SPEECH_IN_PROGRESS`;没声明就查两者可以并存 |

等级:MUST 不满足记失败;SHOULD 不满足记警告,加 `--strict` 算失败。内容检查(P14)是 SHOULD,因为不同引擎的候选本来就不同。

语音只查协议和状态机,不喂音频。没有声音输入时,真实引擎松开后可能一直待定,这是 S6 的警告(可用 `--speech-timeout-ms` 调长),
不是失败。真实识别质量要靠对着麦克风的冒烟测试,不在这里。

## 选项

| 选项 | 含义 |
| --- | --- |
| `ADDR` | `unix:/绝对路径` 或 `tcp:主机:端口` |
| `--profile` | `auto`(缺省,按声明)、`declaration`(只查声明和健康)、`pinyin`、`speech`、`full`(后三者要求后端声明了对应能力) |
| `--require KEY[=VALUE]` | 声明里必须有的注解或标签,可重复。用来断言“我们期望它具备这些特性” |
| `--expect-candidate PINYIN=TEXT` | 内容检查,可重复 |
| `--strict` | 警告也算失败 |
| `--format text\|json` | 输出格式。json 每项检查有 `id`、`requirement`、`status`、`title`、`detail` |
| `--timeout-ms`、`--speech-timeout-ms` | 单个 rpc 和语音等待的上限 |
| `--speech-hold-ms` | 语音按下后按住多久再松开,缺省 400。真实引擎连上麦克风要一百多毫秒,按得太短录不到音频,会返回 `ENGINE_UNAVAILABLE` |
| `--show-text` | 输出里带候选、上屏文字的明文 |

退出码:0 没有失败;1 有失败(`--strict` 时有警告也算);2 参数无效或连不上后端。

## 隐私

识别文字和拼音输入内容不得写入日志(协议的隐私约定)。校验程序默认只输出数量,不输出候选、上屏文字、识别文字和预期的词。
要看明文必须显式加 `--show-text`。

## 测试

`cargo test -p pinshuo-probe`:对进程内的假后端(合规)和几个故意不合规的桩(主版本不同、声明无效、声明了却没实现)跑一遍,
断言每项检查的具体结果,并断言默认输出不含任何文字内容。

需要真实引擎的后端只在本机用:起来之后对它的监听地址运行本程序;不进 CI。
