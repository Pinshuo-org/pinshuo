# 0041 管理服务:命令行经 Gateway 的 `AdminService` 改运行中的个人拼音词库,连不上再改文件

状态:已接受(2026-12-15)。补充 0038:个人拼音词库不再要求"先停 Gateway 才能改"。不推翻 0038 的其余部分(设置、语音热词、语音术语仍然直接读写文件)。

## 背景

0038 让命令行直接读写前端和 Gateway 读的文件。这对设置和两份词表成立,因为它们每次按键或每段语音都重读。个人拼音词库(0037)不同:Gateway 把它放在内存里,每约 2 秒把内存整份写回 `lexicon.jsonl`,并一直拿着 `<文件>.lock`。命令行此时改文件会被下一次写回覆盖,所以 0038 里的做法是拿不到锁就拒绝,用户得先停 Gateway。这对"改一个词"来说太重。

Gateway 没有管理接口:`ClientService` 只有会话、拼音、语音和状态,且是给输入法前端用的,不该放能读写用户数据的 RPC。

## 决定

1. **新增管理协议 `protocol/admin/admin.proto`(包 `pinshuo.admin.v1`,服务 `AdminService`)。** 第一批 4 个一元 RPC,都是个人拼音词库的:`LexiconList`、`LexiconUpsert`(添加,已有同一条就调整次数)、`LexiconRemove`(按词,可加拼音)、`LexiconClear`。业务错误放在响应的 `error` 分支(`AdminError`:`INVALID_REQUEST`、`LEXICON_DISABLED`、`NOT_FOUND`、`INTERNAL`),与客户端协议一致。引擎启停以后在这个服务里追加 RPC,到时另写决策。演进规则同 `client.proto`,并有冻结清单测试 `crates/pinshuo-proto/tests/admin_contract.rs`。
2. **挂在 Gateway 前端的同一个监听上,不另开 socket。** 前端用的 Unix socket 权限是 0600,只有本用户能连,管理请求继承这一点;监听是回环 TCP 时,本机任何进程都能连,和客户端协议一样没有额外认证。放弃了"另开管理 socket":多一个要配置、挂载、清理的路径,而权限模型没有区别。放弃了"放进 `ClientService`":前端不需要这些 RPC,也不该拿到。
3. **Gateway 一侧(`gateway/src/frontend/admin.rs`)** 直接操作内存里的词库,所以改动对下一次组合立刻生效,落盘走原有的延迟写回,不拿第二次锁。`Lexicon` 新增 `snapshot`、`upsert`、`forget_entry`、`is_persisted`。添加的校验与自动学习的门槛里和配置无关的部分一致(字母只能是拼音字母,可带撇号和空白;文字至少两个字、不是纯 ASCII、不含空白和控制字符;次数大于 0),不受 `lexicon_max_chars` 限制(它只限制自动学习)。词库没开(`[gateway] lexicon = false`)时每个 RPC 回 `LEXICON_DISABLED`。
4. **命令行(`pinshuo lexicon ...`)先走 Gateway,走不通再改文件。**
   - 地址按先到先得:`--gateway`,环境变量 `PINSHUO_GATEWAY_ADDR`(前端用的同一个),`$PINSHUO_RUN_DIR/gateway.sock`,`$XDG_RUNTIME_DIR/pinshuo/gateway.sock`(`deploy/pinshuo.sh` 的默认位置)。写法 `unix:/绝对路径` 或 `127.0.0.1:端口`;写错了是错误,不悄悄回退。
   - 连不上(没有 Gateway、socket 不在、1 秒超时)、Gateway 没开词库、或 Gateway 太旧没有管理服务(`UNIMPLEMENTED`),改走 0038 的文件路径(拿文件锁,Gateway 占着就拒绝)。回退时输出里带 `note` 说明用的是文件、Gateway 开启词库后才读它。
   - `--offline` 强制走文件,不连 Gateway。
   - 结果里有 `via`(`gateway` 或 `file`),让人和脚本知道改的是哪里。`list` 的 JSON 仍是数组,不带 `via`。
   - 设置、语音热词、语音术语不变,仍然直接读写文件。
5. **隐私:** `LexiconEntry` 的字母和文字是用户的输入记录,不进日志、不进 `AdminError.message`(Gateway 的测试检查错误信息不含词)。日志只记"经管理接口添加或调整了 1 条""词库删除了 N 条"这类数量。`list` 会把全部记录经 socket 交给调用方,所以只在用户要求时用。

## 后果

- **命令行多了 tokio、tonic 和 `pinshuo-proto` 依赖**(单线程运行时,只在词库命令里用)。设置和词表命令不碰网络。
- **词库的文件读写仍然有两份**(Gateway 的 `read_file`/`write_file` 和 `pinshuo-config` 的 `lexicon` 模块),由 Gateway 的测试 `files_and_lock_agree_with_the_cli_library` 对齐;文件路径只在 Gateway 没运行或没开词库时用。
- **命令行的测试绝不能连到本机真实运行的 Gateway。** 词库命令按环境变量和默认 socket 找 Gateway,测试里这些变量全部清掉,并用一个假的管理服务(`tools/pinshuo-cli/tests/cli.rs` 的 `gateway` 模块)检查命令行一侧的行为;Gateway 一侧由 `gateway/tests/client_multi_pinyin.rs` 的 `admin_rpc` 模块用真 Gateway 和真监听检查。
- **容器里的 Gateway:** 前端和命令行连的是宿主机上共享目录里的 `gateway.sock`(`PINSHUO_RUN_DIR`),Gateway 的 `lexicon_path` 是容器里的路径。经管理服务改,不受路径差异影响;回退到文件时要用 `--lexicon-file` 指向挂载到宿主机的那个文件。
- **管理服务没有认证。** 够用的前提是 Unix socket 的 0600;以后如果支持非本机部署,要先加认证再开放。
- **引擎启停仍没做**,它会是这个服务里的下一批 RPC。
