# 容器编排与部署(`deploy/`)

按决策 0001 与 0003,除原生前端(Fcitx5 插件)外,Gateway 与语言后端都以容器部署。

## 目录内容

- `gateway.toml`:容器编排使用的 Gateway 配置。前端监听 `unix:/run/pinshuo/gateway.sock`,后端由共享目录自动登记(`gateway.discover`,决策 0029、0035):启动时扫描 `/run/pinshuo/*.sock`,之后每 `discover_interval_ms`(缺省 5000 毫秒,写 `0` 关闭)再扫一次;按各后端声明的优先级排列语音和拼音引擎列表。超时比默认长的后端仍写 `[[backend]]`。新起的后端不用重启 Gateway,下一次扫描就会登记并进入列表。
- `gateway.example.toml`:配置字段全量参考与默认值说明(含测试断言)。跨容器网络使用 `tcp:` 地址时可参照它。
- `pinshuo.sh`:纯 rootless `podman` 编排脚本(无需开启 `podman.socket` 或安装 `docker-compose`),负责构建、启动、停止、查看状态与日志。
- `compose.yaml`:标准 Compose 编排文件,适用于已启用 `podman.socket`(`systemctl --user enable --now podman.socket`)或 Docker Compose 的环境。
- `limits.env`:容器内存上限的唯一来源(`角色=值`),`pinshuo.sh` 和 `compose.yaml` 都按它。商业后端的在私有仓库 `pinshuo-ime-adapters/deploy/limits.env`。
- `tests/check-limits.sh`:检查 `limits.env`、compose 默认值和 `pinshuo.sh` 解析结果一致(不需要 podman)。

## 通路设计

1. **前端 → Gateway**:宿主机和 Gateway 容器通过 `--userns=keep-id:uid=1000,gid=1000` 共享 `$PINSHUO_RUN_DIR`(默认 `$XDG_RUNTIME_DIR/pinshuo`)挂载到容器内 `/run/pinshuo`。Gateway 创建权限为 `0600` 的 `gateway.sock`,宿主机 Fcitx5 设置:
   ```bash
   export PINSHUO_GATEWAY_ADDR="unix:$XDG_RUNTIME_DIR/pinshuo/gateway.sock"
   ```
   不使用容器端口映射暴露 `127.0.0.1`,因为 rootless 容器端口映射无法把宿主机流量送进容器回环地址。
2. **Gateway → 后端**:Gateway 和各后端容器共同挂载 `$PINSHUO_RUN_DIR` 到 `/run/pinshuo`,Gateway 通过 `unix:/run/pinshuo/<后端 id>.sock` 连接后端,避免容器端口暴露。
3. **前缀隔离**:编排默认指向拼说专用目录 `$XDG_DATA_HOME/pinshuo/prefix`,不与旧服务或 `taijie-ime` 共用前缀。
- **选择记录**:Gateway 把多引擎选择记录("选中率 近 90 天"条的数据,只有次数,没有识别文字)写到容器内 `/var/lib/pinshuo/history/speech-history.jsonl`,宿主机目录由 `PINSHUO_HISTORY_DIR` 指定(默认 `$XDG_DATA_HOME/pinshuo/history`)。`pinshuo.sh up` 会创建并挂载它;`compose.yaml` 使用同一个变量,但目录要先建好。不挂载的话,容器重建后历史会丢。

## 用法(`pinshuo.sh`)

```bash
cd repos/pinshuo

# 1. 构建镜像(或只构建 gateway: bash deploy/pinshuo.sh build gateway)
bash deploy/pinshuo.sh build

# 2. 启动完整编排(需要先准备好各后端的运行数据和音频套接字)
bash deploy/pinshuo.sh up

# 若暂未准备后端,可先只起 Gateway 验证连接通路(后端能力会报不可用,直到后端上线)
bash deploy/pinshuo.sh up --gateway-only

# 3. 查看状态 / 日志 / 停止清理
bash deploy/pinshuo.sh status
bash deploy/pinshuo.sh logs gateway
bash deploy/pinshuo.sh down
```

