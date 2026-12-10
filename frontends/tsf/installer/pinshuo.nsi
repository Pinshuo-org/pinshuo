; Windows 安装器(NSIS):把 TSF DLL、代理进程和界面辅助进程装进 Program Files,注册文本服务,登记到"应用和功能"。
; 不要直接调 makensis,用 scripts/build-installer.sh(它备好载荷、传参数、可选签名)。
;
; 必填定义: -DSRC=<载荷目录> -DOUT=<输出的安装器路径> -DVERSION=<x.y.z> -DARCH=<x86_64|aarch64|i686>
; 可选定义: -DSIGN=<签名脚本路径>   设了就在安装器和卸载器生成后各调用一次 "<SIGN> <文件>"
;
; 命令行(NSIS 自带):
;   Setup.exe /S                    静默安装,不弹窗、不要求重启(微软商店的 EXE 提交路径要求能静默安装)
;   Setup.exe /S /D=C:\Pinshuo      指定安装目录(/D 必须是最后一个参数,不加引号)
;   uninstall.exe /S                静默卸载
; 退出码: 0 成功;1 用户取消;2 系统不是 64 位;3 注册文本服务失败;4 安装目录不安全。
;
; 注册是 regsvr32 调 DLL 的 DllRegisterServer,和 scripts/register.ps1 一样,只注册、不启用(用户在系统设置里自己添加)。
; 不能做成 MSIX:包外进程加载不了包里的 DLL,注册也进不了真实的 HKLM(决策 0024)。

Unicode true
SetCompressor /SOLID lzma
RequestExecutionLevel admin
ManifestSupportedOS all
ManifestDPIAware true

!ifndef SRC
  !error "缺 -DSRC"
!endif
!ifndef OUT
  !error "缺 -DOUT"
!endif
!ifndef VERSION
  !error "缺 -DVERSION"
!endif
!ifndef ARCH
  !define ARCH "x86_64"
!endif

!define NAME "Pinshuo 拼说"
!define PUBLISHER "Pinshuo"
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Pinshuo"
; 与 dll/src/com.rs 的 CLSID_PINSHUO 相同。
!define CLSID "{6142A2BE-64F5-45BE-A3CD-5FECF13B9457}"
!define DLL "pinshuo_tsf.dll"

!include "MUI2.nsh"
!include "x64.nsh"
!include "LogicLib.nsh"

; 版本号:VIProductVersion 要四段数字,VERSION 可以是 x.y.z 或带后缀(0.1.0-rc1),后缀只进显示版本。
!ifndef VERSION4
  !define VERSION4 "${VERSION}.0"
!endif

Name "${NAME}"
OutFile "${OUT}"
BrandingText "Pinshuo ${VERSION}"
VIProductVersion "${VERSION4}"
VIAddVersionKey "ProductName" "Pinshuo"
VIAddVersionKey "CompanyName" "${PUBLISHER}"
VIAddVersionKey "FileDescription" "Pinshuo installer"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "Apache-2.0"

; 64 位安装器装到 Program Files,32 位(i686)装到 Program Files (x86);注册表和系统目录跟着架构走。
!if "${ARCH}" == "i686"
  !define ROOT "$PROGRAMFILES"
  !define REGVIEW 32
!else
  !define ROOT "$PROGRAMFILES64"
  !define REGVIEW 64
!endif
InstallDir "${ROOT}\Pinshuo"

!ifdef SIGN
  !finalize '"${SIGN}" "%1"'
  !uninstfinalize '"${SIGN}" "%1"'
!endif

!define MUI_ABORTWARNING
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro MUI_LANGUAGE "English"

LangString MSG_NEED_64 ${LANG_SIMPCHINESE} "拼说的这个安装包只能安装在 64 位 Windows 上。"
LangString MSG_NEED_64 ${LANG_ENGLISH} "This installer only supports 64-bit Windows."
LangString MSG_BAD_DIR ${LANG_SIMPCHINESE} "安装目录不安全(不能是盘符根目录或系统目录):$INSTDIR"
LangString MSG_BAD_DIR ${LANG_ENGLISH} "Unsafe install directory (not a drive root or a system directory): $INSTDIR"
LangString MSG_REG_FAIL ${LANG_SIMPCHINESE} "注册文本服务失败(regsvr32 退出码 $0)。文件已复制,输入法未注册。"
LangString MSG_REG_FAIL ${LANG_ENGLISH} "Registering the text service failed (regsvr32 exit code $0). Files were copied but the input method is not registered."
LangString MSG_REBOOT ${LANG_SIMPCHINESE} "部分旧文件正被应用占用,会在下次重启时删除。输入法不需要重启就能用;已打开的应用要重新打开才用上新版本。"
LangString MSG_REBOOT ${LANG_ENGLISH} "Some old files are in use and will be removed at the next restart. The input method works without a restart; already running apps need to be reopened to pick up the new version."

; 安装目录不能是盘符根目录、Program Files 本身或 Windows 目录:卸载时会递归删除它。
!macro CheckInstDir
  StrLen $R1 $INSTDIR
  ${If} $R1 <= 3
  ${OrIf} $INSTDIR == $PROGRAMFILES
  ${OrIf} $INSTDIR == $PROGRAMFILES64
  ${OrIf} $INSTDIR == $WINDIR
  ${OrIf} $INSTDIR == $SYSDIR
    MessageBox MB_OK|MB_ICONSTOP "$(MSG_BAD_DIR)" /SD IDOK
    SetErrorLevel 4
    Abort
  ${EndIf}
!macroend

Function .onInit
!if "${ARCH}" != "i686"
  ${IfNot} ${RunningX64}
    MessageBox MB_OK|MB_ICONSTOP "$(MSG_NEED_64)" /SD IDOK
    SetErrorLevel 2
    Abort
  ${EndIf}
