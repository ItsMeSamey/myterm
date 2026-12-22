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
printf '%s\n' "Built $out/myterm"
