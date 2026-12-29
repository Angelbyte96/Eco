#!/usr/bin/env bash
# A whole session with Eco on one kind of Linux desktop: drive.sh x11|wayland
# Get the models, change the settings, dictate with `eco toggle-dictado` (what the
# desktop shortcut runs) and with the button, move and close the window. The X11
# desktop has no tray, so there closing the window ends Eco; Sway has one.
# Points are pixels of Eco's window, taken from the screenshots of an earlier run.
set -uo pipefail
session=${1:-}
[[ $session == x11 || $session == wayland ]] || { echo "usage: drive.sh x11|wayland" >&2; exit 2; }
# shellcheck source=scripts/linux-ui-check/lib.sh
. "$(dirname "$0")/lib.sh"
start_desktop

# A: the window, and the models. The first session downloads them from the window.
start_eco
if [[ $session == wayland ]]; then
    check 'with a tray Eco starts without a window' no_window
    check 'a second launch ends by itself' ask_eco
    check 'and shows the window' wait_for 10 find_window
else
    check 'without a tray Eco opens its window' wait_for 10 find_window
    sleep 1
    check 'the window has one set of buttons' only_one_bar
fi
sleep 2
if in_new_log 'faltan modelos'; then
    shot a1-no-models
    click 340 510
    sleep 1
    frames a2-downloading 3 0.7
    check 'the models are downloaded from the window' wait_log 'modelo listo.*silero' 900
fi
sleep 3
shot a3-models-ready

# B: the settings. Every change must reach the settings file at once.
click 431 24
shot b1-settings
click 520 186
shot b2-microphones
click 520 186
click 620 134
check 'copy when done is on' setting auto_copy true
click 491 244
check 'the language changes to English' setting language '"english"'
shot b3-changed
click 413 244
check 'the language changes back to Spanish' setting language '"spanish"'

# C: a dictation, listening to the sample.
click 250 24
set_copied before
mark_log
ask_eco toggle-dictado
check 'toggle-dictado starts recording' wait_log 'Grabando'
play_sample
sleep 2
shot c1-recording
frames c2-level 6 0.1
wait "$player"
sleep 1
ask_eco toggle-dictado
check 'toggle-dictado stops recording' wait_log 'grabación guardada'
shot c3-transcribing
frames c4-progress 5 0.6
check 'the dictation reaches the history' wait_log 'dictado guardado en el historial' 400
frames c5-done 5 0.1
sleep 1
shot c6-done
text=$(last_dictation)
echo "dictation: $text" | tee "$out/dictation.txt"
check "the dictation is the sample ($(score "$text") % of its words)" is_sample "$text"
check 'the dictation is copied' copied_is_sample
set_copied before
click 83 690
check 'Copiar copies the dictation' wait_for 5 copied_is_sample
mark_log
click 340 190
check 'the button starts recording' wait_log 'Grabando'
play_sample
sleep 5
click 340 190
kill "$player" 2>/dev/null
check 'the button stops recording' wait_log 'grabación guardada'
check 'the second dictation reaches the history' wait_log 'dictado guardado en el historial' 200
click 340 24
shot c7-history

# D: the window. Eco draws its own bar, so moving and maximizing are its work.
find_window
from="$wx $wy"
size="$ww $wh"
moved() { find_window && [[ "$wx $wy" != "$from" ]]; }
has_size() { find_window && [[ "$ww $wh" == "$size" ]]; }
is_larger() { find_window && ((ww > ${size% *})); }
drag 160 20 120 60
check 'the bar moves the window' wait_for 5 moved
shot d1-moved
if [[ $session == x11 ]]; then
    click -57 25
    check 'maximize' wait_for 5 is_larger
    shot d2-maximized
    click -57 25
    check 'restore' wait_for 5 has_size
fi
click -25 25
if [[ $session == wayland ]]; then
    check 'close hides the window' wait_for 5 no_window
    check 'Eco keeps running' eco_runs
    click_at 1269 888
    check 'a click on the tray icon opens the window' wait_for 5 find_window
    sleep 1
    shot d3-from-tray
    # Sway shows no menu for the icon, so ask for its lines over D-Bus, like GNOME does.
    mark_log
    check 'the tray menu opens Ajustes' tray_menu Ajustes
    check 'Ajustes is shown' wait_log 'la bandeja abrió los ajustes'
    sleep 1
    shot d4-settings
    check 'the tray menu has Salir' tray_menu Salir
    check 'Salir ends Eco without errors' eco_ended_well
else
    check 'without a tray, close ends Eco without errors' eco_ended_well
fi
finish
