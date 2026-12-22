# MyTerm

A lean native terminal emulator for Linux. PTY ownership, bounded input,
terminal integration and policy are written in Rust; the Qt 6 frontend is
C++. The pinned standalone **libghostty-vt 1.1.0** is statically embedded
for its terminal and Kitty graphics implementation, not its application's
renderer. Only direct image transmissions are accepted by default;
file, temp-file and shared-memory image transport from clients is disabled.

## Use

- Ctrl+Space: toggle the focused pane and all panes of the current group.
- Ctrl+Shift+T: new group/tab; Ctrl+Shift+W: close pane/group.
- Ctrl+Shift+E or Ctrl+Shift+Enter: horizontal split; Ctrl+Shift+O: vertical.
- Ctrl+Shift+Right: next pane; Ctrl+PageUp/PageDown: switch groups.
- Ctrl+Shift+C/V: copy/paste; Shift+PageUp/PageDown: scroll history.
- Ctrl+Plus/Minus: adjust font size.

`myterm --panes 4 --all-panes --size 900x600` opens a deterministic test
group. `--focused` starts zoomed. `--history 10000` raises the requested
history limit within the per-pane cell/byte budget. History is in RAM;
cold scrollback is compressed incrementally after activity subsides.
The page-based upstream cap is approximate, not a global RSS guarantee.

## Build

On Linux x86-64 with Rust, Qt 6 development tools, GCC and make:

```sh
./build.sh
.tmp/build/myterm
```

The build downloads pinned official upstream source and dependency
archives plus the required Zig toolchain into `.tmp`, verifies exact
SHA-256 hashes, applies the versioned `.patch` files under
`patches/libghostty-vt/` to a fresh extraction, and builds the selected VT
features statically. The official release checksum file was checked
against the Ghostty signing key at the initial pin. Cargo sources are
pinned by Cargo.lock. Rebuild without network after fetch:
`./build.sh --offline`. No system Zig install or runtime Zig binary,
Ghostty app, Kitty, Alacritty, JavaScript engine or Python is needed.

The Rust C ABI is in `include/myterm.h`; the checked-in Ghostty bindings
are generated from the pinned 1.1 headers, not a moving branch. The
Arch package recipe is in `PKGBUILD`.

## Memory and rendering

- One normal Qt top-level raster backing store and compositor surface per
  window: ordinary pane widgets do not have OpenGL contexts, FBOs or
  separate GPU backing stores. Wayland shares window buffers via wl_shm;
  the compositor may still upload to its own GPU texture.
- Hidden panes release the visible-cell copy, Ghostty render state, and
  app-side font set. The underlying terminal and bounded scrollback stay
  alive. Qt font engine caches are shared and have internal eviction;
  we do not claim a hard byte cap on undocumented Qt caches.
- Images use Ghostty's bounded storage and are borrowed into QPainter
  during a paint call. No persistent app-owned texture/image copies.
  PNG is decoded directly into a bounded Ghostty-owned RGBA allocation.
- Kitty graphics is detected by its actual protocol query, not by falsely
  claiming `TERM=xterm-kitty`. `TERM=xterm-256color` remains the conservative
  terminfo profile. Qt application shortcuts are separate from Ghostty's
  negotiated keyboard encoder.

## Verification

`GHOSTTY_VT_PREFIX=/path/to/prefix cargo test --offline` runs actual PTY,
mode, image, PNG and converter regressions. `myterm --self-test` tests real
shell output, colored text and rendered Kitty image pixels; with multiple
panes it also exercises group focus/restoration. `tests/ghostty_scrollback.c`
benchmarks exact retained cold-page data (sparse and dense) and verifies
readback hashes. `tests/bench_memory.py` is a private Wayland benchmark;
RSS/PSS and GPU allocations are separate measurements.

This is the initial Linux implementation. Full Ghostty app protocol/UI
parity, real platform-specific GPU accounting, arbitrary image file
transfers, and every complex Unicode shaping/terminal edge case are
not implied by the core choice.
