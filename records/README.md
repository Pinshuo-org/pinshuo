# pinshuo-records

拼说记录中心(决策 0050):读收集服务(`tools/pinshuo-collector`)写下的 `events-*.jsonl`,按天统计输入和输出,经只读的 HTTP API 交给统计页面。

## 运行

```sh
# 页面
cd records/web && pnpm install && pnpm build

# 服务(数据目录就是收集服务的数据目录,只读)
cargo run -p pinshuo-records -- --data-dir ~/.local/share/pinshuo/collector --web-dir records/web/dist
# 浏览器打开 http://127.0.0.1:8787
```

开发页面:先照上面起服务,再 `cd records/web && pnpm dev`,`/api` 会转给 `127.0.0.1:8787`。

容器:`podman build -f records/Containerfile -t pinshuo-records:local .`,或 `podman compose -f deploy/compose.yaml --profile records up -d records`
(挂收集服务的同一个数据目录,只读;端口只发布到宿主回环,`PINSHUO_RECORDS_PORT` 改端口)。

## 本机安装和 PWA

```sh
bash deploy/pinshuo.sh build records      # 构建镜像
bash deploy/pinshuo.sh restart-records    # 只启动(或重启)记录中心;平时随 `up` 一起起
# 浏览器打开 http://127.0.0.1:8787
```

经本机 Traefik 代理成 `https://pinshuo.n.pro` 之后,Chrome 地址栏会出现"安装"。路由文件 `deploy/traefik/pinshuo-records.yaml`,安装方法和注意事项(局域网里没有认证、设备要信任 mkcert 根证书)写在文件开头。
页面的 PWA:`web/public/manifest.webmanifest`、`sw.js`、图标(`icon.svg` 是源,PNG 由它渲染);`/api/` 不缓存,断网时能打开外壳但没有数据。

## API

参数 `days`(1 到 366,缺省 30)和 `tz_offset_minutes`(本地时间相对 UTC 的分钟数,东八区 480,-840 到 840,缺省 0)。响应里只有计数。

| 路径 | 内容 |
| --- | --- |
| `GET /api/health` | `{"ok":true}` |
| `GET /api/status` | 文件数、决策数、最早和最近的事件时间、断档和重启次数、读不懂的行数 |
| `GET /api/stats/daily` | 最近 `days` 天,每天一项,没有决策的天补零 |
| `GET /api/stats/summary` | 同一窗口的合计,加拼音来源后端和语音引擎的分布 |

## 口径

- 输入:拼音是选词消耗的字母数 `input_letters`;语音是语音段数 `speech_segments`(事件里没有语音时长)。
- 输出:上屏文字的字符数 `output_chars`。被退格撤销的拼音决策不算,单独记在 `pinyin.undone`;语音重选按改选后的文字算。
- 按 `(boot_id, seq)` 去重。Gateway 重启或缓冲被覆盖造成的断档会在页面上提示,那些时段的统计偏低。

## 没有认证

监听默认只在 `127.0.0.1`。要给别的机器看,前面加带认证的反向代理。

## 测试

`cargo test -p pinshuo-records`;页面 `cd records/web && pnpm test && pnpm build`。
