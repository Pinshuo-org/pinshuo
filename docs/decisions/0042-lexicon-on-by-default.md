# 0042 个人拼音词库默认打开:有两个及以上拼音后端时自动学习并生成词库文件

状态:已接受(2026-12-15)。只改 0037 的默认开关,不改学习规则、隐私边界和命令行。

## 背景

0037 把 `[gateway] lexicon` 默认设为 `false`,理由是词库会把用户选过的词写到本机文件。但词库只作用于多拼音后端的融合路径:
只有一个拼音后端时它不学、不补词、不改候选。要用户自己改配置才有"越用越准",门槛不必要。

## 决定

1. **`lexicon` 默认 `true`。** 不写配置就打开;写 `lexicon = false` 关闭,关闭时与以前一样:不读、不写、不建文件、不应用,管理服务回 `LEXICON_DISABLED`。
2. **"有多个才生成"靠现有的作用范围,不新增开关。** 学习和写入只发生在 `pinyin_multi::fuse` 路径(0037 第 10 条):单后端路径、流式分段输入都不学。
   所以只有两个及以上拼音后端的会话里有明确选词时,词库才变脏、才写出 `lexicon.jsonl`。文件本身是第一次写入时才生成。
3. **打开时仍会建目录和锁文件。** `Lexicon::open` 在启动时建 0700 目录并拿 `<文件>.lock`(0041 的管理服务和命令行靠它协调)。单后端部署因此会多一个空目录和锁文件,但没有 `lexicon.jsonl`。
   没有按"启动时后端数量"决定是否打开:后端可以在运行中登记(0035),启动时数量不可靠。
4. **隐私边界不变。** 只存本机、文件 0600、不进日志、敏感输入框不学、退格撤销、`--lexicon-forget`/`--lexicon-clear` 与 `pinshuo lexicon` 都照旧。默认打开等于默认开始在本机记录选过的词,发行说明里要写明怎么关。
5. **测试不碰真实数据目录。** 默认打开后,起前端服务的集成测试配置一律写 `lexicon_path = "off"`(只放内存);测"关闭"的用例显式写 `lexicon = false`。

## 后果

- 已有部署:没写 `lexicon` 的 Gateway 升级后开始记词(多后端时)。`deploy/gateway.toml` 去掉了 `lexicon = true`,只保留指向挂载目录的 `lexicon_path`。
- 要关:`lexicon = false`,重启 Gateway;已有 `lexicon.jsonl` 不会被删,用 `pinshuo-gateway --lexicon-clear` 或删文件。
- 没有验证:没有在真机多后端上跑过默认配置;只用 fake 后端的集成测试和配置单元测试验证(`config::tests::lexicon_defaults`、`lexicon_can_be_switched_off`、`client_multi_pinyin` 的关闭用例)。
