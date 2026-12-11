# 讯飞输入法后端:给你自己的 AI 用的提示词

*iFlytek IME backend: prompts for your own AI assistant.*

本仓库不含把 讯飞输入法 接成后端的做法、代码、安装包或镜像,也不发布它们。本目录除这份文件外,其余内容都只在本机,被 `.gitignore` 忽略。
下面的提示词只写 Pinshuo 一侧已提交代码的行为(契约、登记、部署方式、速度要求)、边界和交付要求,不写具体接法:接法由你的助手按你手上的软件调查。把它交给你自己的 AI 编码助手,在你自己合法安装并持有授权的前提下,在本机完成。通用说明见 [`docs/commercial-backend-prompt.md`](../../docs/commercial-backend-prompt.md)。

This repository contains no method, code, installer or image for connecting iFlytek IME as a backend, and does not publish any. Everything in this directory except this file stays on your machine and is ignored by `.gitignore`.
The prompts below describe only what the committed Pinshuo code does (the contract, registration, deployment and speed requirements), the boundaries and what to deliver. They do not say how to connect: your assistant investigates that for the software you have. Give one to your own AI coding assistant, provided you installed the software yourself and hold a valid license.

## 中文提示词

````text
你是我的编码助手。请在我本机的 Pinshuo 仓库(当前工作目录)里,把我自己合法安装并持有授权的输入法「讯飞输入法」接成 Pinshuo 的一个本机后端。

## 这个后端在仓库里的位置(以仓库里已提交的代码为准)

- 后端 id 是 `xunfei`,一个后端同时声明拼音和语音,两者共用同一个输入法,声明 `feature.pinshuo.dev/exclusive`。
- deploy/gateway.toml 已经登记了它:地址 `unix:/run/pinshuo/xunfei.sock`,`request_timeout_ms = 2000`,后端声明了优先级(拼音 40、语音 40,数字小的在前),Gateway 启动时自动把它排进 `pinyin_engines` 和 `speech_engines`(决策 0029)。所以不需要改 Gateway 代码,也不需要改任何已提交的配置;后端没起来时那一路显示不可用。
- 本机目录是 backends/xunfei/(Rust 包)和 backends/asr/services/xunfei/(容器,Containerfile 在 backends/asr/services/xunfei/Containerfile),在 deploy/compose.override.yaml 里作为 `asr-xunfei` 服务起;deploy/pinshuo.sh 把它当作语音引擎 `xunfei`,`build asr-xunfei` 和 `up` 靠那个 Containerfile 是否存在判断有没有源码。这两个目录都被 .gitignore 忽略。

## 先读,再动手

- AGENTS.md(尤其"架构"和"约定"两节)。
- protocol/engine/README.md 和 protocol/engine/engine.proto:后端只通过这份 gRPC 契约和 Gateway 说话,后端不知道别的后端,也不知道前端。契约里每个 RPC 的约定、错误码和隐私约定都要照着实现。
- backends/fake(含 README.md 和 tests/contract.rs):确定性的参考实现和契约测试的写法。
- backends/wanxiang:一个真实的拼音后端,看启动顺序、健康状态、命令行、退出码和测试的写法。backends/asr 是已有的语音适配后端,做语音时可参照。
- deploy/gateway.example.toml、deploy/gateway.toml、deploy/compose.yaml、deploy/pinshuo.sh:后端怎么登记、怎么起。
- docs/decisions/0003(后端布局)、0009 和 0018(多拼音后端的聚合)、0021(分段解析与慢路淘汰)。

## 后端必须做到的(Gateway 实际依赖这些行为)

进程与健康
- 命令行至少有 `--listen <unix:/绝对路径 | tcp:127.0.0.1:端口>` 和 `--engine-id <id>`。取值无效直接报错并以退出码 2 退出,不静默改用默认值;启动或运行失败退出码 1;收到 Ctrl-C 或 SIGINT 正常退出(0),并删除自己的 socket 文件。unix 路径必须是绝对路径,父目录存在,路径本身不存在,不覆盖已有文件。
- 先起 gRPC 服务,`GetHealth` 报启动中(`HEALTH_REASON_STARTING`);再在后台检查依赖、启动输入法。缺依赖或启动失败时服务保持运行,`GetHealth` 报不可用或依赖缺失并在 `detail` 里说明缺什么;不要直接退出。后端缺席时 Gateway 照常启动,这一路显示不可用,后端起来后自动恢复。
- `GetCapabilities` 只声明它真能做的(协议主版本 `protocol.major` 为 1;能力是注解里的特性,例如 `feature.pinshuo.dev/pinyin`、`feature.pinshuo.dev/speech`,值是修订号 `"1"`)。拼音和语音共用同一个引擎时声明 `feature.pinshuo.dev/exclusive`:同一时间只有一个拼音组合或语音会话,冲突返回业务错误码(`ENGINE_HELD_BY_PINYIN`、`ENGINE_HELD_BY_SPEECH`、`SESSION_SPEECH_IN_PROGRESS`),不排队,也不用 gRPC 传输错误代替。
- 业务错误放在响应的 `error` 分支里;gRPC 状态码只用于传输和协议层面的失败。没声明的可选能力被调用时返回 `UNIMPLEMENTED`。

