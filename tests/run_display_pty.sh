#!/bin/bash
# Use an isolated X server for X11 and for the nested Wayland compositor.
# Do not run any clipboard or input client until xvfb-run starts its server.
set -eu
mode=${1:-}
case "$mode" in
    xcb|wayland) ;;
    *) echo 'usage: run_display_pty.sh xcb|wayland /path/to/myterm' >&2; exit 2 ;;
esac
bin=$(realpath "${2:?provide release executable}")
test -x "$bin"
tmp=$(mktemp -d /tmp/myterm-display.XXXXXXXX)
trap 'rm -rf "$tmp"' EXIT
cd "$tmp"
timeout 25s env -i PATH="$PATH" LC_ALL=C.UTF-8 HOME="$tmp" XDG_RUNTIME_DIR="$tmp" \
    XDG_CONFIG_HOME="$tmp/config" XDG_CACHE_HOME="$tmp/cache" DBUS_SESSION_BUS_ADDRESS="unix:path=$tmp/no-bus" \
    LD_LIBRARY_PATH="${LD_LIBRARY_PATH:-}" QT_PLUGIN_PATH="${QT_PLUGIN_PATH:-}" \
    WESTON_DATA_DIR="${WESTON_DATA_DIR:-/usr/share/weston}" WESTON_MODULE_MAP="${WESTON_MODULE_MAP:-}" \
    xvfb-run -a -s "-screen 0 1280x800x24 -nolisten tcp" bash -seu -- "$mode" "$bin" <<'FIXTURE'
mode=$1
bin=$2
cat >producer <<'PY'
#!/usr/bin/python3 -I
import base64, os, tty
tty.setraw(0)

def out(data):
    while data:
        data = data[os.write(1, data):]

def expect(expected):
    data = bytearray()
    while len(data) < len(expected):
        part = os.read(0, len(expected) - len(data))
        if not part:
            raise SystemExit("PTY closed")
        data.extend(part)
    if data != expected:
        open("failed", "x").close()
        raise SystemExit("PTY byte mismatch")

out(b'\x1b[?2004h\x1b[5n')
expect(b'\x1b[0n')
open('ready', 'x').close()
# Map and focus can complete after the PTY becomes ready. Only the
# setup key is repeatable. Once acknowledged, all input is byte-exact.
expect(b's')
open('focused', 'x').close()
while True:
    key = os.read(0, 1)
    if key != b's':
        break
if key != b'a':
    open('failed', 'x').close()
    raise SystemExit(1)
initial = os.get_terminal_size()
out(b'\x1b]52;c;' + base64.b64encode('hello-λ'.encode()) + b'\x07')
open('sent', 'x').close()
frame = b'\x1b[?2026h\x1b[H' + (b'X' * 70 + b'\r\n') * 24 + b'\x1b[?2026l'
for i in range(256):
    out(frame + b'\x1b[H%04d' % i)
expect(b'\x1b[200~' + ('reply-Ω' * 4000).encode() + b'\x1b[201~')
# An OSC read must not return clipboard contents before the status reply.
out(b'\x1b]52;c;?\x07\x1b[5n')
expect(b'\x1b[0n')
open('query', 'x').close()
expect(b'b')
final = os.get_terminal_size()
with open("geometry", "w") as f:
    print(initial.columns, initial.lines, final.columns, final.lines, file=f)
open('pass', 'x').close()
os.read(0, 1)
PY
chmod 700 producer
waitfile() {
    for i in {1..400}; do
        if [ -e failed ]; then echo "PTY mismatch before $1" >&2; exit 1; fi
        if [ -e "$1" ]; then return; fi
        sleep .01
    done
    echo "Timed out waiting for $1" >&2
    exit 1
}
cleanup() {
    for pid in $(jobs -pr); do kill "$pid" 2>/dev/null || :; done
}
trap cleanup EXIT
if [ "$mode" = wayland ]; then
    export WAYLAND_DISPLAY=private-wl
    weston --no-config --backend=x11 --renderer=pixman --shell=kiosk-shell.so \
        --socket=private-wl --width=1024 --height=640 >weston.log 2>&1 &
    waitfile private-wl
fi
QT_QPA_PLATFORM="$mode" SHELL="$PWD/producer" "$bin" --shell "$PWD/producer" --cwd "$PWD" &
app=$!
waitfile ready
if [ "$mode" = wayland ]; then
    window=$(xwininfo -root -tree | awk '/Weston Compositor/{print $1; exit}')
else
    window=$(xdotool search --sync --onlyvisible --pid "$app" | head -1)
fi
test -n "$window"
# Establish keyboard focus on the private surface before starting the test.
for i in {1..16}; do
    xdotool windowfocus "$window" mousemove --window "$window" 120 120 click 1
    xdotool key s
    sleep .08
    if [ -e focused ]; then break; fi
done
waitfile focused
xdotool key a
waitfile sent
for i in {1..24}; do
    xdotool windowsize "$window" "$((760+i*17))" "$((510+i*9))"
done
printf 'hello-λ' >expected
read_selection() {
    if [ "$mode" = wayland ]; then
        timeout 1 wl-paste -n
    else
        timeout 1 xclip -o -selection clipboard
    fi
}
for i in {1..20}; do
    if read_selection >actual 2>/dev/null && cmp -s expected actual; then break; fi
    sleep .05
done
cmp expected actual
python3 -I -c 'print("reply-Ω"*4000,end="")' >reply
if [ "$mode" = wayland ]; then
    wl-copy -f <reply &
else
    xclip -quiet -selection clipboard <reply 2>clip.log &
fi
for i in {1..20}; do
    if read_selection >actual 2>/dev/null && cmp -s reply actual; then break; fi
    sleep .05
done
cmp reply actual
xdotool windowfocus "$window" key ctrl+shift+v
waitfile query
xdotool key b
waitfile pass
read -r cols rows final_cols final_rows <geometry
echo "PTY grid $cols x $rows to $final_cols x $final_rows"
if [ "$cols:$rows" = "$final_cols:$final_rows" ]; then
    echo "Missing resize" >&2
    exit 1
fi
echo "MyTerm $mode OSC 52, UTF-8 bracketed paste, status reply and keyboard PASS"
FIXTURE
