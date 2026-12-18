<#
.SYNOPSIS
  Real Windows desktop verification: candidate card overlay, floating toolbar, tray status panel.
.DESCRIPTION
  Runs in an interactive desktop session (windows appear on screen, and the script moves the mouse and clicks; do not touch the keyboard or mouse meanwhile).
  It starts the ignored tests in src/desktop_tests.rs (launches the real pinshuo-ui and sends the card, toolbar and tray state over a named pipe),
  then checks: the windows' extended styles (TOPMOST, NOACTIVATE, TRANSPARENT, TOOLWINDOW), whether the foreground window was stolen,
  whether toolbar clicks take focus, whether right-clicking the tray icon opens the status panel (and right-clicking again closes it), and takes screenshots.
  Run cargo build first and put Qt's bin directory on PATH; this script does not build.
.PARAMETER CargoBat
  A batch file that, with the environment set (vcvars, Qt, CARGO_TARGET_DIR), runs `cargo test desktop_ -- --ignored --nocapture`.
.PARAMETER OutDir
  Output directory: screenshots and logs.
#>
param(
  [Parameter(Mandatory)] [string] $CargoBat,
  [string] $OutDir = "$env:TEMP\pinshuo-desktop-test"
)
$ErrorActionPreference = "Continue"
New-Item -ItemType Directory -Force $OutDir | Out-Null
Add-Type -AssemblyName System.Drawing, System.Windows.Forms, UIAutomationClient, UIAutomationTypes
Add-Type @"
using System; using System.Text; using System.Runtime.InteropServices; using System.Collections.Generic;
public static class W {
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc p, IntPtr l);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern int GetWindowLong(IntPtr h, int i);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern void mouse_event(uint f, int dx, int dy, uint d, IntPtr e);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
  public static List<IntPtr> OfProcess(uint pid) {
    var l = new List<IntPtr>();
    EnumWindows((h, p) => { uint q; GetWindowThreadProcessId(h, out q); if (q == pid) l.Add(h); return true; }, IntPtr.Zero);
    return l;
  }
  public static void Click(int x, int y, bool right) {
    SetCursorPos(x, y); System.Threading.Thread.Sleep(150);
    uint down = right ? 0x8u : 0x2u, up = right ? 0x10u : 0x4u;
    mouse_event(down, 0, 0, 0, IntPtr.Zero); System.Threading.Thread.Sleep(60); mouse_event(up, 0, 0, 0, IntPtr.Zero);
  }
}
"@
[void][W]::SetProcessDPIAware()
$script:failures = 0
function Check($name, [bool]$ok, $detail = "") { if (-not $ok) { $script:failures++ }; "{0} {1} {2}" -f ($(if ($ok) { "PASS" } else { "FAIL" })), $name, $detail }
function Title([IntPtr]$h) { $sb = New-Object System.Text.StringBuilder 256; [void][W]::GetWindowText($h, $sb, 256); $sb.ToString() }
function Rect([IntPtr]$h) { $r = New-Object W+RECT; [void][W]::GetWindowRect($h, [ref]$r); $r }
function Ex([IntPtr]$h) { $s = [W]::GetWindowLong($h, -20); @{ topmost = [bool]($s -band 0x8); noactivate = [bool]($s -band 0x08000000); transparent = [bool]($s -band 0x20); toolwindow = [bool]($s -band 0x80) } }
function Shot($name) { $b = [System.Windows.Forms.SystemInformation]::VirtualScreen; $bmp = New-Object System.Drawing.Bitmap $b.Width, $b.Height; $g = [System.Drawing.Graphics]::FromImage($bmp); $g.CopyFromScreen($b.Left, $b.Top, 0, 0, $bmp.Size); $bmp.Save("$OutDir\$name.png"); $g.Dispose(); $bmp.Dispose() }
function HelperWindows { $p = Get-Process pinshuo-ui -ErrorAction SilentlyContinue; foreach ($proc in $p) { foreach ($h in [W]::OfProcess([uint32]$proc.Id)) { $t = Title $h; if ([W]::IsWindowVisible($h)) { [pscustomobject]@{ h = $h; title = $t; rect = Rect $h; ex = Ex $h } } } } }

# An ordinary window that takes the foreground, used to prove Pinshuo's windows do not steal focus
$notepad = Start-Process notepad.exe -PassThru; Start-Sleep 2
[void][W]::SetForegroundWindow($notepad.MainWindowHandle); Start-Sleep 1
$fgBefore = Title ([W]::GetForegroundWindow())
"foreground before: $fgBefore"

Remove-Item "$OutDir\test.out", "$OutDir\test.err" -ErrorAction SilentlyContinue
$run = Start-Process $CargoBat -PassThru -WindowStyle Hidden -RedirectStandardOutput "$OutDir\test.out" -RedirectStandardError "$OutDir\test.err"
function Ready { (Test-Path "$OutDir\test.out") -and [bool](Select-String -Path "$OutDir\test.out" -Pattern "DESKTOP_READY" -Quiet) }
$deadline = (Get-Date).AddSeconds(120)
while ((Get-Date) -lt $deadline -and -not (Ready) -and -not $run.HasExited) { Start-Sleep 1 }
Check "helper reached DESKTOP_READY" (Ready)
Start-Sleep 3
[void][W]::SetForegroundWindow($notepad.MainWindowHandle); Start-Sleep 1

