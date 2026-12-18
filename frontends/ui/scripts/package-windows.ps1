# Builds the Windows version of the UI helper (pinshuo-ui.exe), and uses windeployqt to collect the Qt libraries it needs into one directory, for the TSF package to place next to the proxy.
# Run on Windows: needs MSVC (a PowerShell with vcvars64 loaded), Rust (MSVC target), and the Qt 6.10 msvc2022_64 kit (QMAKE or -Qt points to it).
#   .\scripts\package-windows.ps1 -Qt C:\Qt\6.10.3\msvc2022_64 -Out .\dist\ui
# The directory holds pinshuo-ui.exe plus Qt's DLLs, platforms\qwindows.dll, the QML modules, etc.; copy the whole directory next to pinshuo-proxy.exe
# (the proxy looks for the helper in its own directory first). For size and licenses, see docs/compliance/.
param(
    [Parameter(Mandatory = $true)][string]$Qt,
    [Parameter(Mandatory = $true)][string]$Out,
    [switch]$SkipBuild
)
$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$ui = (Resolve-Path (Join-Path $here "..")).Path
$Qt = (Resolve-Path $Qt).Path
$env:QMAKE = Join-Path $Qt "bin\qmake.exe"
$env:PATH = (Join-Path $Qt "bin") + ";" + $env:PATH
if (-not (Test-Path $env:QMAKE)) { throw "qmake.exe not found under $Qt" }

if (-not $SkipBuild) {
    Push-Location $ui
    try {
        cargo build --release --locked
        if ($LASTEXITCODE -ne 0) { throw "cargo build failed ($LASTEXITCODE)" }
    } finally { Pop-Location }
}
$targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $ui "target" }
$exe = Join-Path $targetDir "release\pinshuo-ui.exe"
if (-not (Test-Path $exe)) { throw "$exe not found" }

Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $Out
New-Item -ItemType Directory -Force $Out | Out-Null
Copy-Item $exe $Out
# The UI is Qt Quick plus Qt.labs.platform (tray); --qmldir lets it collect modules by the imports in the QML files. No translations, software OpenGL or D3D compiler (large, not needed).
& (Join-Path $Qt "bin\windeployqt.exe") --release --qmldir (Join-Path $ui "qml") --no-translations --no-opengl-sw --no-system-d3d-compiler (Join-Path $Out "pinshuo-ui.exe")
if ($LASTEXITCODE -ne 0) { throw "windeployqt failed ($LASTEXITCODE)" }
$size = (Get-ChildItem -Recurse $Out | Measure-Object Length -Sum).Sum / 1MB
Write-Host ("packaged {0} ({1:N1} MB)" -f $Out, $size)