- `up` 遇到镜像不存在的后端(豆包、语音引擎、万象、青简、libime)会提示并跳过,其余照常启动;只有 Gateway 镜像不存在才中止。镜像被清理或改了标签时,用 `build` 重建,或用 `PINSHUO_DOUBAO_IMAGE`、`PINSHUO_ASR_<引擎>_IMAGE` 指向现有镜像。单独的 `restart-asr <引擎>` 仍然严格报错。
- 决策事件收集(决策 0049)是可选的:`gateway.toml` 里写了 `export_listen = "unix:/run/pinshuo/export.sock"`(导出开着,视为用户同意收集事件里的全部内容)并且构建过镜像(`bash deploy/pinshuo.sh build collector`),`up` 才会在 Gateway 之后启动 `pinshuo-collector` 容器,事件写进 `$XDG_DATA_HOME/pinshuo/collector`(权限 0700,可用 `PINSHUO_COLLECTOR_DIR` 改);没有镜像就提示并跳过。收集服务和 Gateway 必须在同一台机器上,它自己会等 Gateway、断了退避重连,所以只重启 Gateway 不用管它。`logs collector` 看它的日志,`down` 先停它再停 Gateway。
- `gateway` 和各后端容器均配置 `STOPSIGNAL SIGINT`,因此 `down` 会触发优雅退出并删除各自的 `.sock` 文件。

## 用法(`compose.yaml`)

若本机已开启用户态 Podman Socket(`systemctl --user enable --now podman.socket`):

```bash
cd repos/pinshuo
PINSHUO_PREFIX="$HOME/.local/share/pinshuo/prefix" \
PINSHUO_BRIDGE="<本机路径>" \
podman compose -f deploy/compose.yaml up -d
```

## 内存上限与健康检查

### 内存上限

- 数值只在 `limits.env` 里改。`pinshuo.sh` 读它;`compose.yaml` 每个服务写 `${PINSHUO_MEM_<角色>:-<默认值>}`,默认值要一致,改完跑 `bash deploy/tests/check-limits.sh`。
- 单次覆盖:环境变量 `PINSHUO_MEM_<角色大写,- 换成 _>`,例如 `PINSHUO_MEM_RIME_ICE=2g bash deploy/pinshuo.sh up`。
- 内存与 swap 相等,不拿交换空间兜底:后端泄漏时只有这一个容器被杀并被拉起,Gateway 会自己重连。
- 取值依据是 cgroup 的 `memory.peak`(含页缓存)和 `memory.stat` 的 `anon`。2026-12-13 在本机的实测(开源部分):

| 角色 | 峰值 | anon | 上限(原 → 现) |
| --- | --- | --- | --- |
| gateway | 27 MB | 14 MB | 512m → 256m |
| sensevoice | 706 MB | 677 MB | 1g(不变) |
| rime-ice | 1.00 GB | 862 MB | 1g → 1536m(原上限已用到 92%) |
| rime-frost | 1.07 GB | 974 MB | 1g → 1536m(原上限已用到 92%) |
| qingjian | 274 MB | 228 MB | 512m(不变) |
| libime | 177 MB | 134 MB | 512m(不变) |

- 观察窗口只有容器本次启动以来(几分钟到两天),长时间运行的增长要隔一段时间再复测:
  `for n in $(podman ps --format '{{.Names}}'); do echo $n $(podman exec $n cat /sys/fs/cgroup/memory.peak); done`。
- rime-ice、rime-frost 两天后 anon 就到 0.9 GB 左右,而万象刚重启时只有 50 MB。librime 加载词典和语法模型本来就大,但是否随运行时间增长没有查清,建议隔天复测同一个容器。

### 健康检查

