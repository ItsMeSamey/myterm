#!/bin/sh
# The synthetic child never opens an interactive shell or a real clipboard.
set -eu
build=$(realpath "${1:?provide production qmake directory}")
src=$(realpath "$(dirname "$0")/focus_damage.cpp")
test -s "$build/main.o"
tmp=$(realpath "$(mktemp -d)")
trap 'rm -rf "$tmp"' EXIT
make -s -C "$build" -f Makefile -f - PROBE="$src" OUT="$tmp" focus_probe <<'MAKE'
.PHONY: focus_probe
focus_probe:
	$(CXX) $(CXXFLAGS) $(INCPATH) -c "$(PROBE)" -o "$(OUT)/probe.o"
	$(LINK) $(LFLAGS) -o "$(OUT)/probe" "$(OUT)/probe.o" $(OBJECTS) $(OBJCOMP) $(LIBS)
MAKE
cd "$tmp"
mkdir -m700 home runtime
cat >producer <<'EOF'
#!/usr/bin/python3 -I
import os, tty, time
tty.setraw(0)
os.write(1,b'\x1b[2J\x1b[HFocus test\x1b[H\x1b[5n')
reply=b''
while b'\x1b[0n' not in reply:
    reply+=os.read(0,64)
open('ready','x').close()
time.sleep(10)
EOF
chmod 700 producer
timeout 8 env -i PATH=/usr/bin LC_ALL=C.UTF-8 HOME="$PWD/home" XDG_RUNTIME_DIR="$PWD/runtime" \
 DBUS_SESSION_BUS_ADDRESS="unix:path=$tmp/no-bus" QT_QPA_PLATFORM=offscreen QT_SCALE_FACTOR="${QT_SCALE_FACTOR:-1}" \
 SHELL="$tmp/producer" "$tmp/probe" --shell "$tmp/producer" --cwd "$PWD"
