# 发行版打包(`packaging/`)

把拼说的输入法前端发布到 Linux 的包管理器:fcitx5 前端、IBus 前端和界面辅助进程 `pinshuo-ui`。四条通道,做法与 [`pinshuo-mini`](https://github.com/Pinshuo-org/pinshuo-mini) 相同,发布流程里与平台无关的步骤由发布工具 [`pinshuo-release-kit`](https://github.com/Pinshuo-org/pinshuo-release-kit) 完成。Gateway 和各后端是容器,没有打成系统包;[`deploy/`](../deploy/README.md) 负责起容器。

## 包的划分

| 来源 | 包 | 说明 |
| --- | --- | --- |
| RPM(COPR)、DEB(APT 仓库、PPA) | `pinshuo-fcitx5-common`、`-pinyin`、`-voice` | fcitx5 前端:核心库、拼音插件、语音插件。`pinyin`、`voice` 各依赖同版本的 `common`,彼此不依赖,可以只装其中一个(决策 0004) |
| 同上 | `pinshuo-ibus-common`、`-pinyin`、`-voice` | IBus 前端,拆法同上 |
| 同上 | `pinshuo-ui` | 界面辅助进程(候选卡片、语音面板、悬浮工具栏、设置面板),Rust + cxx-qt + Qt 6。可选:前端包只"建议"它,没有它时用输入法框架自己的候选窗和预编辑 |
| Arch AUR | `pinshuo-fcitx5`、`pinshuo-ibus`、`pinshuo-ui` | **不再细拆**:一个 AUR 包装下该前端的 common、pinyin、voice 三个组件(Arch 的习惯)。和 RPM、DEB 的差异只在这里 |

各格式里同名文件的内容相同。fcitx5 包拥有 `pinshuo.svg`,IBus 包把同一份图标装成 `ibus-pinshuo.svg`(`frontends/ibus/CMakeLists.txt` 改的名,组件文件里的路径跟着改),所以两个前端的包在 RPM、DEB、Arch 上都能同时安装,不撞路径。

## 通道

| 通道 | 用户 | 文件 | 谁触发 |
| --- | --- | --- | --- |
| Fedora COPR | Fedora | [`rpm/pinshuo.spec`](rpm/pinshuo.spec)、[`../.copr/Makefile`](../.copr/Makefile)、[`rpm/copr-srpm.sh`](rpm/copr-srpm.sh)、[`make-source.sh`](make-source.sh) | 发布后 `release.yml` 的 `copr` 任务 |
| Arch AUR | Arch、Manjaro | [`arch/PKGBUILD`](arch/PKGBUILD)、[`arch/PKGBUILD-ibus`](arch/PKGBUILD-ibus)、[`arch/PKGBUILD-ui`](arch/PKGBUILD-ui)(发布版);`-git` 后缀的三份(跟 main) | 发布后 `release.yml` 的 `aur` 任务(只更新发布版) |
| APT 仓库 | Debian 13+、Ubuntu | [`deb/debian/`](deb/debian)、[`deb/build-deb.sh`](deb/build-deb.sh)、发布工具的 `apt-repo` | 发布时构建 deb,之后 `apt-repo` 任务重建并签名仓库 |
| Launchpad PPA | Ubuntu(Rust 版本够新的系列) | [`deb/debian/`](deb/debian)、[`deb/build-ppa-source.sh`](deb/build-ppa-source.sh)、发布工具的 `upload-ppa` | 发布后 `release.yml` 的 `ppa` 任务:传源码包,由 Launchpad 构建 |

版本号一律取自发布标签 `vX.Y.Z`,`Cargo.toml` 和 CMake 里的 `0.1.0` 只是占位,不要为发布去改。

## 用户怎么装

```bash
# Fedora(COPR)
sudo dnf copr enable <COPR 账号>/<项目名>
sudo dnf install pinshuo-fcitx5-pinyin pinshuo-fcitx5-voice   # fcitx5:装一个或两个,common 自动带上
sudo dnf install pinshuo-ibus-pinyin pinshuo-ibus-voice       # 或 IBus
sudo dnf install pinshuo-ui                                   # 可选:候选卡片、语音面板、工具栏

# Arch(AUR)
yay -S pinshuo-fcitx5          # 或 pinshuo-fcitx5-git
yay -S pinshuo-ibus            # 或 pinshuo-ibus-git
yay -S pinshuo-ui              # 可选;或 pinshuo-ui-git

# Ubuntu(Launchpad PPA)
sudo add-apt-repository ppa:<PPA 账号>/<PPA 名>
sudo apt install pinshuo-fcitx5-pinyin pinshuo-fcitx5-voice   # 或 pinshuo-ibus-*;pinshuo-ui 可选

# Debian 13+ / Ubuntu(APT 仓库,网址以实际的 Pages 地址为准,见 index.html)
curl -fsSL https://pinshuo-org.github.io/pinshuo/pinshuo-archive-keyring.gpg | sudo tee /usr/share/keyrings/pinshuo-archive-keyring.gpg >/dev/null
echo "deb [signed-by=/usr/share/keyrings/pinshuo-archive-keyring.gpg] https://pinshuo-org.github.io/pinshuo stable main" | sudo tee /etc/apt/sources.list.d/pinshuo.list
sudo apt update && sudo apt install pinshuo-fcitx5-pinyin pinshuo-fcitx5-voice   # 或 pinshuo-ibus-*
```

装好后:

- fcitx5:重启 fcitx5(`fcitx5 -r`),在 fcitx5 配置里把「拼说」(拼音)加进输入法列表;语音插件不要求拼说是当前输入法(见 [`frontends/fcitx5/README.md`](../frontends/fcitx5/README.md))。
- IBus:`ibus restart`,在系统的输入法设置里添加 Pinshuo(拼音)或 Pinshuo 语音引擎(见 [`frontends/ibus/README.md`](../frontends/ibus/README.md))。
- 本机的 fcitx5 在 KDE Wayland 下要用 `frontends/fcitx5/scripts/pinshuo-fcitx5.sh` 重启,不要手动 `fcitx5 -d`、`fcitx5 -r`(见仓库根的 `AGENTS.md`)。

两者都要让 Gateway 运行起来,见 [`deploy/README.md`](../deploy/README.md)。

## 一次性的准备(需要账号和密钥,没有它们对应的任务会跳过)

这些是在仓库之外做的事,代码不能替你做。机密和变量的名字与 `pinshuo-mini` 相同,配在本仓库(`Pinshuo-org/pinshuo`)的 Settings 里。

### COPR

1. 在 <https://copr.fedorainfracloud.org> 用 Fedora 账号登录,新建项目(例如 `pinshuo/pinshuo`),Chroots 选 Fedora rawhide、当前和上一个 Fedora 版本的 x86_64。
2. 不需要在项目里设置"SRPM 构建依赖"(COPR 没有这一项):`.copr/Makefile` 会自己装需要的工具。`make_srpm` 这一步有网络,要联网做 `cargo vendor`(根工作区和 `frontends/ui` 两份);之后的 rpm 构建没有网络,依赖从 vendor 包来。"Other options"保持默认(尤其不要填 Delete after days,不要开 Enable internet access during builds)。
3. 在 <https://copr.fedorainfracloud.org/api/> 取 API 配置,把整份文件内容存为机密 `COPR_CONFIG`,把 `owner/project` 存为变量 `COPR_PROJECT`。
4. 界面辅助进程要 Qt 6 和 layer-shell-qt,COPR 的 chroot 里要能装到(Fedora 自带)。

### Arch AUR

1. 注册 <https://aur.archlinux.org> 账号,把一把 SSH 公钥加到账号里。
2. 第一次手动创建三个包:`git clone ssh://aur@aur.archlinux.org/pinshuo-fcitx5.git`,放进 `arch/PKGBUILD`(版本和校验和用发布工具的 `publish-aur --dry-run` 生成)和 `.SRCINFO`,提交、推送。`pinshuo-ibus`(`arch/PKGBUILD-ibus`)和 `pinshuo-ui`(`arch/PKGBUILD-ui`)同理。`-git` 包同理(把 `PKGBUILD-git`、`PKGBUILD-ibus-git`、`PKGBUILD-ui-git` 改名为 `PKGBUILD`),它们不需要每个版本更新。
3. 把私钥存为机密 `AUR_SSH_PRIVATE_KEY`。之后每次发布由 `release.yml` 更新三个发布版包。

### APT 仓库

1. 生成一把专用的签名密钥(不要用个人密钥),建议无口令或把口令放进机密:

   ```bash
   gpg --batch --passphrase '' --quick-generate-key 'Pinshuo APT <noreply@pinshuo.hagicode.com>' rsa4096 sign never
   gpg --armor --export-secret-keys <指纹>      # 存为机密 APT_GPG_PRIVATE_KEY
   ```

   有口令时另存为 `APT_GPG_PASSPHRASE`。公钥由 `apt-repo` 一并发布(`pinshuo-archive-keyring.gpg`),换密钥会让所有用户重新导入,所以密钥要长期保管。
2. 仓库设置 → Pages → Source 选 **GitHub Actions**。
3. 仓库网址默认是 `https://pinshuo-org.github.io/pinshuo`;要换成自己的域名,改 `release.yml` 的 `--base-url`(只影响首页的安装说明)并在 Pages 里设自定义域名。

### Launchpad PPA

PPA 收的是**源码包**,由 Launchpad 在自己的构建机上为每个 Ubuntu 系列构建并签名二进制包;用户用 `add-apt-repository` 加源。

1. 在 <https://launchpad.net> 注册账号,创建一个 PPA(账号页 → Create a new PPA)。需要在账号的 OpenPGP keys 页面填入签名密钥的指纹(Launchpad 从 Ubuntu 密钥服务器取公钥,再发一封加密邮件确认)。
2. 生成并登记专用的签名密钥(可以和 APT 仓库的不是同一把,但要长期保管):

   ```bash
   # Launchpad 要给密钥发加密邮件来确认,所以必须有加密子密钥(只有签名的密钥登记不上)
   gpg --batch --passphrase '' --quick-generate-key 'Pinshuo PPA <登记在 Launchpad 的邮箱>' rsa4096 cert never
   gpg --batch --passphrase '' --quick-add-key <指纹> rsa4096 sign never
   gpg --batch --passphrase '' --quick-add-key <指纹> rsa4096 encr never
   gpg --keyserver hkps://keyserver.ubuntu.com --send-keys <指纹>   # 公钥先传到 Ubuntu 密钥服务器;Launchpad 只收指纹,再从这里取公钥
   gpg --armor --export-secret-keys <指纹>      # 存为机密 PPA_GPG_PRIVATE_KEY
   ```

   有口令时另存为机密 `PPA_GPG_PASSPHRASE`。
3. 签署 Launchpad 的行为准则(Code of Conduct),否则上传会被拒。
4. 变量(Settings → Variables):`PPA_TARGET`(例如 `ppa:你的账号/pinshuo`)、`PPA_SERIES`(系列代号,空格分隔)。三项(两个变量加机密)缺一项,`ppa` 任务就跳过。
5. PPA 的 Change details 页只能选构建架构(默认 amd64);系列不用选,由源码包 changelog 里的发行版名决定。系列要带够新的 Rust(tonic 要 1.88 以上,具体下限见 `deb/debian/control`)和 Qt 6、layer-shell-qt;不满足的系列构建会因依赖失败,不要选。

源码包的版本号是 `X.Y.Z-1~<系列>N`(N 是修订号,默认 1),orig 压缩包 `pinshuo_X.Y.Z.orig.tar.xz` 里带 `vendor/`(`cargo vendor --locked` 的结果,Launchpad 的构建没有网络)。同一个上游版本的 orig 必须逐字节相同,所以 `ppa` 任务第一次生成后把它挂在发布上,重传时下载同一份;要重传同一系列、同一版本,手动运行 `release.yml`,填 `tag` 并把 `ppa_revision` 加一。

## 在本机验证(只需要 podman,构建要联网)

```bash
packaging/rpm/build-rpm.sh --version 0.1.0     # Fedora 容器,一个 spec 出七个包;rpm 构建步骤无网络,检查文件清单、装、卸
packaging/arch/test-in-container.sh release    # Arch 容器:makepkg、namcap、装、卸(git:PKGBUILD-git;ibus、ibus-git、ui、ui-git:另外四份)
packaging/deb/build-deb.sh --version 0.1.0     # Debian 13 容器:dpkg-buildpackage 出七个 deb、检查、装、卸
packaging/apt/test-in-container.sh             # 用上一步的 deb 建仓库,并在干净容器里按说明 apt install;未知密钥的仓库必须被拒绝
packaging/deb/build-ppa-source.sh --version 0.1.0 --series <系列>   # Ubuntu 容器:生成 PPA 的源码包(orig 带 vendor/),不签名
packaging/deb/test-ppa.sh                      # 照 Launchpad 的样子:解开上一步的源码包,装构建依赖,无网络构建,装、冒烟、卸
# 下面两条用发布工具(仓库 Pinshuo-org/pinshuo-release-kit,本机克隆到本仓库旁边,下面记作 $KIT)
$KIT/bin/release upload-ppa --ppa ppa:账号/名字 --key <指纹> --dir packaging/dist/ppa --source pinshuo --dry-run   # 签名并让 dput 模拟上传(去掉 --dry-run 才真的传)
$KIT/bin/release publish-aur --version 0.1.0 --tarball packaging/dist/pinshuo-0.1.0.tar.gz --work packaging/dist/aur \
    --package pinshuo-fcitx5=packaging/arch/PKGBUILD --package pinshuo-ibus=packaging/arch/PKGBUILD-ibus \
    --package pinshuo-ui=packaging/arch/PKGBUILD-ui --dry-run   # 只生成 PKGBUILD 和 .SRCINFO,不推
```

`make-source.sh --version X.Y.Z` 生成源码包 `pinshuo-X.Y.Z.tar.gz` 和 vendor 包,release 模式的 Arch 测试和 COPR 的源码 RPM 要用。产物都在 `packaging/dist/`(已被 `.gitignore` 忽略)。

## 已知限制

下面写的"没验证",就是没有在真实环境里跑过。

- **只有输入法前端和界面辅助进程。** Gateway 和后端没有系统包,所以只装前端包不能打字:还要按 `deploy/` 起容器。
- **进不了发行版官方仓库。** 构建靠 `cargo vendor` 或联网下载依赖,协议 crate 的 `build.rs` 用 `protoc-bin-vendored` 自带的 `protoc` 二进制;Fedora、Debian 的官方仓库要求用发行版自己的 Rust crate 和系统 `protoc`。COPR、AUR 和自建 APT 不受这些限制。
- **Arch 包的验证。** 六份 PKGBUILD 的 `.SRCINFO` 在 Arch 容器里用 `makepkg --printsrcinfo` 生成过,发布工具的 `publish-aur --dry-run` 对三份发布版跑通。`pinshuo-fcitx5-git` 和 `pinshuo-ibus-git` 用 `arch/test-in-container.sh git`、`ibus-git` 在 Arch 容器里完整构建、检查文件和库、装、卸过(通过)。发布版 PKGBUILD 的构建只差 `source` 一行(标签压缩包而不是 git 克隆),按 `test-in-container.sh release` 和 `ibus` 走的是同一段 `build()`/`package()`,但没有对真实的标签压缩包跑过(标签还不存在)。`pinshuo-ui` 的构建见下一条。
- **`pinshuo-ui` 的 Arch 包。** 要 Qt 6 和 cxx-qt;依赖名是按 CPack 里的 Fedora、Debian 包名换算成 Arch 包名的,没有在真实桌面会话里验证运行。arm64(`aarch64`)的 fcitx5、IBus 包没有构建过,`pinshuo-ui` 只列了 `x86_64`。
- **版本号**:发布构建的包版本取自标签;`pinshuo-ui` 的 `--version` 打印的是 `Cargo.toml` 里的版本(占位值),CMake 里的版本检查要求两者一致。
- COPR、PPA、APT 仓库、七个 RPM 和 DEB 的真实发布没有跑过;各渠道依赖真实的账号和密钥(见上)。
- 包没有嵌入签名:rpm 和 deb 文件本身未签名(APT 仓库的元数据有签名,COPR 由它自己的密钥签名,AUR 靠校验和)。
- 没有在真实桌面会话里装过这些包并打字;fcitx5 的行为验证用的是容器里的测试程序,见 `frontends/fcitx5/README.md`。
