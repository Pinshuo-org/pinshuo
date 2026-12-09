# 构建 Windows 版界面辅助进程(pinshuo-ui.exe),并用 windeployqt 把它要的 Qt 库收进一个目录,供 TSF 发行包放在代理旁边。
# 要在 Windows 上跑:需要 MSVC(vcvars64 已加载的 PowerShell)、Rust(MSVC 目标)和 Qt 6.10 的 msvc2022_64 套件(QMAKE 或 -Qt 指向它)。
#   .\scripts\package-windows.ps1 -Qt C:\Qt\6.10.3\msvc2022_64 -Out .\dist\ui
# 目录里是 pinshuo-ui.exe 加 Qt 的 DLL、platforms\qwindows.dll、QML 模块等;整个目录复制到 pinshuo-proxy.exe 所在目录即可
# (代理找辅助进程时先找自己所在的目录)。体积和许可证见 docs/compliance/。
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
# 界面是 Qt Quick 加 Qt.labs.platform(托盘);--qmldir 让它按 QML 文件里的 import 收模块。不要翻译、软件 OpenGL、D3D 编译器(体积大,用不到)。
& (Join-Path $Qt "bin\windeployqt.exe") --release --qmldir (Join-Path $ui "qml") --no-translations --no-opengl-sw --no-system-d3d-compiler (Join-Path $Out "pinshuo-ui.exe")
if ($LASTEXITCODE -ne 0) { throw "windeployqt failed ($LASTEXITCODE)" }
$size = (Get-ChildItem -Recurse $Out | Measure-Object Length -Sum).Sum / 1MB
Write-Host ("packaged {0} ({1:N1} MB)" -f $Out, $size)
