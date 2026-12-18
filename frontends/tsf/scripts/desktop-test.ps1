# Desktop test: fake Gateway + real proxy + real DLL + real TSF. Must run in an interactive desktop session (session 0 over SSH cannot see the desktop):
#   on a remote machine, put it into the console session with a scheduled task, e.g. my_ansible's playbooks/win_interactive.yml.
# Register the DLL first with register.ps1. The window appears on the desktop for a few seconds and types keys; do not touch the keyboard meanwhile.
#   .\desktop-test.ps1 -Dir .\dist\x86_64 -Out C:\temp\pinshuo-desktop
# With -Ui (the output directory of frontends/ui/scripts/package-windows.ps1, containing pinshuo-ui.exe and its Qt libraries) the candidate card and floating toolbar are tested:
# the proxy launches that helper process itself, and the test checks that the card is drawn next to the caret, the system candidate window yields, and the toolbar appears. Without it only the system's own candidate window is tested (helper process turned off).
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
    # Proxy launched by the test (the DLL starts it from its own directory)
    Get-Process pinshuo-proxy -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$Dir*" } | Stop-Process
    if ($Ui) { Get-Process pinshuo-ui -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$Ui*" } | Stop-Process }
}
