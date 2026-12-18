# pinshuo-collector

决策事件的参考收集服务(决策 0049,协议 `protocol/ingest/ingest.proto`)。从 Gateway 的导出服务拉事件,写成按天分文件的 JSON Lines,并记住拉到哪里。

## 用法

```sh
# Gateway 先在 gateway.toml 里开导出(开启即视为用户同意收集):export_listen = "unix:/run/pinshuo/export.sock"
pinshuo-collector --gateway unix:/run/pinshuo/export.sock --data-dir ~/.local/share/pinshuo/collector
```

容器:`podman build -f tools/pinshuo-collector/Containerfile -t pinshuo-collector:local .`,或 `podman compose -f deploy/compose.yaml --profile collector up -d collector`(挂同一个 `PINSHUO_RUN_DIR`,数据目录 `PINSHUO_COLLECTOR_DIR` 要先建好)。

## 输出

数据目录里:

- `events-YYYY-MM-DD.jsonl`:一行一个事件,按事件时间的 UTC 日期分文件(0600)。`type` 为 `pinyin`、`speech`、`correction`,字段名同 `ingest.proto`,枚举写成小写名字(如 `selection: "human_confirm"`、`kind: "rechosen"`)。每行都有 `boot_id` 和 `seq`,二者合起来是唯一键。
- 断档标记(同一个文件里):`type: "boot_changed"`(Gateway 重启过,重启前没取走的事件已丢)、`type: "gap"`(缓冲写满覆盖了没取走的事件,`missed` 是条数)。
- `cursor.json`:`{"boot_id", "after_seq"}`,原子写入。

## 语义

- **至少一次。** 先写事件并落盘,再写游标;两步之间崩溃,重启后最后一批会重复,下游按 `(boot_id, seq)` 去重。
- **更正不改原行。** `correction` 行的 `target_seq` 指向同一个 `boot_id` 里更早的决策;下游自己合并。
- 连不上 Gateway 就退避重试(1 秒起,最多 30 秒);游标损坏或数据目录写不了则退出。日志只记条数和状态,不记事件内容。

## 测试

`cargo test -p pinshuo-collector`(对进程内的假导出服务)。
