//! `ferrum-build` CLI: `build` (cook + cargo), `cook` (assets only),
//! or `plan` (print the build plan for a platform without running it).
//!
//! Usage:
//!   ferrum-build build [--manifest-path Cargo.toml] [--release|--profile debug|development|release] [--target TRIPLE]
//!   ferrum-build cook  [--manifest-path Cargo.toml]
//!   ferrum-build plan  [--platform desktop|wasm|android|ios] [--manifest-path Cargo.toml]
//!
//! Project root is the manifest's directory; `ferrum.toml` there is
//! honoured when present (see `ferrum_build::ProjectConfig`).

use std::path::PathBuf;
use std::process::ExitCode;

use ferrum_build::{
    BuildProfile, Platform, ProjectConfig, cook_assets, plan_build, plan_platform_build, run_build,
};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let command = args.get(1).map(|s| s.as_str()).unwrap_or("build");
    if !matches!(command, "build" | "cook" | "plan") {
        eprintln!(
            "usage: ferrum-build <build|cook|plan> [--manifest-path PATH] [--release] [--profile P] [--target T] [--platform desktop|wasm|android|ios]"
        );
        return ExitCode::from(2);
    }
    let mut manifest = PathBuf::from("Cargo.toml");
    let mut profile_override: Option<BuildProfile> = None;
    let mut target_override: Option<String> = None;
    let mut platform = Platform::Desktop;
    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--manifest-path" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    manifest = PathBuf::from(v);
                }
            }
            "--release" => profile_override = Some(BuildProfile::Release),
            "--profile" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    match BuildProfile::parse(v) {
                        Ok(p) => profile_override = Some(p),
                        Err(e) => {
                            eprintln!("ferrum-build: {e}");
                            return ExitCode::FAILURE;
                        }
                    }
                }
            }
            "--target" => {
                i += 1;
                target_override = args.get(i).cloned();
            }
            "--platform" => {
                i += 1;
                match args.get(i).and_then(|v| Platform::parse(v).ok()) {
                    Some(p) => platform = p,
                    None => {
                        eprintln!(
                            "ferrum-build: unknown platform '{}'",
                            args.get(i).cloned().unwrap_or_default()
                        );
                        return ExitCode::from(2);
                    }
                }
            }
            other => {
                eprintln!("ferrum-build: unknown argument '{other}'");
                return ExitCode::from(2);
            }
        }
        i += 1;
    }

    let root = manifest
        .parent()
        .map(|p| p.to_path_buf())
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| PathBuf::from("."));
    let mut config = match ProjectConfig::load(&root) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("ferrum-build: {e}");
            return ExitCode::FAILURE;
        }
    };
    if let Some(p) = profile_override {
        config.profile = p;
    }
    if let Some(t) = target_override {
        config.target = t;
    }

    let result = if command == "plan" {
        let plan = plan_platform_build(&config, &manifest, platform);
        for cmd in &plan {
            println!("+ {}", cmd.to_shell_string());
        }
        Ok(())
    } else if command == "cook" {
        cook_assets(&config).map(|report| {
            println!(
                "cooked {} asset(s), skipped {} unsupported",
                report.cooked.len(),
                report.skipped.len()
            );
            for f in &report.cooked {
                println!("  cooked: {}", f.display());
            }
            for f in &report.skipped {
                println!("  skipped (unsupported format): {}", f.display());
            }
        })
    } else {
        let plan = plan_build(&config, &manifest);
        for cmd in &plan {
            println!("+ {}", cmd.to_shell_string());
        }
        run_build(&config, &manifest).map(|report| {
            println!(
                "build ok: cooked {} asset(s), skipped {} unsupported",
                report.cooked.cooked.len(),
                report.cooked.skipped.len()
            );
        })
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ferrum-build: {e}");
            ExitCode::FAILURE
        }
    }
}
