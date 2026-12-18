# 0051 引擎定时重启:容器里的监督程序做 PID 1,Gateway 按用户设的固定时刻发重启指令

状态:已接受(2026-12-18)。补充 0041(`AdminService` 里"引擎启停以后追加 RPC"的第一批:重启)和 0043(设置面板只读写文件,不连 Gateway)。不推翻它们。

## 背景

长时间运行的上游引擎(输入法后端、识别服务)会慢慢变差:内存涨、句柄漏、Wine 里的输入法状态积累。用户希望在设置面板里定一个固定时刻,到点由系统把引擎重启一遍,保持健康。

现在做不到"只重启引擎":

- Rust 后端(`wanxiang`、`qingjian`、`libime`)的镜像是 `FROM scratch`,引擎二进制本身就是 `ENTRYPOINT`,没有别的进程能杀它再拉起它。
- 识别服务(`backends/asr/services/entrypoint.sh`)用 bash 管两个子进程,任何一个退出整个容器就退出。
- `deploy/pinshuo.sh` 已经带 `--init`,但它只转发信号、回收僵尸进程,不会重启子进程。
- 靠"引擎退出、容器退出、`--restart on-failure` 拉起"也不行:`on-failure` 对退出码 0 不重启,计划内的重启不能当成失败。
- Gateway 在容器里,没有 podman 权限,也不该有。

## 决定

1. **新增监督程序 `tools/pinshuo-init`(静态的小二进制),所有上游引擎镜像用它做 `ENTRYPOINT`(PID 1)。**
   `pinshuo-init [--control <路径>|auto] [--grace-ms N] [--signal INT|TERM] -- <命令> [参数…]`:把后面的命令当作"单元"拉起并看管,转发 INT/TERM,回收僵尸进程。
   - 单元是原来的入口:Rust 后端就是引擎二进制;识别服务就是现有的 `entrypoint.sh`(它已经会在 TERM 时干净地停掉两个子进程,不重写)。
   - **非计划的退出照旧:** 单元自己退出,监督程序带着同样的退出码退出,容器退出,由 `--restart on-failure` 和健康检查处理。这一点不变,现有的故障恢复行为不动。
   - 收到 INT/TERM(`podman stop`)是正常停止,退出码 0。
   - **计划重启:** 收到 `restart` 指令后,先给单元的进程组发 INT(与编排的 `--stop-signal SIGINT` 一致,后端靠它清理 socket,`--signal TERM` 可改),等 `--grace-ms`(缺省 10000)还没退就发 KILL,然后重新拉起。容器不退出,不重建。
2. **控制通道:`<运行目录>/<id>.ctl`(`--control auto` 从命令里的 `--listen unix:/…/<id>.sock` 推出来:同一个镜像可以跑多个引擎,如万象镜像也跑 rime-ice、rime-frost,身份只由编排给的 `--listen` 决定),Unix socket,权限 0600,一行一条文本指令。**
   - `restart`:回 `ok restarted pid=<N> count=<K>`,或 `err <原因>`。回复在新单元已经拉起之后,不等它就绪(就绪靠健康检查和 Gateway 的重连,0009、0035)。
   - `status`:回 `ok running pid=<N> restarts=<K> uptime_s=<S>`。
   - 不用 gRPC:监督程序要很小、不依赖异步运行时,调用方只有 Gateway。
   - 后缀是 `.ctl`,不是 `.sock`,Gateway 的自动登记(0029)只收 `<id>.sock`,不会把它当成后端。
   - 运行目录和后端 socket 是同一个共享目录(Gateway 本来就挂着它),所以不用新增挂载。
3. **Gateway 负责定时。** 新模块 `gateway/src/restart.rs`:
   - 读设置里的两个文件:`engine-restart-times`(逗号分隔的 `HH:MM`,空或没有文件 = 关闭,最多 4 个)和 `engine-restart-engines`(引擎 id 列表,空 = 所有有 `.ctl` 的引擎)。按修改时间热重载,改了不用重启 Gateway。
   - **固定时刻,按用户所在时区。** Gateway 镜像里没有时区数据库,所以编排给 Gateway 加 `--tz=local`(podman 把宿主机的 `/etc/localtime` 放进容器),Gateway 用 libc 的 `localtime_r` 取本地时间,夏令时由系统处理。
   - 到点后**逐个**重启,不同时重启:上一个重启后等它的健康检查恢复(最多 60 秒),再重启下一个,免得拼音或语音引擎同时全部不可用。有后端在重启时,组合里的这一路退出、其余继续(0009 第 8 条)。
   - 同一个时刻一天只触发一次。Gateway 在那个时刻不在运行,不补跑。
   - 没有 `.ctl` 的引擎(旧镜像、还没接入的适配后端)跳过,并在日志和管理服务里标明"未接入监督"。
4. **管理服务追加两个 RPC(`protocol/admin/admin.proto`):** `EngineList`(每个引擎:id、有没有登记、是否健康、有没有接入监督程序、计划重启次数、当前进程已运行秒数)和 `EngineRestart`(按 id 立即重启;手动和定时走同一段代码 `restart::restart_engine`)。业务错误放在响应的 `error` 分支,新增错误码 `ENGINE_NOT_FOUND`、`ENGINE_UNSUPERVISED`、`RESTART_FAILED`。冻结清单测试 `crates/pinshuo-proto/tests/admin_contract.rs` 同步。
5. **设置面板只写文件(0043)。** 新增两个设置项 `engine-restart-times`、`engine-restart-engines`,在 `crates/pinshuo-config` 的设置表里定义,命令行 `pinshuo config` 自动可用;设置面板的取值表同步,`panel_choices_and_defaults_agree_with_the_shared_settings_table` 对照两边。
   Gateway 容器把配置目录只读挂到 `/settings`,`gateway.toml` 用 `settings_dir = "/settings"` 指向它;不挂就没有定时重启(手动 RPC 仍可用)。
