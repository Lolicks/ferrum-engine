//! Build tooling for Ferrum games (Level 1, Phase 9 MVP).
//!
//! - [`ProjectConfig`]: parsed from a minimal `ferrum.toml`
//!   (`name`, `target`, `profile`, `assets`, `output` keys; defaults sane).
//! - [`plan_build`]: pure construction of the cargo command line for a
//!   target/profile (unit-testable without executing anything).
//! - [`cook_assets`]: imports every supported asset under the assets dir
//!   with `ferrum-assets` and writes cooked `FER1` files to the output dir;
//!   unsupported formats are reported as skipped, not silently dropped.
//! - [`run_build`]: cook, then execute the planned cargo command.

pub mod project;
pub use project::{
    GraphicsBackend, ProjectFile, TargetPlatform, Template, create_project,
    create_project_with_engine, init_ci, run_local_ci, validate_ci_project,
};

use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug)]
pub enum BuildError {
    Config(String),
    Io(String),
    Cook(String),
    CargoFailed(i32),
}

impl std::fmt::Display for BuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Config(m) => write!(f, "project config error: {m}"),
            Self::Io(m) => write!(f, "build io error: {m}"),
            Self::Cook(m) => write!(f, "asset cooking failed: {m}"),
            Self::CargoFailed(code) => write!(f, "cargo build failed with exit code {code}"),
        }
    }
}

impl std::error::Error for BuildError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildProfile {
    Debug,
    Development,
    Release,
}

impl BuildProfile {
    pub fn parse(s: &str) -> Result<Self, BuildError> {
        match s.to_ascii_lowercase().as_str() {
            "debug" => Ok(Self::Debug),
            "development" | "dev" => Ok(Self::Development),
            "release" => Ok(Self::Release),
            other => Err(BuildError::Config(format!(
                "unknown profile '{other}' (debug|development|release)"
            ))),
        }
    }

    /// cargo profile directory/name for this build profile.
    pub fn cargo_profile(self) -> &'static str {
        match self {
            BuildProfile::Debug => "debug",
            BuildProfile::Development | BuildProfile::Release => "release",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProjectConfig {
    pub name: String,
    pub target: String,
    pub profile: BuildProfile,
    pub assets_dir: PathBuf,
    pub output_dir: PathBuf,
}

fn host_target() -> String {
    let arch = std::env::consts::ARCH;
    match std::env::consts::OS {
        "windows" => format!("{arch}-pc-windows-msvc"),
        "macos" => format!("{arch}-apple-darwin"),
        _ => format!("{arch}-unknown-linux-gnu"),
    }
}

impl ProjectConfig {
    pub fn defaults(root: &Path) -> Self {
        Self {
            name: "game".to_string(),
            target: host_target(),
            profile: BuildProfile::Debug,
            assets_dir: root.join("assets"),
            output_dir: root.join("build"),
        }
    }

    /// Parse the minimal ferrum.toml subset (key = "value" lines).
    /// Unknown keys are ignored; `#` starts a comment.
    pub fn parse_toml(text: &str, root: &Path) -> Result<Self, BuildError> {
        let mut cfg = Self::defaults(root);
        for (lineno, raw) in text.lines().enumerate() {
            let line = raw.split('#').next().unwrap_or("").trim();
            if line.is_empty() || line.starts_with('[') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                return Err(BuildError::Config(format!(
                    "line {}: expected key = value",
                    lineno + 1
                )));
            };
            let key = key.trim();
            let value = value.trim().trim_matches('"');
            match key {
                "name" => cfg.name = value.to_string(),
                "target" if value.eq_ignore_ascii_case("auto") => cfg.target = host_target(),
                "target" => cfg.target = value.to_string(),
                "profile" => cfg.profile = BuildProfile::parse(value)?,
                "assets" => cfg.assets_dir = root.join(value),
                "output" => cfg.output_dir = root.join(value),
                _ => {}
            }
        }
        Ok(cfg)
    }

    pub fn load(root: &Path) -> Result<Self, BuildError> {
        let path = root.join("ferrum.toml");
        if !path.exists() {
            return Ok(Self::defaults(root));
        }
        let text = std::fs::read_to_string(&path)
            .map_err(|e| BuildError::Io(format!("{}: {e}", path.display())))?;
        Self::parse_toml(&text, root)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildCommand {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
}

impl BuildCommand {
    pub fn to_shell_string(&self) -> String {
        let mut s = self.program.clone();
        for arg in &self.args {
            s.push(' ');
            s.push_str(arg);
        }
        s
    }
}

/// Deployment platform for [`plan_platform_build`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    /// Host desktop target from [`ProjectConfig`].
    Desktop,
    WebAssembly,
    Android,
    Ios,
}

impl Platform {
    pub fn parse(s: &str) -> Result<Self, BuildError> {
        match s.to_ascii_lowercase().as_str() {
            "desktop" | "host" => Ok(Self::Desktop),
            "wasm" | "web" | "webassembly" => Ok(Self::WebAssembly),
            "android" => Ok(Self::Android),
            "ios" => Ok(Self::Ios),
            other => Err(BuildError::Config(format!(
                "unknown platform '{other}' (desktop|wasm|android|ios)"
            ))),
        }
    }

    /// Default Rust target triple for this platform.
    pub fn target_triple(self) -> &'static str {
        match self {
            Platform::Desktop => "", // from ProjectConfig
            Platform::WebAssembly => "wasm32-unknown-unknown",
            Platform::Android => "aarch64-linux-android",
            Platform::Ios => "aarch64-apple-ios",
        }
    }
}

/// Pure build-plan construction (no execution): cargo build for the
/// configured target/profile against the game manifest.
pub fn plan_build(config: &ProjectConfig, manifest_path: &Path) -> Vec<BuildCommand> {
    plan_platform_build(config, manifest_path, Platform::Desktop)
}

/// Build plan for a deployment [`Platform`] (still pure data — nothing
/// is executed here):
/// - Desktop: [`plan_build`] (config target/profile).
/// - WebAssembly: `cargo build --target wasm32-unknown-unknown`.
///   The game crate itself owns any `wasm-bindgen`/`trunk` web shell;
///   this plans the engine/game artifact build only.
/// - Android: `cargo ndk -t aarch64-linux-android build …`.
/// - iOS: `cargo build --target aarch64-apple-ios …` (the produced
///   `staticlib` slices are then packaged by
///   `platforms/ios/build-xcframework.sh` on macOS).
pub fn plan_platform_build(
    config: &ProjectConfig,
    manifest_path: &Path,
    platform: Platform,
) -> Vec<BuildCommand> {
    let cwd = manifest_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let manifest_name = manifest_path
        .file_name()
        .unwrap_or(manifest_path.as_os_str());
    let target = match platform {
        Platform::Desktop => &config.target,
        _ => platform.target_triple(),
    };
    let mut args = Vec::new();
    if platform == Platform::Android {
        args.extend(["ndk".into(), "-t".into(), target.into()]);
    }
    args.extend([
        "build".into(),
        "--target".into(),
        target.into(),
        "--manifest-path".into(),
        manifest_name.to_string_lossy().into_owned(),
    ]);
    if config.profile != BuildProfile::Debug {
        args.push("--release".into());
    }
    vec![BuildCommand {
        program: "cargo".into(),
        args,
        cwd: cwd.to_path_buf(),
    }]
}

#[derive(Debug, Default, Clone)]
pub struct CookReport {
    pub cooked: Vec<PathBuf>,
    pub skipped: Vec<PathBuf>,
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, out);
        } else if path.is_file() {
            out.push(path);
        }
    }
}

