# 导出协议(`pinshuo.ingest.v1`)

收集服务从 Gateway 拉取"决策事件"的契约。契约正文是 `ingest.proto`,决策见 `docs/decisions/0049-ingest-pull-export.md`。

## 要点

- **拉取,不推送。** Gateway 只提供 `ExportService.Pull`,不主动连任何下游。事件先进 Gateway 内存里的有界环形缓冲(条数和字节数双限,写满覆盖最旧的),收集服务自己记游标来取。下游慢、不在线,不影响候选返回,也不需要 Gateway 重试。
- **粒度是一次决策。** `PinyinDecision`(选词)、`SpeechDecision`(语音选定,带选定方式)、`Correction`(对更早决策的更正,事件本身不改;撤销、或重开选择卡后改选)。没有逐键事件。
- **默认关闭。** Gateway 配置里没有 `export_listen` 就不绑定、不记任何事件。写了就视为用户同意收集事件里的全部内容。输入框类型为敏感(密码框等)的拼音组合不产生事件。
- **唯一键是 `(boot_id, seq)`。** `boot_id` 每次 Gateway 启动随机生成,`seq` 在其内从 1 起单调递增。收集服务按它去重(至少一次即可);`boot_id` 变了说明 Gateway 重启过,从缓冲最旧的一条重新给。
- **丢失可见。** `PullResult` 里有 `oldest_seq`、`next_seq`、累计 `dropped_total`,以及本次请求漏掉的 `gap`。
- **传输。** 单独的监听:Unix socket(0600)或回环 TCP,不和前端、管理服务共用。这一期收集服务与 Gateway 同机,共享目录里的 `unix:/run/pinshuo/export.sock`。没有认证。

## 配置(`[gateway]`)

| 项 | 缺省 | 说明 |
| --- | --- | --- |
| `export_listen` | 不写(关闭) | `unix:/绝对路径` 或 `tcp:127.0.0.1:端口`,不能和 `listen` 相同 |
| `export_buffer_events` | 5000 | 缓冲最多条数,100 到 1000000 |
| `export_buffer_bytes` | 16 MiB | 缓冲最多字节数(按事件编码长度算),1 MiB 到 1 GiB |

## 状态面板

开了导出,Gateway 的 `WatchStatus`(`protocol/client`)多带可选的 `export`(`ExportStatus`):缓冲占用、累计条数、累计丢弃数、收集服务是否在拉。数据取自缓冲本身,不含事件内容,见决策 0049 的"状态面板"。

## 不在事件里的内容

输入上下文(应用标识、光标前文字)、音频、个人词库的内容、会话 id。

## 收集服务和不在本仓库的内容

最小的参考收集服务在 `tools/pinshuo-collector/`(按天写 JSON Lines、记游标,见决策 0049 的"收集服务")。处理流程(Reducer)和页面在另一个容器里实现,不在本仓库,也不建 `reducer/` 目录。

## 测试

冻结清单:`cargo test -p pinshuo-proto --test ingest_contract`。缓冲和拉取行为:`cargo test -p pinshuo-gateway --lib export`;
集成:`cargo test -p pinshuo-gateway --test client_multi_pinyin export_rpc`、`--test client_multi_speech export_rpc`。
