//! Embeds the folders of `builtin/` as `(folder, [(file, text)])`.

use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};

fn entries(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .expect("a directory of builtin/")
        .map(|e| e.expect("an entry of builtin/"))
        .map(|e| (e.file_name().into_string().expect("a plain name"), e.path()))
        .collect();
    entries.sort();
    entries
}

fn main() {
    println!("cargo::rerun-if-changed=builtin");
    let root = Path::new(&std::env::var("CARGO_MANIFEST_DIR").expect("cargo")).join("builtin");
    let mut out = String::from("&[");
    for (folder, dir) in entries(&root) {
        write!(out, "({folder:?}, &[").expect("a string");
        for (file, path) in entries(&dir) {
            write!(out, "({file:?}, include_str!({path:?})),").expect("a string");
        }
        out.push_str("]),");
    }
    out.push(']');
    let to = Path::new(&std::env::var("OUT_DIR").expect("cargo")).join("builtin.rs");
    fs::write(to, out).expect("the list of built-in folders");
}
