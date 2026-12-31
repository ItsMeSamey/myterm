#!/bin/sh
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
target=${CARGO_TARGET_DIR:-"$root/.tmp/cargo"}
out=${MYTERM_BUILD_DIR:-"$root/.tmp/build"}
case "$target" in /*) ;; *) target="$root/$target";; esac
case "$out" in /*) ;; *) out="$root/$out";; esac
mkdir -p "$target" "$out" "$root/.tmp"
cd "$root"
# The bootstrap checks the pinned archive, raw helper and exact manifest.
# Direct builds must supply both public inputs (SMALLTHINGZ_UI_ARCHIVE and
# SMALLTHINGZ_UI_HELPER); makepkg supplies them after source verification.
shared_ui=$(python3 -I -B "$root/scripts/stage_ui.py" --cache "${SMALLTHINGZ_UI_CACHE:-$root/.tmp/ui-cache}")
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
qmake6 "$root/myterm.pro" "MYTERM_QA=0" "MYTERM_RUST_LIB=$target/release/libmyterm_core.a" "SMALLTHINGZ_UI=$shared_ui"
make -j"${MYTERM_JOBS:-2}"
sh "$root/tests/qt_relocations.sh" "$out/myterm"
# Build the exact Qt private-ABI helper only where that version is available.
# It is optional and dynamically loaded by the main application.
if [ "$(qmake6 -query QT_VERSION)" = 6.12.1 ] &&
   [ -f "$(qmake6 -query QT_INSTALL_HEADERS)/QtWaylandClient/6.12.1/QtWaylandClient/private/qwaylandshmbackingstore_p.h" ]; then
    mkdir -p "$out/shm-trim"
    (cd "$out/shm-trim" && qmake6 "$shared_ui/native/applications/myterm/wayland_trim.pro" && make -j"${MYTERM_JOBS:-2}")
else
    rm -f "$out/libmyterm-wayland-trim.so"
fi
printf '%s\n' "Built $out/myterm"
