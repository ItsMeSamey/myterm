# Maintainer: ItsMeSamey
pkgname=itsmesamey.myterm
# The old unnamespaced package owns the same executable paths.
conflicts=('myterm')
pkgver=0.1.0
pkgrel=74
pkgdesc='Compact native terminal emulator with a Rust core and Qt frontend'
arch=('x86_64')
# Original project MIT; bundled Unicode data, Zlib and dual-licensed code.
license=('MIT AND Unicode-3.0 AND Zlib AND (Apache-2.0 OR BSD-3-Clause)')
depends=('qt6-base>=6.8.2' 'glibc>=2.39' 'libgcc' 'libstdc++' 'ncurses' 'zstd' 'wayland' 'dbus' 'systemd-libs')
makedepends=('rust' 'gcc' 'make' 'pkgconf' 'curl' 'patch' 'tar' 'xz' 'python')
options=('!debug' '!lto')
# Read exact validated data lines; never source/evaluate ui.lock.
_ui_lock="${startdir:-$PWD}/ui.lock"
[[ -f "$_ui_lock" && ! -L "$_ui_lock" && $(stat -c %s "$_ui_lock") == 128 ]] || return 1
mapfile -t _ui_lines < "$_ui_lock" || return 1
[[ ${#_ui_lines[@]} == 2 && ${_ui_lines[0]} =~ ^_ui_commit=([a-f0-9]{40})$ ]] || return 1
_ui_commit="${BASH_REMATCH[1]}"
[[ ${_ui_lines[1]} =~ ^_ui_sha256=([a-f0-9]{64})$ ]] || return 1
_ui_sha256="${BASH_REMATCH[1]}"
printf '_ui_commit=%s\n_ui_sha256=%s\n' "$_ui_commit" "$_ui_sha256" | cmp -s - "$_ui_lock" || return 1
unset _ui_lock _ui_lines
_stage_lock="${startdir:-$PWD}/ui.stage.lock"
[[ -f "$_stage_lock" && ! -L "$_stage_lock" && $(stat -c %s "$_stage_lock") == 169 ]] || return 1
mapfile -t _stage_lines < "$_stage_lock" || return 1
[[ ${#_stage_lines[@]} == 2 && ${_stage_lines[0]} =~ ^_ui_helper_sha256=([a-f0-9]{64})$ ]] || return 1
_ui_helper_sha256="${BASH_REMATCH[1]}"
[[ ${_stage_lines[1]} =~ ^_ui_selection_sha256=([a-f0-9]{64})$ ]] || return 1
_ui_selection_sha256="${BASH_REMATCH[1]}"
printf '_ui_helper_sha256=%s\n_ui_selection_sha256=%s\n' "$_ui_helper_sha256" "$_ui_selection_sha256" | cmp -s - "$_stage_lock" || return 1
unset _stage_lock _stage_lines _ui_selection_sha256
_test_lock="${startdir:-$PWD}/ui.test.lock"
[[ -f "$_test_lock" && ! -L "$_test_lock" && $(stat -c %s "$_test_lock") == 145 ]] || return 1
mapfile -t _test_lines < "$_test_lock" || return 1
[[ ${#_test_lines[@]} == 2 && ${_test_lines[0]} =~ ^_ui_test_commit=([a-f0-9]{40})$ ]] || return 1
_ui_test_commit="${BASH_REMATCH[1]}"
[[ ${_test_lines[1]} =~ ^_ui_test_helper_sha256=([a-f0-9]{64})$ ]] || return 1
_ui_test_helper_sha256="${BASH_REMATCH[1]}"
printf '_ui_test_commit=%s\n_ui_test_helper_sha256=%s\n' "$_ui_test_commit" "$_ui_test_helper_sha256" | cmp -s - "$_test_lock" || return 1
unset _test_lock _test_lines
_ui_archive="smallthingz-ui-$_ui_commit.tar.gz"
_ui_helper="smallthingz-stage-$_ui_helper_sha256.py"
_ui_test_helper="smallthingz-native-test-env-$_ui_test_helper_sha256.py"
source=("$_ui_archive::https://codeload.github.com/SmallThingz/ui/tar.gz/$_ui_commit"
        "$_ui_helper::https://raw.githubusercontent.com/SmallThingz/ui/$_ui_commit/scripts/stage_ui.py"
        "$_ui_test_helper::https://raw.githubusercontent.com/SmallThingz/ui/$_ui_test_commit/scripts/native_test_env.py")
sha256sums=("$_ui_sha256" "$_ui_helper_sha256" "$_ui_test_helper_sha256")
noextract=("$_ui_archive" "$_ui_helper" "$_ui_test_helper")

stage_shared_ui() {
    python3 -I -B scripts/stage_ui.py --archive "$srcdir/$_ui_archive" \
        --helper "$srcdir/$_ui_helper" --cache "$srcdir/ui-cache"
}

prepare() {
    cd "$startdir"
    ./scripts/build-ghostty.sh --fetch-only
    cargo fetch --locked --target x86_64-unknown-linux-gnu
}

build() {
    cd "$startdir"
    MYTERM_PACK_RELR=1 SMALLTHINGZ_UI_ARCHIVE="$srcdir/$_ui_archive" SMALLTHINGZ_UI_HELPER="$srcdir/$_ui_helper" SMALLTHINGZ_UI_CACHE="$srcdir/ui-cache" CARGO_TARGET_DIR="$srcdir/target" MYTERM_BUILD_DIR="$srcdir/build" ./build.sh --frozen
}

check() {
    cd "$startdir"
    TMPDIR="$srcdir" SMALLTHINGZ_UI_HELPER="$srcdir/$_ui_helper" python3 -I -B tests/stage_ui_selection.py
    local shared_ui frontend run qa
    shared_ui=$(stage_shared_ui) || return 1
    frontend="$shared_ui/native/applications/myterm"
    run=$(mktemp -d "$srcdir/myterm-check.XXXXXX")
    mkdir -m700 "$run/home" "$run/runtime" "$run/config" "$run/cache" "$run/data"
    env -u DISPLAY -u WAYLAND_DISPLAY -u DBUS_SESSION_BUS_ADDRESS HOME="$run/home" XDG_RUNTIME_DIR="$run/runtime" XDG_CONFIG_HOME="$run/config" XDG_CACHE_HOME="$run/cache" XDG_DATA_HOME="$run/data" SHELL=/bin/sh CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}" GHOSTTY_VT_PREFIX="$(cat .tmp/ghostty-prefix-path)" CARGO_TARGET_DIR="$srcdir/target" cargo test --frozen -- --test-threads=1
    TMPDIR="$startdir/.tmp" SMALLTHINGZ_UI_TEST_HELPER="$srcdir/$_ui_test_helper" python3 -I -B tests/native_test_env_loader.py
    tests/run_pane_lifetime.sh "$srcdir/target/release/libmyterm_core.a" "$shared_ui" "$srcdir/$_ui_test_helper"
    "${CXX:-c++}" -std=c++17 -O2 -fPIC -no-pie -I"$frontend" tests/clipboard_lease.cpp $(pkg-config --cflags --libs Qt6Core) -o "$run/clipboard-lease"
    env -u DISPLAY -u WAYLAND_DISPLAY -u DBUS_SESSION_BUS_ADDRESS HOME="$run/home" XDG_RUNTIME_DIR="$run/runtime" XDG_CONFIG_HOME="$run/config" XDG_CACHE_HOME="$run/cache" XDG_DATA_HOME="$run/data" timeout 15s "$run/clipboard-lease"
    tests/run_native_key.sh "$srcdir/target/release/libmyterm_core.a" "$shared_ui"
    tests/run_pty_pressure.sh "$srcdir/build"
    tests/run_stack_geometry.sh "$shared_ui"
    tests/run_codex_attachment_store.sh "$shared_ui"
    "${CXX:-c++}" -std=c++17 -O2 -I"$frontend" tests/frame_retirement.cpp -o "$run/frame-retirement"
    "$run/frame-retirement"
    # Private frontend fixtures use a separate executable and the same
    # already-qualified normal Rust core. The installed target has no hooks.
    sh scripts/build-qa.sh "$srcdir/target/release/libmyterm_core.a" "$shared_ui" "$srcdir/build-qa"
    qa="$srcdir/build-qa/myterm-qa"
    bash tests/release_fixture_separation.sh "$srcdir/build/myterm" "$qa"
    mkdir -m700 "$run/release-cli"
    bash tests/release_cli.sh "$srcdir/build/myterm" "$run/release-cli"
    env -u DISPLAY -u WAYLAND_DISPLAY -u DBUS_SESSION_BUS_ADDRESS HOME="$run/home" XDG_RUNTIME_DIR="$run/runtime" XDG_CONFIG_HOME="$run/config" XDG_CACHE_HOME="$run/cache" XDG_DATA_HOME="$run/data" QT_QPA_PLATFORM=offscreen SHELL=/bin/sh MYTERM_TEST_FRAME_RETIRE_ONLY=1 timeout 15s "$qa" --retire-test
    env -u DISPLAY -u WAYLAND_DISPLAY -u DBUS_SESSION_BUS_ADDRESS HOME="$run/home" XDG_RUNTIME_DIR="$run/runtime" XDG_CONFIG_HOME="$run/config" XDG_CACHE_HOME="$run/cache" XDG_DATA_HOME="$run/data" QT_QPA_PLATFORM=offscreen SHELL=/bin/sh MYTERM_PRIVATE_DROP_TEST=1 timeout 15s "$qa" --file-drop-test --size 900x400
    TMPDIR="$run" python3 -I -B tests/notification_receipt.py "$qa"
    env -u DISPLAY -u WAYLAND_DISPLAY -u DBUS_SESSION_BUS_ADDRESS HOME="$run/home" XDG_RUNTIME_DIR="$run/runtime" QT_QPA_PLATFORM=offscreen SHELL=/bin/sh MYTERM_TEST_TEXT_SCRATCH_ONLY=1 "$qa" --damage-test --panes 1
    env -u DISPLAY -u WAYLAND_DISPLAY -u DBUS_SESSION_BUS_ADDRESS HOME="$run/home" XDG_RUNTIME_DIR="$run/runtime" QT_QPA_PLATFORM=offscreen SHELL=/bin/sh "$qa" --damage-test
    # Explicit system-style override must be honored, then live palette and
    # style transitions must repaint chrome without touching terminal ANSI.
    env -u DISPLAY -u WAYLAND_DISPLAY -u DBUS_SESSION_BUS_ADDRESS -u QT_QPA_PLATFORMTHEME -u MYTERM_DESKTOP_THEME HOME="$run/home" XDG_RUNTIME_DIR="$run/runtime" XDG_CONFIG_HOME="$run/config" XDG_DATA_HOME="$run/data" MYTERM_PRIVATE_ICON_CONFIG="$run/config" QT_QPA_PLATFORM=offscreen QT_STYLE_OVERRIDE=Fusion SHELL=/bin/sh "$qa" --theme-test
    for panes in 1 4 5 16 17 30; do
      env -u DISPLAY -u WAYLAND_DISPLAY -u DBUS_SESSION_BUS_ADDRESS HOME="$run/home" XDG_RUNTIME_DIR="$run/runtime" QT_QPA_PLATFORM=offscreen SHELL=/bin/sh timeout 20s "$qa" --self-test --panes "$panes"
    done
}

package() {
    cd "$startdir"
    install -Dm755 "$srcdir/build/myterm" "$pkgdir/usr/bin/myterm"
    sh tests/qt_relocations.sh "$pkgdir/usr/bin/myterm"
    bash tests/release_fixture_separation.sh "$pkgdir/usr/bin/myterm"
    if [ -f "$srcdir/build/libmyterm-wayland-trim.so" ]; then
        install -Dm644 "$srcdir/build/libmyterm-wayland-trim.so" "$pkgdir/usr/lib/myterm/libmyterm-wayland-trim.so"
    fi
    install -Dm644 packaging/myterm.desktop "$pkgdir/usr/share/applications/myterm.desktop"
    local shared_ui
    shared_ui=$(stage_shared_ui) || return 1
    install -Dm644 packaging/myterm.svg "$pkgdir/usr/share/icons/hicolor/scalable/apps/myterm.svg"
    if [[ "${MY_LOCAL_PACKAGE:-0}" != 1 ]]; then
        install -Dm644 LICENSE "$pkgdir/usr/share/licenses/$pkgname/LICENSE"
    fi
    install -Dm644 packaging/THIRD_PARTY.md "$pkgdir/usr/share/licenses/$pkgname/THIRD_PARTY.md"
    install -Dm644 "$shared_ui/qt/include/smallthingz/LICENSE-myted" "$pkgdir/usr/share/licenses/$pkgname/native-ui-MyTed-MIT"
    install -Dm644 "$shared_ui/qt/licenses/MyVid-MIT.txt" "$pkgdir/usr/share/licenses/$pkgname/native-ui-MyVid-MIT"
    python3 scripts/collect-rust-notices.py "$pkgdir/usr/share/licenses/$pkgname/rust"
    local prefix ghost_source ghost_deps dep dep_notices=0
    prefix=$(cat .tmp/ghostty-prefix-path)
    ghost_source="${prefix%/prefix}/libghostty-vt-1.1.0"
    # The verified Ghostty work directory can be overridden. Follow the
    # qualified build prefix, rather than silently dropping dependency notices.
    ghost_deps="$(dirname "$(dirname "$prefix")")/libghostty-vt-1.1.0-deps"
    [ -d "$ghost_deps" ] || return 1
    install -Dm644 "$ghost_source/LICENSE" "$pkgdir/usr/share/licenses/$pkgname/ghostty-MIT"
    # libghostty-vt's pinned archive carries simdutf in its source tree.
    for notice in "$ghost_source"/pkg/simdutf/vendor/LICENSE*; do
        install -Dm644 "$notice" "$pkgdir/usr/share/licenses/$pkgname/ghostty-source/simdutf/${notice##*/}"
    done
    # The pinned uucode release archive omits the two notices linked by its
    # LICENSE.md; preserve the exact notices from the matching source commit.
    for notice in packaging/licenses/uucode/LICENSE*; do
        install -Dm644 "$notice" "$pkgdir/usr/share/licenses/$pkgname/uucode/${notice##*/}"
    done
    for dep in "$ghost_deps"/*; do
        for notice in "$dep"/LICENSE* "$dep"/NOTICE*; do
            [ -f "$notice" ] || continue
            install -Dm644 "$notice" "$pkgdir/usr/share/licenses/$pkgname/ghostty-deps/${dep##*/}/${notice##*/}"
            dep_notices=$((dep_notices + 1))
        done
    done
    [ "$dep_notices" -gt 0 ] || return 1
    if [[ "${MY_LOCAL_PACKAGE:-0}" == 1 && -n "${MY_LOCAL_NOTICE_DIR:-}" ]]; then
        python3 packaging/local_notice_store.py \
            --stage-root "$pkgdir" --notice-root "$pkgdir/usr/share/licenses/$pkgname" \
            --external "$MY_LOCAL_NOTICE_DIR" --package "$pkgname" \
            --exclude-root "$srcdir" --exclude-root "$HOME/.tmp" --exclude-root "$PWD/.tmp" || return 1
    fi
}
