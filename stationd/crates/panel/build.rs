//! Embeds the page, compressed once here rather than on every request.

use std::fs::File;
use std::io::{Write, copy};
use std::path::Path;

use flate2::Compression;
use flate2::write::GzEncoder;

const PAGE: &str = "../../ui/dist/index.html";

fn main() -> std::io::Result<()> {
    println!("cargo::rerun-if-changed={PAGE}");
    let out = std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR");
    let packed = File::create(Path::new(&out).join("index.html.gz"))?;
    let mut packed = GzEncoder::new(packed, Compression::best());
    copy(&mut File::open(PAGE)?, &mut packed)?;
    packed.finish()?.flush()
}