拼音(如果声明)
- `PinyinKey` 的按键是 Windows 虚拟键码;字母追加到组合,退格删最后一个字母,Esc 清空并返回 `CANCELLED`;空格、数字、翻页键在组合中返回 `UNHANDLED`:选词走 `PinyinSelect`,翻页由 Gateway 做。具体取舍对照 backends/fake 的行为表。
- 候选是全表(`CandidateList.texts`),`page_size` 默认 5;`PinyinSelect` 的 `index` 是全表下标;快照只对发起它的 `session_id` 有效,过期返回 `STALE_SNAPSHOT`。部分上屏返回 `COMMITTED`,带 `commit_text` 和剩余的 `preedit`,候选按剩余拼音重新生成。
- 尽量给出 `consumed_lens`:多个拼音后端并存时,Gateway 靠它判断相同文字的候选是否等价,部分选词后让其余后端对齐到剩余拼音(0009)。预编辑里允许有撇号,Gateway 比较时只看字母;预编辑里有字母和撇号以外的字符时,这一路无法重放而被踢出该段组合。
- `PinyinReset` 必须彻底:清空组合,让旧快照失效。Gateway 会"先重置、再把这一段的字母逐个重放"来对齐各后端或重算某一段(0009、0021),所以重放后的预编辑和候选必须与全新输入完全一致。后端多是单实例引擎:不同 `session_id` 的组合不能串,重置要让出引擎。
- 速度是硬指标:次要拼音后端的按键超过 `pinyin_lane_wait_ms`(默认 150 毫秒)没回答就退出该段组合;逐段解析的次要后端限时默认 600 毫秒;连续 3 次没赶上会被淘汰数秒再试探(0021)。所以第一页候选要尽快给出。读更深的页:声明 `feature.pinshuo.dev/candidate-depth` 并实现 `PinyinCandidates`(只读、不改变组合、返回的候选前面部分与此前一致,只在后面追加);做不到就别声明,也不要靠拖慢按键换候选数。

语音(如果声明)
- 音频不经过 Pinshuo:引擎自己读麦克风,Gateway 只发 `SpeechPress`、`SpeechRelease`、`SpeechPoll`、`SpeechAck`、`SpeechCancel`,收文字(和可选的电平)。同一时间只有一个语音会话。
- `SpeechPoll` 返回 `pending`、`draft`(中间结果,可变)、`final_result`(可确认,可以重复返回)或 `no_speech`(会话结束,不需要 ack)。`SpeechAck` 在没有 final 时返回 `FINAL_NOT_READY`;`SpeechCancel` 随时可以,丢弃草稿和结果、释放引擎,不重启引擎。不属于该会话的请求返回 `UNKNOWN_SESSION`。
- 可选:`feature.pinshuo.dev/speech-level`(录音中的输入电平,0 到 1,只是一个数,不保存音频)和 `feature.pinshuo.dev/vocabulary`(`SetVocabulary` 整表下发,只当作"这些词要认对"的提示,不是替换规则)。没声明的 Gateway 不会调用。
- 松开后等最终结果的上限由 Gateway 的 `speech_final_timeout_ms`(默认 10000)决定,超过就结束这段语音,拼音照常可用。

隐私
- 日志、标准错误和 `GetHealth.detail` 里不得出现我键入的拼音、预编辑、候选、识别文字、词表内容,只记数量、状态码、错误码和会话标识。

## 接法由你自己调查

- 先找这个输入法有没有官方的公开接口(开放平台、SDK、输入法框架的插件接口),优先用它们。
- 把你找到的可行方案、各自的代价和风险先告诉我,等我选定后再实现。不要自行决定。
- 如果唯一的办法要绕过授权校验、破解或改动软件本身、绕过登录或加密、或违反它的使用条款,停下来告诉我,不要做。授权条款不清楚时同样先问我。

## 放在哪里、怎么跑

