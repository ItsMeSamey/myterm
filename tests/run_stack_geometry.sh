#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
shared_ui=${1:-$(python3 -I -B scripts/stage_ui.py --cache "${SMALLTHINGZ_UI_CACHE:-$PWD/.tmp/ui-cache}")}
frontend="$shared_ui/native/applications/myterm"
mkdir -p .tmp
tmp=$(mktemp -d "$PWD/.tmp/stack-geometry.XXXXXX")
trap 'rm -rf "$tmp"' EXIT HUP INT TERM
mkdir -m700 "$tmp/home" "$tmp/runtime"
cxx=${CXX:-c++}
"$cxx" -std=c++17 -O2 -fPIC -no-pie -I"$frontend" tests/stack_geometry.cpp $(pkg-config --cflags --libs Qt6Widgets) -o "$tmp/stack_geometry"
env -u DISPLAY -u WAYLAND_DISPLAY -u DBUS_SESSION_BUS_ADDRESS HOME="$tmp/home" XDG_RUNTIME_DIR="$tmp/runtime" XDG_CONFIG_HOME="$tmp/config" XDG_CACHE_HOME="$tmp/cache" XDG_DATA_HOME="$tmp/data" QT_QPA_PLATFORM=offscreen "$tmp/stack_geometry"
