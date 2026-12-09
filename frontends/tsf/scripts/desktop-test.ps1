# 桌面测试:假 Gateway + 真代理 + 真 DLL + 真 TSF。必须在交互式桌面会话里运行(SSH 的会话 0 看不到桌面):
#   在远程机器上用计划任务放进控制台会话,例如 my_ansible 的 playbooks/win_interactive.yml。
# 先 register.ps1 注册 DLL。窗口会在桌面上出现几秒钟并敲键,期间不要碰键盘。
#   .\desktop-test.ps1 -Dir .\dist\x86_64 -Out C:\temp\pinshuo-desktop
# 给了 -Ui(frontends/ui/scripts/package-windows.ps1 的产物目录,里面是 pinshuo-ui.exe 和它的 Qt 库)就测候选卡片和悬浮工具栏:
# 代理自己拉起那个辅助进程,测试检查卡片画在光标旁边、系统候选窗让位、工具栏出现。不给就只测系统自带的候选窗(辅助进程关掉)。
param(
    [Parameter(Mandatory = $true)][string]$Dir,
    [Parameter(Mandatory = $true)][string]$Out,
    [string]$Ui = ""
)
$ErrorActionPreference = 'Stop'
$Dir = (Resolve-Path $Dir).Path
New-Item -ItemType Directory -Force $Out | Out-Null
$gwFile = Join-Path $Out "gateway.txt"
Remove-Item -ErrorAction SilentlyContinue $gwFile, (Join-Path $Out "result.txt"), (Join-Path $Out "shot.bmp")
if ($Ui) {
    $Ui = (Resolve-Path $Ui).Path
    $env:PINSHUO_DESKTOP_CARD = "1"
    $env:PINSHUO_UI_BIN = Join-Path $Ui "pinshuo-ui.exe"
    $env:PINSHUO_VOICE_SOUND = "off"
    $env:PATH = "$Ui;$env:PATH"
}
$gw = Start-Process -FilePath (Join-Path $Dir "fake-gateway.exe") -ArgumentList $gwFile -PassThru -WindowStyle Hidden
try {
    for ($i = 0; $i -lt 50 -and -not (Test-Path $gwFile); $i++) { Start-Sleep -Milliseconds 100 }
    $addr = (Get-Content $gwFile -Raw).Trim()
    "gateway $addr" | Tee-Object (Join-Path $Out "result.txt")
    & (Join-Path $Dir "desktop-test.exe") $addr (Join-Path $Out "shot.bmp") 2>&1 | Tee-Object -Append (Join-Path $Out "result.txt")
    "exit $LASTEXITCODE" | Tee-Object -Append (Join-Path $Out "result.txt")
} finally {
    Stop-Process -Id $gw.Id -ErrorAction SilentlyContinue
    # 测试拉起的代理(DLL 从自己所在目录启动它)
    Get-Process pinshuo-proxy -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$Dir*" } | Stop-Process
    if ($Ui) { Get-Process pinshuo-ui -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$Ui*" } | Stop-Process }
}
