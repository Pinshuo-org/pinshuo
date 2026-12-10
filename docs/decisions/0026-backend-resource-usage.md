# 0026 后端自报资源占用,托盘面板显示

状态:已接受(2026-12-10)。补充 0011(托盘状态面板)和 0023(引擎声明与特性),不推翻它们。

## 背景

托盘面板(0011)只显示"在线、降级、不可用"。用户想在同一个面板里看到后端占了多少 CPU 和内存、数据有多大。数据从哪来有三条路:

1. 辅助进程在宿主机上问 podman(`podman stats`、`podman ps --size`)。能拿到镜像大小和可写层大小,但只限本机容器,要在配置里写容器名,辅助进程要依赖 podman。
2. Gateway 挂 podman socket 去问。权限太大,不要。
3. 后端自己读 cgroup,经引擎契约报告。本机和远程后端都适用,不依赖容器运行时,只是量不到镜像和可写层。

选 3。

## 决定

1. **特性 `resource-usage`(修订号 1)。** 声明了它的后端,在 `GetHealthResponse` 新增的可选字段 `resources`(字段 4,`ResourceUsage`)里带读数。不加 rpc:Gateway 本来每秒调一次 `GetHealth`,复用它不多一次往返,也不用给每个实现者加一个必须实现的方法。引擎协议 `minor` 升到 1。没声明特性时 Gateway 忽略 `resources`(0023 的读声明规则)。
2. **读数是原始值,由 Gateway 折算。** 后端报:读数时刻、CPU 累计时间(`cpu.stat` 的 `usage_usec`)、内存(`memory.current`)、内存上限(`memory.max`,`max` 填 0)、进程数(`pids.current`)、数据目录大小。累计量由 Gateway 用两次读数的差折算成百分比,后端不用记上一次的值。读不到的项填 0,表示"未知"。
3. **Gateway 限频、取整。** 状态每次变化都会经 `WatchStatus` 推给前端,如果每秒的读数都进状态,托盘每秒收到一条。所以每条连接一个 `ResourceSampler`(`gateway/src/resources.rs`):每 5 秒才发布一次,CPU 用这 5 秒的差折算,内存和磁盘取整到 1 MiB。连接重建、读数缺失时从头开始,旧读数不带到新连接。
4. **客户端协议:`BackendStatus.resources`(字段 10,`BackendResources`)。** 新增、可选。每一项带 `has_*`,区分"没读到"和"真的是 0"。界面协议 `ServiceOverview` 直接承载 `BackendStatus`,不改。
5. **共用的读取代码:`crates/pinshuo-resources`。** 读容器自己的 cgroup v2(容器里 `/sys/fs/cgroup` 就是它自己那一层,不要权限)。数据目录大小由后台线程每 60 秒量一次,健康检查只读缓存。要统计的目录由环境变量 `PINSHUO_RESOURCE_DISK_DIRS` 给(冒号分隔),不设就不统计。wanxiang 和 asr 后端用它;商业后端是各自本机的实现,不在版本库里,要显示就自己接。
6. **面板:`Row.usage`。** 辅助进程把 `BackendResources` 排成一行字("CPU 12% · 内存 180 MiB / 512 MiB · 数据 8 MiB · 4 个进程"),只写读得到的项。面板在后端胶囊下面一行一个后端地显示;没报告的后端不占位。整行文字 `Row.text` 末尾也带上,托盘提示照读。
7. **校验程序:H3(SHOULD)。** 声明了 `resource-usage` 的后端,`GetHealth` 要带读数时刻和内存。

## 后果

- 看不到镜像大小和容器可写层大小:从容器里量不到。"数据"只是后端声明的数据目录(万象的方案和用户词库目录等)。真要看这两项,得由宿主机上的辅助进程去问 podman,是另一个决定。
- CPU 是单核为 100 的百分比,两个核满载是 200%。读数每 5 秒才更新一次,刚连上要等一个窗口才有 CPU。
- 内存读的是 cgroup 的 `memory.current`,含页缓存,会比进程自己的常驻内存大。
- 数值是后端自报的,Gateway 不核对。后端不在容器里(进程方式)时读到的是它所在 cgroup(通常是用户会话)的数,偏大,没有意义,这样的后端不要声明特性。
- 不用配置声明容器名,也不依赖 `hosting`、`location`:远程后端只要声明了特性也能显示。
- 验证:`gateway/src/resources.rs` 的单元测试(折算、限频、重启、缺读数)、`gateway/tests/backends.rs`(声明与否)、`crates/pinshuo-resources` 的单元测试(假 cgroup 目录)、界面 `overview.rs` 的单元测试、`pinshuo-probe` 的 H3。没有在真实的容器里量过数值是否对得上 `podman stats`。
