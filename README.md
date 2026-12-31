# MyTerm

Arch/AUR package: `itsmesamey.myterm`. The executable remains `myterm`.

A lean native terminal emulator for Linux. PTY ownership, bounded input,
terminal integration and policy are written in Rust; the Qt 6 frontend is
C++. The pinned standalone **libghostty-vt 1.1.0** is statically embedded
for its terminal and Kitty graphics implementation, not its application's
renderer. Only direct image transmissions are accepted by default;
file, temp-file and shared-memory image transport from clients is disabled.

## Use

The defaults mirror the Kitty configuration used on the original workstation:
pure black, white text, the same 16 ANSI colors, JetBrains Mono 12pt
(Ghostty’s Linux default; system monospace fallback), compact 93% glyph
width, and no external Python kitten.

- Ctrl+Space: show a Ghostty-style live overview of every pane across all
  groups. Click a preview or navigate with arrows then Enter to select and
  focus a pane. Ctrl+Space or Escape returns to the previous view. No tab
  bar, screenshot cache, or extra native surfaces.
- Groups have no tab bar or tab widgets; use Ctrl+Tab / Ctrl+Shift+Tab to cycle.
- Ctrl+Shift+T: new neighboring group/tab in the active shell's directory;
  Ctrl+Shift+Q: close tab; Ctrl+Shift+W: close pane.
- Ctrl+Tab/Ctrl+Shift+Tab or Ctrl+PageDown/PageUp: switch groups.
  Ctrl+Shift+arrow keys are left to applications, matching the previous Ghostty config.
- Ctrl+Shift+]/[: next/previous pane; Ctrl+Shift+1–0: focus numbered pane.
- Ctrl+Shift+Enter: horizontal split; Ctrl+Alt+Enter: vertical split.
  Ctrl+Shift+E/O remain unbound, matching the previous Ghostty config.
- Ctrl+Shift+C/V: copy/paste; Ctrl+Shift+V always pastes normally.
- Ctrl+V: retains ordinary terminal key behavior unless Codex is in the
  foreground PTY process group; then pastes clipboard text or places a private
  PNG/JPEG/WebP attachment path in the input. Attachments are deleted when the
  pane closes, and are individually limited to 32 MiB.
- Ctrl+Shift+mouse overrides application capture for local selection; otherwise
  the active VT application receives negotiated mouse reports and pointer shapes.
- Continuous/high-resolution local scrolling accumulates logical pixels (one
  terminal row per cell height); physical wheel detents retain their existing
  line notch multiplier, including compositor-scaled wheel events.
- Exited shells retain their final output and status; press Enter to close
  just the exited pane or tab (or the window if it was the last one).
- Shift+PageUp/PageDown or Ctrl+Shift+PageUp/PageDown: scroll history.
- Ctrl+Shift+Plus/Minus/Backspace: change/reset all pane font sizes;
  Ctrl+Plus/Minus also adjusts the focused pane.

This mirrors known bindings rather than attempting to run arbitrary Kitty
configuration commands or third-party kittens.

`myterm --panes 4 --all-panes --size 900x600` opens a deterministic test
group. `--focused` starts zoomed. `--history 10000` raises the requested
history limit within the per-pane cell/byte budget. History is in RAM;
cold scrollback is compressed incrementally in bounded background steps, even
while output is arriving. Adaptive LZ4/Zstd coding retains exact original
bytes; no disk-backed history.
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
  the compositor may still upload to its own GPU texture. The terminal queues
  dirty child regions for compositor frame callbacks rather than repainting
  every PTY burst. On exact Qt 6.12.1 only, an optional independently loaded
  private-ABI helper reclaims released surplus SHM buffers after idle; other
  Qt versions retain the stable frame-coalesced renderer and start normally.
  Never overwrite or free buffers the compositor still owns.
- Hidden panes release the visible-cell copy, Ghostty render state, and
  app-side font set. The underlying terminal and bounded scrollback stay
  alive. Qt font engine caches are shared and have internal eviction;
  we do not claim a hard byte cap on undocumented Qt caches.
- QPainter borrows images from Ghostty's bounded storage. To avoid model
  waits on repeated paints, a visible pane can retain one small overlay
  per layer (16 KiB each, 48 KiB total pixel data) for an exact graphics
  revision and grid. Larger and multi-placement layers remain borrowed.
  Hiding, suspending or retiring the pane releases the overlays.
  PNG is decoded directly into a bounded Ghostty-owned RGBA allocation.
- Kitty graphics is detected by its actual protocol query, not by falsely
  claiming `TERM=xterm-kitty`. `TERM=xterm-256color` remains the conservative
  terminfo profile. Qt application shortcuts are separate from Ghostty's
  negotiated keyboard encoder.
- Unicode grapheme width defaults to Ghostty's Unicode mode (joined emoji
  occupy one two-column cell, not several codepoint cells). Applications
  retain DECSET/DECRST 2027 control for compatibility with legacy width
  calculations; a full terminal reset restores the Unicode default.
