# 0038 命令行 `pinshuo`:改设置、语音热词、语音术语和个人拼音词库的文件,不新增管理协议;引擎启停暂不做

状态:已接受(2026-12-14),同日补充个人拼音词库(Gateway 运行时改词库的办法见 0041:经管理服务,这里的"先停 Gateway"只在回退到文件时适用)(第 3 条末尾和后果里的"个人拼音词库")。第一期做设置、语音热词、语音术语和个人拼音词库。不推翻前面的决定;`docs/` 里谈到"设置面板写文件"的地方(0025 等)仍然成立,命令行是同一批文件的另一个写入口。

## 背景

想要一个全功能的命令行,管热词、设置、引擎启停,并且让 AI 代理能用它。现状是:

- **设置**是配置目录(`$XDG_CONFIG_HOME/pinshuo/`,Windows 是 `%APPDATA%\pinshuo`)里的单词文件,界面辅助进程的设置面板和悬浮工具栏写,前端每次按键或每次出面板时重读。没有设置服务,没有协议消息。
- **热词和语音术语**是词表目录里的 `hotwords/*.txt`、`voice-terms/*.txt`,Gateway 按修改时间重读(决策 0008)。容器里只读挂载,所以在宿主机上写。`hotwords/` 每行是 `词 拼音`,但 Gateway 只拿词去偏向语音识别,拼音没人读;台阶输入法共用这个目录。
- **引擎启停**靠 `deploy/pinshuo.sh`(podman,Linux 容器),Windows 上另有一套。Gateway 没有管理接口,`ClientService` 只有会话和状态。

## 决定

