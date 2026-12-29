# Helpers for the scripts of this folder: open Eco, move the mouse, press keys, take
# screenshots and read what Eco logged. Points are pixels of Eco's window without
# its border, taken from the screenshots of an earlier run.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing, System.Windows.Forms
Add-Type -Namespace U -Name W -MemberDefinition @'
public struct R { public int L, T, Ri, B; }
public struct P { public int X, Y; }
[DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
[DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
[DllImport("user32.dll")] public static extern void mouse_event(uint f, int x, int y, uint d, IntPtr e);
[DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
[DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
[DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int c);
[DllImport("user32.dll")] public static extern bool IsZoomed(IntPtr h);
[DllImport("user32.dll")] public static extern bool IsIconic(IntPtr h);
[DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
[DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out R r);
[DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out R r);
[DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref P p);
[DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowW(string c, string t);
[DllImport("user32.dll")] public static extern void keybd_event(byte k, byte s, uint f, IntPtr e);
[DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr a, int x, int y, int w, int t, uint f);
'@
[U.W]::SetProcessDPIAware() | Out-Null
$out = 'C:\t\out'; mkdir -Force $out | Out-Null
$exe = Resolve-Path target\release\eco-gui.exe
$data = "$env:LOCALAPPDATA\eco\data"; $log = "$data\serve.log"
$settings = "$env:APPDATA\eco\config\settings.json"
$title = "Eco $([char]0x2014) Dictado"
$script:bad = 0
# The whole screen, or only Eco's window with -Window. A red circle marks the pointer.
function Shot($n, [switch]$Window) {
  $b = [Windows.Forms.Screen]::PrimaryScreen.Bounds
  if ($Window) { $r = Rect; $b = [Drawing.Rectangle]::new($r.L, $r.T, $r.Ri - $r.L, $r.B - $r.T) }
  $i = [Drawing.Bitmap]::new($b.Width, $b.Height); $g = [Drawing.Graphics]::FromImage($i)
  $g.CopyFromScreen($b.X, $b.Y, 0, 0, $i.Size)
  if (!$Window) { $c = [Windows.Forms.Cursor]::Position; $g.DrawEllipse([Drawing.Pens]::Red, $c.X - 6, $c.Y - 6, 12, 12) }
  $i.Save("$out\$n.png"); $g.Dispose(); $i.Dispose()
}
# Frames of an animation in Eco's window, to look at them one after another.
function Frames($n, [int]$count, [int]$ms) { foreach ($i in 1..$count) { Shot ('{0}-{1:d2}' -f $n, $i) -Window; Start-Sleep -m $ms } }
function Check($n, $ok) { $l = "$(if ($ok) {'ok  '} else {'FAIL'}) $n"; $l; $l >> "$out\result.txt"; if (!$ok) { $script:bad++ } }
function Rect { $r = [U.W+R]::new(); [U.W]::GetWindowRect($script:h, [ref]$r) | Out-Null; $r }
# Point of Eco's window: x from the left edge, or from the right one when negative.
function At([int]$x, [int]$y = 26) {
  $r = [U.W+R]::new(); [U.W]::GetClientRect($script:h, [ref]$r) | Out-Null
  $p = [U.W+P]::new(); [U.W]::ClientToScreen($script:h, [ref]$p) | Out-Null
  if ($x -lt 0) { $x += $r.Ri }
  @(($p.X + $x), ($p.Y + $y))
}
function To($q) { [U.W]::SetCursorPos($q[0], $q[1]) | Out-Null; [U.W]::mouse_event(1, 1, 0, 0, 0); Start-Sleep -m 300 }
function Down { [U.W]::mouse_event(2,0,0,0,0); Start-Sleep -m 60 }
function Up { [U.W]::mouse_event(4,0,0,0,0) }
function Click($q) { To $q; Down; Up; Start-Sleep -m 1200 }
function Double($q) { To $q; Down; Up; Start-Sleep -m 60; Down; Up; Start-Sleep -m 1200 }
function Find-It {
  $end = (Get-Date).AddSeconds(30)
  while ((Get-Date) -lt $end) {
    $script:h = [U.W]::FindWindowW([NullString]::Value, $title)
    if ($script:h -ne 0 -and [U.W]::IsWindowVisible($script:h)) { [U.W]::SetForegroundWindow($script:h) | Out-Null; Start-Sleep 2; return }
    Start-Sleep -m 300
  }
  Shot 'no-window'; Get-Content $log -ErrorAction Ignore; throw 'no window'
}
# Presses a combination of virtual key codes, like a person would.
function Press([byte[]]$keys) {
  foreach ($k in $keys) { [U.W]::keybd_event($k, 0, 0, 0); Start-Sleep -m 40 }
  [Array]::Reverse($keys)
  foreach ($k in $keys) { [U.W]::keybd_event($k, 0, 2, 0); Start-Sleep -m 40 }
}
$CTRL = 0x11; $ALT = 0x12; $SHIFT = 0x10; $SPACE = 0x20
# What Eco logs after Mark-Log is new; Wait-Log waits for a line of it.
$script:mark = 0
function New-Log { @(Get-Content $log -ErrorAction Ignore | Select-Object -Skip $script:mark) }
function Mark-Log { $script:mark = @(Get-Content $log -ErrorAction Ignore).Count }
function Wait-Log($pattern, [int]$seconds = 10) {
  $end = (Get-Date).AddSeconds($seconds)
  do { if (New-Log | Select-String $pattern) { return $true }; Start-Sleep -m 200 } while ((Get-Date) -lt $end)
  $false
}
# Starts Eco (with a tray icon it opens no window), then asks for its window like a
# second launch does, always at the same place and size.
function Start-Eco {
  # One left by a script that failed would take the launch.
  Get-Process eco-gui -ErrorAction Ignore | Stop-Process -Force -PassThru | Wait-Process
  $script:p = Start-Process $exe -PassThru; Start-Sleep 5
  if ($script:p.HasExited) { Get-Content $log, "$env:TEMP\eco-gui-error.log" -ErrorAction Ignore; throw "Eco exited: $($script:p.ExitCode)" }
  Start-Process $exe | Out-Null; Find-It
  [U.W]::SetWindowPos($script:h, 0, 20, 10, 700, $winHeight, 0x40) | Out-Null; Start-Sleep 1
}
$winHeight = 640
function Save-Log { Copy-Item $log, $settings $out -ErrorAction Continue }
# Ends the script: fails when a check failed.
function Finish { if (!$script:p.HasExited) { Stop-Process $script:p; $script:p.WaitForExit() }; if ($script:bad) { throw "$script:bad checks failed" } }
