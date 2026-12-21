use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::process::Command;

/// Everything that decides what a backtest does. Docs, configs and results are left
/// out on purpose: committing those must not change the strategy version.
const CODE_PATHS: [&str; 5] = ["src", "build.rs", "Cargo.toml", "Cargo.lock", "../../shared"];

fn hash_file(path: &str) -> u64 {
    let content = std::fs::read_to_string(path).unwrap_or_default();
    let mut h = DefaultHasher::new();
    content.hash(&mut h);
    h.finish()
}

/// Output of a git command, or None when git or the repository is missing
/// (Docker builds and zip downloads have no `.git`).
fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Date and commit of the last change to the code, e.g. `2026-12-19-75035e8`, with
/// `-dirty` when the build contains edits that are not committed.
fn strategy_code_version() -> String {
    let with_paths = |args: &[&'static str]| git(&[args, &["--"], &CODE_PATHS].concat());
    match with_paths(&["log", "-1", "--abbrev=7", "--format=%cs-%h"]) {
        Some(commit) if !commit.is_empty() => {
            let clean = with_paths(&["status", "--porcelain"]).is_some_and(|s| s.is_empty());
            if clean { commit } else { format!("{commit}-dirty") }
        }
        _ => "unknown".to_string(),
    }
}

/// Version of a dependency as pinned in Cargo.lock.
fn locked_version(name: &str) -> Option<String> {
    let lock = std::fs::read_to_string("Cargo.lock").ok()?;
    let wanted = format!("name = \"{name}\"");
    let mut lines = lock.lines();
    lines.find(|line| *line == wanted)?;
    Some(lines.next()?.strip_prefix("version = \"")?.strip_suffix('"')?.to_string())
}

fn main() {
    let h1 = hash_file("src/historical_aggregator/profile.rs");
    let h2 = hash_file("src/historical_aggregator/session.rs");
    // FNV-style mix so a zero in either file still produces a distinct hash.
    let combined = h1 ^ h2.wrapping_mul(0x9e3779b97f4a7c15);
    println!("cargo:rustc-env=AGGREGATOR_FSM_HASH={combined:016x}");

    // Written into every backtest result, see `RunInfo` in backtest_runner.rs.
    println!("cargo:rustc-env=STRATEGY_CODE_VERSION={}", strategy_code_version());
    println!(
        "cargo:rustc-env=NAUTILUS_ENGINE_VERSION={}",
        locked_version("nautilus-backtest").unwrap_or_else(|| "unknown".to_string())
    );

    for path in CODE_PATHS {
        println!("cargo:rerun-if-changed={path}");
    }
    // Grows with every commit, so a build after committing drops the `-dirty`. Only when
    // it exists: cargo treats a missing file as changed and would rebuild every time.
    if let Some(log) = git(&["rev-parse", "--git-path", "logs/HEAD"]) {
        if std::path::Path::new(&log).exists() {
            println!("cargo:rerun-if-changed={log}");
        }
    }
}
