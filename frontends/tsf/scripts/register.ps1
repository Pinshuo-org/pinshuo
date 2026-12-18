# Registers or unregisters the TSF text service (requires administrator). Registration is in place: the COM class points to pinshuo_tsf.dll in -Dir, so the output directory must not be moved or deleted afterwards.
#   .\register.ps1 -Dir .\dist\x86_64              register
#   .\register.ps1 -Dir .\dist\x86_64 -Unregister  unregister (and stop the proxy process)
# Registration only lets the system recognize the "Pinshuo" IME; it does not make it the current IME. The user adds it in Settings > Time & language > Language & region > Chinese > Keyboard,
# or activates it for a single process only, as desktop-test.ps1 does.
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
    # regsvr32 is a GUI program: when called directly, PowerShell does not wait for it and $LASTEXITCODE is empty, so Start-Process -Wait is used to get the exit code.
    $p = Start-Process regsvr32.exe -ArgumentList '/s', '/u', "`"$dll`"" -Wait -PassThru
    if ($p.ExitCode -ne 0) { throw "regsvr32 /u failed ($($p.ExitCode))" }
    Get-Process pinshuo-proxy -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$(Split-Path $dll)*" } | Stop-Process
    # Unregistering only clears HKLM; the per-user "enabled" record (left by desktop-test, or by the user adding it in Settings) would remain as an IME entry pointing to a deleted DLL.
    # The CLSID is the same as CLSID_PINSHUO in dll/src/com.rs.
    Remove-Item -Recurse -ErrorAction SilentlyContinue "HKCU:\Software\Microsoft\CTF\TIP\{6142A2BE-64F5-45BE-A3CD-5FECF13B9457}"
    Write-Host "unregistered $dll"
} else {
    $p = Start-Process regsvr32.exe -ArgumentList '/s', "`"$dll`"" -Wait -PassThru
    if ($p.ExitCode -ne 0) { throw "regsvr32 failed ($($p.ExitCode))" }
    Write-Host "registered $dll"
}