- 源码、Containerfile、脚本、笔记放在 backends/xunfei/ 和 backends/asr/services/xunfei/ 下(都已被 .gitignore 忽略)。
- 如果用 Rust:在被忽略的 backends/Cargo.toml 里建一个独立的 Cargo 工作区(workspace 表照抄根 Cargo.toml,`pinshuo-proto` 用 `path = "../../crates/pinshuo-proto"`)。不要把它加进根 Cargo.toml 的 `members` 或 `default-members`,也不要改根 Cargo.lock;根工作区和 CI 因此不受影响。构建:`cd backends && cargo build --release -p <包名>`。
- 起服务:在被忽略的 deploy/compose.override.yaml 里加 `asr-xunfei` 服务(把 `${PINSHUO_RUN_DIR:-/run/user/1000/pinshuo}` 挂到容器内 `/run/pinshuo`,`init: true`,`stop_signal: SIGINT`,参数 `--listen unix:/run/pinshuo/xunfei.sock --engine-id xunfei`;语音要读麦克风,再把 `PINSHUO_PULSE_SOCKET` 挂进容器并设 `PULSE_SERVER`)。socket 完整路径要短(deploy/compose.yaml 的注释要求短于 90 字节)。
- 要输入电平,参照 backends/asr 的 `--level-command`:它读到的是 s16le 单声道原始音频,只算音量,不保存。
- deploy/pinshuo.sh 已经把 `xunfei` 当语音引擎处理,不要为它改。

## 验证

- 契约测试照 backends/fake/tests/contract.rs 的写法:经 gRPC 客户端对真的服务调用(unix socket 和回环 TCP)。测试用假桥接或假引擎,没有商业软件也要能跑过。覆盖能力声明、候选、选词、重置后重放、健康状态、超时与失败、日志不含文字。
- 改完后在仓库根跑 `cargo test -p pinshuo-gateway --test backends --test client_pinyin --test client_voice --test client_multi_pinyin --test client_multi_speech`,确认没有影响已提交的部分。
- 用真实软件的冒烟只在我的机器上手工做。报告里分开写"在真实软件上验证过的"和"只用假桥接验证的",没验证的就写没验证,不要写成已验证。

## 硬性约束

- 所有商业软件相关的内容只留在本机:源码、脚本、Containerfile、安装包、运行时数据、Wine 前缀、镜像、密钥、令牌。提交前用 git status 确认没有一个被跟踪。
- 不要提交、不要推送、不要发布;不要把它加进 .github/workflows/containers.yml 的构建矩阵或任何 CI。
- 不要把"怎么接"的做法写进任何会被提交的文件(README、AGENTS.md、docs/、本文件、决策记录、代码注释、提交说明)。要记笔记,写在被忽略的本机文件里。
- 不要修改已提交的 protocol/、gateway/、deploy/ 下的文件和根 Cargo.toml、Cargo.lock;确实需要改时,先停下来问我。
- 不要修改与此无关的文件,不要动已有的未提交改动。
- 不要读取或上传我的个人数据、账号凭据;需要联网的功能先告诉我它连到哪里。

## 完成后的报告

选了哪种接法及原因;改了哪些文件(分"会被提交"和"只在本机"两类,正常情况下前一类应为空);测试的命令和输出;能力声明的内容;各操作实测的耗时;已知限制;升级这个输入法版本后需要重新验证的地方。
````

## English prompt

````text
You are my coding assistant. In the Pinshuo repository on my machine (the current working directory), connect the IME "iFlytek IME", which I installed myself and hold a valid license for, as a local Pinshuo backend.

## Where this backend sits in the repository (as committed code says)

- The backend id is `xunfei`. One backend declares both pinyin and voice; both share the same IME, so it declares `feature.pinshuo.dev/exclusive`.
- deploy/gateway.toml already registers it: address `unix:/run/pinshuo/xunfei.sock`, `request_timeout_ms = 2000`, and the backend declares its priorities (pinyin 40, voice 40; smaller comes first), so the Gateway puts it in both `pinyin_engines` and `speech_engines` automatically at start-up (decision 0029). So no Gateway code and no committed config needs to change; while the backend is down that lane shows as unavailable.
- The local directories are backends/xunfei/ (a Rust package) and backends/asr/services/xunfei/ (the container; its Containerfile is backends/asr/services/xunfei/Containerfile), started as the `asr-xunfei` service from deploy/compose.override.yaml. deploy/pinshuo.sh treats it as the voice engine `xunfei`, and `build asr-xunfei` and `up` decide whether source exists by whether that Containerfile exists. Both directories are ignored by .gitignore.

## Read first, then act