1. **第一期的通道是文件。** 命令行直接读写前端和 Gateway 读的那些文件,不连 Gateway,Gateway 不在运行也能用;改了下一次按键或下一段语音就生效。不新增 `protocol/admin/`,不动任何 `.proto`。放弃了"先加管理 RPC 再让命令行去调":它要改契约和 Gateway,而设置本来就是文件;热词写文件和写 RPC 的效果一样,Gateway 已经会重读。
2. **引擎启停这一期不做。** 它需要先决定包装 `deploy/pinshuo.sh` 还是给 Gateway 加管理 RPC,Windows 上怎么办也没定,到时另写一份决策。命令行里没有 `engine start/stop` 的占位。`speech-engines`、`pinyin-engines` 两个设置项是"偏好哪几个引擎",已有,不是启停。
3. **把读写规则收成一个库 `crates/pinshuo-config`**(纯逻辑,只依赖 `thiserror`、`serde_json`):
   - `paths`:配置目录和词表目录。配置目录的规则从 `frontends/core/src/config_files.rs` 搬来,前端核心改成调它;词表目录和 Gateway 的 `default_directory` 一致(`PINSHUO_VOCABULARY_DIR`,否则 `$XDG_DATA_HOME/pinshuo/vocabulary`,自己的不存在而台阶的存在就用台阶的)。Windows 没有默认词表目录(Gateway 只在容器里跑),要用 `--vocabulary-dir` 指定。
   - `settings`:16 个设置项的表(文件名、合法取值、默认值、环境变量)。**读宽松、写严格**:读时认不出按默认(与前端一致,`Source::InvalidFile` 会说明),写时不合法的值拒绝且不改文件;写进去的永远是规范写法加换行;`unset` 删文件等于默认。写走临时文件加改名,读的一方不会读到半个文件。
   - `vocabulary`:**两份词表**的列出、添加、删除:

     | 词表 | 目录 | 每行 | 谁读 |
     | --- | --- | --- | --- |
     | 语音热词 | `hotwords/*.txt` | `词 [拼音]` | Gateway:识别时偏向的词(决策 0008)。拼音它不读;台阶共用 |
     | 语音术语 | `voice-terms/*.txt` | `正确写法 \| 误识别写法 [\| …]` | Gateway:把误识别写法替换成正确写法 |

     添加只写各自子目录里的 `cli.txt`,已经在任何文件里的不重复;删除可以改任何 `*.txt`,但只删匹配的行,别的行(含注释和 CRLF)原样保留。术语的误识别写法不分 ASCII 大小写,和 Gateway 一致;新写的误识别写法如果也映射到别的正确写法,照写但报告歧义(Gateway 对有歧义的写法整条丢弃)。
   - `lexicon`:**个人拼音词库** `lexicon.jsonl`(决策 0037,Gateway 从用户选过的词里学到的 (拼音字母, 文字, 次数, 最近使用时间))的列出、添加、调整、删除。它**不是拼音热词**:没人手写它,是 Gateway 学出来的;命令行是让用户直接看、补、改、删的入口。规则:
     - 格式和 Gateway 一致(第一行 `{"v":1}`,每行 `{"l","t","c","u"}`,行按键排序,文件 0600、目录 0700,临时文件加改名)。文件存在但格式不对时命令行不动它(Gateway 启动时才会改名成 `.bak`)。
     - **Gateway 运行时命令行只读不写。** Gateway 启动后一直拿着 `<文件>.lock`,并每隔约 2 秒把内存里的词库写回文件,这时改文件会被覆盖;所以命令行写之前先拿同一把锁,拿不到就拒绝(退出码 1,提示先停 Gateway),列出不要锁。这和 `pinshuo-gateway --lexicon-forget`、`--lexicon-clear` 一致。
     - `add 拼音 词 [--count N]` 是添加,已有同一条就把次数改成 N(调整);最近使用时间记成现在。默认次数 5:Gateway 只让次数不少于 2 的条目参与排名,首选得分门槛缺省 5.0,得分随时间按半衰期(缺省 30 天)减半,所以手动加的词不会永久置顶。拼音字母按 Gateway 比较预编辑的写法规范化(小写、去撇号和空格、`ü` 写成 `v`)。词至少两个字、不能全是 ASCII、不含空白(取自 Gateway 的学习门槛里与配置无关的部分;字数上限 `lexicon_max_chars` 是 Gateway 配置,命令行不拦)。
     - `remove 词 [--letters 拼音]` 删这个词的全部条目或指定的一条;`clear` 要 `--yes`。
     - 路径默认 `$XDG_DATA_HOME/pinshuo/lexicon.jsonl`(没有就 `~/.local/share/…`),和 Gateway 的 `path_from_setting(None)` 一致;`gateway.toml` 里配了 `lexicon_path` 就要用 `--lexicon-file` 指过去。写 `lexicon_path = "off"`(只用内存)时没有文件可改。
     - 词库是用户输入的记录,属于隐私:命令只在用户要求 `list` 时打印内容;错误信息和日志里不带词。
4. **命令行叫 `pinshuo`**(`tools/pinshuo-cli`,二进制名 `pinshuo`,Rust、clap),只有 `config list|get|set|unset`、`voice-hotword list|add|remove`、`voice-term list|add|remove`、`lexicon list|add|remove|clear|path`、`paths`。`--json` 时标准输出是一个 JSON 值、错误是标准错误上的 `{"error": "..."}`,给脚本和代理用。退出码:0 成功,1 操作被拒绝,2 用法错误。`--config-dir`、`--vocabulary-dir`、`--lexicon-file` 覆盖默认位置(测试和多实例用)。
5. **Skill 放在本仓库的 `skills/pinshuo/`,不随命令行或安装包发布。** 格式照 `local-cat` 的 `skills/local-cat/`:一个文件夹,`SKILL.md`(前置信息 `name`、`description`)加 `references/`、`scripts/`;别的项目用符号链接引用,不复制,改动只在本仓库做。`SKILL.md` 里的命令清单要与命令行一致,命令行改了同步改。

## 后果

