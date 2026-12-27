#!/bin/sh
# Compile the frozen Qt v18 reference and compare against the actual Rust ABI.
# No compositor, active terminal session, or input injection is involved.
set -eu
lib=$(realpath "${1:?provide production libmyterm_core.a}")
cd "$(dirname "$0")/.."
shared_ui=${2:-$(python3 -I -B scripts/stage_ui.py --cache "${SMALLTHINGZ_UI_CACHE:-$PWD/.tmp/ui-cache}")}
frontend="$shared_ui/native/applications/myterm"
mkdir -p .tmp
tmp=$(mktemp -d "$PWD/.tmp/native-key.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
${CXX:-c++} -std=c++17 -O2 -fPIC -no-pie -Iinclude -I"$frontend" tests/native_key.cpp "$lib" \
 $(pkg-config --cflags --libs Qt6Gui) -ldl -lpthread -lm -lzstd -o "$tmp/native-key"
mkdir -m700 "$tmp/runtime"
unset DISPLAY WAYLAND_DISPLAY
env QT_QPA_PLATFORM=offscreen HOME="$tmp" XDG_RUNTIME_DIR="$tmp/runtime" \
 XDG_CONFIG_HOME="$tmp/config" XDG_CACHE_HOME="$tmp/cache" XDG_DATA_HOME="$tmp/data" \
 DBUS_SESSION_BUS_ADDRESS="unix:path=$tmp/no-bus" DBUS_SYSTEM_BUS_ADDRESS="unix:path=$tmp/no-system" \
 "$tmp/native-key"
