#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
shared_ui=${1:-$(python3 -I -B scripts/stage_ui.py --cache "${SMALLTHINGZ_UI_CACHE:-$PWD/.tmp/ui-cache}")}
frontend="$shared_ui/native/applications/myterm"
tmp=$(mktemp -d "${TMPDIR:-/tmp}/myterm-codex-attachment.XXXXXX")
trap 'rm -rf "$tmp"' EXIT HUP INT TERM
mkdir -m700 "$tmp/home" "$tmp/temp"
"${CXX:-c++}" -std=c++17 -O2 -fPIC -I"$frontend" tests/codex_attachment_store.cpp $(pkg-config --cflags --libs Qt6Core) -o "$tmp/codex_attachment_store"
env -u DISPLAY -u WAYLAND_DISPLAY -u DBUS_SESSION_BUS_ADDRESS HOME="$tmp/home" TMPDIR="$tmp/temp" "$tmp/codex_attachment_store"