- `tools/pinshuo-healthcheck` 是一个小二进制,放进每个镜像的 `/usr/local/bin/`:连后端的 Unix socket,调一次 `GetHealth`(Gateway 用 `--connect-only`,只看 socket 能不能连)。退出码 0 健康、1 不健康、2 参数无效,输出一行状态,不含识别文字或输入内容。
- "健康"回答的是"重启有没有用":就绪、降级是健康;缺依赖(没挂前缀、没有方案数据)也算健康,免得无谓地反复重启;启动中、不可用、连不上、超时都是不健康。
- 命令写在编排里,不写在 `Containerfile` 里:`podman build` 默认是 OCI 格式,会丢掉 `HEALTHCHECK` 指令。命令用 exec 形式(`["CMD", "/usr/local/bin/pinshuo-healthcheck", "/run/pinshuo/<后端>.sock"]`),因为万象、Gateway 的镜像是 `FROM scratch`,没有 shell。
- 间隔 30 秒,超时 5 秒,连续 3 次失败(约 90 秒)才算 unhealthy;`start-period`(Gateway 20 秒,青简、libime 30 秒,万象、雾凇、白霜、azure 60 秒,其余 120 秒)内的失败不计。
- `pinshuo.sh` 默认加 `--health-on-failure restart`:unhealthy 时 podman 重启容器。用 `PINSHUO_HEALTH_ON_FAILURE=none`(只标记)、`kill` 或 `stop` 改。`compose.yaml` 里只标记状态,不自动重启;Gateway 的 `depends_on` 也没有改成等 healthy,因为 Gateway 本来就按"某一路缺了其余照常"设计。
- 看状态:`podman ps` 的状态列带 `(healthy)` / `(unhealthy)`,`bash deploy/pinshuo.sh status` 同样;原因 `podman healthcheck run <容器>` 或 `podman inspect <容器> --format '{{json .State.Health}}'`。
- 旧镜像里没有这个程序,`pinshuo.sh up` 会提示并跳过健康检查,重新 `build` 后才有。

## 一键部署(`pinshuo-install.sh`)

给只想装好就用的人:不用克隆仓库、不用本地构建。`pinshuo-install.sh` 随每个发布一起发出(资产名 `pinshuo-install.sh`,校验和在同一发布的 `SHA256SUMS` 里),它从 GHCR 拉镜像,起 Gateway 和万象后端,再用发行版的包管理器装输入法前端。Linux 专用,用 rootless podman 或 docker,不需要 `podman.socket`、`podman compose` 和 `docker compose`。

```bash
# 一条命令装好
curl -fsSL https://github.com/Pinshuo-org/pinshuo/releases/latest/download/pinshuo-install.sh | bash -s -- install
# 或者先下载、核对校验和、再运行
bash pinshuo-install.sh install --frontend fcitx5 --with-ui
```

装好后命令在 `~/.local/bin/pinshuo-install`:`status`、`doctor`、`logs wanxiang -f`、`down`、`update`、`autostart on`、`uninstall [--purge]`。`--help` 看全部命令和选项,`--dry-run` 只打印会执行的改动命令。

**它做什么**

1. 把万象数据下载到 `~/.local/share/pinshuo/wanxiang`(`rime_wanxiang` 的发布和 LTS 语法模型,约 400 MB,校验 SHA-256,署名说明写在目录里的 `PINSHUO-DATA-NOTICE.txt`)。**拼说的万象镜像不带数据**(与 pinshuo-mini 不同:`backends/wanxiang/Containerfile` 里没有数据阶段),所以数据由脚本下载。目录里已经有 `wanxiang.schema.yaml` 就直接用,不会覆盖;想用自己的数据,`--wanxiang-dir <目录>`(可写,不要指向正在用的 Rime 目录,见 `backends/wanxiang/README.md`)。上游的 LTS 发布是滚动更新的,脚本里的校验和过期时会报 `SHA-256 对不上` 而不是悄悄换数据:换新版脚本,或自己核对上游发布页的 digest 之后用 `PINSHUO_WANXIANG_GRAM_SHA256` 指定。
2. 拉 `ghcr.io/pinshuo-org/pinshuo-gateway` 和 `pinshuo-backend-wanxiang`(标签是发布的版本号;`--version latest` 取最新),起两个容器。容器里没有 shell 和命令行客户端,状态用镜像里的 `pinshuo-healthcheck` 判断。Gateway 配置由脚本生成(`~/.config/pinshuo-install/gateway.toml`,自动登记 `/run/pinshuo` 里的后端),要自己的配置用 `--gateway-config`。
3. 装前端:Fedora 启用 COPR 后 `dnf install`,Debian/Ubuntu 加 APT 源后 `apt-get install`,Arch 只提示 AUR 包名。默认装拼音包(`pinshuo-fcitx5-pinyin` 或 `pinshuo-ibus-pinyin`,公共库 `-common` 由依赖带进来);`--with-voice` 加语音包,`--with-ui` 加界面辅助进程 `pinshuo-ui`。
4. 前端不回退到默认地址,没有 `PINSHUO_GATEWAY_ADDR` 插件就拒绝加载:脚本写 `~/.config/environment.d/60-pinshuo.conf`,并设进当前的 systemd 用户环境。**已经在运行的 fcitx5 或 IBus 读不到,注销再登录。**

