#!/bin/sh
# Compile the actual Qt adapter against the provided production Rust core.
# Use a private session bus, disposable shells and the software offscreen
# platform. Neither the desktop compositor nor any live terminal is touched.
set -eu
lib=$(realpath "${1:?provide production libmyterm_core.a}")
cd "$(dirname "$0")/.."
mkdir -p .tmp
tmp=$(mktemp -d "$PWD/.tmp/pane-lifetime.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
moc=$(pkg-config --variable=libexecdir Qt6Core)/moc
"$moc" ui/notification_router.hpp -o "$tmp/moc-notification.cpp"
${CXX:-c++} -std=c++17 -O0 -fPIC -no-pie -Iinclude tests/pane_lifetime.cpp "$tmp/moc-notification.cpp" "$lib" \
 $(pkg-config --cflags --libs Qt6Widgets Qt6DBus) -ldl -lpthread -lm -lzstd -o "$tmp/pane-lifetime"
mkdir -m700 "$tmp/runtime"
mkdir -p "$tmp/home" "$tmp/config" "$tmp/cache" "$tmp/data"
unset DISPLAY WAYLAND_DISPLAY
timeout 20 env TMPDIR="$tmp/runtime" HOME="$tmp/home" \
 DBUS_SYSTEM_BUS_ADDRESS="unix:path=$tmp/runtime/no-system-bus" \
 QT_QPA_PLATFORM=offscreen MYTERM_PRIVATE_TEST_BUS=1 XDG_RUNTIME_DIR="$tmp/runtime" \
 XDG_CONFIG_HOME="$tmp/config" XDG_CACHE_HOME="$tmp/cache" XDG_DATA_HOME="$tmp/data" \
 dbus-run-session -- "$tmp/pane-lifetime"
