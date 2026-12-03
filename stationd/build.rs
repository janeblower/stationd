//! Embeds the built-in packages of `src/skills/builtin` as the manifests an
//! export would give: each `<name>.rhai` a package names is put in in place.

use std::fs;
use std::path::Path;

use serde_json::Value;

const PACKAGES: &str = "src/skills/builtin";

fn main() {
    println!("cargo::rerun-if-changed={PACKAGES}");
    let mut dirs: Vec<_> = fs::read_dir(PACKAGES)
        .expect("the built-in packages")
        .map(|e| e.expect("a package directory").path())
        .filter(|p| p.join("package.json").is_file())
        .collect();
    dirs.sort();
    let manifests: Vec<String> = dirs.iter().map(|dir| manifest(dir)).collect();
    let out = Path::new(&std::env::var("OUT_DIR").expect("OUT_DIR")).join("builtin_packages.rs");
    fs::write(out, format!("&{manifests:?}")).expect("the embedded packages");
}

fn manifest(dir: &Path) -> String {
    let path = dir.join("package.json");
    let text = fs::read_to_string(&path).expect("package.json");
    let mut package: Value =
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let tools = package["tools"].as_object_mut().into_iter().flatten();
    for (_, tool) in tools {
        if let Some(script) = tool.pointer_mut("/implementation/script") {
            inline(dir, script);
        }
    }
    if let Some(check) = package.pointer_mut("/builtin/connection/check") {
        inline(dir, check);
    }
    package.to_string()
}

fn inline(dir: &Path, script: &mut Value) {
    let Some(file) = script.as_str().filter(|f| f.ends_with(".rhai")) else {
        return;
    };
    let path = dir.join(file);
    let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    *script = Value::String(text);
}
