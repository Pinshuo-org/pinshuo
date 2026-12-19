; Windows installer (NSIS): installs the TSF DLL, the proxy process and the UI helper into Program Files, registers the text service, and records it under "Apps & features".
; Do not call makensis directly; use scripts/build-installer.sh (it prepares the payload, passes the arguments and optionally signs).
;
; Required defines: -DSRC=<payload directory> -DOUT=<output installer path> -DVERSION=<x.y.z> -DARCH=<x86_64|aarch64|i686>
; Optional defines: -DSIGN=<signing script path>   if set, it is called once as "<SIGN> <file>" after the installer and after the uninstaller are generated
;
; Command line (built into NSIS):
;   Setup.exe /S                    silent install, no dialogs and no restart prompt (the Microsoft Store EXE submission path requires silent install)
;   Setup.exe /S /D=C:\Pinshuo      install directory (/D must be the last argument, unquoted)
;   uninstall.exe /S                silent uninstall
; Exit codes: 0 success; 1 user cancelled; 2 system is not 64-bit; 3 registering the text service failed; 4 unsafe install directory.
;
; Registration is regsvr32 calling the DLL's DllRegisterServer; like scripts/register.ps1 it only registers and does not enable (the user adds it in system settings).
; It cannot be an MSIX: a process outside the package cannot load a DLL inside it, and registration cannot reach the real HKLM (decision 0024).

Unicode true
SetCompressor /SOLID lzma
RequestExecutionLevel admin
ManifestSupportedOS all
ManifestDPIAware true

!ifndef SRC
  !error "missing -DSRC"
!endif
!ifndef OUT
  !error "missing -DOUT"
!endif
!ifndef VERSION
  !error "missing -DVERSION"
!endif
!ifndef ARCH
  !define ARCH "x86_64"
!endif

!define NAME "Pinshuo 拼说"
!define PUBLISHER "Pinshuo"
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Pinshuo"
; The same as CLSID_PINSHUO in dll/src/com.rs.
!define CLSID "{6142A2BE-64F5-45BE-A3CD-5FECF13B9457}"
!define DLL "pinshuo_tsf.dll"

!include "MUI2.nsh"
!include "x64.nsh"
!include "LogicLib.nsh"

; Version number: VIProductVersion needs four numeric parts; VERSION may be x.y.z or carry a suffix (0.1.0-rc1), and the suffix only goes into the display version.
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

; A 64-bit installer installs to Program Files, a 32-bit (i686) one to Program Files (x86); the registry and system directories follow the architecture.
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
; Finish page: offer to run the setup (starts the Gateway and the Wanxiang backend as containers, decision 0055). On by default; there is no finish page with /S, so a silent install never runs it.
; The installer is elevated and the setup must run as the user (Docker Desktop's pipe and the user's own data directory), so RunSetup hands the file to the running Explorer instead of starting it itself.
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_TEXT "$(MSG_RUN_SETUP)"
!define MUI_FINISHPAGE_RUN_FUNCTION RunSetup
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

; The install directory must not be a drive root, Program Files itself or the Windows directory: uninstall deletes it recursively.
LangString MSG_RUN_SETUP ${LANG_SIMPCHINESE} "运行拼说设置(用 Docker 启动后台服务)"
LangString MSG_RUN_SETUP ${LANG_ENGLISH} "Run the Pinshuo setup (starts the background services with Docker)"
LangString MSG_SHORTCUT ${LANG_SIMPCHINESE} "拼说设置"
LangString MSG_SHORTCUT ${LANG_ENGLISH} "Pinshuo setup"

; Explorer opens the file in the user's own, unelevated session, so the script runs as the user. Needs Docker Desktop (or Podman) to be installed and running; the script says what to do if it is not.
Function RunSetup
  Exec '"$WINDIR\explorer.exe" "$INSTDIR\pinshuo-setup.cmd"'
FunctionEnd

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
  ; On upgrade, keep the previous install directory; if /D= is given on the command line, leave it alone ($INSTDIR is no longer the default).
  ${If} $INSTDIR == "${ROOT}\Pinshuo"
    ReadRegStr $R0 HKLM "${UNINST_KEY}" "InstallLocation"
    ${If} $R0 != ""
      StrCpy $INSTDIR $R0
    ${EndIf}
  ${EndIf}
