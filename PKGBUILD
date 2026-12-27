# Maintainer: ItsMeSamey
pkgname=itsmesamey.myterm
# The old unnamespaced package owns the same executable paths.
conflicts=('myterm')
pkgver=0.1.0
pkgrel=46
pkgdesc='Compact native terminal emulator with a Rust core and Qt frontend'
arch=('x86_64')
# Original project MIT; bundled Unicode data, Zlib and dual-licensed code.
license=('MIT AND Unicode-3.0 AND Zlib AND (Apache-2.0 OR BSD-3-Clause)')
depends=('qt6-base' 'glibc' 'libgcc' 'libstdc++' 'ncurses' 'zstd' 'wayland' 'dbus')
makedepends=('rust' 'gcc' 'make' 'pkgconf' 'curl' 'patch' 'tar' 'xz' 'python')
options=('!debug' '!lto')
source=()
sha256sums=()

prepare() {
    cd "$startdir"
    ./scripts/build-ghostty.sh --fetch-only
    cargo fetch --locked --target x86_64-unknown-linux-gnu
}

build() {
    cd "$startdir"
    CARGO_TARGET_DIR="$srcdir/target" MYTERM_BUILD_DIR="$srcdir/build" ./build.sh --frozen
}

check() {
    cd "$startdir"
    local run
    run=$(mktemp -d "$srcdir/myterm-test.XXXXXX")
    mkdir -m700 "$run/home" "$run/runtime" "$run/config" "$run/cache" "$run/data"
    env -u DISPLAY -u WAYLAND_DISPLAY -u DBUS_SESSION_BUS_ADDRESS HOME="$run/home" XDG_RUNTIME_DIR="$run/runtime" XDG_CONFIG_HOME="$run/config" XDG_CACHE_HOME="$run/cache" XDG_DATA_HOME="$run/data" SHELL=/bin/sh CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}" GHOSTTY_VT_PREFIX="$(cat .tmp/ghostty-prefix-path)" CARGO_TARGET_DIR="$srcdir/target" cargo test --frozen -- --test-threads=1
    tests/run_pane_lifetime.sh "$srcdir/target/release/libmyterm_core.a"
    "${CXX:-c++}" -std=c++17 -O2 -fPIC -no-pie -Iui tests/clipboard_lease.cpp $(pkg-config --cflags --libs Qt6Core) -o "$run/clipboard-lease"
    env -u DISPLAY -u WAYLAND_DISPLAY -u DBUS_SESSION_BUS_ADDRESS HOME="$run/home" XDG_RUNTIME_DIR="$run/runtime" XDG_CONFIG_HOME="$run/config" XDG_CACHE_HOME="$run/cache" XDG_DATA_HOME="$run/data" timeout 15s "$run/clipboard-lease"
    tests/run_native_key.sh "$srcdir/target/release/libmyterm_core.a"
    tests/run_stack_geometry.sh
    tests/run_codex_attachment_store.sh
    "$srcdir/build/myterm" --protocol-test
    env -u DISPLAY -u WAYLAND_DISPLAY -u DBUS_SESSION_BUS_ADDRESS HOME="$run/home" XDG_RUNTIME_DIR="$run/runtime" XDG_CONFIG_HOME="$run/config" XDG_CACHE_HOME="$run/cache" XDG_DATA_HOME="$run/data" QT_QPA_PLATFORM=offscreen SHELL=/bin/sh MYTERM_PRIVATE_DROP_TEST=1 timeout 15s "$srcdir/build/myterm" --file-drop-test --size 900x400
    env -u DISPLAY -u WAYLAND_DISPLAY HOME="$run/home" XDG_RUNTIME_DIR="$run/runtime" QT_QPA_PLATFORM=offscreen SHELL=/bin/sh MYTERM_PRIVATE_TEST_BUS=1 dbus-run-session -- "$srcdir/build/myterm" --self-test-notifications
    env -u DISPLAY -u WAYLAND_DISPLAY -u DBUS_SESSION_BUS_ADDRESS HOME="$run/home" XDG_RUNTIME_DIR="$run/runtime" QT_QPA_PLATFORM=offscreen SHELL=/bin/sh "$srcdir/build/myterm" --damage-test
    # Explicit system-style override must be honored, then live palette and
    # style transitions must repaint chrome without touching terminal ANSI.
    env -u DISPLAY -u WAYLAND_DISPLAY -u DBUS_SESSION_BUS_ADDRESS -u QT_QPA_PLATFORMTHEME -u MYTERM_DESKTOP_THEME HOME="$run/home" XDG_RUNTIME_DIR="$run/runtime" XDG_CONFIG_HOME="$run/config" XDG_DATA_HOME="$run/data" MYTERM_PRIVATE_ICON_CONFIG="$run/config" QT_QPA_PLATFORM=offscreen QT_STYLE_OVERRIDE=Fusion SHELL=/bin/sh "$srcdir/build/myterm" --theme-test
    for panes in 1 4 5 16 17 30; do
      env -u DISPLAY -u WAYLAND_DISPLAY -u DBUS_SESSION_BUS_ADDRESS HOME="$run/home" XDG_RUNTIME_DIR="$run/runtime" QT_QPA_PLATFORM=offscreen SHELL=/bin/sh timeout 20s "$srcdir/build/myterm" --self-test --panes "$panes"
    done
}

package() {
    cd "$startdir"
    install -Dm755 "$srcdir/build/myterm" "$pkgdir/usr/bin/myterm"
    ln -s myterm "$pkgdir/usr/bin/myterm-test"
    if [ -f "$srcdir/build/libmyterm-wayland-trim.so" ]; then
        install -Dm755 "$srcdir/build/libmyterm-wayland-trim.so" "$pkgdir/usr/lib/myterm/libmyterm-wayland-trim.so"
    fi
    install -Dm644 packaging/myterm.desktop "$pkgdir/usr/share/applications/myterm.desktop"
    install -Dm644 packaging/myterm.svg "$pkgdir/usr/share/icons/hicolor/scalable/apps/myterm.svg"
    install -Dm644 LICENSE "$pkgdir/usr/share/licenses/$pkgname/LICENSE"
    install -Dm644 packaging/THIRD_PARTY.md "$pkgdir/usr/share/licenses/$pkgname/THIRD_PARTY.md"
    python3 scripts/collect-rust-notices.py "$pkgdir/usr/share/licenses/$pkgname/rust"
    local prefix ghost_source dep
    prefix=$(cat .tmp/ghostty-prefix-path)
    ghost_source="${prefix%/prefix}/libghostty-vt-1.1.0"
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
    for dep in .tmp/ghostty-bootstrap/libghostty-vt-1.1.0-deps/*; do
        for notice in "$dep"/LICENSE* "$dep"/NOTICE*; do
            [ -f "$notice" ] || continue
            install -Dm644 "$notice" "$pkgdir/usr/share/licenses/$pkgname/ghostty-deps/${dep##*/}/${notice##*/}"
        done
    done
}
