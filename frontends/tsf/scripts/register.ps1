# 注册或卸载 TSF 文本服务(需要管理员)。就地注册:COM 类指向 -Dir 里的 pinshuo-tsf.dll,所以构建目录不能再移动或删除。
#   .\register.ps1 -Dir ..\build\Release              注册
#   .\register.ps1 -Dir ..\build\Release -Unregister  卸载(并结束代理进程)
# 注册只是让系统认得"拼说"这个输入法,不会把它设成当前输入法;用户在"设置 > 时间和语言 > 语言和区域 > 中文 > 键盘"里加上它,
# 或者像 desktop-test.ps1 那样只对一个进程激活。
param(
    [Parameter(Mandatory = $true)][string]$Dir,
    [switch]$Unregister
)
$ErrorActionPreference = 'Stop'
$principal = [Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { throw "run as Administrator" }
$dll = Join-Path (Resolve-Path $Dir) "pinshuo-tsf.dll"
if (-not (Test-Path $dll)) { throw "$dll not found" }
if ($Unregister) {
    & regsvr32.exe /s /u $dll
    if ($LASTEXITCODE -ne 0) { throw "regsvr32 /u failed ($LASTEXITCODE)" }
    Get-Process pinshuo-proxy -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$(Split-Path $dll)*" } | Stop-Process
    Write-Host "unregistered $dll"
} else {
    & regsvr32.exe /s $dll
    if ($LASTEXITCODE -ne 0) { throw "regsvr32 failed ($LASTEXITCODE)" }
    Write-Host "registered $dll"
}
