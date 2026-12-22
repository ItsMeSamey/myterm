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
