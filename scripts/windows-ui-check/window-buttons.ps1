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
[DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr a, int x, int y, int w, int t, uint f);
'@
[U.W]::SetProcessDPIAware() | Out-Null
$out = 'C:\t\out'; mkdir -Force $out | Out-Null
$exe = Resolve-Path target\debug\eco-gui.exe
$title = "Eco $([char]0x2014) Dictado"
$script:bad = 0
function Shot($n) {
  $b = [Windows.Forms.Screen]::PrimaryScreen.Bounds
  $i = [Drawing.Bitmap]::new($b.Width, $b.Height); $g = [Drawing.Graphics]::FromImage($i)
  $g.CopyFromScreen(0, 0, 0, 0, $i.Size); $c = [Windows.Forms.Cursor]::Position; $g.DrawEllipse([Drawing.Pens]::Red, $c.X - 6, $c.Y - 6, 12, 12); $i.Save("$out\$n.png"); $g.Dispose(); $i.Dispose()
}
function Check($n, $ok) { $l = "$(if ($ok) {'ok  '} else {'FAIL'}) $n"; $l; $l >> "$out\result.txt"; if (!$ok) { $script:bad++ } }
function Rect { $r = [U.W+R]::new(); [U.W]::GetWindowRect($script:h, [ref]$r) | Out-Null; $r }
# Point of Eco's top bar: x from the left edge, or from the right one when negative.
function Bar([int]$x, [int]$y = 26) {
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
  Shot 'no-window'; Get-Content "$env:LOCALAPPDATA\eco\data\serve.log" -ErrorAction Ignore; throw 'no window'
}
$p = Start-Process $exe -PassThru; Start-Sleep 5
if ($p.HasExited) { Get-Content "$env:LOCALAPPDATA\eco\data\serve.log","$env:TEMP\eco-gui-error.log" -ErrorAction Ignore; throw "exited $($p.ExitCode)" }
Start-Process $exe | Out-Null
Find-It
[U.W]::SetWindowPos($h, 0, 20, 10, 700, 640, 0x40) | Out-Null; Start-Sleep 1
Shot '1-start'
$a = Rect; $q = Bar 160; To $q; Down
foreach ($i in 1..8) { [U.W]::SetCursorPos($q[0] + 10*$i, $q[1] + 5*$i) | Out-Null; Start-Sleep -m 40 }
Up; Start-Sleep -m 800; $b = Rect
Check "drag moves the window ($($b.L - $a.L),$($b.T - $a.T))" ($b.L - $a.L -gt 40 -and $b.T - $a.T -gt 20)
Shot '2-dragged'
To (Bar -57); Shot '3-hover-maximize'
Click (Bar -57); Check 'maximize' ([U.W]::IsZoomed($h)); Shot '4-maximized'
Click (Bar -57); Check 'restore' (![U.W]::IsZoomed($h)); Shot '5-restored'
"foreground: $([U.W]::GetForegroundWindow() -eq $h)" >> "$out\result.txt"
Double (Bar 160); Check 'double click maximizes' ([U.W]::IsZoomed($h))
Double (Bar 160); Check 'double click restores' (![U.W]::IsZoomed($h))
$r = [U.W+R]::new(); [U.W]::GetClientRect($h, [ref]$r) | Out-Null
$a = Rect; Click (Bar ([int]($r.Ri / 2))); Shot '6-history-tab'; $b = Rect
Check 'a tab click does not move the window' ($a.L -eq $b.L -and $a.T -eq $b.T)
To (Bar 160); [U.W]::mouse_event(8,0,0,0,0); Start-Sleep -m 60; [U.W]::mouse_event(16,0,0,0,0); Start-Sleep 1
Shot '7-window-menu'; [Windows.Forms.SendKeys]::SendWait('{ESC}'); Start-Sleep 1
Click (Bar -89); Check 'minimize' ([U.W]::IsIconic($h))
[U.W]::ShowWindow($h, 9) | Out-Null; Start-Sleep 2; Shot '8-back'
Click (Bar -25)
Check 'close hides the window' ([U.W]::FindWindowW([NullString]::Value, $title) -eq 0)
Check 'Eco keeps running' (!$p.HasExited)
Shot '9-closed'
Start-Process $exe | Out-Null; Find-It; Check 'opens again' $true; Shot '10-reopened'
Stop-Process $p
if ($bad) { throw "$bad checks failed" }