- OSC 9/777 notifications and complete standalone plain OSC 99 notifications
  are delivered over the standard desktop D-Bus interface asynchronously.
  A normal BEL stays silent; Codex foreground BEL falls back to a generic
  attention notification. For full Codex notification text, use
  `codex -c 'tui.notification_method="osc9"'`; the application's own identity
  is still MyTerm. Multipart OSC 99, response/action reporting, and icon
  protocol negotiation are not advertised.
- Text selection preserves hues with a slightly desaturated foreground and
  tinted background, damages only changed rows and copies Unicode without a
  temporary string per cell. Overview groups use compact titled cards;
  only the active group previews live terminal output. Inactive groups
  retain a bounded, trailing-blank-compacted cell snapshot (no pixel
  framebuffer or atlas), released when overview closes. Inactive graphics
  are represented by a stable paused-image label rather than copied pixels.
- Wayland refresh conversion and paints coalesce behind the window update
  request; a genuinely unexposed/minimized window releases recreatable
  visual grids, fonts and Ghostty render state while PTYs, history and
  notification delivery remain live. Released surplus Wayland buffers may
  be trimmed, but compositor-owned/front buffers are never forcibly freed.
- Terminal colors and black background remain explicit terminal RGB values.
  Surrounding UI follows the live Qt platform palette, style and icon theme,
  with no custom menu stylesheet or forced desktop style. An explicit, installed
  KDE icon theme is honored when the platform reports a different theme;
  atomic config changes update action icons without overriding the palette. Set
  `MYTERM_DESKTOP_THEME=0` before launch for the minimal Fusion fallback;
  PTY children retain their original desktop environment.

## Verification

`GHOSTTY_VT_PREFIX=/path/to/prefix cargo test --offline` runs actual PTY,
mode, image, PNG and converter regressions. The test-only protocol assertions
can also run directly without a display:

```sh
GHOSTTY_VT_PREFIX=/path/to/prefix cargo test --offline --lib protocol_test::protocol_assertions -- --exact --nocapture
```

The protocol test covers
exact ANSI/truecolor, UTF-8 and combining/wide cells, replies, alternate
screens, focus/paste/mouse toggles, chunked PNG, multiple image placements,
image memory release, notification protocols, 1,000 malformed sequences,
scrollback and resize.
`myterm --emit-test` prints a visual gallery in the current terminal with
color ramps, Unicode, styles and streamed Kitty PNG. This ordinary user CLI
does not run the private protocol assertions.

To measure scrollback conversion with the same Ghostty prefix, run
`cargo test --release --offline --lib scrollback_snapshot_cpu -- --ignored --nocapture`.
Each case writes 25,000 lines, times 400 viewport scrolls using thread CPU
time and compares the final grid with the reference converter. Each snapshot
uses a 1 KiB stack table for raw cell properties. Narrow codepoints can
reuse a visible character's resolved style within the same row and style
ID. Grapheme clusters, wide styled cells and background-only cells still
use the full converter.

Set `QT_SCALE_FACTOR=2` for either Qt fixture below to exercise HiDPI rendering.

Run `tests/run_focus_damage.sh .tmp/build` with the production Qt objects
to check focus and short selection drags. A private PTY receives a status
reply before the driver compares each partial repaint with a full render.
Selection damage includes adjacent ASCII runs for shaping. Complex glyphs
keep the whole-row fallback.

Run `tests/run_pty_pressure.sh .tmp/build` against a completed release
build to measure Qt event, paint, focus, resize and key timings. The
offscreen driver uses a synthetic raw PTY and checks the exact focus
and key reports while resizing a text-only alternate screen. A Kitty
image stays on the primary screen. The test counts graphics calls at
link time and fails if the inactive image causes paint-layer visits.
The raw child stays silent until the focused widget receives a paint event
and the child reads the exact early key. The probe times Qt startup to
that paint event, early input to the child's confirmed status reply and
the first visible foreground and background pixels of its READY marker.
A delayed clipboard provider opens and closes the overview before
returning. The original paste must be canceled even after focus returns.
The next paste must reach the PTY byte-for-byte, followed by a key and
status reply while the reader stalls through 512 output frames.
The same run checks bracketed paste after Ctrl+Space, Kitty pixels in
scrollback, and recovery when the producer leaves a synchronized frame open.
With a helper holding the model lock during a Kitty visit, the probe compares
an unrelated text repaint against a full render and requires zero image calls.
An overlapping repaint of the small overlay must also match with zero calls.
Pass `multi` or `large` after the build directory to check the borrowed
path with 258 placements of two images or a 65×64 RGBA image. The
multi-image probe counts both native source lookups and Qt callbacks
to catch dropped placements and redundant image queries. Each run also times 20
key-to-PTY-to-frame round trips. Each sample includes a paint notification,
5 ms timer polling and pixel verification. These offscreen measurements
have no machine-specific threshold.

Use `tests/run_pty_pressure.sh .tmp/build cache-pair` to compare first
paint, early input and peak startup RSS across two processes. Each gets
a fresh home and PTY. Only the temporary XDG cache is shared and it is
removed on exit. System Fontconfig caches remain available in both runs,
so the first run can already be warm on a configured desktop.

