# 开源拼音输入法样例的许可证核对

决策 0031 引入的几个样例后端。数据和代码都**不进镜像或仓库**(除非另行说明),这里只记发布前要核对的事。
许可证信息核对于 2026-12-11,以各项目当前仓库为准,发布前请重核。

| 样例 | 引擎 / 数据 | 许可证 | 在拼说里的位置 | 要注意 |
| --- | --- | --- | --- | --- |
| 雾凇 `rime-ice` | 数据(Rime 方案和词库) | GPL-3.0 | 用户自己取,运行时挂载,不进镜像 | 青简明确说它与青简的 GPL-3.0-or-later 不兼容(雾凇是 GPL-3.0 only),所以不要把雾凇词库放进青简后端的镜像 |
| 白霜 `rime-frost` | 数据 | GPL-3.0 | 同上 | 同上 |
| 万象 `rime-wanxiang` | 数据 | CC-BY-4.0(GitHub 显示) | 同上 | 与雾凇、白霜的许可证不同,三者并存时分别署名和说明 |
| `librime` | 引擎 | BSD-3-Clause | 万象后端镜像里装的发行版包 | |
| 青简 `qingjian` | 引擎(Rust) | GPL-3.0-or-later | `backends/qingjian`,独立工作区,镜像按 GPL-3.0-or-later 分发 | 附许可证文本并提供对应源码(`QINGJIAN_REF` 加适配代码)。项目名称和 logo 不在代码授权内,不要在镜像或界面里用它的 logo |
| `libime` | 引擎(C++),加 Fedora 的 `libime-data`(系统词库 `sc.dict`、语言模型 `zh_CN.lm`) | LGPL-2.1-or-later(`libime-data` 见发行版包的许可证声明) | `backends/libime`,独立工作区;镜像里装发行版的 `libime`、`libime-data` 包,动态链接,不改、不静态链接、不自带数据 | 动态链接不传染,适配代码仍是 Apache-2.0。镜像附 libime 的许可证文本(发行版包自带 `/usr/share/licenses/libime*`)。若改成静态链接或自己改 libime,就要提供重新链接的办法和对应源码。`libime-data` 的词库许可证发布前要再按它的包元数据核对一遍 |

镜像里自带的青简样例词库来自青简仓库的 `assets/sample/`,随它的 GPL-3.0-or-later,只用于演示和测试。
