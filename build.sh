#!/bin/sh
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
target=${CARGO_TARGET_DIR:-"$root/.tmp/cargo"}
out=${MYTERM_BUILD_DIR:-"$root/.tmp/build"}
case "$target" in /*) ;; *) target="$root/$target";; esac
case "$out" in /*) ;; *) out="$root/$out";; esac
mkdir -p "$target" "$out"
cd "$root"
if [ -n "${GHOSTTY_VT_PREFIX:-}" ]; then
    prefix="$GHOSTTY_VT_PREFIX"
else
    mode=
    for arg in "$@"; do case "$arg" in --offline|--frozen) mode=--offline;; esac; done
    prefix=$("$root/scripts/build-ghostty.sh" ${mode:+"$mode"})
fi
printf '%s\n' "$prefix" > "$root/.tmp/ghostty-prefix-path"
GHOSTTY_VT_PREFIX="$prefix" CARGO_TARGET_DIR="$target" cargo build --release --locked "$@"
cd "$out"
qmake6 "$root/myterm.pro" "MYTERM_RUST_LIB=$target/release/libmyterm_core.a"
make -j"${MYTERM_JOBS:-2}"
# Build the exact Qt private-ABI helper only where that version is available.
# It is optional and dynamically loaded by the main application.
if [ "$(qmake6 -query QT_VERSION)" = 6.12.1 ] &&
   [ -f "$(qmake6 -query QT_INSTALL_HEADERS)/QtWaylandClient/6.12.1/QtWaylandClient/private/qwaylandshmbackingstore_p.h" ]; then
    mkdir -p "$out/shm-trim"
    (cd "$out/shm-trim" && qmake6 "$root/ui/wayland_trim.pro" && make -j"${MYTERM_JOBS:-2}")
else
    rm -f "$out/libmyterm-wayland-trim.so"
fi
printf '%s\n' "Built $out/myterm"
