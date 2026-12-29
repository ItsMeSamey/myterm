#!/bin/sh
# Compile the explicit, uninstalled UI fixture target against the exact
# already-built production Rust core, without another dependency build.
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
[ "$#" -eq 3 ] || { echo "Usage: $0 core-staticlib verified-ui-stage private-qa-output" >&2; exit 2; }
core=$(realpath -- "$1")
ui=$(realpath -- "$2")
test -f "$core"
test -f "$ui/native/applications/myterm/main.cpp"
mkdir -p -- "$3"
out=$(realpath -- "$3")
cd "$out"
qmake6 "$root/myterm.pro" "MYTERM_QA=1" "MYTERM_RUST_LIB=$core" "SMALLTHINGZ_UI=$ui"
make -j"${MYTERM_JOBS:-2}"
test -x "$out/myterm-qa"
printf '%s\n' "Built uninstalled QA target $out/myterm-qa"
