//! Compiles the vendored libxkbcommon. Smithay's bindings ask for a library of that name, and
//! find this static one first.
#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("linux") {
        return;
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../vendor/libxkbcommon");
    println!("cargo:rerun-if-changed={}", root.display());
    let mut sources = Vec::new();
    c_files(&root, &mut sources);
    // A stable order keeps the archive reproducible.
    sources.sort();
    cc::Build::new()
        .files(sources)
        .includes(["generated", "src", "include", "."].map(|dir| root.join(dir)))
        .std("c11")
        .flag("-fno-strict-aliasing")
        .flag("-fvisibility=hidden")
        .warnings(false)
        .compile("xkbcommon");
    // The bindings do not say that the library is static. Zig, which links source updates, then
    // looks only for a shared one. This linker script has that name and leads to the archive.
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    std::fs::write(out.join("libxkbcommon.so"), "INPUT(libxkbcommon.a)\n")
        .expect("write the linker script for libxkbcommon");
}

fn c_files(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("list the vendored libxkbcommon") {
        let path = entry.expect("read the vendored libxkbcommon").path();
        if path.is_dir() {
            c_files(&path, found);
        } else if path.extension().is_some_and(|extension| extension == "c") {
            found.push(path);
        }
    }
}