- **界面辅助进程还没有用这个库(0043 起已经用了:配置目录规则和词表页的读写;取值表仍各有一份,靠面板的对照测试盯住)。** `frontends/ui` 是独立的 Cargo 工作区(cxx-qt),它的 `settings.rs` 仍有一份自己的取值表。现在两边靠测试对齐的只有符号设置(`pinshuo-config` 的测试对照 `pinshuo-symbols`),其余设置项的合法取值在两处各写一份。后续:让 `frontends/ui` 依赖 `pinshuo-config`(路径依赖,在容器里构建要确认 `crates/` 在构建上下文里),删掉重复的表。
- **个人拼音词库的读写也有两份。** `gateway/src/lexicon.rs` 的 `read_file`、`write_file`、锁和库里的 `lexicon` 模块各写了一份(Gateway 的是私有的);`gateway` 的测试 `files_and_lock_agree_with_the_cli_library` 保证互相读得懂、认同一把锁。以后可以把文件的读写抽进库里让 Gateway 用。
- **直接改个人拼音词库文件要先停 Gateway。** 这是 Gateway 把词库放内存、定时写回的结果。运行时改词库的办法是经管理服务(决策 0041),命令行先走它,连不上才改文件。
- **Gateway 的词表解析也是单独一份,靠一个测试对齐。** 库里的行解析按 `gateway/src/vocabulary.rs` 的规则另写了一份;`gateway` 把 `pinshuo-config` 作为开发依赖,`files_written_by_the_cli_library_are_read_as_written` 用库写语音热词和术语再让 Gateway 读,确认读得到、删掉后读不到。只覆盖这个用例,以后可以把行解析抽进库里让 Gateway 直接用。
- **没有拼音热词,个人拼音词库不是它。** 做过一版(`pinyin-hotwords/`,每行 `词 拼音`,给拼音输入用),查代码发现没有任何程序读它:Gateway 的 `list_files` 只认 `voice-terms` 和 `hotwords`,拼音候选路径不碰词表,`vocabulary` 特性限定在语音范围、万象等拼音后端不接收词表。是死数据,所以删掉了。要做,得先决定谁来消费:Gateway 把它导入个人拼音词库(决策 0037 的"`词 拼音` 导入"后续,导入的条目要有自己的初始计数)是最小的路;下发给拼音后端要新增能力、改契约。到那时另写决策,命令行再加。
- **命令行不装进安装包。** 这一期只有可构建、可测试的程序和 Skill。装进 Windows NSIS 安装器和 Linux 的 RPM、DEB(需要 `PATH` 处理和 `package-check*` 里的检查)是单独的工作。
- **词表和设置的并发写不加锁**(个人拼音词库加锁,见上)。同时跑两个 `pinshuo` 改同一个文件,后写的会覆盖先写的那一行追加;单文件写本身是原子的,不会留下半个文件。命令行和设置面板同时写同一个设置项同理,后写的生效。
- **词表目录可能是台阶输入法的。** 自己的目录不存在、台阶的存在时,默认指向台阶的,改它也影响台阶。`pinshuo paths` 会显示实际用的目录。
- **令牌、密钥不经过这里。** 设置项里没有密钥;azure 的密钥在它自己的目录里,命令行不碰。

## 补充:`lexicon import`(批量导入个人拼音词库)

决策 0037 把"`词 拼音` 导入"列为后续,这里落地了命令行一侧,Gateway 不改:

- `pinshuo lexicon import <文件|-> [--count N] [--dry-run]`。文件格式与决策 0008 的 `hotwords/*.txt` 一样,每行 `词 拼音`,`#` 和空行跳过,拼音可含空格和撇号。
- **整体校验,有错就一条都不写**:任何一行不合法,按行号全部列出后退出(退出码 1)。同一 (拼音, 词) 只取第一条。
- **次数默认 3,最大 4**。0037 要求导入的条目不能一次越过首位阈值(得分 5.0);3 让词参与排序和补词(≥2 且衰减后仍有加分),又低于首位。要更高的次数用 `add --count`。
- **不压低用户的记录**:已有条目次数不低于导入次数就不动;低于则调高到导入次数。再导一次同一个文件不产生变化。
- 走和其他词库命令同一条路:先经管理服务交给运行中的 Gateway,连不上或没开词库才改文件。Gateway 一侧还是一条条 `LexiconUpsert`,没有新增 RPC,`AdminService` 的冻结清单不变。
- 没做:每行带次数、从语音热词文件自动同步、给拼音后端下发词表(要改引擎契约,另写决策)。
