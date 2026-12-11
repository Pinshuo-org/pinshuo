# 0031 开源拼音输入法样例:Rime 方案变体、青简(原型)、libime(原型)

状态:已接受(2026-12-11)。补充 0009(多拼音后端)、0010(万象)、0029(自动登记)和 0003(后端语言与来源),不推翻它们。

## 背景

拼说只有万象这一个开源拼音后端,而且它和豆包等商业后端是不同的东西:要证明"后端可替换"这个主张,需要几个**真正不同的引擎族**,
也需要几个只换数据的**同引擎变体**来验证多实例配置。GitHub 上维护活跃、适合当样例的有(2026-12-11 核对):

- Rime 方案数据:雾凇 `iDvel/rime-ice`(约 2 万星)、白霜 `gaboolic/rime-frost`(约 3900 星),同属 librime。
- 青简 `qingjian-team/qingjian`(约 8300 星,Rust,GPL-3.0-or-later):自研引擎,有平台无关的 `qingjian-core`,本地整句模型,已接 Fcitx5 和 IBus。
- `fcitx/libime`(C++,LGPL-2.1-or-later):fcitx5 拼音引擎库。
- 暂不做:`libpinyin`(GPL-3.0,封装思路和 libime 相同,排在后面)、`Ismantic/Sime`(Apache-2.0,较新、星数少)、`xushengfeng/lime`(本地大模型,按键数据隐私风险大)、SunPinyin(基本停更)。

## 决定

1. **雾凇和白霜做成万象后端的实例,不新建后端。** 同一个镜像,换数据目录、`--schema`、`--engine-id` 和 `--pinyin-priority`。
   - 万象后端新增 `--pinyin-priority`(默认 20),写进能力声明的 `param.pinshuo.dev/pinyin-priority`(决策 0029)。
   - 引擎标识 `rime-ice`、`rime-frost`,套接字 `rime-ice.sock`、`rime-frost.sock`;`deploy/pinshuo.sh up` 在数据目录里有对应方案文件时启动它们,`deploy/compose.yaml` 用 `--profile rime-ice` / `--profile rime-frost`。
   - 数据由 `backends/wanxiang/scripts/prepare-rime-data.sh` 浅克隆到 `~/.local/share/pinshuo/rime-ice`、`rime-frost`,是可写的专用拷贝,不进镜像。
   - 首次部署雾凇约 15 秒、白霜约 29 秒;内存上限给 1 GB(万象 512 MB 是按它的数据量定的,白霜的词库更大)。
2. **青简做成独立工作区里的新后端 `backends/qingjian`(原型)。** 它实现万象后端库的 `Ime` 接口,协议层复用;
   青简 Core 源码按 `QINGJIAN_REF` 检出到 `backends/qingjian-src`,不进仓库。
   - **许可证决定了结构。** 本仓库是 Apache-2.0,青简 Core 是 GPL-3.0-or-later,链接它的二进制只能按 GPL-3.0-or-later 分发。
     所以这个后端是独立的 Cargo 工作区、独立的镜像,适配代码也按 GPL-3.0-or-later;根工作区不依赖它,根的构建和测试不会拉进青简(根 `Cargo.toml` 用 `exclude` 列出 `backends/qingjian` 和 `backends/qingjian-src`,否则 Cargo 会把这两个目录当作根工作区的路径)。
   - 青简源码不能放在 `backends/qingjian/` 下面:路径依赖落在工作区目录里会被当作本工作区的成员,青简 Core 就继承不到它自己工作区的 `[workspace.package]`。
   - 选词时关掉青简的 `hold_selections`,让部分选词当场上屏、剩余拼音留在它的缓冲区,这和拼说协议一致,不需要万象后端那条取出已选文字再重放的路。
3. **`libime` 做成 `backends/libime`(原型),在青简之后。** libime 只有 C++ 接口,所以写一个很薄的 C++ 壳(`cpp/shim.cpp`,约 150 行,每个函数都把异常挡在边界内),Rust 用 FFI 调,再实现万象后端库的 `Ime` 接口。
   - 许可证:libime 是 LGPL-2.1-or-later,**动态链接**发行版的包,适配代码仍是 Apache-2.0,所以不必像青简那样按 GPL 分发。
   - 仍是独立的 Cargo 工作区(根 `Cargo.toml` 的 `exclude` 里),原因不是许可证,是构建:C++ 壳要 `libime-devel` 和 `fcitx5-devel`,宿主机不一定有,根的构建和测试不应受影响。没有这两个开发包时它以"无引擎"方式构建,健康状态报告缺少依赖(和万象后端找不到 librime 时一样)。
   - 词库和语言模型用 Fedora 的 `libime-data`(`/usr/share/libime/sc.dict`、`/usr/lib64/libime/zh_CN.lm`),镜像里装发行版的包,不自带数据。
   - libime 把部分选词的已选文字留在预编辑开头,和 librime 一样,所以 `sel_start` 报已选文字的字节数,走协议层已有的"取出已选文字、清空、重放剩余拼音"那条路。
4. **排位(决策 0029 的表)新增:** 白霜 22、雾凇 24、青简 26、libime 28。万象 20 不变,搜狗 30 不变。同一引擎族的实例按数据质量排:万象、白霜在雾凇之前(白霜自称词库准确性更高,未经我们评测)。
5. **许可证核对写进 `docs/compliance/open-source-pinyin-samples.md`。** 雾凇、白霜(GPL-3.0)只在用户本机用,不进镜像;三个 Rime 方案的许可证不同(万象 CC-BY-4.0),并存时分别说明。

## 后果

- 放弃了:把雾凇、白霜、万象做成一个后端里的多方案切换。它们要同时参与多拼音融合(决策 0009),所以必须是各自的后端实例。
- 要付出:
  - 同一个 librime 引擎族的三个实例候选高度相似(都是 librime 的整句),融合时"多数一致"的信号会被放大;这三路不等于三个独立的意见。样例的价值在验证多实例配置,不在融合质量。
  - 每个实例一份可写数据(雾凇约 66 MB、白霜约 288 MB 浅克隆),各自维护用户词库。
  - 青简后端是原型:只有样例词库上的行为测试,没有真词库的延迟和质量数据,没有学习落盘、神经重排和云联想(见 `backends/qingjian/README.md`)。
  - libime 后端是原型:学习只在进程内存里不落盘,只处理小写字母、撇号、退格、Esc、回车,没有 `consumed_lens`,没有量过延迟(见 `backends/libime/README.md`)。
  - libime 的 C++ 壳是我们要维护的一小块 C++ 代码;libime 升级后接口变了要跟着改(壳用到的只有 `PinyinContext` 的十来个方法)。
- 验证情况:
  - 雾凇、白霜用真实数据经 `smoke-real-wanxiang.sh` 跑通(首次部署 15 秒和 29 秒,单次按键最慢 41 毫秒和 27 毫秒,预算 500 毫秒)。
  - 青简、libime 两个原型的镜像都起得来,`pinshuo-probe --profile pinyin --strict` 全部 22 项通过(青简用样例词库,libime 用 Fedora 的真词库和语言模型);libime 的适配测试 6 项通过,青简 6 项通过。
  - 万象后端新增 `pinyin_priority` 有单元测试,原有的 15 个单元测试和 29 个契约测试仍通过。
  - 没有在真实的 Gateway 下做过万象、雾凇、白霜三路并存的端到端多引擎聚合输入。