For native clipboard and keyboard checks, run
`tests/run_display_pty.sh xcb /path/to/myterm` or
`tests/run_display_pty.sh wayland /path/to/myterm`. Both start a private
Xvfb server with `xvfb-run`, `xauth`, and `xdotool`. The X11 test uses
`xclip`. The Wayland test runs Weston’s X11 backend and kiosk shell inside
that server and needs `xwininfo`, `wl-clipboard`, and the Qt Wayland plugin.
Each test uses a synthetic raw PTY, checks UTF-8 clipboard bytes in both
directions, verifies OSC 52 read privacy, and checks that resizing during
synchronized output changes the child's terminal geometry.

The normal release has no private UI fixture dispatch or paint/drop
measurement counters. For native fixture development, build the separate,
never-installed QA executable against the already-built production Rust core
and the same verified UI stage:

```sh
sh scripts/build-qa.sh /path/to/libmyterm_core.a /path/to/verified-ui-stage target/myterm-qa
```

`target/myterm-qa/myterm-qa --self-test` tests real shell output, the black background, rendered
raw RGBA and PNG image pixels, hidden-group cycling and group focus/restoration.
`myterm-qa --theme-test` verifies live palette/style changes, native action icons,
unchanged pane geometry on palette changes, and the explicit black terminal.
`myterm-qa --selection-bench --size 3840x2160` measures full versus damaged-row
raster work in an isolated visual fixture. Package checks use private D-Bus
for actual desktop-message delivery assertions and verify that the actual
release rejects the former private CLI options. `tests/ghostty_scrollback.c`
benchmarks exact retained cold-page data (sparse, dense, and mixed code/logs) and verifies
readback hashes. `tests/bench_memory.py` is a private Wayland benchmark;
RSS/PSS and GPU allocations are separate measurements.

This is the initial Linux implementation. Full Ghostty app protocol/UI
parity, real platform-specific GPU accounting, arbitrary image file
transfers, and every complex Unicode shaping/terminal edge case are
not implied by the core choice.

## License

MyTerm's original project code is released under the [MIT license](LICENSE).
Bundled and linked third-party components retain their own licenses; see
[third-party notices](packaging/THIRD_PARTY.md).

### Shared desktop frontend

The exact SmallThingz/ui revision and archive digest live in `ui.lock`;
`ui.headers.sha256` names the exact authoritative MyTerm Qt frontend, icon, required common headers and MIT notices. The frontend is maintained in `SmallThingz/ui/native/applications/myterm`. This repository retains the Rust core and its C ABI.
Both qmake targets apply `patches/myterm/frontend.patch` to a build-local
copy of the verified source. This keeps the shared cache unchanged.
The patch handles stale image recovery, adds its damage regression and
sets the Qt display name. Retire the corresponding hunks when updating
to a shared revision that includes them.
`ui.stage.lock` separately pins the SHA-256 of the exact manifest and the
shared Python staging helper. A normal package build obtains both public
inputs through makepkg. For a direct local build, supply the pinned archive
`smallthingz-ui-<commit>.tar.gz` and raw helper
`smallthingz-stage-<helper SHA-256>.py` beside `ui.lock`, or set
`SMALLTHINGZ_UI_ARCHIVE` and `SMALLTHINGZ_UI_HELPER` to their absolute paths
before `./build.sh`. The helper is `scripts/stage_ui.py` from the same
shared revision as the archive. No UI input is downloaded by the build itself.
The trusted bootstrap checks the independent pins before executing only
the verified raw helper. The bounded helper materializes the required
frontend and common closure, with exact 0644 file modes, in the digest-keyed
private cache. Malformed inputs or a changed cache are rejected, not repaired;
use a fresh private `SMALLTHINGZ_UI_CACHE` if an older cache is incompatible.

The standalone pane-lifetime test independently pins the shared runtime-only
fixture environment helper in `ui.test.lock`. For direct use of
`tests/run_pane_lifetime.sh`, supply
`smallthingz-native-test-env-<helper SHA-256>.py` beside that lock or set
`SMALLTHINGZ_UI_TEST_HELPER` to its absolute path. This is the raw
`scripts/native_test_env.py` from the pinned test revision, independently
verified before in-memory execution. The runtime frontend lock and compiler
environment are unchanged. Keep the fixture root short, private and ASCII
(as required by the fixed D-Bus socket addresses); the helper sets the
offscreen/private-session environment only after fixture compilation.
The existing 20-second timeout remains.

## Private local packages

For personal use only, keep the private package output separate from
distributable builds. Set an explicit durable notice store outside package
and temporary build directories:

```sh
MY_LOCAL_PACKAGE=1 MY_LOCAL_NOTICE_DIR=/absolute/durable/notice-store \
  PKGDEST=/absolute/private-package-output makepkg --force
```

The private profile omits the owner's original MIT license copy from the
installed package. With an explicit notice store, exact dependency notice
bytes are kept as content-addressed gzip objects and indexed JSON records
under that store, instead of being copied into each private package. With
no store configured, required dependency notices remain in the package.
Python is required for the external-record option. Do not redistribute
private-profile packages. Ordinary builds retain all license files and
notices; source licenses and original attribution are unchanged.