/// Import+cook every supported asset under `assets_dir` into
/// `<output_dir>/cooked/<stem>.fer1` (zlib-compressed).
pub fn cook_assets(config: &ProjectConfig) -> Result<CookReport, BuildError> {
    let mut report = CookReport::default();
    if !config.assets_dir.exists() {
        return Ok(report);
    }
    let cooked_dir = config.output_dir.join("cooked");
    std::fs::create_dir_all(&cooked_dir)
        .map_err(|e| BuildError::Io(format!("{}: {e}", cooked_dir.display())))?;
    let mut files = Vec::new();
    collect_files(&config.assets_dir, &mut files);
    files.sort();
    for path in files {
        match ferrum_assets::import_asset(&path) {
            Ok(asset) => {
                let stem = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("asset")
                    .to_string();
                let out_path = cooked_dir.join(format!("{stem}.fer1"));
                let bytes = ferrum_assets::cook(&asset, true);
                std::fs::write(&out_path, &bytes)
                    .map_err(|e| BuildError::Io(format!("{}: {e}", out_path.display())))?;
                report.cooked.push(out_path);
            }
            Err(ferrum_assets::AssetError::UnsupportedFormat(_)) => {
                report.skipped.push(path);
            }
            Err(e) => {
                return Err(BuildError::Cook(format!("{}: {e}", path.display())));
            }
        }
    }
    Ok(report)
}

#[derive(Debug)]
pub struct BuildReport {
    pub cooked: CookReport,
    pub commands: Vec<BuildCommand>,
}