**和 `pinshuo.sh` 的关系**:两个脚本管的是同一套服务,容器名(`pinshuo-gateway`、`pinshuo-wanxiang`)、socket 目录(`$XDG_RUNTIME_DIR/pinshuo`)和万象数据目录都一样,所以不能同时运行,但数据和词库互通。`pinshuo-install.sh` 起的容器带标签 `io.pinshuo.installer=1`;遇到不带这个标签的同名容器(例如 `pinshuo.sh up` 起的),它不会去动,让你先 `bash deploy/pinshuo.sh down`。反过来,`pinshuo.sh up` 遇到同名的运行中容器也会拒绝。在仓库里开发用 `pinshuo.sh`,装给自己用 `pinshuo-install.sh`。本机构建的镜像(`pinshuo.sh build` 或 `pinshuo-install.sh build`,标签 `:local`)可以用 `pinshuo-install.sh up --local` 启动。

**语音后端不在一键脚本里。** 语音引擎要模型文件或云端密钥(见 `backends/asr/services/README.md`),不适合一条命令装好。要加语音,两种办法:

- 用 `pinshuo-install.sh down` 停掉两个容器,再在仓库里用 `bash deploy/pinshuo.sh build asr-<引擎>` 和 `up`,它会把拼音、语音一起起来(同一个数据目录)。
- 保持一键部署的两个容器不动,自己再起一个语音容器,挂同一个 socket 目录。Gateway 每 5 秒扫描一次,新的后端不用重启 Gateway 就会登记,例如本地 sensevoice(模型目录按 `backends/asr/services/README.md` 准备,镜像是 `ghcr.io/pinshuo-org/pinshuo-backend-asr-sensevoice`):

  ```bash
  podman run -d --name pinshuo-asr-sensevoice --init --userns=keep-id:uid=1000,gid=1000 --security-opt label=disable \
    -v "$XDG_RUNTIME_DIR/pinshuo:/run/pinshuo" -v <模型目录>:/models:ro \
    ghcr.io/pinshuo-org/pinshuo-backend-asr-sensevoice:latest \
    --listen unix:/run/pinshuo/sensevoice.sock --engine-id sensevoice --speech-priority 50
  ```

**测试**

- `bash deploy/tests/install-dry-run.sh`:假的 podman、docker、sudo 和 curl,不联网,不需要容器运行时。检查各发行版上打印的命令、docker 与 podman 的参数差别、万象数据的校验与不覆盖、和 `pinshuo.sh` 的同名容器共存时的拒绝、版本标记的格式。
- `bash deploy/tests/install-smoke.sh [万象数据目录]`:真的起容器。用脚本起两个容器,`pinshuo-probe` 直连后端,`pinshuo-latency` 经 Gateway 走分段拼音,停止后端再恢复。没有给数据目录时用 `backends/wanxiang/tests/data` 的测试方案;已有 `pinshuo-gateway` 或 `pinshuo-wanxiang` 容器在运行时直接退出,不动它们。

**发布**:`DEFAULT_VERSION="latest" # release-stamp: ...` 那一行由发布流水线的 `release stamp-version` 改成发布的版本号,这样 `curl` 下载的脚本拉的就是同一版本的镜像,而不是 `latest`。

## 当前未包含的环节

本目录只负责 Gateway 与后端的容器编排,以下后续步骤仍需独立完成:

- 宿主机安装 Fcitx5 插件与 F2 语音输入实现。
