# libghostty-vt patches

MyTerm pins the official standalone VT release and downloads its verified source and dependency archives at build time. Only local changes live here as normal unified `.patch` files. They are applied in filename order to a fresh source extraction; do not modify the Cargo registry or system libraries.

A patch should include its rationale, memory/latency evidence and correctness regression coverage. Keep the native cell semantics, scroll/selection, pixel data and image accounting intact. The initial comparison baseline is unmodified upstream 1.1.0.

## 0001: cold-page byte lanes

For compressed cold pages, preserve upstream LZ4 as the baseline and try
a byte-lane transform in bounded, transient scratch when the first encode
is large enough. Retain the alternative only if at least 10% or 4 KiB
smaller (whichever is greater). Restore decodes exactly and unshuffles
into the retained mapping; both restore and snapshot clone use the codec
tag. Live pages, cell metadata, backgrounds, graphemes, and scrollback
line counts are unchanged. Track the original encoder's dirty scratch
size independently from the shorter chosen representation.

See tests/ghostty_scrollback.c. On DC, 10,001 retained rows of deterministic
random printable text and sparse 12-character lines, at 80/200 columns:

| Width | Lines | Unpatched cold resident bytes | Patched cold resident bytes |
|---:|---|---:|---:|
| 80 | dense | 2,770,539 | 1,693,542 |
| 80 | sparse | 855,443 | 708,227 |
| 200 | dense | 6,370,834 | 3,681,517 |
| 200 | sparse | 900,854 | 900,854 |

All raw/readback cell hashes matched. These are library page accounting
figures, not application RSS or VRAM. Dense compression costs additional
idle work (about 0.9 ms maximum recorded step on the benchmark); sparse
200-column pages skip the extra transform. The app schedules incremental
idle compression instead of continuously rescanning during painting.

## 0002: adaptive Zstd and larger shuffle tiles

Zstd level 3 competes with the original and lane-shuffled LZ4 encodings;
only smaller lossless pages are retained. No per-terminal dictionary or
encoder context is kept. The 8 KiB shuffle tile improves dense history
with bounded stack scratch. Measurements for 10,001 rows (resident bytes):

| Columns / workload | 1 KiB / Zstd 3 | 8 KiB / Zstd 3 | 32 KiB / Zstd 5 |
|---|---:|---:|---:|
| 80 dense | 1,209,953 | 1,172,478 | 1,155,612 |
| 80 sparse | 580,736 | 566,360 | 555,579 |
| 200 dense | 2,446,124 | 2,352,787 | 2,304,170 |
| 200 sparse | 601,242 | 596,057 | 581,214 |
| 80 mixed code/logs | 769,441 | 769,434 | 754,588 |
| 200 mixed code/logs | 767,370 | 766,456 | 760,081 |

All cell hashes matched after decompression. The 32 KiB/level 5 variant
added up to 7.96 ms per compression step versus 2.57 ms for 8 KiB/level 3;
we keep the latter to avoid trading interactive latency for small gains.
These single-run measurements are page accounting, not process RSS.

## 0003: preserve malformed-page recovery semantics

Map truncated Zstd frames and too-small output to the existing Ghostty
codec errors. Malformed encoded pages remain retryable; the retained
mapping is restored only after an exact successful decode.

## 0004: smaller standard warm pages

Reduce the pooled standard cell capacity from 215×215 to 128×128,
retaining existing page metadata, reflow, oversized-page fallback, compression
and exact restoration semantics. This cuts the standard page from 397,312 to
159,744 bytes. A cold scrollback cannot compress the currently visible/active
page(s); smaller standard pages reduce the uncompressed warm tail and cap
individual compression/decompression stalls. No new dependency or codec.

Three repeats of 10,001 rows in tests/ghostty_scrollback.c, median cold page
accounting (decimal kB):

| Columns | Dense v16 → smaller | Sparse v16 → smaller | Mixed Unicode/log v16 → smaller |
|---:|---:|---:|---:|
| 80 | 1172 → 959 | 566 → 339 | 769 → 538 |
| 120 | 1582 → 1354 | 581 → 351 | 768 → 577 |
| 180 | 2520 → 1942 | 982 → 367 | 797 → 582 |
| 240 | 3111 → 2526 | 997 → 373 | 786 → 770 |
| 512 | 5746 → 5331 | 1008 → 617 | 812 → 810 |