/// Full build: cook assets, then run the planned cargo command.
pub fn run_build(config: &ProjectConfig, manifest_path: &Path) -> Result<BuildReport, BuildError> {
    let cooked = cook_assets(config)?;
    let commands = plan_build(config, manifest_path);
    for cmd in &commands {
        let status = Command::new(&cmd.program)
            .args(&cmd.args)
            .current_dir(&cmd.cwd)
            .status()
            .map_err(|e| BuildError::Io(format!("failed to run {}: {e}", cmd.program)))?;
        if !status.success() {
            return Err(BuildError::CargoFailed(status.code().unwrap_or(-1)));
        }
    }
    Ok(BuildReport { cooked, commands })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_parse_and_defaults() {
        let root = Path::new("/tmp/proj");
        let cfg = ProjectConfig::parse_toml(
            "# коммент\nname = \"demo\"\ntarget = \"aarch64-apple-darwin\"\nprofile = \"release\"\nassets = \"src_assets\"\nunknown_key = \"x\"\n",
            root,
        )
        .unwrap();
        assert_eq!(cfg.name, "demo");
        assert_eq!(cfg.target, "aarch64-apple-darwin");
        assert_eq!(cfg.profile, BuildProfile::Release);
        assert_eq!(cfg.assets_dir, root.join("src_assets"));
        assert_eq!(cfg.output_dir, root.join("build"));
        assert!(ProjectConfig::parse_toml("not a kv line", root).is_err());
        assert!(BuildProfile::parse("turbo").is_err());
    }

    #[test]
    fn plan_contains_target_and_release_flag() {
        let root = Path::new("/tmp/proj");
        let cfg = ProjectConfig::parse_toml(
            "profile = \"release\"\ntarget = \"x86_64-pc-windows-msvc\"\n",
            root,
        )
        .unwrap();
        let plan = plan_build(&cfg, &root.join("Cargo.toml"));
        assert_eq!(plan.len(), 1);
        let shell = plan[0].to_shell_string();
        assert!(shell.contains("cargo build"), "{shell}");
        assert!(shell.contains("--target x86_64-pc-windows-msvc"));
        assert!(shell.contains("--release"));
        let dbg = ProjectConfig::defaults(root);
        assert!(
            !plan_build(&dbg, &root.join("Cargo.toml"))[0]
                .to_shell_string()
                .contains("--release")
        );
    }

    #[test]
    fn build_plan_resolves_relative_manifest_from_its_working_directory() {
        let root = Path::new("projects/my game");
        let config = ProjectConfig::parse_toml("[platform]\ntarget = \"auto\"", root).unwrap();
        assert_eq!(config.target, host_target());

        let commands = plan_build(&config, &root.join("Cargo.toml"));
        assert_eq!(commands[0].cwd, root);
        assert!(
            commands[0]
                .args
                .ends_with(&["--manifest-path".into(), "Cargo.toml".into()])
        );
        assert_eq!(
            plan_build(&config, Path::new("Cargo.toml"))[0].cwd,
            Path::new(".")
        );
    }

    #[test]
    fn platform_plans_wasm_android_ios() {
        let root = Path::new("/tmp/proj");
        let manifest = root.join("Cargo.toml");
        let cfg = ProjectConfig {
            profile: BuildProfile::Release,
            ..ProjectConfig::defaults(root)
        };
        let wasm = plan_platform_build(&cfg, &manifest, Platform::WebAssembly);
        let shell = wasm[0].to_shell_string();
        assert!(shell.contains("--target wasm32-unknown-unknown"), "{shell}");
        assert!(shell.contains("--release"));

        let android = plan_platform_build(&cfg, &manifest, Platform::Android);
        let shell = android[0].to_shell_string();
        assert!(
            shell.contains("cargo ndk -t aarch64-linux-android build"),
            "{shell}"
        );
        assert!(shell.contains("--target aarch64-linux-android"));

        let ios = plan_platform_build(&cfg, &manifest, Platform::Ios);
        assert!(
            ios[0]
                .to_shell_string()
                .contains("--target aarch64-apple-ios")
        );

        let desktop = plan_platform_build(&cfg, &manifest, Platform::Desktop);
        assert_eq!(desktop, plan_build(&cfg, &manifest));

        assert_eq!(Platform::parse("WASM").unwrap(), Platform::WebAssembly);
        assert_eq!(Platform::parse("web").unwrap(), Platform::WebAssembly);
        assert!(Platform::parse("toaster").is_err());
    }

    #[test]
    fn cook_assets_imports_and_skips() {
        let root = std::env::temp_dir().join(format!("ferrum_build_test_{}", std::process::id()));
        let assets = root.join("assets");
        std::fs::create_dir_all(&assets).unwrap();
        std::fs::write(
            assets.join("tri.obj"),
            "v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n",
        )
        .unwrap();
        // Unsupported image type (99) in an 18-byte TGA header: the
        // importer reports UnsupportedFormat and cooking skips the file.
        // (A corrupt .gltf would be a Decode error instead: text glTF
        // is a supported format now.)
        let mut tga = vec![0u8; 18];
        tga[2] = 99; // image type
        tga[12] = 1; // width = 1 (zero dimensions are a Decode error first)
        tga[14] = 1; // height = 1
        std::fs::write(assets.join("notes.tga"), &tga).unwrap();
        let cfg = ProjectConfig {
            assets_dir: assets.clone(),
            output_dir: root.join("out"),
            ..ProjectConfig::defaults(&root)
        };
        let report = cook_assets(&cfg).unwrap();
        assert_eq!(report.cooked.len(), 1);
        assert_eq!(report.skipped.len(), 1);
        let cooked_path = cfg.output_dir.join("cooked/tri.fer1");
        let bytes = std::fs::read(&cooked_path).unwrap();
        let (kind, asset) = ferrum_assets::decode_cooked(&bytes).unwrap();
        assert_eq!(kind, ferrum_assets::AssetKind::Mesh);
        assert!(matches!(asset, ferrum_assets::LoadedAsset::Mesh(_)));
        let _ = std::fs::remove_dir_all(&root);
    }
}