6. **接入顺序。** 本仓库先接 `wanxiang` 和识别服务(`asr`),再接 `qingjian`、`libime`;私有仓库 `pinshuo-ime-adapters` 的 sogou、baidu、qqpinyin、wetype、doubao、xunfei 各自接入。没接入的引擎不受影响,只是不参与定时重启。

## 实现状态(2026-12-18)

已做,有测试:
- `tools/pinshuo-init`:监督程序,13 个行为测试(退出码透传、`restart` 换 pid 且容器不退、忽略信号时 KILL 升级、信号转发、0600、孙进程清理、`--sweep`)。`--sweep` 在重启时清掉容器里脱离进程组的残留进程(Wine 的 wineserver),只在它是 PID 1 或父进程是 PID 1(`podman run --init`)时生效,否则忽略并告警;已在真实容器里验证。
- `wanxiang`、识别服务(`asr`)、`qingjian`、`libime` 的 Containerfile 已改成用它做入口。四个镜像都已构建并实机验证(`restart` 换 pid、容器 StartedAt 和 RestartCount 不变、`podman stop` 不到 1 秒、退出码 0)。
- 设置面板页面「引擎维护」(`maintenance`,在 `settings_panel.rs`):两个文本项写同一对文件,留空即清除;容器内 UI 测试 329 个通过。
- 私有仓库 `pinshuo-ime-adapters`:`backends/init` 是同源副本,六个适配后端(搜狗两个 Containerfile、豆包、QQ 拼音、百度、微信、讯飞)的 ENTRYPOINT 已接入,Wine 系带 `--sweep`;百度镜像的构建阶段已验证能产出 `pinshuo-init`,其余未构建。
- Gateway:`gateway/src/restart.rs`(时刻表解析、一天一次、逐个重启并等恢复、跳过未接入)、配置项 `settings_dir`、`AdminService` 的两个 RPC 和冻结清单。
- 设置项 `engine-restart-times`、`engine-restart-engines`(`crates/pinshuo-config`,命令行 `pinshuo config` 可设,Gateway 读写规则有对齐测试)。
- 命令行 `pinshuo engine list|restart`(`tools/pinshuo-cli/src/engine.rs`):只经 Gateway,没有改文件的退路;测试用假管理服务覆盖列出、重启成功、未接入和未找到的拒绝、连不上和 `--offline`。
- 编排:`deploy/pinshuo.sh`、`compose.yaml`、`gateway.toml` 挂设置目录、给 Gateway 加本地时区。

实机验证(2026-12-18,隔离的容器和运行目录,镜像标签 `init-test`,没有碰线上容器):Gateway、`wanxiang`、`qingjian`、`libime` 一起起;`engine-restart-times` 设成两分钟后,到点 Gateway 记"定时重启:到点,开始一轮",三个引擎逐个重启(各 +1 次),容器没有重建;`pinshuo engine list|restart` 对着它们工作。识别服务镜像(azure)的控制 socket 和 `status` 也验证了。

还没做:
- 线上部署换用新镜像(要 `deploy/pinshuo.sh build` 后重建容器,会短暂中断输入)。
- 适配仓库里除百度构建阶段外的 Wine 镜像完整构建和实机验证(需要各自的 bridge.exe 等构建上下文)。

## 后果

- **每个引擎镜像都要重建**才有监督程序。旧镜像照常工作,只是没有 `.ctl`,被跳过。
- 重启期间该引擎不可用(Wine 系的启动要几十秒)。第一版**不判断用户是否正在输入**,所以建议设在夜里;以后要避开使用中的时刻,可以让 Gateway 在 `restart` 前先看会话是否空闲,协议不用改。
- 监督程序是新的 PID 1,它自己出错会拖垮容器;所以它只做拉起、停止、转发、回收、一个控制 socket,不做别的。
- **放弃了:** 宿主机定时 `podman restart`(最简单,但重建的是整个容器,Gateway 不知道,也不能只重启引擎进程);给 Gateway 挂 podman socket(权限太大);把监督逻辑写进每个后端(语言不同、Wine 系和 Python 系各写一份)。
- 控制 socket 没有认证,靠 0600 和同用户。以后若支持跨主机部署,要先加认证。
- 日志不记用户输入;重启只记引擎 id、时间、结果。

## 验证

- `tools/pinshuo-init/tests`:单元的拉起与退出码透传、`restart` 后换了 pid、TERM 不退时 KILL、INT/TERM 退出码 0、控制 socket 权限 0600、坏指令回 `err`。
- Gateway:定时判断(时刻表解析、跨午夜、一天一次、热重载)用假时钟单测;逐个重启和跳过未接入引擎用假监督 socket 测。
- 镜像:`wanxiang` 和一个识别引擎构建后,`podman exec` 里 `restart`,确认容器没重启、引擎 pid 变了、健康检查恢复。
