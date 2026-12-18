---
name: pinshuo
description: "Manage the Pinshuo input method on this machine with the `pinshuo` command line: add, list and remove voice hotwords (words speech recognition should favour) and voice terms (misrecognition corrections), view and edit the personal pinyin lexicon (words the Gateway learned from the user's pinyin choices; edited through the running Gateway), and read or change settings (voice key, candidate window style, symbol width, punctuation, sound, theme, which speech or pinyin engines to prefer). It edits the same files the input method frontends and the Gateway read, so changes apply on the next keystroke or next utterance without a restart. Use when the user wants Pinshuo to recognise a word, stop mis-hearing a term, or change a Pinshuo setting. It can also list the engines and restart one engine process through the running Gateway (`pinshuo engine list|restart`), and set the daily scheduled restart (`engine-restart-times`); starting, stopping or recreating containers is not part of it. 拼说 / 输入法设置 / 热词 / 语音热词 / 语音术语 / 个人拼音词库 / 拼音选词记录 / 词库 / 误识别 / 纠错词表 / 候选窗 / 全角半角 / 中文标点 / 语音键 / 提示音 / 引擎偏好 / pinshuo."
---

# Pinshuo 命令行

`pinshuo` 管理拼说输入法的两份词表(语音热词、语音术语)、个人拼音词库和设置。它读写的是前端和 Gateway 自己读的那些文件,所以不需要 Gateway 在运行,改完下一次按键或下一段语音就生效,不用重启。它不连 Gateway,也不启停容器。有两处例外:个人拼音词库,Gateway 把它放在内存里,所以命令先经 Gateway 的管理接口改,连不上才改文件(见规则 11);引擎命令 `engine list|restart` 只能经 Gateway 做(见规则 12)。

| 项目 | 说明 |
| --- | --- |
| 命令 | `pinshuo`(源码在拼说仓库的 `tools/pinshuo-cli`,库在 `crates/pinshuo-config`) |
| 配置目录 | `$XDG_CONFIG_HOME/pinshuo`,没有就 `~/.config/pinshuo`;Windows 是 `%APPDATA%\pinshuo` |
| 词表目录 | 环境变量 `PINSHUO_VOCABULARY_DIR`,否则 `$XDG_DATA_HOME/pinshuo/vocabulary`(Gateway 的默认位置) |
| 两份词表 | 语音热词 `hotwords/`、语音术语 `voice-terms/`,都在词表目录下,互相独立 |
| 个人拼音词库 | `$XDG_DATA_HOME/pinshuo/lexicon.jsonl`,没有就 `~/.local/share/pinshuo/lexicon.jsonl`;Gateway 学到的,不是词表 |
| 决策记录 | 拼说仓库 `docs/decisions/0038-cli-file-channel.md` |

用 `pinshuo paths` 看实际用的目录和词库文件。

## 使用这个 skill

这个文件夹就是 skill,别的项目引用它,不复制:

```bash
ln -s <拼说仓库>/skills/pinshuo .claude/skills/pinshuo
```

改动只在拼说仓库里做。命令行改了,要同步改这里的命令清单和 `references/settings.md`。

## 开始之前

```bash
bash skills/pinshuo/scripts/preflight.sh     # 只读:命令装了没有、目录在哪
```

命令没有装:在拼说仓库里 `cargo build --release -p pinshuo-cli`,产物是 `target/release/pinshuo`,放进 `PATH`(或 `cargo install --path tools/pinshuo-cli`)。命令行还没有随安装包发布。

## 规则

1. **只在用户要求时改。** 设置和词表是用户的个人数据,改了立刻影响他正在用的输入法。别为了试一试而改真实的设置或词表;要试就用 `--config-dir`、`--vocabulary-dir` 指向临时目录。
2. **用命令改,不手写文件。** 命令写的永远是规范写法,而且不合法的值会被拒绝;手写一个认不出的值,前端会悄悄按默认处理,看起来像"没生效"。
3. **先看再改。** 改设置前 `pinshuo config get <项>`,改词表前先 `list`,告诉用户改了什么、原来是什么。回到默认用 `pinshuo config unset <项>`。
4. **脚本里用 `--json`。** 标准输出是一个 JSON 值;失败时退出码是 1,标准错误是 `{"error": "..."}`。用法错误退出码是 2。
5. **分清两份词表。**
   - 语音热词:让**语音识别**偏向这个词。只要词,不含空白、不含 `#`。
   - 语音术语:"正确写法 ← 误识别写法",识别结果里的误识别写法会被替换。
   两份各管各的,删一份不动另一份。拼说**没有拼音热词**:打字时"想让某个词排在前面或打得出来",别拿语音热词凑数,用个人拼音词库(`pinshuo lexicon add 拼音 词`)——它才是拼音候选排序和补词读的东西(决策 0037)。它默认打开(决策 0042),但只在两个及以上拼音后端的融合路径里生效;Gateway 配置写了 `lexicon = false` 或只有一个拼音后端时,加了也没用,要告诉用户。
