//! Project-level tooling (spec §28.15/§28.19): sectioned `ferrum.toml`,
//! graphics backend selection, game project scaffolding and CI helpers.

use std::path::{Path, PathBuf};

use crate::{BuildError, BuildProfile};

/// Graphics backends supported by the engine (spec §1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphicsBackend {
    Dx12,
    Dx11,
    Metal,
    Null,
}

impl GraphicsBackend {
    pub fn parse(s: &str) -> Result<Self, BuildError> {
        match s.to_ascii_lowercase().as_str() {
            "dx12" => Ok(Self::Dx12),
            "dx11" => Ok(Self::Dx11),
            "metal" => Ok(Self::Metal),
            "null" => Ok(Self::Null),
            other => Err(BuildError::Config(format!(
                "unknown graphics backend '{other}' (dx12|dx11|metal|null|auto)"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dx12 => "dx12",
            Self::Dx11 => "dx11",
            Self::Metal => "metal",
            Self::Null => "null",
        }
    }

    /// Whether this backend is valid for the target platform (spec §3.3).
    pub fn valid_for(self, platform: TargetPlatform) -> bool {
        match platform {
            TargetPlatform::Windows => matches!(self, Self::Dx12 | Self::Dx11 | Self::Null),
            TargetPlatform::Ios | TargetPlatform::IpadOs => {
                matches!(self, Self::Metal | Self::Null)
            }
            TargetPlatform::Headless => self == Self::Null,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetPlatform {
    Windows,
    Ios,
    IpadOs,
    Headless,
}

impl TargetPlatform {
    pub fn parse(s: &str) -> Result<Self, BuildError> {
        match s.to_ascii_lowercase().as_str() {
            "windows" => Ok(Self::Windows),
            "ios" => Ok(Self::Ios),
            "ipados" | "ipad" => Ok(Self::IpadOs),
            "headless" | "null" => Ok(Self::Headless),
            other => Err(BuildError::Config(format!(
                "unsupported platform '{other}' (windows|ios|ipados|headless)"
            ))),
        }
    }

    /// Host platform, or Windows for unknown hosts (the primary dev OS).
    pub fn host() -> Self {
        match std::env::consts::OS {
            "ios" => Self::Ios,
            "macos" | "linux" | "windows" => Self::Windows,
            _ => Self::Windows,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Windows => "windows",
            Self::Ios => "ios",
            Self::IpadOs => "ipados",
            Self::Headless => "headless",
        }
    }
}

/// Sectioned project configuration (`ferrum.toml`).
#[derive(Debug, Clone)]
pub struct ProjectFile {
    pub name: String,
    pub version: String,
    pub engine_version: String,
    pub bundle_identifier: String,
    pub target: TargetPlatform,
    pub backend: Option<GraphicsBackend>,
    pub profile: BuildProfile,
    pub entry_scene: PathBuf,
    pub width: u32,
    pub height: u32,
}

impl Default for ProjectFile {
    fn default() -> Self {
        Self {
            name: "game".to_string(),
            version: "0.1.0".to_string(),
            engine_version: "2.0.0".to_string(),
            bundle_identifier: "com.example.game".to_string(),
            target: TargetPlatform::host(),
            backend: None,
            profile: BuildProfile::Release,
            entry_scene: PathBuf::from("scenes/main.json"),
            width: 1280,
            height: 720,
        }
    }
}

impl ProjectFile {
    /// Parse the sectioned format. Unknown keys are ignored; invalid
    /// values (bad backend, bad platform) are hard errors.
    pub fn parse(text: &str) -> Result<Self, BuildError> {
        let mut cfg = Self::default();
        let mut section = String::new();
        for (lineno, raw) in text.lines().enumerate() {
            let line = raw.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                section = line[1..line.len() - 1].trim().to_ascii_lowercase();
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
            match (section.as_str(), key) {
                ("project", "name") => cfg.name = value.to_string(),
                ("project", "version") => cfg.version = value.to_string(),
                ("project", "engine_version") => cfg.engine_version = value.to_string(),
                ("project", "bundle_identifier") => cfg.bundle_identifier = value.to_string(),
                ("platform", "target") => {
                    if value != "auto" {
                        cfg.target = TargetPlatform::parse(value)?;
                    }
                }
                ("graphics", "backend") => {
                    cfg.backend = if value == "auto" {
                        None
                    } else {
                        Some(GraphicsBackend::parse(value)?)
                    };
                }
                ("build", "profile") => cfg.profile = BuildProfile::parse(value)?,
                ("build", "entry_scene") => cfg.entry_scene = PathBuf::from(value),
                ("app", "width") => {
                    cfg.width = value.parse().map_err(|_| {
                        BuildError::Config(format!("line {}: bad width", lineno + 1))
                    })?
                }
                ("app", "height") => {
                    cfg.height = value.parse().map_err(|_| {
                        BuildError::Config(format!("line {}: bad height", lineno + 1))
                    })?
                }
                _ => {}
            }
        }
        Ok(cfg)
    }

    pub fn load(root: &Path) -> Result<Self, BuildError> {
        let path = root.join("ferrum.toml");
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(&path)
            .map_err(|e| BuildError::Io(format!("{}: {e}", path.display())))?;
        Self::parse(&text)
    }

    /// Resolve the configured backend: explicit choice, or `auto` rules
    /// (dx12 on Windows, metal on iOS, null when headless). An explicit
    /// backend invalid for the target is an error, not a silent fallback.
    pub fn resolve_backend(&self) -> Result<GraphicsBackend, BuildError> {
        let chosen = match (self.backend, self.target) {
            (Some(b), target) => {
                if !b.valid_for(target) {
                    return Err(BuildError::Config(format!(
                        "backend '{}' is not valid for target '{}'",
                        b.as_str(),
                        target.as_str()
                    )));
                }
                b
            }
            (None, TargetPlatform::Windows) => GraphicsBackend::Dx12,
            (None, TargetPlatform::Ios | TargetPlatform::IpadOs) => GraphicsBackend::Metal,
            (None, TargetPlatform::Headless) => GraphicsBackend::Null,
        };
        Ok(chosen)
    }
}

// ---------------------------------------------------------------------------
// Project scaffolding
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Template {
    /// Minimal 2D scene.
    TwoD,
    /// Minimal 3D scene.
    ThreeD,
    /// 2D + 3D + touch input, cross-platform.
    CrossPlatform,
}

impl Template {
    pub fn parse(s: &str) -> Result<Self, BuildError> {
        match s.to_ascii_lowercase().as_str() {
            "2d" => Ok(Self::TwoD),
            "3d" => Ok(Self::ThreeD),
            "cross-platform" | "cross" => Ok(Self::CrossPlatform),
            other => Err(BuildError::Config(format!(
                "unknown template '{other}' (2d|3d|cross-platform)"
            ))),
        }
    }
}

/// Scaffold a new game project at `dir`. Refuses to overwrite an
/// existing non-empty directory.
pub fn create_project(
    dir: &Path,
    name: &str,
    template: Template,
    engine_ref: &str,
) -> Result<Vec<PathBuf>, BuildError> {
    create_project_with_engine(dir, name, template, engine_ref, None)
}

/// Like [`create_project`], but when `engine_path` is given the generated
/// `Cargo.toml` depends on a local engine checkout (path dependencies)
/// instead of the pinned git tag — the supported Windows-first setup:
/// the game runs on the DX11/DX12 backends or the CPU software renderer
/// with no Vulkan/OpenGL involved.
pub fn create_project_with_engine(
    dir: &Path,
    name: &str,
    template: Template,
    engine_ref: &str,
    engine_path: Option<&Path>,
) -> Result<Vec<PathBuf>, BuildError> {
    create_project_configured(dir, name, template, engine_ref, engine_path, false)
}

/// Generate either the classic callback project or the modular game runtime.
pub fn create_project_configured(
    dir: &Path,
    name: &str,
    template: Template,
    engine_ref: &str,
    engine_path: Option<&Path>,
    modules: bool,
) -> Result<Vec<PathBuf>, BuildError> {
    let engine_root: Option<PathBuf> = match engine_path {
        Some(p) if p.is_absolute() => Some(p.to_path_buf()),
        Some(p) => Some(
            std::env::current_dir()
                .map_err(|e| BuildError::Io(format!("current_dir: {e}")))?
                .join(p),
        ),
        None => None,
    };
    if dir.exists() {
        let non_empty = std::fs::read_dir(dir)
            .map(|mut it| it.next().is_some())
            .unwrap_or(true);
        if non_empty {
            return Err(BuildError::Io(format!(
                "{} already exists and is not empty",
                dir.display()
            )));
        }
    }
    let crate_name = name.replace(' ', "_");
    let mut written = Vec::new();
    let mut write = |rel: &str, content: String| -> Result<(), BuildError> {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| BuildError::Io(format!("{}: {e}", parent.display())))?;
        }
        std::fs::write(&path, content)
            .map_err(|e| BuildError::Io(format!("{}: {e}", path.display())))?;
        written.push(path);
        Ok(())
    };

    let mut dep_crates = vec!["ferrum-app", "ferrum-core", "ferrum-input", "ferrum-render"];
    if modules {
        dep_crates.push("ferrum-game");
    }
    let selector = if engine_ref.len() == 40 && engine_ref.bytes().all(|b| b.is_ascii_hexdigit()) {
        "rev"
    } else {
        "tag"
    };
    let dep_lines: Vec<String> = match &engine_root {
        Some(root) => {
            let root = root.display().to_string().replace('\\', "/");
            dep_crates
                .iter()
                .map(|c| format!("{c} = {{ path = \"{root}/crates/{c}\" }}"))
                .collect()
        }
        None => dep_crates
            .iter()
            .map(|c| {
                format!("{c} = {{ git = \"https://github.com/Lolicks/ferrum-engine\", {selector} = \"{engine_ref}\" }}")
            })
            .collect(),
    };
    let engine_version = if engine_root.is_some() {
        "local".to_string()
    } else {
        engine_ref.to_string()
    };
    write(
        "Cargo.toml",
        format!(
            "[package]\nname = \"{crate_name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\nrust-version = \"1.85\"\n\n[workspace]\n\n[dependencies]\n{}\n\n[profile.release]\nlto = \"fat\"\ncodegen-units = 1\n",
            dep_lines.join("\n")
        ),
    )?;
    let scene = match template {
        Template::TwoD => "scenes/main.json",
        Template::ThreeD | Template::CrossPlatform => "scenes/main.json",
    };
    write(
        "ferrum.toml",
        format!(
            "[project]\nname = \"{name}\"\nversion = \"0.1.0\"\nengine_version = \"{engine_version}\"\n\
             bundle_identifier = \"com.example.{crate_name}\"\n\n[platform]\ntarget = \"auto\"\n\n\
             [graphics]\nbackend = \"auto\"\n\n[assets]\ndirectories = [\"assets\"]\n\
             shader_directories = [\"shaders\"]\nfont_directories = [\"fonts\"]\nscene_directories = [\"scenes\"]\n\n\
             [build]\nprofile = \"release\"\nentry_scene = \"{scene}\"\n\n[app]\ntitle = \"{name}\"\nwidth = 1280\nheight = 720\n"
        ),
    )?;
    let demo = match template {
        Template::TwoD => "//! 2D demo: sprites, camera and a HUD label.\n",
        Template::ThreeD => "//! 3D demo: a GLB model, a camera and a directional light.\n",
        Template::CrossPlatform => {
            "//! Cross-platform demo: shared 2D/3D logic, keyboard and touch input.\n"
        }
    };
    let mut main_rs = demo.to_string();
    main_rs.push_str(
        r#"mod game;

use ferrum_app::{App, AppConfig};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let frames = ferrum_app::parse_target_frames();
    let config = AppConfig::new(env!("CARGO_PKG_NAME"), 800, 600)
        .with_software_renderer()
        .with_frames(frames);
    let mut game = game::Game::new();
    App::new(config, move |frame| game.draw(frame)).run()?;
    Ok(())
}
"#,
    );
    if modules {
        main_rs = include_str!("modular.rs.in").to_owned();
    }
    write("src/main.rs", main_rs)?;
    let classic = r#"use ferrum_app::Frame;
use ferrum_core::math::Mat4;
use ferrum_input::KeyCode;
use ferrum_render::{
    Camera3D, DrawState, LightSample, Mesh, MeshDraw, MeshVertex, Shading, Texture,
};

/// Axis-aligned cube mesh centered at the origin.
fn cube_mesh(half: f32) -> Mesh {
    let mut vertices = Vec::with_capacity(24);
    let mut indices = Vec::with_capacity(36);
    let faces: [([f32; 3], [[f32; 3]; 4]); 6] = [
        (
            [0.0, 0.0, -1.0],
            [
                [-1.0, -1.0, -1.0],
                [1.0, -1.0, -1.0],
                [1.0, 1.0, -1.0],
                [-1.0, 1.0, -1.0],
            ],
        ),
        (
            [0.0, 0.0, 1.0],
            [
                [-1.0, -1.0, 1.0],
                [1.0, -1.0, 1.0],
                [1.0, 1.0, 1.0],
                [-1.0, 1.0, 1.0],
            ],
        ),
        (
            [-1.0, 0.0, 0.0],
            [
                [-1.0, -1.0, -1.0],
                [-1.0, -1.0, 1.0],
                [-1.0, 1.0, 1.0],
                [-1.0, 1.0, -1.0],
            ],
        ),
        (
            [1.0, 0.0, 0.0],
            [
                [1.0, -1.0, -1.0],
                [1.0, -1.0, 1.0],
                [1.0, 1.0, 1.0],
                [-1.0, 1.0, 1.0],
            ],
        ),
        (
            [0.0, -1.0, 0.0],
            [
                [-1.0, -1.0, -1.0],
                [1.0, -1.0, -1.0],
                [1.0, 1.0, -1.0],
                [-1.0, -1.0, 1.0],
            ],
        ),
        (
            [0.0, 1.0, 0.0],
            [
                [-1.0, 1.0, -1.0],
                [1.0, 1.0, -1.0],
                [1.0, 1.0, 1.0],
                [-1.0, 1.0, 1.0],
            ],
        ),
    ];
    for (normal, corners) in faces {
        let base = vertices.len() as u32;
        for corner in corners {
            vertices.push(MeshVertex::new(
                [corner[0] * half, corner[1] * half, corner[2] * half],
                normal,
                [0.0, 0.0],
            ));
        }
        indices.extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    Mesh::new(vertices, indices)
}

pub struct Game {
    mesh: Mesh,
    texture: Texture,
    angle: f32,
}

impl Game {
    pub fn new() -> Self {
        Self {
            mesh: cube_mesh(1.0),
            texture: Texture::solid(4, 4, [200, 120, 60, 255]),
            angle: 0.0,
        }
    }

    /// One frame: update from input, then draw into the frame the app owns.
    pub fn draw(&mut self, frame: &mut Frame<'_>) -> Result<(), String> {
        // Hold Space to spin faster: input arrives through the frame.
        let speed = if frame.input.key_down(KeyCode::Space) {
            2.4
        } else {
            0.8
        };
        self.angle += frame.dt * speed;
        self.render(frame, self.angle)
    }

    pub fn render(&self, frame: &mut Frame<'_>, angle: f32) -> Result<(), String> {
        let (w, h) = (frame.software.width(), frame.software.height());
        frame.software.clear([18, 20, 34, 255]);
        let camera = Camera3D::perspective(
            [3.2, 2.4, 4.2],
            [0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            std::f32::consts::FRAC_PI_4,
            w as f32 / h.max(1) as f32,
            0.1,
            100.0,
        );
        let draw = MeshDraw {
            model: Mat4::from_rotation_y(angle) * Mat4::from_rotation_x(angle * 0.7),
            texture: Some(&self.texture),
            state: DrawState {
                shading: Shading::Phong,
                ..DrawState::default()
            },
            light: LightSample {
                dir_to_light: [0.4, 1.0, 0.3],
                ambient: [0.25, 0.25, 0.3],
                dir_color: [0.9, 0.85, 0.8],
                specular: 0.5,
                shininess: 24.0,
                ..LightSample::default()
            },
            ..MeshDraw::default()
        };
        frame.software.draw_mesh(&self.mesh, &camera, &draw);
        Ok(())
    }
}
"#;
    let source = match (modules, template) {
        (true, Template::TwoD) => include_str!("view2d.rs.in"),
        (true, _) => include_str!("view3d.rs.in"),
        _ => classic,
    };
    write("src/game.rs", source.to_owned())?;
    for dir_name in ["assets", "shaders", "fonts", "config"] {
        write(&format!("{dir_name}/.gitkeep"), String::new())?;
    }
    write("scenes/main.json", "{\"entities\":[]}\n".to_string())?;
    if modules {
        write(
            ".github/workflows/build.yml",
            include_str!("modular.yml.in").to_owned(),
        )?;
        write(
            "README.md",
            format!(
                "# {name}\n\nWASD moves the player. Space accelerates rotation.\n\n\
                 Edit src/main.rs for input and simulation and src/game.rs for drawing.\n\
                 Run cargo run or download the Windows artifact from GitHub Actions.\n\
                 Cloud builds require portable dependencies. Use a Git revision instead of a local engine path.\n"
            ),
        )?;
    } else {
        write(
            ".github/workflows/build.yml",
            "name: Ferrum Game Build\n\non:\n  push:\n    branches: [main]\n    tags: [\"v*\"]\n  pull_request:\n  workflow_dispatch:\n\npermissions:\n  contents: read\n\njobs:\n  build:\n    uses: Lolicks/ferrum-engine/.github/workflows/ferrum-build.yml@v2\n    with:\n      build_windows: true\n      build_ios: true\n      run_tests: true\n      validate_assets: true\n      compile_shaders: true\n      ios_ipa: true\n".to_string(),
        )?;
        write(
            "README.md",
            format!(
                "# {name}\n\nA Ferrum Engine game project (Windows-first).\n\n\
                 The starter draws with the CPU software renderer, so `cargo run` opens a\n\
                 window with no graphics backend DLLs at all — no Vulkan/OpenGL needed.\n\
                 To render through DX11/DX12 instead, set `FERRUM_GAME_BACKEND=dx11`\n\
                 (or `dx12`) and build the backend from your engine checkout first:\n\n\
                 ```bash\ncargo run\n```\n\n\
                 Hold **Space** to spin the cube faster. Close the window to quit.\n\
                 Cloud builds run on push via `.github/workflows/build.yml`.\n"
            ),
        )?;
    }
    Ok(written)
}

// ---------------------------------------------------------------------------
// CI helpers
// ---------------------------------------------------------------------------

/// Checks that a project is ready for cloud builds (spec §28.19
/// `ferrum ci validate`). Returns human-readable problems.
pub fn validate_ci_project(root: &Path) -> Vec<String> {
    let mut problems = Vec::new();
    let config_path = root.join("ferrum.toml");
    if !config_path.exists() {
        problems.push("ferrum.toml is missing".to_string());
        return problems;
    }
    match std::fs::read_to_string(&config_path)
        .map_err(|e| e.to_string())
        .and_then(|t| ProjectFile::parse(&t).map_err(|e| e.to_string()))
    {
        Ok(cfg) => {
            if let Err(e) = cfg.resolve_backend() {
                problems.push(e.to_string());
            }
            if cfg.bundle_identifier.is_empty() {
                problems.push("bundle_identifier is empty (needed for iOS)".to_string());
            }
            if !cfg.entry_scene.exists() && !root.join(&cfg.entry_scene).exists() {
                problems.push(format!(
                    "entry scene {} does not exist",
                    cfg.entry_scene.display()
                ));
            }
        }
        Err(e) => problems.push(format!("ferrum.toml: {e}")),
    }
    if !root.join("Cargo.toml").exists() {
        problems.push("Cargo.toml is missing".to_string());
    }
    if !root.join(".github/workflows").is_dir() {
        problems.push("no .github/workflows (run `ferrum-build ci init`)".to_string());
    }
    problems
}

/// Installs the game CI workflow (`ferrum ci init`). Returns the path.
pub fn init_ci(root: &Path) -> Result<PathBuf, BuildError> {
    let path = root.join(".github/workflows/build.yml");
    if path.exists() {
        return Err(BuildError::Io(format!(
            "{} already exists (delete it to regenerate)",
            path.display()
        )));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| BuildError::Io(format!("{}: {e}", parent.display())))?;
    }
    std::fs::write(
        &path,
        "name: Ferrum Game Build\n\non:\n  push:\n    branches: [main]\n    tags: [\"v*\"]\n  pull_request:\n  workflow_dispatch:\n\npermissions:\n  contents: read\n\njobs:\n  build:\n    uses: Lolicks/ferrum-engine/.github/workflows/ferrum-build.yml@v2\n    with:\n      build_windows: true\n      build_ios: true\n      run_tests: true\n      validate_assets: true\n      compile_shaders: true\n      ios_ipa: true\n",
    )
    .map_err(|e| BuildError::Io(format!("{}: {e}", path.display())))?;
    Ok(path)
}

/// Local checks equivalent to CI (`ferrum ci run`): formatting, clippy
/// and tests. Returns the commands that failed.
pub fn run_local_ci(root: &Path) -> Result<Vec<String>, BuildError> {
    let mut failed = Vec::new();
    for (program, args) in [
        ("cargo", vec!["fmt", "--check"]),
        (
            "cargo",
            vec!["clippy", "--all-targets", "--", "-D", "warnings"],
        ),
        ("cargo", vec!["test"]),
    ] {
        let status = std::process::Command::new(program)
            .args(&args)
            .current_dir(root)
            .status()
            .map_err(|e| BuildError::Io(format!("failed to run {program}: {e}")))?;
        if !status.success() {
            failed.push(format!("{program} {}", args.join(" ")));
        }
    }
    Ok(failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_file_parses_sections_and_resolves_backend() {
        let text = r#"
[project]
name = "demo"
engine_version = "2.0.0"
bundle_identifier = "com.example.demo"

[platform]
target = "windows"

[graphics]
backend = "dx11"

[build]
profile = "debug"
"#;
        let cfg = ProjectFile::parse(text).unwrap();
        assert_eq!(cfg.name, "demo");
        assert_eq!(cfg.target, TargetPlatform::Windows);
        assert_eq!(cfg.resolve_backend().unwrap(), GraphicsBackend::Dx11);
        assert_eq!(cfg.profile, BuildProfile::Debug);
    }

    #[test]
    fn auto_backend_follows_platform_and_rejects_invalid() {
        let mut cfg = ProjectFile {
            target: TargetPlatform::Windows,
            ..ProjectFile::default()
        };
        assert_eq!(cfg.resolve_backend().unwrap(), GraphicsBackend::Dx12);
        cfg.target = TargetPlatform::Ios;
        assert_eq!(cfg.resolve_backend().unwrap(), GraphicsBackend::Metal);
        cfg.target = TargetPlatform::Headless;
        assert_eq!(cfg.resolve_backend().unwrap(), GraphicsBackend::Null);
        cfg.backend = Some(GraphicsBackend::Dx12);
        assert!(cfg.resolve_backend().is_err(), "dx12 on headless must fail");
        cfg.target = TargetPlatform::Windows;
        cfg.backend = Some(GraphicsBackend::Metal);
        assert!(cfg.resolve_backend().is_err(), "metal on windows must fail");
        assert!(ProjectFile::parse("[platform]\ntarget = \"android\"").is_err());
        assert!(ProjectFile::parse("[graphics]\nbackend = \"vulkan\"").is_err());
    }

    #[test]
    fn create_project_scaffolds_and_refuses_overwrite() {
        let dir = std::env::temp_dir().join(format!(
            "ferrum-new-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let files = create_project(&dir, "My Game", Template::TwoD, "v2.0.0").unwrap();
        assert!(files.iter().any(|f| f.ends_with("Cargo.toml")));
        assert!(dir.join("src/main.rs").exists());
        assert!(dir.join(".github/workflows/build.yml").exists());
        let cfg = ProjectFile::load(&dir).unwrap();
        assert_eq!(cfg.name, "My Game");
        // Second run must not clobber the project.
        assert!(create_project(&dir, "Other", Template::ThreeD, "v2.0.0").is_err());
        let problems = validate_ci_project(&dir);
        assert!(problems.is_empty(), "{problems:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_project_with_engine_path_uses_local_path_deps() {
        let dir = std::env::temp_dir().join(format!(
            "ferrum-new-path-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let engine_root = std::env::temp_dir();
        create_project_with_engine(
            &dir,
            "Path Game",
            Template::ThreeD,
            "v2.2.2",
            Some(&engine_root),
        )
        .unwrap();
        let manifest = std::fs::read_to_string(dir.join("Cargo.toml")).unwrap();
        assert!(manifest.contains("ferrum-app = { path ="), "{manifest}");
        assert!(manifest.contains("ferrum-render = { path ="), "{manifest}");
        assert!(!manifest.contains("git ="), "{manifest}");
        let main_rs = std::fs::read_to_string(dir.join("src/main.rs")).unwrap();
        assert!(
            main_rs.contains("with_software_renderer"),
            "starter must run without any backend DLL: {main_rs}"
        );
        let game_rs = std::fs::read_to_string(dir.join("src/game.rs")).unwrap();
        assert!(game_rs.contains("frame.input.key_down"), "{game_rs}");
        assert!(game_rs.contains("draw_mesh"), "{game_rs}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn init_ci_and_validation_report_missing_pieces() {
        let dir = std::env::temp_dir().join(format!("ferrum-ci-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(
            validate_ci_project(&dir)
                .iter()
                .any(|p| p.contains("ferrum.toml"))
        );
        std::fs::write(dir.join("ferrum.toml"), "[project]\nname = \"x\"\n").unwrap();
        std::fs::write(dir.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
        assert!(
            validate_ci_project(&dir)
                .iter()
                .any(|p| p.contains("workflows"))
        );
        let path = init_ci(&dir).unwrap();
        assert!(path.exists());
        assert!(init_ci(&dir).is_err(), "must not overwrite existing CI");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
