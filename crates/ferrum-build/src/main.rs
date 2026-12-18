//! `ferrum-build` CLI: `build` (cook + cargo), `cook` (assets only),
//! `plan` (print the build plan without running it), and project
//! tooling: `new`, `init`, `ci`, `engine`, `doctor`.
//!
//! Usage:
//!   ferrum-build build [--manifest-path Cargo.toml] [--release|--profile debug|development|release] [--target TRIPLE]
//!   ferrum-build cook  [--manifest-path Cargo.toml]
//!   ferrum-build plan  [--platform desktop|wasm|android|ios] [--manifest-path Cargo.toml]
//!   ferrum-build new <dir> [--name N] [--template 2d|3d|cross-platform] [--modules] [--engine TAG_OR_SHA] [--engine-path PATH]
//!   ferrum-build init  [--dir PATH]
//!   ferrum-build ci <init|validate|run|status> [--dir PATH]
//!   ferrum-build engine <status|verify> [--dir PATH]
//!   ferrum-build doctor [--dir PATH]
//!
//! Project root is the manifest's directory; `ferrum.toml` there is
//! honoured when present (see `ferrum_build::ProjectConfig`).

use std::path::PathBuf;
use std::process::ExitCode;

use ferrum_build::{
    BuildProfile, Platform, ProjectConfig, ProjectFile, Template, cook_assets, init_ci, plan_build,
    plan_platform_build, run_build, run_local_ci, validate_ci_project,
};

