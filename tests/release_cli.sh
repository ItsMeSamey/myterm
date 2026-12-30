#!/bin/bash
# Exercise the actual product CLI in a private environment. Former fixture
# options must not open any terminal or execute a shell.
set -euo pipefail
if (( $# != 2 )); then echo "Usage: $0 product-myterm empty-owned-directory" >&2; exit 2; fi
app=$(realpath -- "$1")
work=$(realpath -- "$2")
test -x "$app"
[[ -d "$work" && -z $(ls -A "$work") && $(stat -c %u "$work") == "$(id -u)" && $(stat -c %a "$work") == 700 ]]
mkdir -m700 "$work/home" "$work/runtime" "$work/config" "$work/cache" "$work/data"
printf '%s\n' '#!/bin/sh' ': > "$HOME/unexpected-shell"' 'exit 0' > "$work/shell"
chmod 700 "$work/shell"
private=(env -i PATH=/usr/bin LC_ALL=C HOME="$work/home" XDG_RUNTIME_DIR="$work/runtime"
    XDG_STATE_HOME="$work/state" XDG_CONFIG_HOME="$work/config" XDG_CACHE_HOME="$work/cache"
    XDG_DATA_HOME="$work/data" DBUS_SESSION_BUS_ADDRESS="unix:path=$work/no-bus"
    DBUS_SYSTEM_BUS_ADDRESS="unix:path=$work/no-system" QT_QPA_PLATFORM=offscreen
    SHELL="$work/shell")
timeout 5s "${private[@]}" "$app" --emit-test > "$work/gallery.out"
grep -aFq 'MyTerm live protocol gallery' "$work/gallery.out"
grep -aFq 'Gallery complete.' "$work/gallery.out"
grep -aFq $'\e_Ga=T,f=100,' "$work/gallery.out"
# The user-facing gallery is deliberately byte-stable, including its Kitty
# payload. This detects a size optimization that changes its visual/protocol output.
printf '%s  %s\n' 4d478e1ee572dcc006d04ff8bc50b51a8dc6960f4f23d6e8d257f2113dcd584c "$work/gallery.out" | sha256sum -c --quiet
timeout 5s "${private[@]}" "$app" --help > "$work/help.out"
grep -Fq -- '--emit-test' "$work/help.out"
for flag in --protocol-test --self-test --self-test-notifications --close-confirmation-test --damage-test --theme-test --retire-test --file-drop-test --selection-bench; do
    if grep -Fq -- "$flag" "$work/help.out"; then
        echo "Former QA flag exposed in production help: $flag" >&2; exit 1
    fi
    if timeout 5s "${private[@]}" "$app" "$flag" --shell "$work/shell" > "$work/rejected.out" 2>&1; then
        echo "Production accepted former QA option: $flag" >&2; exit 1
    else
        rc=$?
        [[ "$rc" == 1 || "$rc" == 2 ]]
    fi
    grep -qi 'unknown option' "$work/rejected.out"
done
test ! -e "$work/home/unexpected-shell"
printf 'MyTerm product gallery and former fixture CLI rejection passed\n'
