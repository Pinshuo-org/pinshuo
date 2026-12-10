# 0011 系统托盘显示 Gateway 和后端状态

## 背景

Gateway 已经汇总拼音、语音能力和已配置后端的健康状态。用户希望在桌面托盘里查看这些状态，并区分 Gateway 断开与某个后端不可用。此前的 [0003](0003-language-backend-layout-and-source.md) 将 KDE 托盘列为当时未纳入的功能。

## 决定

- Gateway 通过 `WatchStatus` 向前端发送完整状态。订阅无需创建输入会话。旧版本 Gateway 通过 `GetCapabilities` 提供已有状态。
- fcitx5 和 IBus 用后台监视线程订阅状态，经现有界面协议连接把 `ServiceOverview` 送给辅助进程。断开时清除旧状态，恢复连接时重新发送当前状态。
- `pinshuo-ui` 通过 Qt 系统托盘显示前端、Gateway、拼音、语音和各后端的状态，并提供设置入口。桌面提供 StatusNotifier 托盘时，由桌面呈现图标和菜单。
- 托盘图标的右键打开或关闭拼说自己用 Qt Quick 绘制的状态面板，复用同一份状态模型（`TrayBridge`、`ServiceOverview`）；每行有文字和绿、黄、红、灰指示，并带"打开设置…"。左键没有效果，托盘不再有原生菜单（原先的状态行菜单由面板取代）。面板内容（`StatusPanelView.qml`）不依赖平台，各平台各有窗口宿主；本期只有 Linux 的宿主（KDE Wayland 的 layer-shell、X11、普通窗口回退），Windows 和 macOS 的宿主留待后续。
- 面板画成链路图而不是文字清单：总体状态的圆点和摘要在上，下面按真实架构画前端 → Gateway → 拼音、语音 → 各后端，连线随状态变色（正常有光点流过，不可用断成虚线，未知灰色点线），后端用引擎色胶囊挂在它服务的能力下面。每一环仍写着状态词，不只靠颜色。为此 `ServiceOverview` 整理出的每一行在 `text`、`level` 之外多带 `kind`、`name`、`state`、`detail`、`key`、`color`、`caps`（只增不改，托盘提示和旧读法不变）；协议和 Gateway 不变。持续动画只有连线上的光点，面板不可见时停下。
- 每个后端标注托管方式（容器或进程）和位置（本地或远程）。这两项只能由配置声明，Gateway 不探测：从地址推不出来（容器与 Gateway 共享挂载目录时也是 unix 地址，容器服务名也可能是本机容器）。`[[backend]]` 可写 `hosting = "container" | "process"` 和 `location = "local" | "remote"`，经 `BackendStatus.hosting`（字段 8）、`location`（字段 9，只增不改，旧 Gateway 不带即按未指定）送到前端。没声明 `hosting` 就是"未知"；没声明 `location` 时，unix 地址和回环地址推为本地，其余（服务名、局域网地址、域名）也是"未知"，不猜；unix 和回环地址声明为远程会报配置错误。托盘显示为后端行整行文字末尾的"· 容器 · 本地"（未声明写"托管方式未知"、"位置未知"），面板里是后端胶囊上的小标签，`Row` 多带 `hosting`、`location`（只有后端行有）。它们只是标注，不影响状态颜色和路由。
- 辅助进程在进程内改用 Qt 通用平台主题：KDE 的平台主题用 KStatusNotifierItem 接管托盘的点击，应用收不到右键，面板打不开（在真实 KDE 会话里发现）。
- Wayland 上 StatusNotifier 不报告图标位置：KDE 下右键时辅助进程装载一次性 KWin 脚本取鼠标位置（此刻指针就在图标上），面板摆在它旁边，图标在下半屏时在上方；取不到（不是 KDE、没有 KWin、超时 400 毫秒）时面板在 layer-shell 下贴所在输出的右下角并避开桌面面板，没有 layer-shell 的合成器交给窗口系统，定位受限时仍能打开。

- 后端胶囊下面显示后端自报的资源占用(CPU、内存、数据目录、进程数),见 [0026](0026-backend-resource-usage.md);没声明的后端不显示。

## 后果

托盘反映的是 Gateway 观测到的连接和健康状态；托管方式和位置是配置里的声明，不是观测结果，写错了托盘就显示错的。辅助进程继续使用现有的本机界面协议。没有桌面托盘支持时，输入、候选窗和设置面板仍可使用。
