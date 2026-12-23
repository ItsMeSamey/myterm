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