Linux process anonymous PSS corroborates the page estimates (at 80 columns,
mixed 2536 → 1892 KiB). Raw virtual page accounting increases by 6–12% for
very long scrollback because more pages carry metadata; that is not physical
resident usage. A full absolute cell-by-cell diagnostic traversing the page
list for each cell becomes up to 3× slower at wide grids, but the application's
viewport paint and copy paths do not do that. Three runs of 600 random
history scroll+render updates (optional fourth argument to the benchmark)
retained sub-millisecond latency, and median p99 improved at every tested
width (at 80/240 columns, 0.218/0.150 ms → 0.097/0.123 ms). The cold-touch
p95 at narrow grids increased to about 0.075 ms. Actual word selection follows
the production grid-ref/word/project path; measured p95 remains below 2 µs up
to 512 cols. Every compressed history round-tripped its raw cell hash exactly.

Private 1280×720 Weston/Pixman, 16 panes, 10,000 lines per pane, settled at
matched 35×8 grids: loaded process anonymous PSS 18,136 → 13,148 KiB (−27.5%),
total PSS 33,506 → 27,054 KiB (−19.3%). Both sampled 0% CPU and zero voluntary
switches after a six-second settle. Real Qt selection raster, protocol,
Unicode, image, resize/reflow, notification and 1/4/16-pane graphical tests
passed. This is process RAM, not VRAM.

## 0005: preserve cold pages during text formatting

The upstream page-list formatter calls `node.page()` on every selected page,
which permanently restores compressed scrollback. For read-only clipboard
formatting, borrow resident pages and use the existing
`pagePreservingState` decoder for compressed pages. The transient page lives
through its whole formatter call and is freed at the end of that iteration;
only plain trailing whitespace counters carry to the next page. A failed
allocation returns an ordinary writer error. This prevents a full-history
copy from retaining a second raw scrollback; at most a single decoded page
plus the requested bounded clipboard output is needed. Endpoint checks may
restore a page, so the Rust backend also observes compression activity after
copy and lets the existing idle compression schedule reclaim it.


## 0006: image-only storage accounting

PTY OSC/DCS/APC termination can require checking the Kitty storage charge.
The general memory usage API traverses every retained page on both screens;
its two image byte fields are only the already-maintained storage counters.
Expose a small constant-work query for those same counters, with saturating
addition and no page traversal. Keep full diagnostics unchanged. A Rust
fixture checks actual title/cwd/notification sequences against 10,000-line
history without any general memory query, and matches the image charge
against the full diagnostic through primary/alternate image add/delete.

## 0007: bound Kitty zlib output by the image budget

The upstream chunk loader bounds input and image storage, but its inflater
previously admitted up to 400 MiB of output before the storage layer
could reject an oversized image. Check raw dimensions and checked pixel
multiplication against the configured storage limit before inflating;
ordinary raw images have an exact declared output bound. Animation frames
retain the existing within-budget surplus/truncation behavior. PNG keeps its
existing decoder and MyTerm's separate bounded PNG validation. The small
128-byte synthetic protocol regression exercises chunked exact-cap output,
oversize dimensions, surplus compressed output, truncation and recovery
without allocating large images.

### Verification plan (v31 candidate; results pending)

Run the full existing package test gate against a newly patched pinned VT
build. The ignored `bench_image_accounting_query_cost` release test compares
20,000 general-memory and image-only queries on identical 0/1k/10k-history
terminals, four alternating-order passes, with exact charge agreement and
actual retained line count. Run it separately on a quiet core; compare
median per-query latency and history scaling, not absolute CI thresholds.
Use the existing private Weston `tests/bench_memory.py` on both exact v30
and candidate binaries, same 16 panes, geometry, history and settled samples;
include dense and sparse histories plus image workload as separate fixtures,
record PSS/Pss_Anon, active PTY throughput, idle CPU/context switches and
package bytes. For image tests, compare exact RGBA and charge for primary,
alternate, replacement, chunked exact-cap, malformed and budget rejection;
check hidden animation deadline and first-exposure equivalence. No claims of
RSS reduction for ordinary text from the image-only patch alone, nor VRAM
savings from logical image accounting. The full history compression codec
and existing selection semantics are unchanged.
