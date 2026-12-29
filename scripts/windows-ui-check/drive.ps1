# A whole session with Eco: download the models, change the settings, dictate with the
# global shortcut and with the button, and use the tray icon.
. $PSScriptRoot\lib.ps1
trap { Save-Log; break }
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
$repo = Resolve-Path $PSScriptRoot\..\..
$fixture = "$repo\crates\transcribe\tests\fixtures\es-muestra"
$sound = [Media.SoundPlayer]::new("$fixture.wav"); $sound.Load()
$words = { param($t) @([regex]::Matches($t.ToLower(), '\p{L}+') | ForEach-Object Value) }
# How many words of the sample are in a text, from 0 to 1.
function Match-Sample($t) {
  $want = & $words (Get-Content -Raw "$fixture.txt"); $got = & $words "$t"
  @($want | Where-Object { $_ -in $got }).Count / $want.Count
}
function Last-Dictation {
  $env:DB = "$data\history.sqlite3"
  python -I -X utf8 -c "import os, sqlite3; r = sqlite3.connect(os.environ['DB']).execute('select text from dictations order by id desc limit 1').fetchone(); print(r[0] if r else '')" | Out-String
}
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$winHeight = 740
Set-DisplayResolution -Width 1920 -Height 1080 -Force -ErrorAction Continue; Start-Sleep 2

# A: no models yet. The window offers them and downloads them.
Start-Eco; Shot 'a1-no-models'
Click (At 342 509); Start-Sleep 2; Frames 'a2-downloading' 3 700
Check 'the models are downloaded from the window' (Wait-Log 'modelo listo.*silero' 900)
Start-Sleep 3; Shot 'a3-models-ready'

# B: the settings. Every change must reach the settings file at once.
function Setting($n) { (Get-Content -Raw $settings -ErrorAction Ignore | ConvertFrom-Json).$n }
function Autostart { (Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run').Eco }
Click (At 431 24); Shot 'b1-settings'
Click (At 532 186); Shot 'b2-microphones'; Click (At 532 186)
Click (At 624 133); Check 'copy when done is on' (Setting auto_copy)
Click (At 498 347); Check 'the language changes to English' ((Setting language) -eq 'english')
Click (At 421 347); Check 'the language changes back to Spanish' ((Setting language) -eq 'spanish')
Click (At 624 401); Check "Eco starts with Windows ($(Autostart))" ((Autostart) -eq "`"$exe`""); Shot 'b3-changed'
Click (At 624 401); Check 'Eco no longer starts with Windows' ($null -eq (Autostart))
Mark-Log; Click (At 267 286)
Check 'the shortcut changes' ((Wait-Log 'atajo global registrado') -and (Setting hotkey) -eq 'ctrl+shift+space'); Shot 'b4-shortcut'
Mark-Log; Press $CTRL, $ALT, $SPACE
Check 'the old shortcut does nothing' (!(Wait-Log 'state="?recording' 3))

# C: dictation with the new shortcut, listening to the sample.
Click (At 254 24); Set-Clipboard 'before'
Mark-Log; Press $CTRL, $SHIFT, $SPACE
Check 'the shortcut starts recording' (Wait-Log 'state="?recording')
$sound.Play(); Start-Sleep 2; Shot 'c1-recording'; Frames 'c2-level' 8 120
Start-Sleep 16
Press $CTRL, $SHIFT, $SPACE
Check 'the shortcut stops recording' (Wait-Log 'grabaci.n guardada')
Shot 'c3-transcribing'; Frames 'c4-progress' 8 700
Check 'the dictation reaches the history' (Wait-Log 'dictado guardado en el historial' 400)
Frames 'c5-done' 8 100; Shot 'c6-done'
$text = Last-Dictation; "dictation: $text"; $text > "$out\dictation.txt"
$score = Match-Sample $text; Check ("the dictation is the sample ({0:p0} of its words)" -f $score) ($score -ge 0.8)
Check 'the dictation is copied' ((Match-Sample (Get-Clipboard -Raw)) -ge 0.8)
Set-Clipboard 'before'; Click (At 83 675); Check 'Copiar copies the dictation' ((Match-Sample (Get-Clipboard -Raw)) -ge 0.8)
Mark-Log; Click (At 342 190); Check 'the button starts recording' (Wait-Log 'Grabando')
$sound.Play(); Start-Sleep 5; Click (At 342 190); $sound.Stop()
Check 'the button stops recording' (Wait-Log 'grabaci.n guardada')
Check 'the second dictation reaches the history' (Wait-Log 'dictado guardado en el historial' 200)
Click (At 340 24); Shot 'c7-history'

# D: the tray icon. Windows hides new icons, so ask for it to be always shown.
Get-ChildItem 'HKCU:\Control Panel\NotifyIconSettings' -ErrorAction Ignore | Where-Object { $_.GetValue('ExecutablePath') -like '*eco-gui.exe' } |
  ForEach-Object { Set-ItemProperty $_.PSPath IsPromoted 1 -Type DWord }
Start-Sleep 3
$all = [Windows.Automation.TreeScope]::Descendants; $any = [Windows.Automation.Condition]::TrueCondition
function Tray-Icon {
  $bar = [Windows.Automation.AutomationElement]::FromHandle([U.W]::FindWindowW('Shell_TrayWnd', [NullString]::Value))
  $found = @($bar.FindAll($all, $any)); $found | ForEach-Object { "$($_.Current.ClassName) | $($_.Current.Name) | $($_.Current.BoundingRectangle)" } > "$out\taskbar.txt"
  $icon = $found | Where-Object { $_.Current.Name -like 'Eco*dictado local*' } | Select-Object -First 1
  if (!$icon) { return $null }
  $r = $icon.Current.BoundingRectangle; @([int]($r.X + $r.Width / 2), [int]($r.Y + $r.Height / 2))
}
$tray = Tray-Icon; Check "the tray icon is shown ($tray)" ($null -ne $tray)
if ($tray) {
  function Menu-Item([int]$n) {
    # While something records, Windows adds its own icon and moves the others.
    $tray = Tray-Icon; if (!$tray) { throw 'the tray icon is gone' }
    To $tray; [U.W]::mouse_event(8,0,0,0,0); Start-Sleep -m 60; [U.W]::mouse_event(16,0,0,0,0); Start-Sleep 1
    $script:menus++; Shot "d-menu-$script:menus"
    foreach ($i in 1..$n) { Press 0x28; Start-Sleep -m 80 }; Press 0x0D; Start-Sleep 1
  }
  Click (At -25)
  Check 'close hides the window' ([U.W]::FindWindowW([NullString]::Value, $title) -eq 0)
  Click $tray; Find-It; Check 'a click on the tray icon opens the window' $true; Shot 'd1-from-tray'
  Mark-Log; Menu-Item 5; Check 'the menu opens Ajustes' (Wait-Log 'la bandeja abri. los ajustes'); Shot 'd2-settings'
  Mark-Log; Menu-Item 1; Check 'the menu starts recording' (Wait-Log 'icono de la bandeja.*Recording'); Shot 'd3-tray-recording'
  Mark-Log; Menu-Item 1; Check 'the menu stops recording' (Wait-Log 'grabaci.n guardada')
  Check 'silence is not turned into words' ((Wait-Log 'dictado guardado en el historial' 60) -and !(Last-Dictation).Trim()); Shot 'd4-silence'
}

# Z: quit from the tray menu.
if ($tray) { Menu-Item 6; Start-Sleep 3; Check 'Salir ends Eco' $p.HasExited; Shot 'z-quit' }
Save-Log
Finish
