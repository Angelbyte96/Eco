# shellcheck shell=bash
# Helpers for the Linux screen check: a desktop of its own inside Xvfb, with its own
# D-Bus, sound server, settings and history, so it can also run on a PC that is in use.
# drive.sh sets `session` (x11 or wayland) before it loads this file.
repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
eco=${ECO:-$repo/target/release/eco}
base=${ECO_UI_CHECK_DIR:-/tmp/eco-ui-check}
fixture=$repo/crates/transcribe/tests/fixtures/es-muestra
out=$base/out/$session
# The models are shared: 1.6 GB is downloaded once for both sessions.
models=$base/models
home=$base/$session
bad=0
pids=()

die() { echo "error: $*" >&2; exit 1; }
check() { # check TEXT COMMAND...
    local text=$1
    shift
    if "$@"; then echo "ok    $text"; else echo "FAIL  $text"; bad=$((bad + 1)); shot "fail-$bad"; fi
}
# Waits for a command to succeed: wait_for SECONDS COMMAND...
wait_for() {
    local end=$((SECONDS + $1))
    shift
    until "$@" >/dev/null 2>&1; do
        ((SECONDS < end)) || return 1
        sleep 0.2
    done
}
background() { # background NAME COMMAND...
    local name=$1
    shift
    "$@" >"$out/$name.log" 2>&1 </dev/null &
    pids+=($!)
}
stop_all() {
    local pid
    for ((i = ${#pids[@]} - 1; i >= 0; i--)); do
        pid=${pids[i]}
        kill "$pid" 2>/dev/null && wait "$pid" 2>/dev/null
    done
    cp "$log" "$settings" "$out" 2>/dev/null
    return 0
}

# --- The desktop -----------------------------------------------------------------
start_desktop() {
    local tool
    for tool in Xvfb xdotool xwininfo xprop import dbus-daemon pipewire wireplumber pw-loopback pw-play wpctl python3; do
        command -v "$tool" >/dev/null || die "$tool not found"
    done
    [[ -x $eco ]] || die "no Eco at $eco"
    rm -rf "$home" "$out"
    mkdir -p "$out" "$models" "$home"/{config/wireplumber/wireplumber.conf.d,data/eco,state}
    mkdir -m 700 "$home/run"
    ln -s "$models" "$home/data/eco/models"
    export HOME=$home XDG_CONFIG_HOME=$home/config XDG_DATA_HOME=$home/data XDG_STATE_HOME=$home/state
    export XDG_RUNTIME_DIR=$home/run XDG_CACHE_HOME=$home/cache
    unset WAYLAND_DISPLAY XAUTHORITY PIPEWIRE_REMOTE PULSE_SERVER
    log=$home/eco.log
    settings=$XDG_CONFIG_HOME/eco/settings.json
    trap stop_all EXIT

    Xvfb -displayfd 3 -screen 0 1280x900x24 -nolisten tcp 3>"$home/display" >"$out/xvfb.log" 2>&1 </dev/null &
    pids+=($!)
    wait_for 10 grep -q . "$home/display" || die "Xvfb did not start"
    DISPLAY=:$(<"$home/display")
    export DISPLAY
    screen=$DISPLAY
    background dbus dbus-daemon --session --nofork --nopidfile --address="unix:path=$XDG_RUNTIME_DIR/bus"
    wait_for 10 test -S "$XDG_RUNTIME_DIR/bus" || die "D-Bus did not start"
    export DBUS_SESSION_BUS_ADDRESS=unix:path=$XDG_RUNTIME_DIR/bus
    start_sound
    "start_$session"
}
# XFCE's window manager lets Eco draw its own frame, like GNOME and KDE. A manager
# without _GTK_FRAME_EXTENTS (Openbox) adds its title bar on top of Eco's.
# xprop also succeeds when nobody has set the property.
wm_ready() { x xprop -root _NET_SUPPORTING_WM_CHECK | grep 'window id'; }
start_x11() {
    background xfwm4 xfwm4 --compositor=off
    wm_pid=${pids[-1]}
    wait_for 10 wm_ready || die "xfwm4 did not start"
    sleep 2
}
# Sway shows its screen in a window of Xvfb, so its mouse is a real one for Eco and the
# same clicks and screenshots work in both sessions. Without Xwayland, and without
# DISPLAY for Eco, everything Eco does goes through Wayland.
start_wayland() {
    cat >"$home/sway.conf" <<CONF
xwayland disable
output X11-1 mode 1280x900
output * bg #30343c solid_color
default_border none
for_window [app_id="^eco$"] floating enable, border none, move absolute position 20 10
bar {
    position bottom
    tray_output *
    status_command while true; do echo; sleep 60; done
}
CONF
    WLR_BACKENDS=x11 WLR_RENDERER=pixman background sway sway --unsupported-gpu -c "$home/sway.conf"
    wait_for 15 compgen -G "$XDG_RUNTIME_DIR/wayland-*.lock" || { cat "$out/sway.log"; die "sway did not start"; }
    WAYLAND_DISPLAY=$(basename "$XDG_RUNTIME_DIR"/wayland-*.lock .lock)
    export WAYLAND_DISPLAY XDG_SESSION_TYPE=wayland
    wait_for 10 compgen -G "$XDG_RUNTIME_DIR/sway-ipc.*.sock" || die "sway has no IPC socket"
    SWAYSOCK=$(compgen -G "$XDG_RUNTIME_DIR/sway-ipc.*.sock")
    export SWAYSOCK
    unset DISPLAY
    sleep 2
}

# --- The microphone ----------------------------------------------------------------
# What is played on `eco_feed` is what the microphone `eco_mic` hears. Eco only lists
# nodes of the plain class Audio/Source, so Audio/Source/Virtual would not do.
start_sound() {
    # The hardware of the PC stays with its owner (WirePlumber 0.5; a CI machine has none).
    cat >"$XDG_CONFIG_HOME/wireplumber/wireplumber.conf.d/no-hardware.conf" <<CONF
wireplumber.profiles = {
  main = {
    monitor.alsa = disabled, monitor.alsa-midi = disabled, monitor.bluez = disabled
    monitor.bluez-midi = disabled, monitor.v4l2 = disabled, monitor.libcamera = disabled
  }
}
CONF
    background pipewire pipewire
    wait_for 10 test -S "$XDG_RUNTIME_DIR/pipewire-0" || die "PipeWire did not start"
    background wireplumber wireplumber
    background loopback pw-loopback --channels 1 \
        --capture-props 'media.class=Audio/Sink node.name=eco_feed node.description=Alimentador' \
        --playback-props 'media.class=Audio/Source node.name=eco_mic node.description="Micrófono de prueba"'
    wait_for 15 node_id eco_mic || die "the virtual microphone did not start"
    sleep 1
    wpctl set-default "$(node_id eco_mic)"
}
node_id() {
    pw-dump | python3 -I -c '
import json, sys
for o in json.load(sys.stdin):
    if (o.get("info") or {}).get("props", {}).get("node.name") == sys.argv[1]:
        print(o["id"]); sys.exit()
sys.exit(1)' "$1"
}
play_sample() { timeout 40 pw-play --target eco_feed "$fixture.wav" & player=$!; }

# --- The screen ----------------------------------------------------------------------
# DISPLAY is only for the tools: under Wayland Eco must not see it.
x() { DISPLAY=$screen "$@"; }
shot() { x import -silent -window root "$out/$1.png" || true; }
frames() { # frames NAME COUNT SECONDS
    local i
    for ((i = 1; i <= $2; i++)); do shot "$(printf '%s-%02d' "$1" "$i")"; sleep "$3"; done
}
# Where the window is: sets wx, wy, ww and wh; fails without a window.
find_window() {
    if [[ $session == x11 ]]; then
        local id
        id=$(x xdotool search --onlyvisible --name '^Eco .* Dictado$' | tail -n 1)
        [[ -n $id ]] || return 1
        # Not `xdotool getwindowgeometry`: it counts the frame of the window twice.
        eval "$(x xwininfo -id "$id" | sed -n 's/.*Absolute upper-left X: */wx=/p; s/.*Absolute upper-left Y: */wy=/p; s/^ *Width: */ww=/p; s/^ *Height: */wh=/p')"
    else
        local box
        box=$(swaymsg -t get_tree | python3 -I -c '
import json, sys
def walk(n):
    if n.get("app_id") == "eco":
        r = n["rect"]; print(r["x"], r["y"], r["width"], r["height"]); sys.exit()
    for c in n["nodes"] + n["floating_nodes"]: walk(c)
walk(json.load(sys.stdin)); sys.exit(1)') || return 1
        read -r wx wy ww wh <<<"$box"
    fi
}
# X11: the window manager is there and adds no frame to the one Eco draws.
only_one_bar() {
    kill -0 "$wm_pid" 2>/dev/null &&
        x xprop -name 'Eco — Dictado' _NET_FRAME_EXTENTS | tee "$out/frame.txt" | grep -q '= 0, 0, 0, 0$'
}
no_window() { ! find_window; }
click_at() { # click_at X Y, on the screen
    x xdotool mousemove "$1" "$2"
    sleep 0.2
    x xdotool mousedown 1
    sleep 0.08
    x xdotool mouseup 1
    sleep 0.7
}
click() { # click X Y inside the window; a negative X counts from its right edge
    find_window || { echo "no window to click"; return 1; }
    click_at $((wx + ($1 < 0 ? ww : 0) + $1)) $((wy + $2))
}
drag() { # drag X Y DX DY: from a point of the window
    local i
    find_window || return 1
    x xdotool mousemove $((wx + $1)) $((wy + $2)) mousedown 1
    for ((i = 1; i <= 10; i++)); do
        sleep 0.05
        x xdotool mousemove $((wx + $1 + $3 * i / 10)) $((wy + $2 + $4 * i / 10))
    done
    sleep 0.2
    x xdotool mouseup 1
    sleep 0.5
}

# --- Eco --------------------------------------------------------------------------------
start_eco() {
    "$eco" >>"$log" 2>&1 </dev/null &
    eco_pid=$!
    pids+=("$eco_pid")
    sleep 4
    eco_runs || { cat "$log"; die "Eco ended"; }
}
eco_runs() { kill -0 "$eco_pid" 2>/dev/null; }
eco_ended() { ! eco_runs; }
# A crash also ends Eco, so its exit status counts.
eco_ended_well() { wait_for 10 eco_ended && wait "$eco_pid"; }
# A second Eco hands its request to the first one and ends; it must not stay.
ask_eco() { timeout 20 "$eco" "$@" >>"$out/second.log" 2>&1; }
# What Eco logs after mark_log is new; wait_log waits for a line of it.
mark=0
mark_log() { mark=$(wc -l <"$log"); }
new_log() { tail -n +$((mark + 1)) "$log" | sed 's/\x1b\[[0-9;]*m//g'; }
# Not `grep -q`: with pipefail, ending before the log does counts as a failure.
in_new_log() { new_log | grep -E "$1" >/dev/null; }
wait_log() { wait_for "${2:-10}" in_new_log "$1"; } # wait_log PATTERN [SECONDS]
setting() { # setting NAME VALUE
    python3 -I -c '
import json, sys
sys.exit(json.load(open(sys.argv[1])).get(sys.argv[2]) != json.loads(sys.argv[3]))' "$settings" "$1" "$2" 2>/dev/null
}
last_dictation() {
    python3 -I -c '
import sqlite3, sys
r = sqlite3.connect(sys.argv[1]).execute("select text from dictations order by id desc limit 1").fetchone()
print(r[0] if r else "")' "$XDG_DATA_HOME/eco/history.sqlite3"
}
# How much of the sample is in a text, in % of its words.
score() {
    python3 -I -c '
import re, sys
want, got = (re.findall(r"[^\W\d_]+", t.lower()) for t in (open(sys.argv[1], encoding="utf-8").read(), sys.argv[2]))
print(100 * sum(w in got for w in want) // len(want))' "$fixture.txt" "$1"
}
is_sample() { (($(score "$1") >= 80)); }
if [[ $session == x11 ]]; then
    copied() { x timeout 5 xclip -selection clipboard -o 2>/dev/null; }
    set_copied() { printf %s "$1" | x xclip -selection clipboard -i >/dev/null 2>&1; }
else
    copied() { timeout 5 wl-paste --no-newline 2>/dev/null; }
    set_copied() { printf %s "$1" | wl-copy >/dev/null 2>&1; }
fi
copied_is_sample() { is_sample "$(copied)"; }
# Presses a line of the menu of the tray icon: tray_menu LABEL
tray_menu() {
    local name id
    name=$(busctl --user --list --no-legend | grep -o 'org\.kde\.StatusNotifierItem-[0-9-]*' | head -n 1)
    [[ -n $name ]] || return 1
    id=$(busctl --user --json=short -- call "$name" /MenuBar com.canonical.dbusmenu GetLayout iias 0 -1 1 label |
        python3 -I -c '
import json, sys
for line in json.load(sys.stdin)["data"][1][2]:
    number, properties, _ = line["data"]
    if properties.get("label", {}).get("data", "").replace("_", "") == sys.argv[1]:
        print(number); sys.exit()
sys.exit(1)' "$1") || return 1
    busctl --user call "$name" /MenuBar com.canonical.dbusmenu Event isvu "$id" clicked s "" 0 >/dev/null
}
finish() { ((bad == 0)) || die "$bad checks failed"; echo "all checks passed"; }
