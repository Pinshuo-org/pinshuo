# 设置项

由 `pinshuo config list --json` 生成,与 `crates/pinshuo-config/src/settings.rs` 的表一致;表改了要重新生成。

| 设置项 | 默认值 | 合法取值 | 环境变量 | 说明 |
| --- | --- | --- | --- | --- |
| `voice-key` | `Alt_R` | 一个不含空白的词 | `PINSHUO_VOICE_KEY` | 按住说话的键(X11 键名,如 Alt_R、Shift_R、Pause) |
| `voice-size` | `small` | 取 small、medium、large 之一 | `PINSHUO_VOICE_SIZE` | 语音面板的大小 |
| `voice-position` | `upper-middle` | 取 upper-middle、middle、lower-middle 之一 | `PINSHUO_VOICE_POSITION` | 语音面板在屏幕上的位置 |
| `voice-screen` | `(空)` | 逗号分隔的屏幕序号或输出名(一行) | `PINSHUO_VOICE_SCREENS` | 语音面板放在哪块屏:逗号分隔,数字是第几块(从 1 起),其他是输出名,取第一个连着的;空 = 主屏 |
| `voice-suffix-enabled` | `off` | 取 on、off 之一 | — | 语音上屏时追加括号后缀(on、off) |
| `voice-suffix-text` | `(空)` | 单行文字 | — | 语音后缀内容,不用写括号,留空不追加 |
| `voice-suffix-blacklist` | `(空)` | 逗号分隔的程序标识(一行),不分大小写 | — | 不追加语音后缀的程序:逗号分隔的程序标识(如 qq,不分大小写);空 = 所有程序都追加 |
| `voice-sound-start` | `on` | 取 on、off 之一 | — | 开始录音时的提示音(on、off) |
| `voice-sound-done` | `on` | 取 on、off 之一 | — | 录音结束时的提示音(on、off) |
| `voice-sound-style` | `woodblock` | 取 woodblock、sine、drop、bell、bubble、marimba、tick、glass、soft-fifth 之一 | — | 提示音的音色 |
| `voice-sound-volume` | `medium` | 取 low、medium、high 之一 | — | 提示音的音量 |
| `toolbar` | `on` | 取 on、off 之一 | — | 悬浮工具栏(on、off) |
| `symbol-width` | `half` | 取 half、full 之一 | — | 符号的宽度:half 半角、full 全角 |
| `punctuation` | `english` | 取 english、chinese 之一 | — | 标点的样式:english 英文标点、chinese 中文标点 |
| `pinyin-input` | `classic` | 取 classic、panel 之一 | — | 拼音输入方式:classic 逐键同步、预编辑在应用里;panel 面板输入(本地回显、自动切块、点字修改,要候选卡片) |
| `candidate-ui` | `custom` | 取 custom、system 之一 | — | 拼音候选窗:custom 用拼说自己的候选卡片、system 只用输入法框架自带的 |
| `candidate-theme` | `system` | 取 system、dai、indigo、amber、rouge、moss 之一 | — | 候选卡片的配色主题:system 跟随系统,或五套之一 |
| `candidate-scheme` | `auto` | 取 auto、light、dark 之一 | — | 候选卡片的明暗:auto 跟随系统 |
| `speech-engines` | `(空)` | 引擎 id 列表,用逗号、加号或空白分隔,id 只含字母、数字、_、- | `PINSHUO_SPEECH_ENGINES` | 语音识别引擎的偏好,如 doubao,sensevoice;空 = 用 Gateway 配置的全部引擎 |
| `pinyin-engines` | `(空)` | 引擎 id 列表,用逗号、加号或空白分隔,id 只含字母、数字、_、- | `PINSHUO_PINYIN_ENGINES` | 拼音后端的偏好,如 doubao,wanxiang;空 = 用 Gateway 配置的全部拼音后端 |
| `engine-restart-times` | `(空)` | 本地时间 HH:MM,逗号分隔,最多 4 个(如 04:00,16:30) | — | 上游引擎定时重启的时刻,本地时间 HH:MM,逗号分隔,最多 4 个,如 04:00;空 = 不定时重启(决策 0051) |
| `engine-restart-engines` | `(空)` | 引擎 id 列表,用逗号、加号或空白分隔,id 只含字母、数字、_、- | — | 参与定时重启的引擎 id,如 wanxiang,sensevoice;空 = 所有接入了监督程序的引擎(决策 0051) |

## 生效时机

- 候选窗样式、符号宽度、标点、拼音引擎偏好:前端每次按键或每段组合开始时重读,下一次按键或下一段组合生效。
- 语音键 `voice-key`:前端最多隔一秒重读,下一次按键生效,不用重启。
- 语音面板的大小、位置、屏幕、提示音、候选卡片配色:界面辅助进程在面板或卡片每次出现时重读。
- `voice-suffix-enabled` 和 `voice-suffix-text` 在每次语音上屏前重读。开关为 `on` 且内容非空时追加 `（内容）`。关闭开关保留内容，清空用 `pinshuo config unset voice-suffix-text`。`voice-suffix-blacklist` 同样每次上屏前重读:当前程序的标识（Wayland 的 app_id、X11 的 WM_CLASS）整串等于名单里某一项（不分大小写）时不追加后缀，识别文字照常上屏，压过开关和“尾”钮；只有 fcitx5 前端取得到程序标识，IBus 和 Windows 上名单不起作用；清空用 `pinshuo config unset voice-suffix-blacklist`。悬浮工具栏的“尾”钮能临时盖过开关（运行时目录里的 `voice-suffix-override`，`on` 或 `off`，登出即清），命令行不管它；要回到跟随设置，删掉那个文件或在工具栏上再点一次。
- `speech-engines`:每次按住语音键时重读。
- 环境变量非空时优先于文件(进程启动时就定了),这时改文件看不出变化。`pinshuo config get` 的 `env` 字段告诉你有没有这个变量可以设,它读不到前端进程的环境。

## 文件格式

每个设置项是配置目录里的一个文件,文件名就是设置项名,内容是规范写法加换行(列表是逗号连接)。前端读时宽松:没有文件、空文件、认不出的内容都按默认。命令行写时严格,不合法的值不写。所以不要手写这些文件,用 `pinshuo config set`。
