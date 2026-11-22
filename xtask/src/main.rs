//! `cargo xtask check` = fmt --check + clippy -D warnings + tests + dependency rule.
//! `cargo xtask record-fixture` snapshots a machine for collector tests.
//! `cargo xtask bench` guards the collector's tick time against a regression threshold.
use std::process::{exit, Command};

mod bench;
mod fixture;

const FORBIDDEN_IN_CORE: &[&str] = &[
    "slint", "rusqlite", "libc", "nix", "zbus", "winit", "btm-platform", "btm-store", "btm-ui", "btm-ipc", "tokio",
];

fn run(args: &[&str]) -> bool {
    println!("$ cargo {}", args.join(" "));
    Command::new("cargo").args(args).status().map(|s| s.success()).unwrap_or(false)
}

fn check_deps() -> bool {
    let text = match std::fs::read_to_string("crates/btm-core/Cargo.toml") {
        Ok(t) => t,
        Err(e) => {
            eprintln!("cannot read btm-core manifest: {e}");
            return false;
        }
    };
    let mut ok = true;
    let mut in_deps = false;
    for line in text.lines() {
        let l = line.trim();
        if l.starts_with('[') {
            in_deps = l.contains("dependencies");
            continue;
        }
        if in_deps {
            let name = l.split(['=', '.', ' ']).next().unwrap_or("");
            if FORBIDDEN_IN_CORE.contains(&name) {
                eprintln!("dependency rule violated: btm-core depends on `{name}`");
                ok = false;
            }
        }
    }
    println!("dependency rule: {}", if ok { "ok" } else { "FAILED" });
    ok
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().cloned().unwrap_or_else(|| "check".into());
    let ok = match cmd.as_str() {
        "check-deps" => check_deps(),
        "test" => run(&["test", "--workspace"]),
        "record-fixture" => fixture::run(&args[1..]),
        "bench" => bench::run(&args[1..]),
        "package" => Command::new("bash")
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/../packaging/package.sh"))
            .args(&args[1..])
            .status()
            .map(|s| s.success())
            .unwrap_or_else(|e| {
                eprintln!("Could not run packaging script: {e}");
                false
            }),
        "check" => {
            check_deps()
                && run(&["fmt", "--all", "--", "--check"])
                && run(&["clippy", "--workspace", "--all-targets", "--", "-D", "warnings"])
                && run(&["test", "--workspace"])
        }
        _ => {
            eprintln!("Usage: cargo xtask [check|check-deps|test|record-fixture|bench|package <deb|rpm|pacman|tar|all>]");
            false
        }
    };
    exit(if ok { 0 } else { 1 });
}