6. **两份词表都是 Gateway 在读的**,改完下一段语音生效。术语的一个误识别写法如果也映射到别的正确写法,命令会照写但报告歧义,Gateway 对有歧义的写法不替换:要告诉用户,让他决定删哪一条。术语两侧都不能含 `|`。已经有的词不会重复添加,返回 `changed: false`。
7. **删除只删匹配的行。** 词表的删除可能改多个文件,别的行(含注释)原样保留;命令会列出改动了哪些文件。
8. **词表目录可能是台阶输入法的。** 拼说自己的词表目录不存在、台阶的存在时,默认指向台阶的,改它也影响台阶。执行写操作前先 `pinshuo paths` 确认,不对就用 `--vocabulary-dir`。
9. **不要把密钥写进词表或设置。** 这些文件是明文,识别日志之外的任何地方都可能被看到。引擎的密钥(如 azure 的 `credentials.env`)不归这个命令管。
10. **个人拼音词库是用户的输入记录,按隐私对待。** 只在用户要看时才 `lexicon list`,别把内容贴进别处、别写进文档或日志。`add` 是用户明确要的词才加;`remove`、`clear` 前先说明要删什么(`clear` 不能撤销,要 `--yes`,先让用户确认)。
11. **词库命令先走 Gateway。** Gateway 把词库放在内存里并定时写回文件,所以 `lexicon` 命令先连它的管理接口(`PINSHUO_GATEWAY_ADDR`,或 `--gateway`,或 `deploy/pinshuo.sh` 的默认 socket),改动立刻生效,不用停 Gateway。结果里 `via` 是 `gateway` 就是改在运行中的 Gateway 里。连不上、或 Gateway 没开词库时才改文件(`via` 是 `file`,带 `note`):这时 Gateway 如果占着文件锁,命令会被拒绝(退出码 1)。不要自己去删 `.lock` 或手改 `lexicon.jsonl`,那样会被覆盖或写坏。`--offline` 强制改文件,别在 Gateway 运行时用。Gateway 的 `gateway.toml` 里配了 `lexicon_path` 又要改文件时,用 `--lexicon-file` 指过去;配了 `"off"` 就没有文件。
12. **引擎只能重启进程,不能启停容器。** `pinshuo engine list` 看引擎是否健康、有没有接入监督程序、重启过几次;`pinshuo engine restart <id>` 立即重启那个引擎的进程(容器不重建,Wine 系要几十秒才就绪,期间该引擎不可用),**先说明影响并得到用户同意再重启**,别在用户正在打字或说话时重启。两个命令只经运行中的 Gateway,连不上就报错,没有改文件的退路;报"没有接入监督程序"说明是旧镜像,要重建镜像,别去 `podman restart`。每天固定时刻自动重启用设置项 `engine-restart-times`(如 `pinshuo config set engine-restart-times 04:00`)和 `engine-restart-engines`。`speech-engines`、`pinyin-engines` 只是"偏好哪几个引擎",不会启动或停止任何容器。启停容器是拼说仓库 `deploy/pinshuo.sh` 的事,要用户明确同意再碰。

## 命令

