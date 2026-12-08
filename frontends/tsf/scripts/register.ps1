# 注册或卸载 TSF 文本服务(需要管理员)。就地注册:COM 类指向 -Dir 里的 pinshuo_tsf.dll,所以产物目录不能再移动或删除。
#   .\register.ps1 -Dir .\dist\x86_64              注册
#   .\register.ps1 -Dir .\dist\x86_64 -Unregister  卸载(并结束代理进程)
# 注册只是让系统认得"拼说"这个输入法,不会把它设成当前输入法;用户在"设置 > 时间和语言 > 语言和区域 > 中文 > 键盘"里加上它,
# 或者像 desktop-test.ps1 那样只对一个进程激活。
param(
    [Parameter(Mandatory = $true)][string]$Dir,
    [switch]$Unregister
)
$ErrorActionPreference = 'Stop'
$principal = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { throw "run as Administrator" }
$dll = Join-Path (Resolve-Path $Dir) "pinshuo_tsf.dll"
if (-not (Test-Path $dll)) { throw "$dll not found" }
if ($Unregister) {
    # regsvr32 是 GUI 程序,直接调用时 PowerShell 不等它,$LASTEXITCODE 也是空的,所以用 Start-Process -Wait 取退出码。
    $p = Start-Process regsvr32.exe -ArgumentList '/s', '/u', "`"$dll`"" -Wait -PassThru
    if ($p.ExitCode -ne 0) { throw "regsvr32 /u failed ($($p.ExitCode))" }
    Get-Process pinshuo-proxy -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$(Split-Path $dll)*" } | Stop-Process
    # 卸载只清 HKLM;用户账户下的"已启用"记录(desktop-test 或用户自己在设置里添加过就会有)留着会是一条指向已删除 DLL 的输入法。
    # CLSID 与 dll/src/com.rs 的 CLSID_PINSHUO 相同。
    Remove-Item -Recurse -ErrorAction SilentlyContinue "HKCU:\Software\Microsoft\CTF\TIP\{6142A2BE-64F5-45BE-A3CD-5FECF13B9457}"
    Write-Host "unregistered $dll"
} else {
    $p = Start-Process regsvr32.exe -ArgumentList '/s', "`"$dll`"" -Wait -PassThru
    if ($p.ExitCode -ne 0) { throw "regsvr32 failed ($($p.ExitCode))" }
    Write-Host "registered $dll"
}