FunctionEnd

; Stop our own processes (the proxy and the UI helper do not load the DLL, but they hold their own exe). Match by image name only; do not touch other programs.
!macro StopOurProcesses
  nsExec::Exec '"$WINDIR\System32\taskkill.exe" /F /IM pinshuo-proxy.exe /IM pinshuo-ui.exe'
  Pop $R9
!macroend

Section "Pinshuo" SecMain
  SectionIn RO
  SetShellVarContext all
  SetRegView ${REGVIEW}
!if "${ARCH}" != "i686"
  ; In a 32-bit installer process System32 is redirected to SysWOW64, where regsvr32 is 32-bit and cannot register a 64-bit DLL.
  ${DisableX64FSRedirection}
!endif
  !insertmacro CheckInstDir
  !insertmacro StopOurProcesses

  SetOutPath "$INSTDIR"

  ; The DLL may be loaded by applications: it cannot be overwritten or deleted, but it can be renamed. Move it aside first, then write the new file; the old file is deleted on reboot.
  ${If} ${FileExists} "$INSTDIR\${DLL}"
    ClearErrors
    Delete "$INSTDIR\${DLL}"
    ${If} ${Errors}
      ; Find an unused .oldN name (and delete any leftover old one that can now be deleted).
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
        ; Renaming also failed: leave it for replacement on reboot.
        Rename /REBOOTOK "$INSTDIR\${DLL}" "$INSTDIR\${DLL}.old$R2"
      ${EndIf}
      Delete /REBOOTOK "$INSTDIR\${DLL}.old$R2"
    ${EndIf}
  ${EndIf}
  File "${SRC}\${DLL}"

  ; The remaining files (proxy, UI helper and its Qt libraries, LICENSE, NOTICE).
  File /r /x "${DLL}" "${SRC}\*.*"

  ; Register the text service. Registering again is idempotent.
  ExecWait '"$WINDIR\System32\regsvr32.exe" /s "$INSTDIR\${DLL}"' $0
  ${If} $0 != 0
    MessageBox MB_OK|MB_ICONSTOP "$(MSG_REG_FAIL)" /SD IDOK
    SetErrorLevel 3
    Abort
  ${EndIf}

  ; Start menu entry to run the setup again later (it can be run any number of times).
  CreateDirectory "$SMPROGRAMS\Pinshuo"
  CreateShortCut "$SMPROGRAMS\Pinshuo\$(MSG_SHORTCUT).lnk" "$INSTDIR\pinshuo-setup.cmd" "" "$INSTDIR\pinshuo-proxy.exe" 0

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

  ; Old files can only be deleted after a reboot (the DLL is held by an application). Do not force a reboot; only notify.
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

  ; Unregister: delete the COM class and CTF\TIP in HKLM. If the DLL cannot be loaded (file deleted or corrupt), regsvr32 fails, so the keys are deleted directly below as a fallback.
  ExecWait '"$WINDIR\System32\regsvr32.exe" /s /u "$INSTDIR\${DLL}"' $0
  DeleteRegKey HKLM "Software\Microsoft\CTF\TIP\${CLSID}"
  DeleteRegKey HKLM "Software\Classes\CLSID\${CLSID}"
  ; The "enabled" record under the current user: if left, it is an IME entry pointing to a deleted DLL (other users' records are ignored by the system once loading fails).
  DeleteRegKey HKCU "Software\Microsoft\CTF\TIP\${CLSID}"

  ; The shortcut's name depends on the language, which can differ between the installer and the uninstaller, so remove the whole folder (it holds only our entry).
  RMDir /r "$SMPROGRAMS\Pinshuo"

  ; The DLL may still be held by an application: RMDir /REBOOTOK deletes what could not be removed on the next reboot.
  RMDir /r /REBOOTOK "$INSTDIR"
  DeleteRegKey HKLM "${UNINST_KEY}"
!if "${ARCH}" != "i686"
  ${EnableX64FSRedirection}
!endif
SectionEnd
