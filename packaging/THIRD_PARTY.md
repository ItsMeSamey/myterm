MyTerm statically embeds the standalone libghostty-vt 1.1.0 release.
Its upstream MIT license and source-dependency notices are installed
alongside this file. MyTerm's local modifications are maintained as
unified patches in patches/libghostty-vt, applied at build time.

Rust dependencies are pinned in Cargo.lock. The PNG decoder is png
0.18.1 (MIT OR Apache-2.0), and its transitive pinned dependencies retain
their respective upstream licenses. MyTerm does not include the Ghostty
application, Alacritty, Kitty or any of their GPU renderers in its runtime.

This documents the dependency provenance; MyTerm's own source license
has not been selected.
