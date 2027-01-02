<#
.SYNOPSIS
  Pinshuo one-step setup for Windows: Gateway and the Wanxiang pinyin backend in two containers (Docker Desktop or Podman).

.DESCRIPTION
  The Windows counterpart of deploy/pinshuo-install.sh (decision 0055). The installer for the input method frontend (pinshuo-<version>-windows-x86_64-setup.exe)
  only registers the text service; this script starts the two background services it talks to. Run it as yourself, not as administrator.

  Usage:  powershell -ExecutionPolicy Bypass -File pinshuo-install.ps1 <command> [options]

  Commands:
    install    check the runtime -> download Wanxiang data -> pull images -> start both containers -> write the Gateway address for the frontend
    data       download only the Wanxiang data (does nothing if it is already there; -RefreshData downloads again)
    up         start the two containers (does nothing if they are already running)
    down       stop and remove the two containers; keeps the Wanxiang data and the user lexicon
    restart    down, then up
    status     state of the containers and Gateway; exit code 0 when both are healthy
    logs [gateway|wanxiang] [runtime logs options, e.g. -f]
    doctor     check runtime, images, containers, data and the Gateway port item by item, and suggest fixes
    update     pull new images (re-download the data if its pinned version changed) and recreate the containers
    uninstall  stop containers, remove the socket volume and the Gateway address; -Purge also deletes the data this script downloaded, the user lexicon and the images
    version    versions of the script and images

  Options:
    -Runtime docker|podman   container runtime. Default: docker if present, otherwise podman (or $env:PINSHUO_RUNTIME)
    -Version X.Y.Z|latest    image tag (default DEFAULT_VERSION below; a release stamps its own version in)
    -DataDir DIR             Wanxiang data directory (default %LOCALAPPDATA%\pinshuo\wanxiang). If it has wanxiang.schema.yaml it is used as is
    -Local                   use locally built images (pinshuo-gateway:local, pinshuo-backend-wanxiang:local); no pull
    -NoData                  do not download Wanxiang data (the data directory must be prepared)
    -RefreshData             download the Wanxiang data again even if it is there
    -NoWait                  do not wait for readiness after up
    -Purge                   with uninstall, also delete downloaded data, the user lexicon and the images
    -Voice                   with install, data and update: also download the SenseVoice speech model (about 160 MB); install also pulls the speech
                             image (x86_64, published with each release). From then on up starts the speech container whenever the model and the image are there.
    -DryRun                  print the commands that would change something; do not run them

  Environment variables (all have defaults):
    PINSHUO_RUNTIME  PINSHUO_VERSION  PINSHUO_REGISTRY (ghcr.io/pinshuo-org)  PINSHUO_GATEWAY_IMAGE  PINSHUO_WANXIANG_IMAGE
    PINSHUO_SENSEVOICE_MODEL_DIR  PINSHUO_ASR_SENSEVOICE_IMAGE  PINSHUO_MEM_SENSEVOICE (1g)  PINSHUO_SENSEVOICE_URL / _SHA256
    PINSHUO_MEM_GATEWAY (256m)  PINSHUO_MEM_WANXIANG (1536m)  PINSHUO_WAIT_SECONDS (240)  PINSHUO_WANXIANG_AUTO_PHRASE (false)
    PINSHUO_WANXIANG_ZIP_URL / _GRAM_URL / _ZIP_SHA256 / _GRAM_SHA256  (override the pinned data; for tests and mirrors)
    PINSHUO_LOCALAPPDATA / PINSHUO_APPDATA  (override %LOCALAPPDATA% / %APPDATA%; for tests)
    PINSHUO_RUN_VOLUME  (name of the socket volume, default pinshuo-run; use another name to test next to an existing deployment)

  What it does not do:
    - It does not install a container runtime, and it cannot make Docker Desktop start at sign-in: turn that on in Docker Desktop's settings,
      otherwise the containers are gone after a restart until you start Docker Desktop.
    - It does not touch the input method itself (registering and enabling are the installer's job).
    - Speech is optional and local (SenseVoice only; see -Voice). The proxy records the microphone and sends the audio to the Gateway (decision 0094), so the
      containers need no audio device. The Gateway must have the upload call (release 0.20.0 or later). The commercial input method backends are not here.
    - The containers run as root inside the Linux VM (--user 0:0) so that the shared socket volume needs no permission setup; see docs/plans/0055-windows-one-click-install.md.
    - Written for Windows PowerShell 5.1 and later. It has been run on Linux with PowerShell 7 and a fake runtime only (deploy/tests/install-ps1-dry-run.sh),
      not on Windows and not against a real runtime.
#>

$ErrorActionPreference = 'Stop'

$DefaultVersion = 'latest' # release-stamp: release.yml rewrites this to the release version when publishing

# Names, labels and the data directory layout match deploy/pinshuo-install.sh.
$GatewayContainer = 'pinshuo-gateway'
$BackendContainer = 'pinshuo-wanxiang'
$GatewayImageName = 'pinshuo-gateway'
$BackendImageName = 'pinshuo-backend-wanxiang'
$RunVolume = if ($env:PINSHUO_RUN_VOLUME) { $env:PINSHUO_RUN_VOLUME } else { 'pinshuo-run' }
$LabelKey = 'io.pinshuo.installer'
$HealthBin = '/usr/local/bin/pinshuo-healthcheck'
$BackendSocketInContainer = '/run/pinshuo/wanxiang.sock'
$HostPort = 50151          # on the host's 127.0.0.1; the frontend reads it from gateway-addr. The Gateway listens on the same port inside its container.
$DataMarker = '.pinshuo-install-data'

# Speech (optional). The same model and digest as deploy/macos/pinshuo-install.sh (deploy/tests/install-ps1-dry-run.sh checks it).
$VoiceContainer = 'pinshuo-asr-sensevoice'
$VoiceImageName = 'pinshuo-backend-asr-sensevoice'
$VoiceSocketInContainer = '/run/pinshuo/sensevoice.sock'
$SenseVoiceName = 'sherpa-onnx-sense-voice-zh-en-ja-ko-yue-int8-2024-07-17'
$SenseVoiceUrl = if ($env:PINSHUO_SENSEVOICE_URL) { $env:PINSHUO_SENSEVOICE_URL } else { "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/$SenseVoiceName.tar.bz2" }
$SenseVoiceSha256 = if ($env:PINSHUO_SENSEVOICE_SHA256) { $env:PINSHUO_SENSEVOICE_SHA256 } else { '7d1efa2138a65b0b488df37f8b89e3d91a60676e416f515b952358d83dfd347e' }

# Wanxiang data: keep these three lines equal to the ones in deploy/pinshuo-install.sh (deploy/tests/install-ps1-dry-run.sh checks it).
$WanxiangVersion = 'v18.3.0'
$WanxiangZipSha256 = if ($env:PINSHUO_WANXIANG_ZIP_SHA256) { $env:PINSHUO_WANXIANG_ZIP_SHA256 } else { 'b27218b5f5a417c5f18324d0a02f94e9b51aa9069564c400f435e07077febf9a' }
$WanxiangGramSha256 = if ($env:PINSHUO_WANXIANG_GRAM_SHA256) { $env:PINSHUO_WANXIANG_GRAM_SHA256 } else { 'f524299e34277883f36068ec2cd036bac91d16656c39f66279c91408aa0a742b' }
$WanxiangZipUrl = if ($env:PINSHUO_WANXIANG_ZIP_URL) { $env:PINSHUO_WANXIANG_ZIP_URL } else { "https://github.com/amzxyz/rime_wanxiang/releases/download/$WanxiangVersion/rime-wanxiang-base.zip" }
$WanxiangGramUrl = if ($env:PINSHUO_WANXIANG_GRAM_URL) { $env:PINSHUO_WANXIANG_GRAM_URL } else { 'https://github.com/amzxyz/rime-wanxiang-data/releases/download/LTS/wanxiang-lts-zh-hans.gram' }

# ---------- arguments ----------
# Parsed by hand: `logs wanxiang -f` passes -f on to the runtime, which a param() block would reject.
$Command = 'help'
$OptRuntime = ''; $OptVersion = ''; $OptDataDir = ''
$OptLocal = $false; $OptNoData = $false; $OptRefreshData = $false; $OptNoWait = $false; $OptPurge = $false; $OptVoice = $false; $DryRun = $false
$Extra = @()
$argList = @($args)
if ($argList.Count -gt 0 -and -not $argList[0].StartsWith('-')) { $Command = $argList[0]; $argList = @($argList | Select-Object -Skip 1) }
for ($i = 0; $i -lt $argList.Count; $i++) {
  $a = $argList[$i]
  switch -Regex ($a) {
    '^-Runtime$' { $i++; $OptRuntime = $argList[$i]; continue }
    '^-Version$' { $i++; $OptVersion = $argList[$i]; continue }
    '^-DataDir$' { $i++; $OptDataDir = $argList[$i]; continue }
    '^-Local$' { $OptLocal = $true; continue }
    '^-NoData$' { $OptNoData = $true; continue }
    '^-RefreshData$' { $OptRefreshData = $true; continue }
    '^-NoWait$' { $OptNoWait = $true; continue }
    '^-Purge$' { $OptPurge = $true; continue }
    '^-Voice$' { $OptVoice = $true; continue }
    '^-DryRun$' { $DryRun = $true; continue }
    '^-(h|help|\?)$' { $Command = 'help'; continue }
    default { $Extra += $a }
  }
}

# ---------- output ----------
function Say($m) { Write-Host $m }
function Step($m) { Write-Host ''; Write-Host "== $m" }
function Warn($m) { [Console]::Error.WriteLine("Warning: $m") }
function Die($m) { [Console]::Error.WriteLine("Error: $m"); exit 1 }

# ---------- settings ----------
function Resolve-Settings {
  $script:LocalApp = if ($env:PINSHUO_LOCALAPPDATA) { $env:PINSHUO_LOCALAPPDATA } elseif ($env:LOCALAPPDATA) { $env:LOCALAPPDATA } else { Join-Path $HOME '.local/share' }
  $script:AppData = if ($env:PINSHUO_APPDATA) { $env:PINSHUO_APPDATA } elseif ($env:APPDATA) { $env:APPDATA } else { Join-Path $HOME '.config' }
  $script:Base = Join-Path $script:LocalApp 'pinshuo'
  $script:ConfigDir = Join-Path $script:Base 'install'
  $script:GatewayConfig = Join-Path $script:ConfigDir 'gateway.toml'
  $script:AddrFile = Join-Path (Join-Path $script:AppData 'pinshuo') 'gateway-addr'
  $script:DataDir = if ($OptDataDir) { $OptDataDir } elseif ($env:PINSHUO_WANXIANG_DIR) { $env:PINSHUO_WANXIANG_DIR } else { Join-Path $script:Base 'wanxiang' }
  $script:Version = if ($OptVersion) { $OptVersion } elseif ($env:PINSHUO_VERSION) { $env:PINSHUO_VERSION } else { $DefaultVersion }
  $registry = if ($env:PINSHUO_REGISTRY) { $env:PINSHUO_REGISTRY } else { 'ghcr.io/pinshuo-org' }
  $script:VoiceDir = if ($env:PINSHUO_SENSEVOICE_MODEL_DIR) { $env:PINSHUO_SENSEVOICE_MODEL_DIR } else { Join-Path $script:Base 'sense-voice' }
  $script:VoiceImage = if ($env:PINSHUO_ASR_SENSEVOICE_IMAGE) { $env:PINSHUO_ASR_SENSEVOICE_IMAGE } elseif ($OptLocal) { "${VoiceImageName}:local" } else { "$registry/${VoiceImageName}:$($script:Version)" }
  $script:VoiceMemory = if ($env:PINSHUO_MEM_SENSEVOICE) { $env:PINSHUO_MEM_SENSEVOICE } else { '1g' }
  $script:HistoryDir = Join-Path $script:Base 'history'
  if ($OptLocal) {
    $script:GatewayImage = if ($env:PINSHUO_GATEWAY_IMAGE) { $env:PINSHUO_GATEWAY_IMAGE } else { "${GatewayImageName}:local" }
    $script:BackendImage = if ($env:PINSHUO_WANXIANG_IMAGE) { $env:PINSHUO_WANXIANG_IMAGE } else { "${BackendImageName}:local" }
  } else {
    $script:GatewayImage = if ($env:PINSHUO_GATEWAY_IMAGE) { $env:PINSHUO_GATEWAY_IMAGE } else { "$registry/${GatewayImageName}:$($script:Version)" }
    $script:BackendImage = if ($env:PINSHUO_WANXIANG_IMAGE) { $env:PINSHUO_WANXIANG_IMAGE } else { "$registry/${BackendImageName}:$($script:Version)" }
  }
  $script:WaitSeconds = if ($env:PINSHUO_WAIT_SECONDS) { [int]$env:PINSHUO_WAIT_SECONDS } else { 240 }
  $script:GatewayMemory = if ($env:PINSHUO_MEM_GATEWAY) { $env:PINSHUO_MEM_GATEWAY } else { '256m' }
  $script:BackendMemory = if ($env:PINSHUO_MEM_WANXIANG) { $env:PINSHUO_MEM_WANXIANG } else { '1536m' }
  foreach ($m in @($script:GatewayMemory, $script:BackendMemory, $script:VoiceMemory)) {
    if ($m -notmatch '^[0-9]+[kKmMgG]?$') { Die "invalid memory limit format (use values like 512m or 1g): $m" }
  }
  if ($OptRuntime -and $OptRuntime -notin @('docker', 'podman')) { Die "the container runtime must be docker or podman, got: $OptRuntime" }
}

# ---------- runtime ----------
function Find-Runtime {
  $want = if ($OptRuntime) { $OptRuntime } else { $env:PINSHUO_RUNTIME }
  $cands = if ($want) { @($want) } else { @('docker', 'podman') }
  foreach ($c in $cands) { if (Get-Command $c -ErrorAction SilentlyContinue) { return $c } }
  return $null
}

# Runs the runtime and returns its output lines; the exit code is left in $script:RtExit. Native stderr is not turned into an error.
function Rt {
  $ErrorActionPreference = 'Continue'
  $out = & $script:RT @args 2>&1 | ForEach-Object { "$_" }
  $script:RtExit = $LASTEXITCODE
  return $out
}

# A command that changes something: printed only in -DryRun, otherwise run and checked.
function Act {
  if ($DryRun) { Say ("[dry-run] $($script:RT) " + ($args -join ' ')); return }
  $out = Rt @args
  if ($script:RtExit -ne 0) { Die ("command failed ($($script:RtExit)): $($script:RT) " + ($args -join ' ') + "`n" + (($out | Select-Object -First 15) -join "`n")) }
}
function Act-Quiet { if ($DryRun) { Say ("[dry-run] $($script:RT) " + ($args -join ' ')); return }; $null = Rt @args }

function Need-Runtime {
  $script:RT = Find-Runtime
  if (-not $script:RT) {
    Die ("no container runtime found (looked for docker and podman). Install Docker Desktop from https://www.docker.com/products/docker-desktop/ " +
      "(or Podman Desktop from https://podman-desktop.io/), start it, then run this script again. Nothing was changed.")
  }
  if ($DryRun) { return }
  $null = Rt info
  if ($script:RtExit -ne 0) {
    Die "$($script:RT) is installed but not answering. Start Docker Desktop (or run 'podman machine start') and wait until it says it is running, then run this script again."
  }
}

function Container-Exists($n) { $null = Rt container inspect $n; return ($script:RtExit -eq 0) }
function Container-Restarting($n) { return ((Rt inspect -f '{{.State.Restarting}}' $n) -join '').Trim() -eq 'true' }
function Container-Running($n) { return ((Rt inspect -f '{{.State.Running}}' $n) -join '').Trim() -eq 'true' }
# Not `{{index .Config.Labels "key"}}`: Windows PowerShell 5.1 drops the double quotes inside an argument it hands to a native program.
function Container-Ours($n) { return ((Rt inspect -f '{{json .Config.Labels}}' $n) -join '') -match ('"' + [regex]::Escape($LabelKey) + '":"1"') }
function Image-Exists($i) { $null = Rt image inspect $i; return ($script:RtExit -eq 0) }
function Have-Images { return (Image-Exists $script:BackendImage) -and (Image-Exists $script:GatewayImage) }

# ---------- data ----------
function Data-Ready { return Test-Path (Join-Path $script:DataDir 'wanxiang.schema.yaml') }
function Data-Ours { return Test-Path (Join-Path $script:DataDir $DataMarker) }
function Data-MarkerVersion {
  $f = Join-Path $script:DataDir $DataMarker
  if (-not (Test-Path $f)) { return '' }
  foreach ($l in Get-Content $f) { if ($l -like 'version=*') { return $l.Substring(8) } }
  return ''
}

function Get-File($url, $dest) {
  if ($url -like 'file://*') { Copy-Item -LiteralPath ([Uri]$url).LocalPath -Destination $dest -Force; return }
  $ProgressPreference = 'SilentlyContinue' # Windows PowerShell 5.1 is very slow with the progress bar on
  for ($try = 1; $try -le 5; $try++) {
    try { Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $dest; return }
    catch { if ($try -eq 5) { throw }; Start-Sleep -Seconds 3 }
  }
}
function Sha256($f) { return (Get-FileHash -Algorithm SHA256 -LiteralPath $f).Hash.ToLowerInvariant() }

function Cmd-Data($refresh) {
  if ((Data-Ready) -and -not $refresh) { Say "Wanxiang data is already in $($script:DataDir) (wanxiang.schema.yaml), not downloading."; return }
  if ($OptNoData) { Say '-NoData given, not downloading Wanxiang data.'; return }
  if ((Data-Ready) -and -not (Data-Ours)) {
    Die "the Wanxiang data in $($script:DataDir) was not downloaded by this script (no $DataMarker), so it is not overwritten. To use it, drop -RefreshData; to switch to the script's version, delete it first or choose another -DataDir."
  }
  if (-not (Data-Ready) -and (Test-Path $script:DataDir) -and (Get-ChildItem -Force $script:DataDir | Select-Object -First 1) -and -not (Data-Ours)) {
    Die "$($script:DataDir) is not empty and has no wanxiang.schema.yaml, so the script will not put data in it. Empty it, or choose another -DataDir."
  }
  Step "Downloading Wanxiang data (rime_wanxiang $WanxiangVersion, about 400 MB)"
  if ($DryRun) {
    Say "[dry-run] download $WanxiangZipUrl"
    Say "[dry-run] download $WanxiangGramUrl"
    Say "[dry-run] check SHA-256 of both files; extract to $($script:DataDir), write $DataMarker and the notice file"
    return
  }
  $tmp = Join-Path ([IO.Path]::GetTempPath()) ('pinshuo-data-' + [Guid]::NewGuid().ToString('N'))
  New-Item -ItemType Directory -Path $tmp | Out-Null
  try {
    $zip = Join-Path $tmp 'wanxiang.zip'
    $gram = Join-Path $tmp 'wanxiang.gram'
    try { Get-File $WanxiangZipUrl $zip } catch { Die "download failed: $WanxiangZipUrl ($($_.Exception.Message)). No network, or the upstream release moved. You can also prepare the data yourself and use -DataDir." }
    if ((Sha256 $zip) -ne $WanxiangZipSha256) {
      Die "SHA-256 mismatch for the schema package (expected $WanxiangZipSha256), not using it. Upstream may have re-uploaded the release: use a newer script, or prepare the data yourself with -DataDir."
    }
    try { Get-File $WanxiangGramUrl $gram } catch { Die "download failed: $WanxiangGramUrl ($($_.Exception.Message))" }
    if ((Sha256 $gram) -ne $WanxiangGramSha256) {
      Die "SHA-256 mismatch for the grammar model (expected $WanxiangGramSha256), not using it. The upstream LTS release is a rolling release and may have been re-uploaded: use a newer script, or set PINSHUO_WANXIANG_GRAM_SHA256 after checking the digest on the release page."
    }
    $data = Join-Path $tmp 'data'
    Expand-Archive -LiteralPath $zip -DestinationPath $data -Force
    if (-not (Test-Path (Join-Path $data 'wanxiang.schema.yaml'))) { Die 'the schema package has no wanxiang.schema.yaml; did the upstream directory layout change?' }
    Get-ChildItem -Path (Join-Path $data 'custom') -Filter *.jpg -ErrorAction SilentlyContinue | Remove-Item -Force
    Move-Item -LiteralPath $gram -Destination (Join-Path $data 'wanxiang-lts-zh-hans.gram') -Force
    New-Item -ItemType Directory -Force -Path $script:DataDir | Out-Null
    # A new version replaces the build output (librime redeploys); the user lexicon (*.userdb) is kept.
    Remove-Item -Recurse -Force -ErrorAction SilentlyContinue (Join-Path $script:DataDir 'build')
    Copy-Item -Path (Join-Path $data '*') -Destination $script:DataDir -Recurse -Force
    Write-Utf8 (Join-Path $script:DataDir $DataMarker) ("version=$WanxiangVersion`ngram_sha256=$WanxiangGramSha256`n")
    Write-Utf8 (Join-Path $script:DataDir 'PINSHUO-DATA-NOTICE.txt') (@"
Wanxiang Pinyin (rime_wanxiang) schema data and grammar model, downloaded from upstream by pinshuo-install; not distributed with Pinshuo.

Authors: amzxyz and others, https://github.com/amzxyz/rime_wanxiang
Schema package: rime-wanxiang-base.zip, $WanxiangVersion
Grammar model: https://github.com/amzxyz/rime-wanxiang-data (wanxiang-lts-zh-hans.gram from the LTS release)
License: CC BY 4.0, https://creativecommons.org/licenses/by/4.0/legalcode
Changes: none to the content. To reduce the size, the images (*.jpg) in the custom/ directory of the schema package were deleted.

This directory is writable by the Wanxiang backend: the deployment output build/ and the user lexicon (*.userdb) are also written here.
"@)
  } finally {
    Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $tmp
  }
  Say "Wanxiang data ready: $($script:DataDir)"
}

# ---------- speech model ----------
function Voice-ModelReady { return (Test-Path (Join-Path $script:VoiceDir 'model.int8.onnx')) -and (Test-Path (Join-Path $script:VoiceDir 'tokens.txt')) }
# The speech container runs when both its model and its image are there.
function Voice-Wanted { return (Voice-ModelReady) -and (Image-Exists $script:VoiceImage) }

function Cmd-VoiceData {
  if (Voice-ModelReady) { Say "SenseVoice model is already in $($script:VoiceDir), not downloading."; return }
  if ($OptNoData) { Say '-NoData given, not downloading the SenseVoice model.'; return }
  Step 'Downloading the SenseVoice model (about 160 MB)'
  if ($DryRun) { Say "[dry-run] download $SenseVoiceUrl"; Say "[dry-run] check the SHA-256; extract model.int8.onnx and tokens.txt to $($script:VoiceDir)"; return }
  $tmp = Join-Path ([IO.Path]::GetTempPath()) ('pinshuo-voice-' + [Guid]::NewGuid().ToString('N'))
  New-Item -ItemType Directory -Path $tmp | Out-Null
  try {
    $package = Join-Path $tmp 'model.tar.bz2'
    try { Get-File $SenseVoiceUrl $package } catch { Die "download failed: $SenseVoiceUrl ($($_.Exception.Message))" }
    if ((Sha256 $package) -ne $SenseVoiceSha256) { Die "SHA-256 mismatch for the SenseVoice model (expected $SenseVoiceSha256), not using it." }
    # tar.exe ships with Windows 10 and later and reads bzip2.
    & tar -xjf $package -C $tmp
    if ($LASTEXITCODE -ne 0) { Die 'failed to extract the SenseVoice model' }
    New-Item -ItemType Directory -Force -Path $script:VoiceDir | Out-Null
    foreach ($f in @('model.int8.onnx', 'tokens.txt', 'LICENSE', 'README.md')) {
      $from = Join-Path (Join-Path $tmp $SenseVoiceName) $f
      if (Test-Path $from) { Copy-Item -LiteralPath $from -Destination (Join-Path $script:VoiceDir $f) -Force }
    }
    if (-not (Voice-ModelReady)) { Die 'the package has no model.int8.onnx and tokens.txt; did the upstream layout change?' }
    Write-Utf8 (Join-Path $script:VoiceDir $DataMarker) "name=$SenseVoiceName`n"
  } finally {
    Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $tmp
  }
  Say "SenseVoice model ready: $($script:VoiceDir)"
}

# UTF-8 without a BOM and with LF line ends: the Gateway reads the config, and the frontend reads the first line of gateway-addr.
function Write-Utf8($path, $text) {
  $dir = Split-Path -Parent $path
  if ($dir) { New-Item -ItemType Directory -Force -Path $dir | Out-Null }
  [IO.File]::WriteAllText($path, ($text -replace "`r`n", "`n"), (New-Object Text.UTF8Encoding($false)))
}

# ---------- containers ----------
function Cmd-Pull {
  if ($OptLocal) { Say 'using locally built images, not pulling.'; return }
  Step "Pulling images (version $($script:Version))"
  foreach ($img in @($script:BackendImage, $script:GatewayImage)) { Act pull $img }
  if ($OptVoice -or (Voice-ModelReady)) { Act pull $script:VoiceImage }
}

function Stop-And-Remove {
  foreach ($c in @($GatewayContainer, $BackendContainer, $VoiceContainer)) {
    if (-not $DryRun -and (Container-Exists $c)) {
      if (-not (Container-Ours $c)) { Die "container $c was not started by this script (no label $LabelKey). Remove or rename it yourself first; this script leaves it alone." }
    }
    if ($DryRun -or (Container-Exists $c)) {
      Act-Quiet stop -t 10 $c
      Act-Quiet rm -f $c
    }
  }
}

function Refuse-Foreign {
  if ($DryRun) { return }
  foreach ($c in @($GatewayContainer, $BackendContainer, $VoiceContainer)) {
    if ((Container-Exists $c) -and -not (Container-Ours $c)) {
      Die "container $c already exists but was not started by this script (no label $LabelKey). Remove or rename it yourself first; this script leaves it alone."
    }
  }
}

# The Gateway listens on all interfaces of its own container (listen_any_interface, decision 0055) because Docker Desktop cannot publish a port bound to the container's
# loopback; the port is published on the host's 127.0.0.1 only (-p below). Backends are found in the shared volume.
function Write-GatewayConfig($voice) {
  # With speech, the Gateway also reads the user's settings (engine choice, translation and so on) and keeps the engine selection counts.
  $extra = if ($voice) { "settings_dir = `"/settings`"`nspeech_history = `"/var/lib/pinshuo/history/speech-history.jsonl`"`n" } else { '' }
  if ($DryRun) { Say "[dry-run] write $($script:GatewayConfig)"; return }
  $config = @'
# Generated by pinshuo-install.ps1; overwritten on every up.
[gateway]
listen = "tcp:0.0.0.0:50151"
listen_any_interface = true
# Auto-register: scans /run/pinshuo for <backend id>.sock every 5 seconds, so a backend that starts late is fine.
discover = "/run/pinshuo"
discover_hosting = "container"
discover_interval_ms = 5000
speech_final_timeout_ms = 10000

# Wanxiang candidates update quickly; the 1000 ms timeout leaves room for the first session setup and occasional redeployments.
[[backend]]
id = "wanxiang"
address = "unix:/run/pinshuo/wanxiang.sock"
hosting = "container"
request_timeout_ms = 1000
connect_timeout_ms = 1000
health_interval_ms = 1000
retry_initial_ms = 200
retry_max_ms = 5000
'@
  Write-Utf8 $script:GatewayConfig (($config -replace "`r`n", "`n") -replace "speech_final_timeout_ms = 10000`n", "speech_final_timeout_ms = 10000`n$extra")
}

function Backend-Ok { $null = Rt exec $BackendContainer $HealthBin $BackendSocketInContainer; return ($script:RtExit -eq 0) }

# The Gateway port is published by a forwarder that accepts the connection even when the Gateway is not up yet and then closes it:
# connected and still open after a moment means the Gateway is really there.
function Gateway-Ok {
  $c = New-Object Net.Sockets.TcpClient
  try {
    $iar = $c.BeginConnect('127.0.0.1', $HostPort, $null, $null)
    if (-not ($iar.AsyncWaitHandle.WaitOne(1000, $false) -and $c.Connected)) { return $false }
    if ($c.Client.Poll(500000, [Net.Sockets.SelectMode]::SelectRead) -and $c.Client.Available -eq 0) { return $false }
    return $true
  } catch { return $false } finally { $c.Close() }
}

function Wait-Ready {
  if ($DryRun -or $OptNoWait) { return $true }
  Say "Waiting for Gateway and the Wanxiang backend to be ready (the first run deploys the Wanxiang scheme, which can take a minute or two; waiting up to $($script:WaitSeconds) seconds)..."
  $waited = 0
  while ($waited -lt $script:WaitSeconds) {
    foreach ($c in @($BackendContainer, $GatewayContainer)) {
      if (-not (Container-Running $c) -or (Container-Restarting $c)) {
        Warn "container $c is not running (or keeps restarting). Recent logs:"
        Rt logs --tail 20 $c | ForEach-Object { [Console]::Error.WriteLine($_) }
        return $false
      }
    }
    if ((Backend-Ok) -and (Gateway-Ok)) { Say "Ready (took $waited seconds)."; return $true }
    Start-Sleep -Seconds 2
    $waited += 2
  }
  Warn "waited $($script:WaitSeconds) seconds, still not ready. See the logs: pinshuo-install.ps1 logs wanxiang"
  Rt logs --tail 40 $BackendContainer | ForEach-Object { [Console]::Error.WriteLine($_) }
  return $false
}

function Write-AddrFile {
  if ($DryRun) { Say "[dry-run] write $($script:AddrFile): 127.0.0.1:$HostPort"; return }
  Write-Utf8 $script:AddrFile "127.0.0.1:$HostPort`n"
}

function Cmd-Up {
  Need-Runtime
  Step 'Starting Gateway and the Wanxiang backend'
  Refuse-Foreign
  $voice = (Voice-ModelReady) -and ($DryRun -or (Image-Exists $script:VoiceImage))
  if (-not $DryRun -and (Container-Running $GatewayContainer) -and (Container-Running $BackendContainer) -and (-not $voice -or (Container-Running $VoiceContainer))) { Say 'Both containers are already running.'; Write-AddrFile; return }
  if (-not $DryRun -and -not (Have-Images)) {
    if ($OptLocal) { Die "$($script:GatewayImage) and $($script:BackendImage) are not on this machine. Build them first (see docs/plans/0055-windows-one-click-install.md)." }
    Cmd-Pull
  }
  if (-not (Data-Ready) -and -not $OptNoData -and -not $DryRun) {
    Die "$($script:DataDir) has no wanxiang.schema.yaml; the backend cannot start. First run: pinshuo-install.ps1 data (downloads the Wanxiang data), or use -DataDir to point at prepared data."
  }
  Stop-And-Remove
  # Sockets left by a killed container would make the next start fail: the volume is recreated on every start.
  Act-Quiet volume rm -f $RunVolume
  Act volume create $RunVolume
  if (-not $DryRun) { New-Item -ItemType Directory -Force -Path $script:DataDir | Out-Null }
  Write-GatewayConfig $voice

  $common = @('--detach', '--restart', 'unless-stopped', '--stop-signal', 'SIGINT', '--user', '0:0', '--label', "$LabelKey=1", '-v', "${RunVolume}:/run/pinshuo")
  if ($script:RT -eq 'podman') { $common += @('--security-opt', 'label=disable', '--log-driver', 'k8s-file', '--log-opt', 'max-size=10mb') }
  else { $common += @('--log-opt', 'max-size=10m', '--log-opt', 'max-file=2') } # max-file=1 is refused by Docker Desktop 29 ("compression cannot be enabled when max file count is 1")
  $autoPhrase = if ($env:PINSHUO_WANXIANG_AUTO_PHRASE) { $env:PINSHUO_WANXIANG_AUTO_PHRASE } else { 'false' }

  $backend = $common + @('--name', $BackendContainer, '--init', '--memory', $script:BackendMemory, '--memory-swap', $script:BackendMemory,
    '-e', "PINSHUO_WANXIANG_AUTO_PHRASE=$autoPhrase", '-v', "$($script:DataDir):/var/lib/pinshuo/wanxiang",
    $script:BackendImage, '--listen', "unix:$BackendSocketInContainer", '--engine-id', 'wanxiang', '--schema', 'wanxiang', '--user-data-dir', '/var/lib/pinshuo/wanxiang')
  $gateway = $common + @('--name', $GatewayContainer, '--memory', $script:GatewayMemory, '--memory-swap', $script:GatewayMemory,
    '-p', "127.0.0.1:${HostPort}:$HostPort", '-v', "$($script:GatewayConfig):/etc/pinshuo/gateway.toml:ro",
    $script:GatewayImage, '--config', '/etc/pinshuo/gateway.toml')
  if ($voice) {
    $settings = Split-Path -Parent $script:AddrFile
    if (-not $DryRun) { New-Item -ItemType Directory -Force -Path $settings, $script:HistoryDir | Out-Null }
    # Mounts go before the image name.
    $at = [Array]::IndexOf($gateway, $script:GatewayImage)
    $gateway = $gateway[0..($at - 1)] + @('-v', "${settings}:/settings:ro", '-v', "$($script:HistoryDir):/var/lib/pinshuo/history") + $gateway[$at..($gateway.Count - 1)]
  }

  Act run @backend
  if ($voice) {
    $speech = $common + @('--name', $VoiceContainer, '--memory', $script:VoiceMemory, '--memory-swap', $script:VoiceMemory, '-v', "$($script:VoiceDir):/models:ro",
      $script:VoiceImage, '--listen', "unix:$VoiceSocketInContainer", '--engine-id', 'sensevoice', '--speech-priority', '50', '--audio-input')
    Act run @speech
  }
  Act run @gateway
  if (-not $DryRun) { Say 'Containers started.' }
  Write-AddrFile
  if (-not (Wait-Ready)) { exit 1 }
}

function Cmd-Down {
  Need-Runtime
  Step 'Stopping containers'
  Stop-And-Remove
  Act-Quiet volume rm -f $RunVolume
  Say "Stopped. Wanxiang data and user lexicon are kept in $($script:DataDir)."
}

function Cmd-Status {
  Need-Runtime
  $ok = $true
  foreach ($c in @($BackendContainer, $GatewayContainer)) {
    if (Container-Running $c) { '{0,-18} running  {1}' -f $c, ((Rt inspect -f '{{.Config.Image}}' $c) -join '') }
    elseif (Container-Exists $c) { '{0,-18} stopped ({1})' -f $c, ((Rt inspect -f '{{.State.Status}}' $c) -join ''); $ok = $false }
    else { '{0,-18} missing' -f $c; $ok = $false }
  }
  if (Container-Running $VoiceContainer) { '{0,-18} running  {1}' -f $VoiceContainer, ((Rt inspect -f '{{.Config.Image}}' $VoiceContainer) -join '') }
  elseif (Voice-Wanted) { '{0,-18} not running' -f $VoiceContainer; $ok = $false }
  Say "Wanxiang data dir  $($script:DataDir)"
  if (Container-Running $BackendContainer) { if (Backend-Ok) { Say 'wanxiang: healthy' } else { Say 'wanxiang: not healthy'; $ok = $false } }
  if (Container-Running $GatewayContainer) { if (Gateway-Ok) { Say "gateway: answering on 127.0.0.1:$HostPort" } else { Say "gateway: nothing answering on 127.0.0.1:$HostPort"; $ok = $false } }
  if (-not $ok) { exit 1 }
}

function Cmd-Logs {
  Need-Runtime
  $which = if ($Extra.Count -gt 0) { $Extra[0] } else { '' }
  $rest = if ($Extra.Count -gt 1) { @($Extra | Select-Object -Skip 1) } else { @() }
  switch ($which) {
    'gateway' { & $script:RT logs @rest $GatewayContainer }
    { $_ -in @('wanxiang', 'backend') } { & $script:RT logs @rest $BackendContainer }
    'sensevoice' { & $script:RT logs @rest $VoiceContainer }
    default { & $script:RT logs @Extra $GatewayContainer; Say '---- wanxiang ----'; & $script:RT logs @Extra $BackendContainer }
  }
}

function Cmd-Doctor {
  $script:RT = Find-Runtime
  $script:DoctorBad = 0
  function Item($ok, $text, $fix) { if ($ok) { Say "  ok    $text" } else { Say "  FAIL  $text"; if ($fix) { Say "        -> $fix" }; $script:DoctorBad++ } }
  Say 'Pinshuo doctor'
  Item ([bool]$script:RT) "container runtime: $($script:RT)" 'Install Docker Desktop (https://www.docker.com/products/docker-desktop/) or Podman Desktop and start it.'
  if ($script:RT) {
    $null = Rt info
    Item ($script:RtExit -eq 0) 'runtime answers' "Start Docker Desktop (or 'podman machine start')."
    if ($script:RtExit -eq 0) {
      Item (Image-Exists $script:BackendImage) "image $($script:BackendImage)" 'Run: pinshuo-install.ps1 install'
      Item (Image-Exists $script:GatewayImage) "image $($script:GatewayImage)" 'Run: pinshuo-install.ps1 install'
      foreach ($c in @($BackendContainer, $GatewayContainer)) { Item (Container-Running $c) "container $c running" 'Run: pinshuo-install.ps1 up   (and check: pinshuo-install.ps1 logs)' }
      if (Voice-ModelReady) {
        Item (Image-Exists $script:VoiceImage) "speech image $($script:VoiceImage)" 'Run: pinshuo-install.ps1 install -Voice'
        Item (Container-Running $VoiceContainer) "container $VoiceContainer running" 'Run: pinshuo-install.ps1 up   (and check: pinshuo-install.ps1 logs sensevoice)'
      }
      Item (Gateway-Ok) "Gateway answers on 127.0.0.1:$HostPort" 'Run: pinshuo-install.ps1 logs gateway'
    }
  }
  Item (Data-Ready) "Wanxiang data in $($script:DataDir)" 'Run: pinshuo-install.ps1 data'
  $addr = if (Test-Path $script:AddrFile) { (Get-Content $script:AddrFile -TotalCount 1) } else { '' }
  Item ($addr -eq "127.0.0.1:$HostPort") "frontend address file $($script:AddrFile)" 'Run: pinshuo-install.ps1 up'
  Say '  note  Docker Desktop must start when you sign in (Settings > General), or the containers are gone after a restart.'
  if ($script:DoctorBad -gt 0) { Say "$($script:DoctorBad) problem(s) found."; exit 1 }
  Say 'All good.'
}

function Cmd-Update {
  Need-Runtime
  if ((Data-Ours) -and (Data-MarkerVersion) -ne $WanxiangVersion) { Say "Wanxiang data is $(Data-MarkerVersion), this script pins ${WanxiangVersion}: downloading again."; Cmd-Data $true } else { Cmd-Data $false }
  if ($OptVoice) { Cmd-VoiceData }
  Cmd-Pull
  Cmd-Down
  Cmd-Up
}

function Cmd-Uninstall {
  Need-Runtime
  Cmd-Down
  if ((Test-Path $script:AddrFile) -and ((Get-Content $script:AddrFile -TotalCount 1) -eq "127.0.0.1:$HostPort")) {
    if ($DryRun) { Say "[dry-run] remove $($script:AddrFile)" } else { Remove-Item -Force $script:AddrFile }
  }
  if ($DryRun) { Say "[dry-run] remove $($script:ConfigDir)" } else { Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $script:ConfigDir }
  if ($OptPurge) {
    foreach ($img in @($script:GatewayImage, $script:BackendImage, $script:VoiceImage)) { Act-Quiet rmi $img }
    if (Test-Path (Join-Path $script:VoiceDir $DataMarker)) {
      if ($DryRun) { Say "[dry-run] remove $($script:VoiceDir)" } else { Remove-Item -Recurse -Force $script:VoiceDir }
    }
    if (Data-Ours) {
      if ($DryRun) { Say "[dry-run] remove $($script:DataDir)" } else { Remove-Item -Recurse -Force $script:DataDir }
    } elseif (Test-Path $script:DataDir) { Warn "$($script:DataDir) was not downloaded by this script, so it is not deleted." }
  } else {
    Say "Kept the images and $($script:DataDir). -Purge deletes them as well."
  }
}

function Cmd-Version {
  Say "pinshuo-install.ps1  default version $DefaultVersion  wanxiang data $WanxiangVersion"
  Say "gateway image  $($script:GatewayImage)"
  Say "backend image  $($script:BackendImage)"
  Say "speech image   $($script:VoiceImage)"
}

function Show-Help { Get-Help $PSCommandPath -Full }

# ---------- main ----------
Resolve-Settings
switch ($Command) {
  'install' {
    Need-Runtime
    Cmd-Data $OptRefreshData
    if ($OptVoice) { Cmd-VoiceData }
    Cmd-Pull
    Cmd-Up
    Say ''
    Say 'Done. Add the Pinshuo keyboard in Windows settings if the installer has not done it for you, and keep Docker Desktop set to start at sign-in.'
  }
  'data' { Cmd-Data $OptRefreshData; if ($OptVoice) { Cmd-VoiceData } }
  'up' { Cmd-Up }
  'down' { Cmd-Down }
  'restart' { Need-Runtime; Cmd-Down; Cmd-Up }
  'status' { Cmd-Status }
  'logs' { Cmd-Logs }
  'doctor' { Cmd-Doctor }
  'update' { Cmd-Update }
  'uninstall' { Cmd-Uninstall }
  'version' { Cmd-Version }
  'help' { Show-Help }
  default { Die "unknown command: $Command (see: pinshuo-install.ps1 help)" }
}