!endif
  SetRegView ${REGVIEW}
  ; 升级时沿用上次的安装目录;命令行给了 /D= 就不动($INSTDIR 已不是默认值)。
  ${If} $INSTDIR == "${ROOT}\Pinshuo"
    ReadRegStr $R0 HKLM "${UNINST_KEY}" "InstallLocation"
    ${If} $R0 != ""
      StrCpy $INSTDIR $R0
    ${EndIf}
  ${EndIf}
FunctionEnd

; 结束我们自己的进程(代理和界面辅助进程不加载 DLL,但占着自己的 exe)。只按映像名,不碰别的程序。
!macro StopOurProcesses
  nsExec::Exec '"$WINDIR\System32\taskkill.exe" /F /IM pinshuo-proxy.exe /IM pinshuo-ui.exe'
  Pop $R9
!macroend

Section "Pinshuo" SecMain
  SectionIn RO
  SetShellVarContext all
  SetRegView ${REGVIEW}
!if "${ARCH}" != "i686"
  ; 32 位的安装器进程里 System32 会被重定向到 SysWOW64,那里的 regsvr32 是 32 位的,注册不了 64 位 DLL。
  ${DisableX64FSRedirection}
!endif
  !insertmacro CheckInstDir
  !insertmacro StopOurProcesses

  SetOutPath "$INSTDIR"

  ; DLL 可能正被应用加载:不能覆盖或删除,但可以改名。先改名挪开,再写新文件;旧文件在重启时删掉。
  ${If} ${FileExists} "$INSTDIR\${DLL}"
    ClearErrors
    Delete "$INSTDIR\${DLL}"
    ${If} ${Errors}
      ; 找一个没被占用的 .oldN 名字(上次留下、已能删掉的顺手删掉)。
      StrCpy $R2 0
      ${Do}
        IntOp $R2 $R2 + 1
        ${IfNot} ${FileExists} "$INSTDIR\${DLL}.old$R2"
          ${ExitDo}
        ${EndIf}
        ClearErrors
        Delete "$INSTDIR\${DLL}.old$R2"
        ${IfNot} ${Errors}
          ${ExitDo}
        ${EndIf}
      ${Loop}
      ClearErrors
      Rename "$INSTDIR\${DLL}" "$INSTDIR\${DLL}.old$R2"
      ${If} ${Errors}
        ; 改名也不行:留给重启时替换。
        Rename /REBOOTOK "$INSTDIR\${DLL}" "$INSTDIR\${DLL}.old$R2"
      ${EndIf}
      Delete /REBOOTOK "$INSTDIR\${DLL}.old$R2"
    ${EndIf}
  ${EndIf}
  File "${SRC}\${DLL}"

  ; 其余文件(代理、界面辅助进程和它的 Qt 库、LICENSE、NOTICE)。
  File /r /x "${DLL}" "${SRC}\*.*"

  ; 注册文本服务。重复注册是幂等的。
  ExecWait '"$WINDIR\System32\regsvr32.exe" /s "$INSTDIR\${DLL}"' $0
  ${If} $0 != 0
    MessageBox MB_OK|MB_ICONSTOP "$(MSG_REG_FAIL)" /SD IDOK
    SetErrorLevel 3
    Abort
  ${EndIf}

  WriteUninstaller "$INSTDIR\uninstall.exe"
  SectionGetSize ${SecMain} $1
  WriteRegStr HKLM "${UNINST_KEY}" "DisplayName" "${NAME}"
  WriteRegStr HKLM "${UNINST_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKLM "${UNINST_KEY}" "Publisher" "${PUBLISHER}"
  WriteRegStr HKLM "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKLM "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\pinshuo-proxy.exe"
  WriteRegStr HKLM "${UNINST_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKLM "${UNINST_KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKLM "${UNINST_KEY}" "EstimatedSize" $1
  WriteRegDWORD HKLM "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKLM "${UNINST_KEY}" "NoRepair" 1

  ; 有旧文件要等重启才能删(DLL 被应用占着)。不强制重启,只告知。
  ${If} ${RebootFlag}
    MessageBox MB_OK|MB_ICONINFORMATION "$(MSG_REBOOT)" /SD IDOK
  ${EndIf}
!if "${ARCH}" != "i686"
  ${EnableX64FSRedirection}
!endif
SectionEnd

Function un.onInit
  SetRegView ${REGVIEW}
FunctionEnd

Section "Uninstall"
  SetShellVarContext all
  SetRegView ${REGVIEW}
!if "${ARCH}" != "i686"
  ${DisableX64FSRedirection}
!endif
  !insertmacro CheckInstDir
  !insertmacro StopOurProcesses

  ; 反注册:删 HKLM 的 COM 类和 CTF\TIP。DLL 加载不了时(文件被删或损坏)regsvr32 会失败,下面再直接删键兜底。
  ExecWait '"$WINDIR\System32\regsvr32.exe" /s /u "$INSTDIR\${DLL}"' $0
  DeleteRegKey HKLM "Software\Microsoft\CTF\TIP\${CLSID}"
  DeleteRegKey HKLM "Software\Classes\CLSID\${CLSID}"
  ; 当前用户下的"已启用"记录:留着会是一条指向已删除 DLL 的输入法(其他用户的由系统在下次加载失败时忽略)。
  DeleteRegKey HKCU "Software\Microsoft\CTF\TIP\${CLSID}"

  ; DLL 可能还被应用占着:RMDir /REBOOTOK 让没删掉的在重启时删。
  RMDir /r /REBOOTOK "$INSTDIR"
  DeleteRegKey HKLM "${UNINST_KEY}"
!if "${ARCH}" != "i686"
  ${EnableX64FSRedirection}
!endif
SectionEnd
