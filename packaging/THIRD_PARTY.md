MyTerm statically embeds the standalone libghostty-vt 1.1.0 release.
Its upstream MIT license and source-dependency notices are installed
alongside this file. MyTerm's local modifications are maintained as
unified patches in patches/libghostty-vt, applied at build time.

Rust dependencies are pinned in Cargo.lock. The PNG decoder is png
0.18.1 (MIT OR Apache-2.0), and its transitive pinned dependencies retain
their respective upstream licenses. MyTerm does not include the Ghostty
application, Alacritty, Kitty or any of their GPU renderers in its runtime.

MyTerm's original source code and documentation are licensed under the
MIT license, see the repository LICENSE. This does not change the licenses
of upstream dependency code (including context in the Ghostty patches).
The package includes the original upstream notice files, including
simdutf's dual Apache-2.0/MIT licenses, and Highway's dual
Apache-2.0/BSD-3-Clause licenses; Rust dependency notices list their SPDX
expressions individually. The aggregate package license also covers the
Unicode-3.0 data and Zlib dependency code.

The pinned Ghostty dependency archive ships uucode's LICENSE.md but omits
its linked `licenses/` files. `packaging/licenses/uucode/` preserves the
original Hoehrmann decoder and Unicode notices from uucode commit
`1fb73433bba5d93366c57f23ff2e9d7939746500` (the source pin in
Ghostty's `build.zig.zon`). Both are installed with the package.
Upstream sources retain their original copyrights and permissions.

The authoritative MyTerm Qt frontend and icon, including its native renderer
and optional private Wayland helper, are maintained under the pinned
SmallThingz/ui native/applications/myterm module under MyTerm's original
MIT license. Desktop appearance follows its pinned shared Qt headers.
The shared header provenance notices (MyTed and MyVid MIT) are included in
the package. The Ghostty VT integration and Rust pane/session core remain in MyTerm.
The build-time staging bootstrap and independently pinned raw staging helper
from SmallThingz/ui are Apache-2.0, not MIT; the source repository includes
their exact notice in `scripts/LICENSE-ui-Apache-2.0.txt`. The helper is
not shipped in the runtime package. It materializes only the exact declared
frontend sources, common headers and notices. The separately pinned native
test environment helper from SmallThingz/ui also retains its Apache-2.0
license and is used only for the standalone pane-lifetime fixture.
