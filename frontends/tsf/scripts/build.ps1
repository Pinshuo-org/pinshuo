# 在 Windows 上构建 Windows 前端。
#   .\build.ps1 -DllOnly                       只构建 pinshuo-tsf.dll(不需要 vcpkg)
#   .\build.ps1 -Vcpkg C:\path\to\vcpkg        全部:DLL、pinshuo-proxy.exe、pipe-harness.exe
# vcpkg 需要先装好 gRPC:vcpkg install grpc:x64-windows-static-md-rel --overlay-triplets=<triplets 目录>
# (triplet 只构建 Release,见 README;用标准的 x64-windows-static-md 也行,只是装得久一倍)。
param(
    [switch]$DllOnly,
    [string]$Vcpkg = "",
    [string]$Triplet = "x64-windows-static-md-rel",
    [string]$OverlayTriplets = "",
    [string]$BuildDir = "",
    [string]$Config = "Release"
)
$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$src = Split-Path -Parent $here
if (-not $BuildDir) { $BuildDir = Join-Path $src "build" }

$cmake = (Get-Command cmake -ErrorAction SilentlyContinue).Source
if (-not $cmake) {
    $vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
    $vs = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    $cmake = Join-Path $vs "Common7\IDE\CommonExtensions\Microsoft\CMake\CMake\bin\cmake.exe"
}
if (-not (Test-Path $cmake)) { throw "cmake not found (install Visual Studio with the C++ CMake tools)" }

$args = @('-S', $src, '-B', $BuildDir, '-A', 'x64')
if ($DllOnly) {
    $args += '-DPINSHUO_TSF_DLL_ONLY=ON'
} else {
    if (-not $Vcpkg) { throw "-Vcpkg <vcpkg root> is required unless -DllOnly" }
    $args += "-DCMAKE_TOOLCHAIN_FILE=$Vcpkg\scripts\buildsystems\vcpkg.cmake"
    $args += "-DVCPKG_TARGET_TRIPLET=$Triplet"
    $args += "-DVCPKG_HOST_TRIPLET=$Triplet"
    $args += "-DVCPKG_MANIFEST_MODE=OFF"
    if ($OverlayTriplets) { $args += "-DVCPKG_OVERLAY_TRIPLETS=$OverlayTriplets" }
}
& $cmake @args
if ($LASTEXITCODE -ne 0) { throw "cmake configure failed ($LASTEXITCODE)" }
& $cmake --build $BuildDir --config $Config --parallel
if ($LASTEXITCODE -ne 0) { throw "build failed ($LASTEXITCODE)" }
Write-Host "built: $BuildDir\$Config"
