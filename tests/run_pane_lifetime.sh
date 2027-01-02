#!/bin/sh
# Compile the actual Qt adapter against the provided production Rust core.
# Use a private session bus, disposable shells and the software offscreen
# platform. Neither the desktop compositor nor any live terminal is touched.
set -eu
lib=$(realpath "${1:?provide production libmyterm_core.a}")
cd "$(dirname "$0")/.."
shared_ui=${2:-$(python3 -I -B scripts/stage_ui.py --cache "${SMALLTHINGZ_UI_CACHE:-$PWD/.tmp/ui-cache}")}
frontend="$shared_ui/native/applications/myterm"
test_helper=${3:-${SMALLTHINGZ_UI_TEST_HELPER:-}}
mkdir -p .tmp
tmp=$(mktemp -d "$PWD/.tmp/pane-lifetime.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
sh scripts/compose-frontend.sh "$frontend/main.cpp" patches/myterm/frontend.patch "$tmp/main.cpp"
# Only main.cpp is corrected; the actual sibling frontend headers remain
# from the same authenticated shared revision.
${CXX:-c++} -std=c++17 -O0 -fPIC -no-pie -Iinclude -I"$tmp" -I"$frontend" -I"$shared_ui/qt/include" tests/pane_lifetime.cpp "$lib" \
 $(pkg-config --cflags --libs Qt6Widgets Qt6DBus libsystemd) -ldl -lpthread -lm -lzstd -o "$tmp/pane-lifetime"
SMALLTHINGZ_UI_TEST_HELPER="$test_helper" timeout 20 \
 python3 -I -B scripts/run_native_test_env.py --root "$tmp" \
 --profile term-private-bus -- "$tmp/pane-lifetime"
