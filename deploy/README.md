# 容器编排与部署(`deploy/`)

按决策 0001 与 0003,除原生前端(Fcitx5 插件)外,Gateway 与语言后端都以容器部署。

## 目录内容

- `gateway.toml`:容器编排使用的 Gateway 配置。前端监听 `unix:/run/pinshuo/gateway.sock`,后端由共享目录自动登记(`gateway.discover`,决策 0029):启动时扫描 `/run/pinshuo/*.sock`,按各后端声明的优先级生成语音和拼音引擎列表;超时比默认长的后端(豆包、搜狗、讯飞、QQ、百度、微信、万象)仍写 `[[backend]]`。新起的后端要重启 Gateway 才会加入。
- `gateway.example.toml`:配置字段全量参考与默认值说明(含测试断言)。跨容器网络使用 `tcp:` 地址时可参照它。
- `pinshuo.sh`:纯 rootless `podman` 编排脚本(无需开启 `podman.socket` 或安装 `docker-compose`),负责构建、启动、停止、查看状态与日志。
- `compose.yaml`:标准 Compose 编排文件,适用于已启用 `podman.socket`(`systemctl --user enable --now podman.socket`)或 Docker Compose 的环境。

## 通路设计

1. **前端 → Gateway**:宿主机和 Gateway 容器通过 `--userns=keep-id:uid=1000,gid=1000` 共享 `$PINSHUO_RUN_DIR`(默认 `$XDG_RUNTIME_DIR/pinshuo`)挂载到容器内 `/run/pinshuo`。Gateway 创建权限为 `0600` 的 `gateway.sock`,宿主机 Fcitx5 设置:
   ```bash
   export PINSHUO_GATEWAY_ADDR="unix:$XDG_RUNTIME_DIR/pinshuo/gateway.sock"
   ```
   不使用容器端口映射暴露 `127.0.0.1`,因为 rootless 容器端口映射无法把宿主机流量送进容器回环地址。
2. **Gateway → 豆包后端**:两个容器共同挂载 `$PINSHUO_RUN_DIR` 到 `/run/pinshuo`,Gateway 通过 `unix:/run/pinshuo/doubao.sock` 连接后端,避免容器端口暴露。
3. **前缀隔离**:编排默认指向拼说专用目录 `$XDG_DATA_HOME/pinshuo/prefix`,不与旧服务或 `taijie-ime` 共用前缀。
- **选择记录**:Gateway 把多引擎选择记录("选中率 近 90 天"条的数据,只有次数,没有识别文字)写到容器内 `/var/lib/pinshuo/history/speech-history.jsonl`,宿主机目录由 `PINSHUO_HISTORY_DIR` 指定(默认 `$XDG_DATA_HOME/pinshuo/history`)。`pinshuo.sh up` 会创建并挂载它;`compose.yaml` 使用同一个变量,但目录要先建好。不挂载的话,容器重建后历史会丢。

## 用法(`pinshuo.sh`)

```bash
cd repos/pinshuo

# 1. 构建镜像(或只构建 gateway: bash deploy/pinshuo.sh build gateway)
bash deploy/pinshuo.sh build

# 2. 启动完整编排(需要先在本机准备好豆包后端的运行数据和音频套接字;豆包是商业授权软件,不在版本库里)
bash deploy/pinshuo.sh up

# 若暂未准备豆包前缀,可先只起 Gateway 验证连接通路(豆包能力会报不可用,直到后端上线)
bash deploy/pinshuo.sh up --gateway-only

# 3. 查看状态 / 日志 / 停止清理
bash deploy/pinshuo.sh status
bash deploy/pinshuo.sh logs gateway
bash deploy/pinshuo.sh down
```

- `gateway` 和 `doubao` 容器均配置 `STOPSIGNAL SIGINT`,因此 `down` 会触发优雅退出并删除各自的 `.sock` 文件。

## 用法(`compose.yaml`)

若本机已开启用户态 Podman Socket(`systemctl --user enable --now podman.socket`):

```bash
cd repos/pinshuo
PINSHUO_PREFIX="$HOME/.local/share/pinshuo/prefix" \
PINSHUO_BRIDGE="<本机路径>" \
podman compose -f deploy/compose.yaml up -d
```

## 当前未包含的环节

本目录只负责 Gateway 与豆包后端的容器编排,以下后续步骤仍需独立完成:

- 豆包后端运行数据的首次准备与账号登录流程(本机操作,不在版本库里);
- 豆包后端在真实引擎下的 `smoke-real-engine.sh` 冒烟验证;
- 宿主机安装 Fcitx5 插件与 F2 语音输入实现。
