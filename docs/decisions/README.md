# 决策记录

一个决定一个文件,文件名 `NNNN-短名.md`,编号递增,写完不改。要推翻时,新建一份并在旧文件顶部标注"已被 NNNN 取代"。

每份记录包含:背景、决定、后果(包括放弃了什么)。

| 编号 | 标题 |
| --- | --- |
| [0001](0001-native-frontend-gateway-containers.md) | 原生前端、Gateway 与容器后端 |
| [0002](0002-grpc-transport.md) | 传输方式:gRPC(提议) |
| [0003](0003-language-backend-layout-and-source.md) | 语言、后端布局与代码来源 |
| [0004](0004-frontend-split-voice-pinyin-fcitx5-ibus.md) | 前端拆分:语音与拼音可分开安装,fcitx5 与 IBus 都适配(已接受) |
| [0005](0005-ui-qt-quick-helper-process.md) | 候选窗与语音面板的界面:Qt Quick 辅助进程 |
| [0006](0006-ui-helper-rust-and-ui-protocol.md) | 界面辅助进程:用 Rust 实现,契约是 protocol/ui |
| [0007](0007-multi-engine-speech.md) | 多引擎语音:同时识别,一致就合并,不一致让用户选 |
| [0008](0008-vocabulary-and-voice-correction.md) | 词表:热词和语音修正与引擎无关,Gateway 本地替换,再下发给能用的后端 |
| [0009](0009-multi-pinyin-provider-aggregation.md) | 多拼音后端:同时询问,按名次融合,首位锚定 |
| [0010](0010-wanxiang-pinyin-provider.md) | 万象拼音后端:librime 驱动万象方案,容器运行 |
| [0011](0011-system-tray-status.md) | 系统托盘显示 Gateway 和后端状态 |
| [0012](0012-sogou-pinyin-provider.md) | 搜狗拼音后端:旧镜像里的 fcitx4 加搜狗 Linux 版,容器运行 |
| [0013](0013-xunfei-pinyin-and-voice-one-container.md) | 讯飞后端:拼音和语音合在一个容器里,从 kimpanel 读候选 |
| [0014](0014-multi-pinyin-visible-participation.md) | 多拼音后端的前端呈现:谁给出了候选、谁在参与、优选为什么是它 |
| [0015](0015-windows-tsf-thin-dll-and-proxy.md) | Windows 前端:薄 TSF DLL 加代理进程 |