- AGENTS.md (especially the "架构" (architecture) and "约定" (conventions) sections; they are in Chinese).
- protocol/engine/README.md and protocol/engine/engine.proto: a backend talks to the Gateway only through this gRPC contract and knows neither other backends nor the frontend. Implement every RPC convention, error code and the privacy convention in it.
- backends/fake (its README.md and tests/contract.rs): the deterministic reference implementation and the contract-test style.
- backends/wanxiang: a real pinyin backend; see its start-up order, health states, command line, exit codes and tests. backends/asr is the existing voice adapter backend; use it as a reference for voice.
- deploy/gateway.example.toml, deploy/gateway.toml, deploy/compose.yaml, deploy/pinshuo.sh: how a backend is registered and started.
- docs/decisions/0003 (backend layout), 0009 and 0018 (multi-pinyin aggregation), 0021 (segment resolution and slow-lane eviction).

## What the backend must do (the Gateway really depends on this)

Process and health
- The command line has at least `--listen <unix:/absolute/path | tcp:127.0.0.1:port>` and `--engine-id <id>`. An invalid value is an error with exit code 2, never a silent default; a start-up or runtime failure exits with 1; Ctrl-C or SIGINT ends normally (0) and removes the backend's own socket file. A unix path must be absolute, its parent must exist, the path itself must not exist, and nothing existing is overwritten.
- Start the gRPC server first, with `GetHealth` reporting starting (`HEALTH_REASON_STARTING`); then check dependencies and start the IME in the background. If a dependency is missing or start-up fails, keep the server running and let `GetHealth` report unavailable or dependency-missing, with what is missing in `detail`; do not exit. When a backend is absent the Gateway still starts and shows that lane as unavailable, and recovers when the backend comes up.
- `GetCapabilities` declares only what the backend can really do (`protocol.major` is 1; capabilities are features in the annotations, for example `feature.pinshuo.dev/pinyin` and `feature.pinshuo.dev/speech`, with the revision `"1"` as value). When pinyin and voice share one engine, declare `feature.pinshuo.dev/exclusive`: only one pinyin composition or voice session at a time, and a conflict returns a business error code (`ENGINE_HELD_BY_PINYIN`, `ENGINE_HELD_BY_SPEECH`, `SESSION_SPEECH_IN_PROGRESS`), without queueing and without a gRPC transport error instead.
- Business errors go in the response's `error` branch; gRPC status codes are for transport and protocol failures only. An optional capability that was not declared returns `UNIMPLEMENTED` when called.

Pinyin (if declared)
- Keys in `PinyinKey` are Windows virtual-key codes. A letter is appended to the composition, backspace removes the last letter, Esc clears it and returns `CANCELLED`; space, digits and paging keys during a composition return `UNHANDLED`, because selection goes through `PinyinSelect` and paging is done by the Gateway. Follow the key table in the backends/fake README for the exact choices.
- Candidates are the full list (`CandidateList.texts`) and `page_size` defaults to 5. `PinyinSelect.index` is an index into the full list. A snapshot is valid only for the `session_id` that got it, and an expired one returns `STALE_SNAPSHOT`. A partial commit returns `COMMITTED` with `commit_text` and the remaining `preedit`, and the candidates are regenerated for the remaining pinyin.
- Provide `consumed_lens` where you can. With several pinyin backends the Gateway uses it to decide whether candidates with the same text are equivalent and to align the other backends to the remaining pinyin after a partial selection (0009). Apostrophes in the preedit are fine, since the Gateway compares letters only; any other non-letter character makes replay impossible and the lane drops out of that composition.
- `PinyinReset` must be thorough: clear the composition and invalidate old snapshots. The Gateway "resets, then replays the letters of a segment one by one" to align backends or to recompute one segment (0009, 0021), so after a replay the preedit and candidates must be identical to fresh input. Backends are usually single-instance engines: compositions of different `session_id`s must not mix, and a reset must release the engine.
- Speed is a hard requirement. A secondary pinyin backend that does not answer a key within `pinyin_lane_wait_ms` (default 150 ms) drops out of that composition; for segment resolution the default limit for secondary backends is 600 ms; three misses in a row get a lane evicted for a few seconds before it is probed again (0021). So deliver the first page of candidates as fast as you can. For deeper pages, declare `feature.pinshuo.dev/candidate-depth` and implement `PinyinCandidates` (read-only, no change to the composition, the earlier part of the returned list identical to what was returned before, only appended to). If you cannot, do not declare it, and do not slow down keys to get more candidates.

