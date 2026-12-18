# Product

<!-- impeccable:product-schema 1 -->

## Platform

web

## Users

- **主要用户**：拼说（Pinshuo）输入法的个人自托管用户，在本机或局域网设备（桌面浏览器或已安装的 PWA）上查看自己的日常输入统计。
- **核心场景**：日常快速查看今日拼音与语音输入量、输出字数、拼音首选命中率及各引擎表现，并在需要时核对多天趋势与按天明细。

## Product Purpose

将 `tools/pinshuo-collector` 按天采集落盘的决策事件（`events-YYYY-MM-DD.jsonl`）转化为直观、可随时打开的统计面板，回答“每天输入了多少、输出了多少、拼音与语音各表现如何”。成功意味着用户在几秒内看清当日输入状态与长期变化，并在数据不完整时明确感知原因。

## Positioning

- **只读直算的个人输入法记录中心**：直接读取本地采集事件目录按需计算（以 `(boot_id, seq)` 去重并合并撤销/重选更正），不另建外部数据库，不反向写入采集或 Gateway 状态。
- **面向本人的统计视图**：当前版本 API 仅提供计数统计；在产品边界上，后续允许面向用户本人扩展展示输入高频词、常用短语等内容（仅供本人查看）。

## Operating Context

- **运行形态**：由 Rust（axum）服务托管 `records/web` 静态资源并提供只读 HTTP API（`/api/health`、`/api/status`、`/api/stats/daily`、`/api/stats/summary`），每 30 秒自动刷新；经本地反向代理（如 `https://pinshuo.n.pro`）可安装为独立 PWA。
- **时间与日界线**：采集文件按 UTC 日期切分，前端传入浏览器时区偏移（`tz_offset_minutes`），确保“今日”与按天统计符合用户所在时区。
- **离线与缓存策略**：`/api/*` 永远走网络不缓存（避免过期数字误导），页面外壳与带哈希的静态资源支持 PWA 离线外壳提示。

## Capabilities and Constraints

- **统计范围与口径**：支持 `7 / 30 / 90` 天快捷切换（API 窗口上限 366 天）；区分拼音输入字母数（`input_letters`）、语音段数（`speech_segments`）与上屏输出字数（`output_chars`）；统计拼音首选命中率、撤销次数、人工确认耗时、拼音候选来源后端分布及语音引擎/选定方式分布。
- **诚实透明约束**：Gateway 重启（`boot_changed`）、缓冲覆盖造成的断档（`gaps`、`missed_events`）及无法解析的跳过行（`skipped_lines`）必须在界面上如实提示，不粉饰偏低统计。
- **技术与安全边界**：无认证设计，默认仅监听回环或局域网受控代理；不引入重型外部数据库或冗余后端依赖；中文界面为主。

## Brand Commitments

- **产品名称**：拼说记录中心（Pinshuo Records），隶属 Pinshuo（拼说）生态（*One session for pinyin and voice. Swap the engines behind it.*）。
- **现有资产**：`records/web/public/icon.svg`、`records/web/public/icon-maskable.svg`、`records/web/public/manifest.webmanifest` 与 `records/web/public/sw.js` 构成 PWA 壳与图标资产基础。

## Evidence on Hand

- `repos/pinshuo/docs/decisions/0050-records-center.md`：记录中心架构、口径、PWA 策略与验证方式。
- `repos/pinshuo/records/README.md`：运行、部署、API 路由与口径说明。
- `repos/pinshuo/records/web/src/App.tsx`、`repos/pinshuo/records/web/src/BarChart.tsx`、`repos/pinshuo/records/web/src/api.ts`：现有仪表盘、柱状图与接口客户端实现。
- 当前暂无真实生产事件样本截图；开发与测试使用单元测试及合成多天数据验证。

## Product Principles

1. **本人视角与可控透明**：统计服务于用户本人回顾自身输入习惯，数字口径清晰，断档与异常永不隐瞒。
2. **轻量直达**：打开即看今日焦点与近期趋势，无需复杂配置或额外存储基础设施。
3. **跨环境可用**：桌面与移动端浏览器、浅色与深色模式、在线与离线 PWA 外壳均保持清晰可读。

## Accessibility & Inclusion

- 完整支持浅色（Light）与深色（Dark）系统配色模式。
- 满足键盘可访问性（焦点态可见、语义化地标与表格结构）及 WCAG 文本/控件对比度要求，尊重 `prefers-reduced-motion`。
