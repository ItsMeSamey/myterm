#!/bin/sh
# Compile the actual Qt adapter against the provided production Rust core.
# Use a private session bus, disposable shells and the software offscreen
# platform. Neither the desktop compositor nor any live terminal is touched.
set -eu
lib=$(realpath "${1:?provide production libmyterm_core.a}")
cd "$(dirname "$0")/.."
shared_ui=${2:-$(python3 -I -B scripts/stage_ui.py --cache "${SMALLTHINGZ_UI_CACHE:-$PWD/.tmp/ui-cache}")}
frontend="$shared_ui/native/applications/myterm"
mkdir -p .tmp
tmp=$(mktemp -d "$PWD/.tmp/pane-lifetime.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
${CXX:-c++} -std=c++17 -O0 -fPIC -no-pie -Iinclude -I"$frontend" -I"$shared_ui/qt/include" tests/pane_lifetime.cpp "$lib" \
 $(pkg-config --cflags --libs Qt6Widgets Qt6DBus libsystemd) -ldl -lpthread -lm -lzstd -o "$tmp/pane-lifetime"
mkdir -m700 "$tmp/runtime"
mkdir -p "$tmp/home" "$tmp/config" "$tmp/cache" "$tmp/data"
unset DISPLAY WAYLAND_DISPLAY
timeout 20 env TMPDIR="$tmp/runtime" HOME="$tmp/home" \
 DBUS_SYSTEM_BUS_ADDRESS="unix:path=$tmp/runtime/no-system-bus" \
 QT_QPA_PLATFORM=offscreen MYTERM_PRIVATE_TEST_BUS=1 XDG_RUNTIME_DIR="$tmp/runtime" \
 XDG_CONFIG_HOME="$tmp/config" XDG_CACHE_HOME="$tmp/cache" XDG_DATA_HOME="$tmp/data" \
 dbus-run-session -- "$tmp/pane-lifetime"