Voice (if declared)
- Audio does not pass through Pinshuo: the engine reads the microphone itself, and the Gateway only sends `SpeechPress`, `SpeechRelease`, `SpeechPoll`, `SpeechAck` and `SpeechCancel` and receives text (and optionally a level). Only one voice session at a time.
- `SpeechPoll` returns `pending`, `draft` (an intermediate result that may change), `final_result` (can be confirmed, and may be returned repeatedly) or `no_speech` (the session ends, no ack needed). `SpeechAck` returns `FINAL_NOT_READY` when there is no final yet; `SpeechCancel` is allowed at any time, drops the draft and result and releases the engine without restarting it. A request that does not belong to the session returns `UNKNOWN_SESSION`.
- Optional: `feature.pinshuo.dev/speech-level` (the input level while recording, 0 to 1, just a number, no audio kept) and `feature.pinshuo.dev/vocabulary` (`SetVocabulary` sends the whole list; treat it only as a hint that these words must be recognized correctly, not as replacement rules). The Gateway never calls what is not declared.
- The wait for the final result after release is bounded by the Gateway's `speech_final_timeout_ms` (default 10000); after that this utterance ends and pinyin keeps working.

Privacy
- Logs, stderr and `GetHealth.detail` must never contain the pinyin I type, preedit, candidates, recognized text or vocabulary contents. Log counts, state codes, error codes and session ids only.

## How to connect it is for you to investigate

- First look for official public interfaces of this IME (an open platform, an SDK, the input-method framework's plugin interface) and prefer them.
- Tell me the feasible options you find, with their costs and risks, and wait for my choice before implementing. Do not decide on your own.
- If the only way would bypass license checks, crack or modify the software, get around login or encryption, or break its terms of use, stop and tell me. Do not do it. If the license terms are unclear, ask me first as well.

## Where it goes and how it runs

- Put source, Containerfiles, scripts and notes under backends/xunfei/ and backends/asr/services/xunfei/ (both already ignored by .gitignore).
- If you use Rust: create a standalone Cargo workspace in the ignored backends/Cargo.toml (copy the workspace table from the root Cargo.toml and use `path = "../../crates/pinshuo-proto"` for `pinshuo-proto`). Do not add it to `members` or `default-members` of the root Cargo.toml and do not change the root Cargo.lock, so the root workspace and CI stay unaffected. Build with `cd backends && cargo build --release -p <package>`.
- Start it from the ignored deploy/compose.override.yaml by adding an `asr-xunfei` service (mount `${PINSHUO_RUN_DIR:-/run/user/1000/pinshuo}` at `/run/pinshuo`, `init: true`, `stop_signal: SIGINT`, arguments `--listen unix:/run/pinshuo/xunfei.sock --engine-id xunfei`; voice reads the microphone, so also mount `PINSHUO_PULSE_SOCKET` into the container and set `PULSE_SERVER`). The full socket path must be short (the comment in deploy/compose.yaml asks for under 90 bytes).
- For the input level, follow `--level-command` in backends/asr: it reads s16le mono raw audio and only computes the volume, keeping nothing.
- deploy/pinshuo.sh already treats `xunfei` as a voice engine; do not change it for this.

## Verification

- Write contract tests in the style of backends/fake/tests/contract.rs: call the real server through a gRPC client (unix socket and loopback TCP). Use a fake bridge or fake engine so that the tests pass without the commercial software. Cover the capability declaration, candidates, selection, replay after reset, health states, timeouts and failures, and that logs contain no text.
- When done, run `cargo test -p pinshuo-gateway --test backends --test client_pinyin --test client_voice --test client_multi_pinyin --test client_multi_speech` at the repository root to confirm the committed parts are unaffected.
- Smoke tests against the real software are done by hand on my machine only. In the report, separate "verified on the real software" from "verified with a fake bridge only". Say plainly what is not verified; never write it up as verified.

## Hard constraints

- Everything about the commercial software stays on this machine only: source, scripts, Containerfiles, installers, runtime data, Wine prefixes, images, keys, tokens. Before any commit, check with git status that none of it is tracked.
- Do not commit, push or publish. Do not add it to the build matrix of .github/workflows/containers.yml or to any CI.
- Do not write how it is connected into any file that could be committed (README, AGENTS.md, docs/, this file, decision records, code comments, commit messages). If you need notes, keep them in an ignored local file.
- Do not change the committed files under protocol/, gateway/ and deploy/, or the root Cargo.toml and Cargo.lock. If a change seems necessary, stop and ask me.
- Do not touch unrelated files or the existing uncommitted changes.
- Do not read or upload my personal data or account credentials. If a feature needs the network, tell me where it connects first.

## Report when done

Which approach you chose and why; which files you changed (split into "will be committed" and "local only"; normally the first group is empty); the test commands and their output; what the capability declaration says; measured timings of each operation; known limits; and what to re-verify after the IME is upgraded.
````
