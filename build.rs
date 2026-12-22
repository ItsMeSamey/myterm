use std::{env, fs, path::PathBuf};
fn main() {
    println!("cargo:rerun-if-env-changed=GHOSTTY_VT_PREFIX");
    println!("cargo:rerun-if-changed=.tmp/ghostty-prefix-path");
    let prefix = env::var_os("GHOSTTY_VT_PREFIX")
        .map(PathBuf::from)
        .or_else(|| {
            fs::read_to_string(".tmp/ghostty-prefix-path")
                .ok()
                .map(|s| PathBuf::from(s.trim()))
        })
        .expect("Build the pinned libghostty-vt via scripts/build-ghostty.sh or ./build.sh first");
    let lib = prefix.join("lib");
    assert!(
        lib.join("libghostty-vt.a").is_file(),
        "missing static libghostty-vt"
    );
    println!(
        "cargo:rerun-if-changed={}",
        lib.join("libghostty-vt.a").display()
    );
    println!("cargo:rustc-link-search=native={}", lib.display());
    println!("cargo:rustc-link-lib=static=ghostty-vt");
    println!("cargo:rustc-link-lib=zstd");
}