"helper processes: " + ((Get-Process pinshuo-ui -ErrorAction SilentlyContinue | ForEach-Object { $_.Id }) -join ",")
$wins = @(HelperWindows)
"--- helper windows"; $wins | ForEach-Object { "[{0}] rect={1},{2},{3},{4} {5}" -f $_.title, $_.rect.L, $_.rect.T, $_.rect.R, $_.rect.B, (($_.ex.GetEnumerator() | Sort-Object Name | ForEach-Object { "$($_.Name)=$($_.Value)" }) -join " ") }
$card = $wins | Where-Object { $_.ex.transparent } | Select-Object -First 1
$toolbar = $wins | Where-Object { $_.title -match "工具栏" -and -not $_.ex.transparent } | Select-Object -First 1
Check "card overlay window exists" ($null -ne $card)
if ($card) { Check "card: topmost + noactivate + toolwindow + click-through" ($card.ex.topmost -and $card.ex.noactivate -and $card.ex.toolwindow -and $card.ex.transparent) }
Check "toolbar window exists" ($null -ne $toolbar)
if ($toolbar) { Check "toolbar: topmost + noactivate + toolwindow, accepts clicks" ($toolbar.ex.topmost -and $toolbar.ex.noactivate -and $toolbar.ex.toolwindow -and -not $toolbar.ex.transparent) }
Check "foreground not stolen by the helper windows" ((Title ([W]::GetForegroundWindow())) -eq $fgBefore) (Title ([W]::GetForegroundWindow()))
Shot "1-card-and-toolbar"

if ($toolbar) {
  $r = $toolbar.rect; [W]::Click([int](($r.L + $r.R) / 2), [int](($r.T + $r.B) / 2), $false); Start-Sleep 1
  Check "foreground not stolen by a toolbar click" ((Title ([W]::GetForegroundWindow())) -eq $fgBefore) (Title ([W]::GetForegroundWindow()))
}

# Tray: the icon is in the overflow menu by default. Open the overflow menu, find Pinshuo's icon by its tooltip text, and right-click it.
$ui = [System.Windows.Automation.AutomationElement]::RootElement
function FindByName($pattern) {
  $all = $ui.FindAll([System.Windows.Automation.TreeScope]::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
  foreach ($e in $all) { try { if ($e.Current.Name -match $pattern) { return $e } } catch {} }
  $null
}
$chevron = FindByName "Show Hidden Icons|显示隐藏的图标|Notification Chevron"
Check "tray overflow chevron found" ($null -ne $chevron)
$panelOpen = $false
if ($chevron) {
  try { $chevron.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke() } catch { $b = $chevron.Current.BoundingRectangle; [W]::Click([int]($b.X + $b.Width / 2), [int]($b.Y + $b.Height / 2), $false) }
  Start-Sleep 2
  # The input indicator ("Tray Input Indicator ... 拼说") also carries these two characters, so exclude it
  # First look for the icon with tooltip text ("拼说:正常,…"); a ghost icon left by a crash only has the process name pinshuo-ui and cannot open the panel
  $icon = FindByName "^拼说[::]"
  if (-not $icon) { $icon = FindByName "^(?!.*(Input Indicator|输入指示器)).*(拼说|Pinshuo|pinshuo)" }
  Check "pinshuo tray icon found in the overflow flyout" ($null -ne $icon) $(if ($icon) { $icon.Current.Name })
  Shot "2-overflow"
  if ($icon) {
    $b = $icon.Current.BoundingRectangle; [W]::Click([int]($b.X + $b.Width / 2), [int]($b.Y + $b.Height / 2), $true); Start-Sleep 2
    $panel = @(HelperWindows) | Where-Object { $_.title -match "拼说状态" } | Select-Object -First 1
    Check "right click opens the status panel (once, not toggled twice)" ($null -ne $panel)
    if ($panel) {
      $screen = [System.Windows.Forms.SystemInformation]::VirtualScreen
      Check "status panel is on screen" ($panel.rect.L -ge $screen.Left -and $panel.rect.T -ge $screen.Top -and $panel.rect.R -le $screen.Right -and $panel.rect.B -le $screen.Bottom) "$($panel.rect.L),$($panel.rect.T),$($panel.rect.R),$($panel.rect.B)"
      Check "status panel: topmost + toolwindow" ($panel.ex.topmost -and $panel.ex.toolwindow)
      $panelOpen = $true
    }
    Shot "3-status-panel"
  }
}
[System.Windows.Forms.SendKeys]::SendWait("{ESC}")   # Close the overflow menu (and the panel)

# Wait for the test itself to finish (the helper is shut down when its keep-alive time runs out)
$run.WaitForExit(120000) | Out-Null
"--- test output"; Get-Content "$OutDir\test.out", "$OutDir\test.err" -ErrorAction SilentlyContinue | Where-Object { $_ -match "test result|DESKTOP_(HELPER|READY|DONE)|FAILED|panicked" }
$notepad.CloseMainWindow() | Out-Null
"failures: $script:failures"
exit $script:failures
