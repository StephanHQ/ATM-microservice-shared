// shared/indicators_core/build.rs
use std::env;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

fn main() {
    // Let rustc know about the rust_analyzer cfg to silence "unexpected cfg" warn
    println!("cargo:rustc-check-cfg=cfg(rust_analyzer)");

    let src_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("src");

    // Files/dirs to skip from auto-loading (plumbing & bins, not indicators).
    let exclude = [
        "mod.rs",
        "prelude.rs",
        "indicator.rs",
        "candle_view.rs",
        "trade_view.rs", // Excluded because it is explicitly defined in mod.rs
        "specs.rs",
        "key_format.rs",
        "bin", // any binaries
    ];

    let mut modules: Vec<String> = Vec::new();

    if let Ok(read_dir) = fs::read_dir(&src_dir) {
        for entry in read_dir.flatten() {
            let p = entry.path();
            let name = p.file_name().unwrap().to_string_lossy().into_owned();

            // Exclude plumbing & bin dir
            if exclude.iter().any(|e| *e == name) {
                continue;
            }

            if p.is_dir() {
                // support nested indicator modules with src/foo/mod.rs
                if p.join("mod.rs").exists() {
                    modules.push(name);
                }
                continue;
            }

            if p.extension().map(|e| e == "rs").unwrap_or(false) {
                let stem = p.file_stem().unwrap().to_string_lossy().into_owned();
                modules.push(stem);
            }
        }
    }

    modules.sort();
    modules.dedup();

    let out = env::var("OUT_DIR").unwrap();
    let gen_path = Path::new(&out).join("generated_indicators.rs");
    let mut f = fs::File::create(&gen_path).expect("create generated_indicators.rs");

    for m in &modules {
        // Prefer src/<m>/mod.rs if present, else src/<m>.rs
        let candidate_dir = src_dir.join(m).join("mod.rs");
        let file_path = if candidate_dir.exists() {
            candidate_dir
        } else {
            src_dir.join(format!("{m}.rs"))
        };

        // Absolute path so resolution does not depend on OUT_DIR
        writeln!(
            f,
            "#[path = \"{}\"] pub mod {};",
            file_path.display(),
            m
        )
        .unwrap();
    }

    // Re-run if anything under src/ changes
    println!("cargo:rerun-if-changed=src");
}