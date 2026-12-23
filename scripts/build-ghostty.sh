#!/bin/sh
# Fetch pinned, signed-release checksums verified against upstream at initial pin.
# Patch a fresh libghostty-vt source tree, build only the VT core. Toolchain
# and dependency sources are project-local; nothing is installed system-wide.
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
work=${MYTERM_GHOSTTY_WORK:-"$root/.tmp/ghostty-bootstrap"}
case "$work" in /*) ;; *) work="$root/$work";; esac
mkdir -p "$work"
offline=0
fetch_only=0
for arg in "$@"; do
    case "$arg" in
        --offline|--frozen) offline=1 ;;
        --fetch-only) fetch_only=1 ;;
        *) echo "Unknown Ghostty build option: $arg" >&2; exit 2 ;;
    esac
done
[ "$(uname -m)" = x86_64 ] || { echo 'Pinned toolchain currently targets Linux x86_64.' >&2; exit 2; }
vt=1.1.0
zig=0.17.1
src="libghostty-vt-$vt.tar.gz"
deps="libghostty-vt-$vt-deps.tar.gz"
compiler="zig-x86_64-linux-$zig.tar.xz"
src_sha=e6bc7f1299b57c74c61fbf8d8a05cc102974d0a848731dae568bb7a362eee570
deps_sha=a4165a3ad16193a0740eb77d1b1379d43cfd90f42d42a89bf74ce21794eb5ac8
zig_sha=3581863e3cbcfd0fce0efc682ce7e9e93da96668a977791d356a26d2a7e9b17a
base="https://release.files.ghostty.org/libghostty-vt/$vt"
fetch() {
    name=$1; hash=$2; url=$3
    if [ -f "$work/$name" ] && printf '%s  %s\n' "$hash" "$work/$name" | sha256sum -c --status -; then return; fi
    [ "$offline" = 0 ] || { echo "Missing verified offline archive: $name" >&2; exit 1; }
    temp=$(mktemp "$work/.download.XXXXXX")
    if curl -fL --retry 2 "$url" -o "$temp" && printf '%s  %s\n' "$hash" "$temp" | sha256sum -c --status -; then
        mv "$temp" "$work/$name"
    else
        rm -f "$temp"; exit 1
    fi
}
fetch "$src" "$src_sha" "$base/$src"
fetch "$deps" "$deps_sha" "$base/$deps"
fetch "$compiler" "$zig_sha" "https://ziglang.org/download/$zig/$compiler"
[ "$fetch_only" = 0 ] || exit 0
features='-all,+render-state,+input-encode,+selection,+color,+kitty-graphics,+grid-introspection,+formatter'
key=$({
    printf '%s\n' "$src_sha" "$deps_sha" "$zig_sha" "$features" "ReleaseFast baseline strip"
    for p in "$root"/patches/libghostty-vt/*.patch; do
        [ -f "$p" ] || continue
        sha256sum "$p" | cut -d' ' -f1
    done
} | sha256sum | cut -d' ' -f1)
stage="$work/build-$key"
prefix="$stage/prefix"
if [ -f "$stage/verified-build" ] && [ -f "$prefix/lib/libghostty-vt.a" ]; then
    printf '%s\n' "$prefix"; exit 0
fi
# A failed or interrupted build is not a verified prefix. Extract the pinned
# archive again into the unique staging directory before applying patches.
mkdir -p "$stage"
if [ ! -f "$stage/patched-source" ]; then
    tree="$stage/libghostty-vt-$vt"
    if [ -e "$tree" ]; then
        echo "Incomplete patched tree: move $tree aside before retrying." >&2; exit 1
    fi
    tar --no-same-owner --no-same-permissions -xzf "$work/$src" -C "$stage"
    for p in "$root"/patches/libghostty-vt/*.patch; do
        [ -f "$p" ] || continue
        patch --batch --forward -d "$tree" -p1 <"$p" >&2
    done
    printf '%s\n' "$key" > "$stage/patched-source"
fi
depdir="$work/libghostty-vt-$vt-deps"
zigdir="$work/zig-x86_64-linux-$zig"
[ -d "$depdir" ] || tar --no-same-owner --no-same-permissions -xzf "$work/$deps" -C "$work"
[ -x "$zigdir/zig" ] || tar --no-same-owner --no-same-permissions -xJf "$work/$compiler" -C "$work"
[ "$("$zigdir/zig" version)" = "$zig" ]
mkdir -p "$stage/cache" "$prefix"
(cd "$stage/libghostty-vt-$vt" &&
 ZIG_GLOBAL_CACHE_DIR="$stage/cache" "$zigdir/zig" build -j"${MYTERM_JOBS:-4}" --prefix "$prefix" \
 --system "$depdir" -Doptimize=ReleaseFast -Dcpu=baseline -Dstrip=true "-Dvt-features=$features") >&2
test -f "$prefix/lib/libghostty-vt.a"
printf '%s\n' "$key" > "$stage/verified-build"
printf '%s\n' "$prefix"