```bash
# 设置
pinshuo config list                           # 全部设置项和此刻的值(标出是不是默认)
pinshuo config get symbol-width
pinshuo config set symbol-width full          # 全角
pinshuo config set punctuation chinese        # 中文标点
pinshuo config set candidate-ui system        # 只用输入法框架自带的候选窗
pinshuo config set voice-suffix-text "这段信息来自于语音识别"  # 上屏时自动加中文括号
pinshuo config set voice-suffix-enabled on    # 改为 off 可关闭并保留内容
pinshuo config set voice-suffix-blacklist qq,telegram   # 这些程序里不加后缀(fcitx5 才取得到程序标识)
pinshuo config set speech-engines doubao sensevoice   # 语音引擎的偏好(列表可以分开写)
pinshuo config unset speech-engines           # 回到默认:用 Gateway 配置的全部引擎

# 语音热词(语音识别偏向的词)
pinshuo voice-hotword list
pinshuo voice-hotword add 拼说
pinshuo voice-hotword remove 拼说

# 语音术语(正确写法 ← 误识别写法)
pinshuo voice-term list
pinshuo voice-term add HagiCode 哈基扣 哈吉code
pinshuo voice-term remove HagiCode 哈基扣     # 只去掉一个误识别写法
pinshuo voice-term remove HagiCode            # 删掉它的全部行

# 个人拼音词库(Gateway 运行时经它的管理接口改,不用停)
pinshuo lexicon list                          # 拼音 / 词 / 次数 / 距上次使用多少天
pinshuo lexicon add pinshuo 拼说              # 次数默认 5;已有就调整次数
pinshuo lexicon add pin'shuo 拼说 --count 9   # 调整次数(拼音的大小写、撇号、空格不影响)
pinshuo lexicon import words.txt              # 批量导入,每行「词 拼音」,# 开头和空行跳过;- 读标准输入
pinshuo lexicon import words.txt --dry-run    # 只报告新增/调高/不动各几条,不写
pinshuo lexicon import words.txt --count 4    # 导入次数,默认 3、最大 4(不越过首位阈值)
pinshuo lexicon remove 拼说                   # 删这个词的全部条目
pinshuo lexicon remove 拼说 --letters pinsuo  # 只删这一条
pinshuo lexicon clear --yes                   # 清空,不能撤销
pinshuo lexicon path                          # 词库文件的位置(回退到文件时用)
pinshuo --gateway unix:/run/user/1000/pinshuo/gateway.sock lexicon list   # 指定 Gateway 地址

pinshuo engine list                           # 引擎:登记/健康/监督/重启次数/已运行多久(要 Gateway 在运行)
pinshuo engine restart wanxiang               # 立即重启这个引擎的进程(容器不重建;先征得用户同意)

pinshuo paths                                 # 实际用的配置目录、词表目录和词库文件
```

全部设置项、合法取值和生效时机见 [references/settings.md](references/settings.md)。

## 常见情况

| 用户说 | 做什么 |
| --- | --- |
| "让拼说认识 XXX" | `voice-hotword add`;如果它常被听成别的字,再 `voice-term add XXX <听成的字>` |
| "一批词都要让打字认识" | 写成每行 `词 拼音` 的文件,先 `lexicon import 文件 --dry-run` 给用户看,确认后去掉 `--dry-run`。有一行不合法整个文件都不导入;已有且次数不低于导入次数的条目不动 |
| "打字时让 XXX 好打 / 排前面" | 没有拼音热词。用 `lexicon add 拼音 XXX`(次数调大一点更靠前),并确认 Gateway 没写 `lexicon = false`、有两个以上拼音后端(关了时命令会改文件并提示,开启后才生效) |
| "它老是把我不想要的词排前面" | `lexicon list` 找到那一条,`lexicon remove 词` 或用 `add --count` 调低 |
| "看看/清掉拼说记住了我什么" | `lexicon list` / `lexicon clear --yes`(先确认) |
| "它老是把 A 听成 B" | `voice-term add A B`,先 `voice-term list` 看有没有冲突 |
| "改成全角" / "用中文标点" | `config set symbol-width full` / `config set punctuation chinese` |
| "别用你们的候选卡片" | `config set candidate-ui system` |
| "换个提示音" | `config set voice-sound-style <名字>`,名字见 `references/settings.md` |
| "只用某个语音引擎" | `config set speech-engines <id>`;用户没说清是哪个 id 就先问,不要猜 |
| "重启某个引擎 / 引擎卡住了" | `engine list` 看它有没有接入监督程序,再 `engine restart <id>`(先征得同意) |
| "每天夜里自动重启引擎" | `config set engine-restart-times 04:00`(最多 4 个时刻);只重启部分引擎再设 `engine-restart-engines` |
| "把引擎关掉 / 重启 Gateway" | 超出这个 skill 的范围,命令行只能重启引擎进程,不管容器启停 |
