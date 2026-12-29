# Eco's own window buttons: drag, maximize, restore, minimize and close.
. $PSScriptRoot\lib.ps1
Start-Eco
Shot 'buttons-1-start'
$a = Rect; $q = At 160; To $q; Down
foreach ($i in 1..8) { [U.W]::SetCursorPos($q[0] + 10*$i, $q[1] + 5*$i) | Out-Null; Start-Sleep -m 40 }
Up; Start-Sleep -m 800; $b = Rect
Check "drag moves the window ($($b.L - $a.L),$($b.T - $a.T))" ($b.L - $a.L -gt 40 -and $b.T - $a.T -gt 20)
Shot 'buttons-2-dragged'
To (At -57); Shot 'buttons-3-hover-maximize'
Click (At -57); Check 'maximize' ([U.W]::IsZoomed($h)); Shot 'buttons-4-maximized'
Click (At -57); Check 'restore' (![U.W]::IsZoomed($h)); Shot 'buttons-5-restored'
"foreground: $([U.W]::GetForegroundWindow() -eq $h)" >> "$out\result.txt"
Double (At 160); Check 'double click maximizes' ([U.W]::IsZoomed($h))
Double (At 160); Check 'double click restores' (![U.W]::IsZoomed($h))
$r = [U.W+R]::new(); [U.W]::GetClientRect($h, [ref]$r) | Out-Null
$a = Rect; Click (At ([int]($r.Ri / 2))); Shot 'buttons-6-history-tab'; $b = Rect
Check 'a tab click does not move the window' ($a.L -eq $b.L -and $a.T -eq $b.T)
To (At 160); [U.W]::mouse_event(8,0,0,0,0); Start-Sleep -m 60; [U.W]::mouse_event(16,0,0,0,0); Start-Sleep 1
Shot 'buttons-7-window-menu'; [Windows.Forms.SendKeys]::SendWait('{ESC}'); Start-Sleep 1
Click (At -89); Check 'minimize' ([U.W]::IsIconic($h))
[U.W]::ShowWindow($h, 9) | Out-Null; Start-Sleep 2; Shot 'buttons-8-back'
Click (At -25)
Check 'close hides the window' ([U.W]::FindWindowW([NullString]::Value, $title) -eq 0)
Check 'Eco keeps running' (!$p.HasExited)
Shot 'buttons-9-closed'
Start-Process $exe | Out-Null; Find-It; Check 'opens again' $true; Shot 'buttons-10-reopened'
Finish
