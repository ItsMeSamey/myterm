#!/bin/sh
# Optional maintainer task. Set LIBCLANG_PATH if libclang is not system-installed.
# The normal build uses the committed exact 1.1 bindings instead.
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
prefix=$("$root/scripts/build-ghostty.sh" "$@")
gen="$root/.tmp/ghostty-bindgen"
mkdir -p "$gen/src"
cat > "$gen/Cargo.toml" <<'TOML'
[package]
name="myterm-bindgen"
version="0.1.0"
edition="2024"
[dependencies]
bindgen={version="=0.73.2",default-features=false,features=["runtime"]}
TOML
cat > "$gen/src/main.rs" <<'RUST'
fn main() {
 let mut args = std::env::args().skip(1);
 let include = args.next().unwrap();
 let out = args.next().unwrap();
 let b=bindgen::Builder::default().header(format!("{include}/ghostty/vt.h"))
    .clang_arg(format!("-I{include}"))
    .allowlist_function("^ghostty_.*").allowlist_type("^Ghostty.*").allowlist_var("^GHOSTTY_.*")
    .prepend_enum_name(false).generate_comments(false).derive_default(true)
    .layout_tests(true).generate().expect("generate");
 b.write_to_file(out).unwrap();
}
RUST
CARGO_TARGET_DIR="$root/.tmp/bindgen-target" cargo run --manifest-path "$gen/Cargo.toml" "$@" -- "$prefix/include" "$root/src/ghostty_ffi.rs"