fn project_command(command: &str, args: &[String]) -> ExitCode {
    // --dir PATH (defaults to the current directory)
    let mut dir = PathBuf::from(".");
    let mut template = Template::CrossPlatform;
    let mut name: Option<String> = None;
    let mut modules = false;
    let mut explicit_ref = false;
    let mut engine_ref = option_env!("FERRUM_SDK_REV")
        .unwrap_or("v2.3.1")
        .to_string();
    let mut engine_path: Option<PathBuf> = None;
    let mut positional: Vec<String> = Vec::new();
    let mut sub = String::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--modules" if command == "new" => modules = true,
            "--dir" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    dir = PathBuf::from(v);
                }
            }
            "--template" => {
                i += 1;
                match args.get(i).and_then(|v| Template::parse(v).ok()) {
                    Some(t) => template = t,
                    None => {
                        eprintln!(
                            "ferrum-build: unknown template '{}'",
                            args.get(i).cloned().unwrap_or_default()
                        );
                        return ExitCode::from(2);
                    }
                }
            }
            "--name" => {
                i += 1;
                name = args.get(i).cloned();
            }
            "--engine" => {
                i += 1;
                if let Some(v) = args.get(i) {
                    explicit_ref = true;
                    engine_ref = v.clone();
                }
            }
            "--engine-path" => {
                i += 1;
                engine_path = args.get(i).map(PathBuf::from);
            }
            other if other.starts_with('-') => {
                eprintln!("ferrum-build: unknown argument '{other}'");
                return ExitCode::from(2);
            }
            other => {
                if positional.is_empty() && matches!(command, "new" | "ci" | "engine") {
                    if command == "new" {
                        dir = PathBuf::from(other);
                    } else {
                        sub = other.to_string();
                    }
                }
                positional.push(other.to_string());
            }
        }
        i += 1;
    }

    let result: Result<(), String> = match command {
        "new" => {
            if modules && !explicit_ref && option_env!("FERRUM_SDK_REV").is_none() {
                let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
                if engine_path.is_none() && root.join("crates/ferrum-game/Cargo.toml").is_file() {
                    engine_path = Some(root);
                }
                if engine_path.is_none() {
                    eprintln!("choose --engine SHA or --engine-path for a modular project");
                    return ExitCode::from(2);
                }
            }
            let project_name = name.unwrap_or_else(|| {
                dir.file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("game")
                    .to_string()
            });
            ferrum_build::project::create_project_configured(
                &dir,
                &project_name,
                template,
                &engine_ref,
                engine_path.as_deref(),
                modules,
            )
            .map(|files| {
                println!("created {} file(s) in {}", files.len(), dir.display());
                println!("next: cd {} && cargo run", dir.display());
            })
            .map_err(|e| e.to_string())
        }
        "init" => init_ci(&dir)
            .map(|p| println!("wrote {}", p.display()))
            .map_err(|e| e.to_string()),
        "ci" => match sub.as_str() {
            "init" => init_ci(&dir)
                .map(|p| println!("wrote {}", p.display()))
                .map_err(|e| e.to_string()),
            "validate" => {
                let problems = validate_ci_project(&dir);
                if problems.is_empty() {
                    println!("CI project validation: OK");
                    Ok(())
                } else {
                    for p in &problems {
                        eprintln!("  problem: {p}");
                    }
                    Err(format!("{} problem(s) found", problems.len()))
                }
            }
            "run" => run_local_ci(&dir)
                .map_err(|e| e.to_string())
                .and_then(|failed| {
                    if failed.is_empty() {
                        println!("local CI: all checks passed");
                        Ok(())
                    } else {
                        for f in &failed {
                            eprintln!("  failed: {f}");
                        }
                        Err(format!("{} check(s) failed", failed.len()))
                    }
                }),
            "status" => match ProjectFile::load(&dir) {
                Ok(cfg) => {
                    println!("project:  {}", cfg.name);
                    println!("target:   {}", cfg.target.as_str());
                    match cfg.resolve_backend() {
                        Ok(b) => println!("backend:  {}", b.as_str()),
                        Err(e) => println!("backend:  INVALID ({e})"),
                    }
                    println!(
                        "workflow: {}",
                        if dir.join(".github/workflows").is_dir() {
                            "installed"
                        } else {
                            "missing (run `ferrum-build ci init`)"
                        }
                    );
                    Ok(())
                }
                Err(e) => Err(e.to_string()),
            },
            other => Err(format!(
                "unknown ci command '{other}' (init|validate|run|status)"
            )),
        },
        "engine" => match ProjectFile::load(&dir) {
            Ok(cfg) => match sub.as_str() {
                "status" | "" => {
                    println!("engine_version: {}", cfg.engine_version);
                    println!("project:        {} {}", cfg.name, cfg.version);
                    Ok(())
                }
                "verify" => {
                    if cfg.engine_version.is_empty() {
                        Err("engine_version is not pinned in ferrum.toml".to_string())
                    } else {
                        println!(
                            "engine pin {} accepted; check compatibility with `ferrum-build ci validate`",
                            cfg.engine_version
                        );
                        Ok(())
                    }
                }
                other => Err(format!("unknown engine command '{other}' (status|verify)")),
            },
            Err(e) => Err(e.to_string()),
        },
        "doctor" => match ProjectFile::load(&dir) {
            Ok(cfg) => {
                println!("ferrum.toml: OK ({})", cfg.name);
                match cfg.resolve_backend() {
                    Ok(b) => println!(
                        "backend:      {} (valid for {})",
                        b.as_str(),
                        cfg.target.as_str()
                    ),
                    Err(e) => eprintln!("backend:      {e}"),
                }
                println!(
                    "cargo:        {}",
                    std::process::Command::new("cargo")
                        .arg("--version")
                        .output()
                        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                        .unwrap_or_else(|_| "not found".into())
                );
                let problems = validate_ci_project(&dir);
                for p in &problems {
                    eprintln!("  warning: {p}");
                }
                Ok(())
            }
            Err(e) => Err(e.to_string()),
        },
        _ => Err(format!("unknown project command '{command}'")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ferrum-build: {e}");
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let command = args.get(1).map(|s| s.as_str()).unwrap_or("build");
    if matches!(command, "new" | "init" | "ci" | "engine" | "doctor") {
        return project_command(command, &args[2..]);
    }
    if !matches!(command, "build" | "cook" | "plan") {
        eprintln!("usage: ferrum-build <build|cook|plan|new|init|ci|engine|doctor> [options]");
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
