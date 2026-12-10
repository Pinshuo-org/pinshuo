# 0024 Windows 发行用 NSIS 安装器,不做 MSIX

状态:已接受(2026-12-09)。

## 背景

Windows 前端(决策 0015、0016)是一个 TSF DLL 加代理进程。之前的发行包是 zip,安装靠管理员手动跑 `register.ps1`,DLL 注册是就地的,目录之后不能移动。要给用户发安装包,需要一个能静默安装、能升级、能卸载、能签名的形式。MSIX 是首选的候选,所以先验证它。

## 验证:TSF DLL 不能放在 MSIX 里

2026-12-09,在 win01(Windows 11 build 26200,开发者模式)上,用最小的自签名 MSIX(包内是 `pinshuo_tsf.dll` 和 `pinshuo-proxy.exe`,`runFullTrust`)实测:

1. **包外进程加载不了包里的 DLL。** 同一个 DLL 放在包外,`LoadLibrary` 成功;放在 `C:\Program Files\WindowsApps\<包>\` 里,包外进程(普通用户和管理员都一样)得到 `ERROR_ACCESS_DENIED`(5)。TSF 把 DLL 装进的是记事本、浏览器这类包外应用,所以这一条就足以否决。
2. **包内的注册进不了真实的 `HKLM`。** 在包内进程里运行 `regsvr32`,退出码 0,但真实的 `HKLM\SOFTWARE\Microsoft\CTF\TIP\{CLSID}` 和 `HKLM\SOFTWARE\Classes\CLSID\{CLSID}` 都没有出现(包外的 `regsvr32` 同样的操作要么写进去、要么报错)。从现象推断是写入被重定向进包私有的注册表;没有在包内再读一次去证实。
3. **折中不可行。** 在包外用 `regsvr32` 注册包内的 DLL:退出码 3(`LoadLibrary` 失败),COM 激活报 `REGDB_E_CLASSNOTREG`。
4. 唯一能用的是包外进程直接启动包内的代理 exe,但这救不了 DLL。

测试用的包、证书、目录和进程都已从 win01 清除。没有穷尽 MSIX 的所有声明方式(服务、`windows.comServer` 的各种形式、AppContainer 里的行为),没有文档或现象指向可行的方向。

## 决定

1. **发行用 NSIS 安装器**(`frontends/tsf/installer/pinshuo.nsi`,`scripts/build-installer.sh` 构建,CI 的 `windows` 任务一起出,挂到 Release)。不做 MSIX。
2. **形态**:装到 `Program Files\Pinshuo`,注册走 `regsvr32`(与 `register.ps1` 一样,只注册、不启用),登记到"应用和功能";`/S` 静默安装和卸载,不弹窗、不要求重启;升级沿用上次的目录。
3. **升级时 DLL 被占用**:把旧 DLL 改名成 `.oldN` 后写入新 DLL,旧文件登记在重启时删除;不强制重启,不要求用户先关应用。已经打开的应用重新打开才用上新版本。
4. **目前不签名,但留了签名的口子**(2026-12-09 决定:先出未签名版本):`scripts/sign.sh` 是钩子,由环境变量 `PINSHUO_SIGN_CMD` 给命令,签载荷里自己的 PE 文件、卸载器和安装器;`PINSHUO_REQUIRE_SIGN=1` 时没签名就失败。证书不进仓库。没配 `PINSHUO_SIGN_CMD` 时只提示、不签、照常出包,CI 也不需要任何密钥。
5. **只发 x86_64**,和现在 zip 一致;脚本支持 i686、ARM64,但没有验证,也不进 CI 矩阵。
6. **zip 保留**,给要手动放目录、用 `register.ps1` 的开发和测试用。

## 后果

- **发布的是未签名安装器。** 用户运行时会看到 SmartScreen 的"未知发布者"警告;微软的文档要求第三方输入法必须签名,win01(Windows 11 25H2,Smart App Control 关闭)上未签名的 DLL 实测能注册、能被加载、端到端测试通过,但开了 Smart App Control 或企业代码完整性策略的机器可能拦截,没有测过。以后要消除警告或上架,就拿受信任根的代码签名证书(或 Azure Trusted Signing),把 `PINSHUO_SIGN_CMD` 配进 CI,不用改安装器。
- **以后上微软商店**走商店的"EXE 或 MSI 安装包"提交路径(商店从 2021 年起接受非打包的 Win32 应用):我们自己托管带版本号的安装器 URL,要求静默安装和签名;这个安装器已经满足静默安装,签名是上架的前提,到时再配。商店是否接受输入法这类系统级组件没有查到依据,要提交时才知道;商店不给这条路径推送更新,更新由安装器自己处理。
- `uninstall.exe /S` 会把自己复制到临时目录再运行,调用方看到的退出码是复制那一步的。实测 PowerShell `Start-Process -Wait` 能等到全部完成,但别的调用方不一定。
- 安装器里的中文界面和 i686、ARM64 没有实测;DLL 被占用时卸载(`RMDir /REBOOTOK`)也没有实测。
- 端到端桌面测试:安装器装到 `Program Files` 的 DLL 在 win01 上 9/9 通过(两次)。同一天系统更新并重启后的头几次测试曾经失败,与安装器无关,原因没有查出来,最可能是系统暂态,详见 `frontends/tsf/README.md` 的"安装器验证记录"。
