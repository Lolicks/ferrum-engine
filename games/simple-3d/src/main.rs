//! simple-3d — самая простая играбельная 3D-игра на Ferrum Engine.
//!
//! Что умеет (Level 3, поверх публичного Core):
//! - окно (winit через `ferrum-window`), backend через `ferrum-runtime`
//!   (DX11 → Vulkan → null; DX11 получает свои фрагментные шейдеры по
//!   цвету, остальные backend'ы — встроенный pipeline);
//! - мир на ECS (`ferrum-core::ecs::World`): игрок и препятствия —
//!   сущности с компонентами позиции/скорости/коллайдера;
//! - CPU-трансформ вершин в NDC (матрицы `ferrum-math`, клиппинг
//!   треугольников в homogeneous-координатах), загрузка в вершинный
//!   буфер каждый кадр, отрисовка диапазонами по мешам;
//! - движение WASD относительно камеры, прыжок (пробел), спринт (Shift),
//!   гравитация, приземление на землю и на кубы-препятствия (AABB);
//! - камера-третье лицо: правая кнопка мыши + движение — обзор,
//!   стрелки Left/Right/Up/Down — тот же обзор с клавиатуры.
//!
//! Запуск: `cargo run --manifest-path games/simple-3d/Cargo.toml`
//! Автопрогон для проверки: `--frames=120` (выйти после N кадров с ОК).

use std::collections::HashSet;
use std::time::{Duration, Instant};

use ferrum_core::Name;
use ferrum_core::ecs::{Component, Entity, World};
use ferrum_core::math::{Mat4, Vec3, Vec4};
use ferrum_facade::*;
use ferrum_runtime::{LoadedBackend, select_backend};
use ferrum_window::info_for_window;
use winit::application::ApplicationHandler;
use winit::dpi::PhysicalSize;
use winit::event::{ElementState, KeyEvent, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{Window, WindowAttributes, WindowId};

// ---------------------------------------------------------------------------
// Компоненты мира (ECS)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
struct Pos3(Vec3);
impl Component for Pos3 {
    const ID: u32 = 9201;
}

#[derive(Debug, Clone, Copy, Default)]
struct Vel3(Vec3);
impl Component for Vel3 {
    const ID: u32 = 9202;
}

#[derive(Debug, Clone, Copy)]
struct PlayerTag;
impl Component for PlayerTag {
    const ID: u32 = 9203;
}

#[derive(Debug, Clone, Copy)]
struct SolidBox {
    half: Vec3,
}
impl Component for SolidBox {
    const ID: u32 = 9204;
}

const PLAYER_HALF: f32 = 0.5;
const GRAVITY: f32 = -20.0;
const JUMP_VELOCITY: f32 = 8.0;
const WALK_SPEED: f32 = 6.0;
const SPRINT_SPEED: f32 = 11.0;

// ---------------------------------------------------------------------------
// Геометрия: кубы, земля, проекция с клиппингом
// ---------------------------------------------------------------------------

fn cube_triangles(center: Vec3, half: Vec3) -> Vec<[Vec3; 3]> {
    // 8 углов, индексы по битам знака (x = бит0, y = бит1, z = бит2).
    let mut c = [Vec3::ZERO; 8];
    for i in 0..8 {
        let sx = if i & 1 != 0 { 1.0 } else { -1.0 };
        let sy = if i & 2 != 0 { 1.0 } else { -1.0 };
        let sz = if i & 4 != 0 { 1.0 } else { -1.0 };
        c[i] = center + Vec3::new(sx * half.x, sy * half.y, sz * half.z);
    }
    // Порядок обхода не важен: cull в pipeline отключён.
    let faces: [[usize; 4]; 6] = [
        [0, 1, 3, 2], // z-
        [5, 4, 6, 7], // z+
        [4, 0, 3, 7], // x-
        [1, 5, 6, 2], // x+
        [4, 5, 1, 0], // y-
        [3, 2, 6, 7], // y+
    ];
    let mut tris = Vec::with_capacity(12);
    for f in &faces {
        tris.push([c[f[0]], c[f[1]], c[f[2]]]);
        tris.push([c[f[0]], c[f[2]], c[f[3]]]);
    }
    tris
}

fn ground_triangles() -> Vec<[Vec3; 3]> {
    // Сетка 8x8 клеток по 5 юнитов: каждая клетка отдельно клиппится,
    // поэтому земля не «пропадает», когда часть её за камерой.
    let mut tris = Vec::new();
    for gx in -4..4 {
        for gz in -4..4 {
            let x0 = (gx * 5) as f32;
            let z0 = (gz * 5) as f32;
            let a = Vec3::new(x0, 0.0, z0);
            let b = Vec3::new(x0 + 5.0, 0.0, z0);
            let c = Vec3::new(x0 + 5.0, 0.0, z0 + 5.0);
            let d = Vec3::new(x0, 0.0, z0 + 5.0);
            tris.push([a, b, c]);
            tris.push([a, c, d]);
        }
    }
    tris
}

/// Клиппинг треугольника по frustum-плоскостям в homogeneous-пространстве
/// (Сазерленд–Ходжман), затем деление на w. Возвращает NDC-вершины всех
/// треугольников после клиппинга (0, 3, 6, ... вершин).
fn project_triangle(tri: [Vec3; 3], view_proj: Mat4) -> Vec<[f32; 2]> {
    let mut poly: Vec<Vec4> = tri
        .iter()
        .map(|p| view_proj * Vec4::new(p.x, p.y, p.z, 1.0))
        .collect();
    let plane_dist = |p: &Vec4, plane: usize| -> f32 {
        match plane {
            0 => p.w + p.x,
            1 => p.w - p.x,
            2 => p.w + p.y,
            3 => p.w - p.y,
            4 => p.w + p.z,
            5 => p.w - p.z,
            _ => p.w - 1e-4,
        }
    };
    for plane in 0..7 {
        if poly.is_empty() {
            break;
        }
        let mut out: Vec<Vec4> = Vec::new();
        for i in 0..poly.len() {
            let curr = poly[i];
            let prev = poly[(i + poly.len() - 1) % poly.len()];
            let dc = plane_dist(&curr, plane);
            let dp = plane_dist(&prev, plane);
            let (curr_in, prev_in) = (dc >= 0.0, dp >= 0.0);
            if curr_in {
                if !prev_in {
                    let t = dp / (dp - dc);
                    out.push(prev.lerp(curr, t));
                }
                out.push(curr);
            } else if prev_in {
                let t = dp / (dp - dc);
                out.push(prev.lerp(curr, t));
            }
        }
        poly = out;
    }
    let mut verts = Vec::new();
    if poly.len() < 3 {
        return verts;
    }
    for i in 1..poly.len() - 1 {
        for p in [poly[0], poly[i], poly[i + 1]] {
            verts.push([p.x / p.w, p.y / p.w]);
        }
    }
    verts
}

// ---------------------------------------------------------------------------
// Мир и физика (простейшая)
/// Ввод Игрока за кадр (семантика, не сырые клавиши).
#[derive(Debug, Clone, Copy, Default)]
struct MoveInput {
    forward: bool,
    back: bool,
    left: bool,
    right: bool,
    jump: bool,
    sprint: bool,
}

fn new_game_world() -> (World, Entity) {
    let mut world = World::new();
    let ground = world.spawn();
    world.insert(ground, Name::new("Ground"));

    let obstacles: [(&str, Vec3, Vec3); 5] = [
        ("CrateA", Vec3::new(3.0, 0.5, -2.0), Vec3::splat(0.5)),
        ("CrateB", Vec3::new(-3.0, 1.0, -5.0), Vec3::splat(1.0)),
        (
            "BlockC",
            Vec3::new(0.0, 0.5, -8.0),
            Vec3::new(1.5, 0.5, 0.5),
        ),
        (
            "TowerD",
            Vec3::new(6.0, 2.0, -10.0),
            Vec3::new(1.0, 2.0, 1.0),
        ),
        ("CrateE", Vec3::new(-6.0, 0.5, 2.0), Vec3::splat(0.5)),
    ];
    for (name, center, half) in obstacles {
        let e = world.spawn();
        world.insert(e, Name::new(name));
        world.insert(e, Pos3(center));
        world.insert(e, SolidBox { half });
    }

    let player = world.spawn();
    world.insert(player, Name::new("Player"));
    world.insert(player, PlayerTag);
    world.insert(player, Pos3(Vec3::new(0.0, PLAYER_HALF, 6.0)));
    world.insert(player, Vel3::default());
    (world, player)
}

fn obstacle_list(world: &World) -> Vec<(Vec3, Vec3)> {
    let mut out = Vec::new();
    for e in world.entities() {
        if let (Some(pos), Some(solid)) = (world.get::<Pos3>(e), world.get::<SolidBox>(e)) {
            out.push((pos.0, solid.half));
        }
    }
    out
}

/// Столкновения игрока (AABB, полуразмер PLAYER_HALF) с препятствиями:
/// выталкивание по оси минимального перекрытия; падение на верх = посадка.
fn resolve_obstacles(
    pos: &mut Vec3,
    vel: &mut Vec3,
    obstacles: &[(Vec3, Vec3)],
    grounded: &mut bool,
) {
    for &(center, half) in obstacles {
        let overlap = Vec3::new(
            PLAYER_HALF + half.x - (pos.x - center.x).abs(),
            PLAYER_HALF + half.y - (pos.y - center.y).abs(),
            PLAYER_HALF + half.z - (pos.z - center.z).abs(),
        );
        if overlap.x <= 0.0 || overlap.y <= 0.0 || overlap.z <= 0.0 {
            continue;
        }
        // Ось минимального перекрытия.
        let axis = if overlap.x <= overlap.y && overlap.x <= overlap.z {
            0
        } else if overlap.y <= overlap.z {
            1
        } else {
            2
        };
        match axis {
            0 => {
                pos.x += if pos.x >= center.x {
                    overlap.x
                } else {
                    -overlap.x
                };
            }
            2 => {
                pos.z += if pos.z >= center.z {
                    overlap.z
                } else {
                    -overlap.z
                };
            }
            _ => {
                if vel.y <= 0.0 && pos.y >= center.y {
                    pos.y = center.y + half.y + PLAYER_HALF;
                    vel.y = 0.0;
                    *grounded = true;
                } else {
                    pos.y += if pos.y >= center.y {
                        overlap.y
                    } else {
                        -overlap.y
                    };
                }
            }
        }
    }
}

/// Один физический шаг игрока. Возвращает true, если был прыжок.
fn step_player(world: &mut World, player: Entity, input: MoveInput, yaw: f32, dt: f32) -> bool {
    let obstacles = obstacle_list(world);
    let (mut pos, mut vel) = {
        let p = world.get::<Pos3>(player).expect("player pos").0;
        let v = world.get::<Vel3>(player).expect("player vel").0;
        (p, v)
    };
    let grounded_now = pos.y <= PLAYER_HALF + 1e-4 && vel.y <= 0.0;

    let forward = Vec3::new(yaw.sin(), 0.0, -yaw.cos());
    let right = Vec3::new(yaw.cos(), 0.0, yaw.sin());
    let mut move_dir = Vec3::ZERO;
    if input.forward {
        move_dir += forward;
    }
    if input.back {
        move_dir -= forward;
    }
    if input.right {
        move_dir += right;
    }
    if input.left {
        move_dir -= right;
    }
    let speed = if input.sprint {
        SPRINT_SPEED
    } else {
        WALK_SPEED
    };
    if move_dir.length_squared() > 0.0 {
        pos += move_dir.normalize() * speed * dt;
    }

    let mut jumped = false;
    if input.jump && grounded_now {
        vel.y = JUMP_VELOCITY;
        jumped = true;
    }
    vel.y += GRAVITY * dt;
    pos += vel * dt;

    let mut grounded = false;
    if pos.y < PLAYER_HALF {
        pos.y = PLAYER_HALF;
        vel.y = 0.0;
        grounded = true;
    }
    resolve_obstacles(&mut pos, &mut vel, &obstacles, &mut grounded);

    *world.get_mut::<Pos3>(player).expect("player pos") = Pos3(pos);
    *world.get_mut::<Vel3>(player).expect("player vel") = Vel3(vel);
    jumped
}

// ---------------------------------------------------------------------------
// Рендер: сборка вершинного буфера кадра
// ---------------------------------------------------------------------------

const COLOR_PLAYER: usize = 0;
const COLOR_GROUND: usize = 1;
const COLOR_OBSTACLE: usize = 2;

#[derive(Debug, Clone, Copy)]
struct MeshDraw {
    color: usize,
    first: u32,
    count: u32,
}

fn append_triangles(tris: &[[Vec3; 3]], view_proj: Mat4, verts: &mut Vec<f32>) -> (u32, u32) {
    let first = (verts.len() / 2) as u32;
    for tri in tris {
        for [x, y] in project_triangle(*tri, view_proj) {
            verts.push(x);
            verts.push(y);
        }
    }
    let count = (verts.len() / 2) as u32 - first;
    (first, count)
}

fn build_frame(
    world: &World,
    player: Entity,
    view_proj: Mat4,
    camera_pos: Vec3,
) -> (Vec<f32>, Vec<MeshDraw>) {
    let mut verts: Vec<f32> = Vec::with_capacity(8192);
    let mut draws: Vec<MeshDraw> = Vec::new();

    // Земля — всегда первой (painter's algorithm без depth-буфера).
    let (first, count) = append_triangles(&ground_triangles(), view_proj, &mut verts);
    if count > 0 {
        draws.push(MeshDraw {
            color: COLOR_GROUND,
            first,
            count,
        });
    }

    // Остальные меши — от дальних к ближним (по центру).
    let mut meshes: Vec<(f32, Vec3, Vec3, usize)> = Vec::new(); // (dist, center, half, color)
    for (center, half) in obstacle_list(world) {
        let dist = (center - camera_pos).length();
        meshes.push((dist, center, half, COLOR_OBSTACLE));
    }
    if let Some(pos) = world.get::<Pos3>(player) {
        let dist = (pos.0 - camera_pos).length();
        meshes.push((dist, pos.0, Vec3::splat(PLAYER_HALF), COLOR_PLAYER));
    }
    meshes.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    for (_, center, half, color) in meshes {
        let tris = cube_triangles(center, half);
        let (first, count) = append_triangles(&tris, view_proj, &mut verts);
        if count > 0 {
            draws.push(MeshDraw {
                color,
                first,
                count,
            });
        }
    }
    (verts, draws)
}

// ---------------------------------------------------------------------------
// Приложение: окно, backend, главный цикл
// ---------------------------------------------------------------------------

fn preferred_kinds() -> Vec<u32> {
    match std::env::var("FERRUM_GAME_BACKEND").as_deref() {
        Ok("dx12") => vec![KIND_DX12],
        Ok("dx11") => vec![KIND_DX11],
        Ok("vulkan") => vec![KIND_VULKAN],
        Ok("null") => vec![KIND_NULL],
        // Explicitly requested backend is never silently swapped for null:
        // selection fails loudly (see select_backend).
        _ => {
            #[cfg(windows)]
            {
                vec![KIND_DX12, KIND_DX11, KIND_VULKAN, KIND_NULL]
            }
            #[cfg(not(windows))]
            {
                vec![KIND_VULKAN, KIND_NULL]
            }
        }
    }
}

fn dx11_ps_source(rgb: (f32, f32, f32)) -> String {
    format!(
        "float4 PSMain() : SV_Target {{ return float4({}, {}, {}, 1.0); }}",
        rgb.0, rgb.1, rgb.2
    )
}

struct App {
    window: Option<Window>,
    backend: Option<LoadedBackend>,
    surface: u64,
    vertex_buffer: u64,
    /// Индексируется COLOR_*: [игрок, земля, препятствия].
    pipelines: Vec<u64>,
    world: World,
    player: Entity,
    keys: HashSet<KeyCode>,
    right_mouse: bool,
    last_cursor: Option<(f64, f64)>,
    yaw: f32,
    pitch: f32,
    aspect: f32,
    frames_done: u32,
    target_frames: u32,
    jumps: u32,
    last_step: Instant,
    started: Instant,
    user_quit: bool,
    failure: Option<String>,
}

impl App {
    fn fail(&mut self, event_loop: &ActiveEventLoop, message: String) {
        eprintln!("simple-3d: FAIL: {message}");
        self.failure = Some(message);
        event_loop.exit();
    }

    fn create_pipeline_for(
        backend: &LoadedBackend,
        color_rgb: Option<(f32, f32, f32)>,
    ) -> Result<u64, String> {
        let mut pipeline = 0u64;
        let fs_source = color_rgb.map(dx11_ps_source);
        let desc = match &fs_source {
            Some(src) => PipelineDesc {
                fragment_shader: src.as_ptr(),
                fragment_shader_len: src.len() as u64,
                ..Default::default()
            },
            None => PipelineDesc::default(),
        };
        // SAFETY: desc и (опционально) исходник живут дольше вызова.
        let code = unsafe { (backend.vtable().create_pipeline)(&desc, &mut pipeline) };
        if code != ERR_OK {
            return Err(format!("create_pipeline failed: code {code}"));
        }
        Ok(pipeline)
    }

    fn setup(&mut self, event_loop: &ActiveEventLoop, window: Window) {
        let info = info_for_window(&window);
        if info.width > 0 && info.height > 0 {
            self.aspect = info.width as f32 / info.height as f32;
        }
        if info.native_kind == 0 || info.window_handle == 0 {
            self.window = Some(window);
            self.fail(event_loop, "window has no native handle".into());
            return;
        }
        let mut dirs = ferrum_runtime::default_search_dirs();
        if let Ok(dir) = std::env::var("FERRUM_BACKEND_DIR") {
            dirs.push(dir.into());
        }
        dirs.push("target/debug".into());
        dirs.push("../../target/debug".into());
        dirs.push("games/simple-3d/../../target/debug".into());
        let selection = match select_backend(&dirs, &preferred_kinds()) {
            Ok(s) => s,
            Err(e) => {
                self.window = Some(window);
                self.fail(event_loop, format!("backend selection failed: {e}"));
                return;
            }
        };
        let backend = selection.backend;
        eprintln!(
            "backend: {} (kind {})",
            backend.info().kind,
            kind_name(backend.info().kind)
        );
        let surface = match backend.create_surface(&info.to_surface_desc()) {
            Ok(s) => s,
            Err(e) => {
                self.backend = Some(backend);
                self.window = Some(window);
                self.fail(event_loop, format!("create_surface failed: {e:?}"));
                return;
            }
        };
        let vertex_buffer = match backend.create_buffer(&BufferDesc {
            size: 1 << 16,
            usage: BUFFER_VERTEX,
            memory: MEMORY_CPU,
        }) {
            Ok(b) => b,
            Err(e) => {
                self.backend = Some(backend);
                self.window = Some(window);
                self.fail(event_loop, format!("create_buffer failed: {e:?}"));
                return;
            }
        };
        // DX11: по пайплайну на цвет; остальные backend'ы — встроенный.
        let use_custom_ps = backend.info().kind == KIND_DX11;
        let colors: [(f32, f32, f32); 3] = [
            (0.2, 0.8, 1.0),   // игрок — циан
            (0.25, 0.7, 0.3),  // земля — зелёная
            (1.0, 0.55, 0.15), // препятствия — оранжевые
        ];
        let mut pipelines = Vec::new();
        if use_custom_ps {
            for rgb in colors {
                match Self::create_pipeline_for(&backend, Some(rgb)) {
                    Ok(p) => pipelines.push(p),
                    Err(e) => {
                        self.backend = Some(backend);
                        self.window = Some(window);
                        self.fail(event_loop, e);
                        return;
                    }
                }
            }
        } else {
            match Self::create_pipeline_for(&backend, None) {
                Ok(p) => pipelines = vec![p, p, p],
                Err(e) => {
                    self.backend = Some(backend);
                    self.window = Some(window);
                    self.fail(event_loop, e);
                    return;
                }
            }
        }
        if let Err(e) = backend.bind_vertex_buffer(vertex_buffer) {
            self.backend = Some(backend);
            self.window = Some(window);
            self.fail(event_loop, format!("bind_vertex_buffer failed: {e:?}"));
            return;
        }
        self.surface = surface;
        self.vertex_buffer = vertex_buffer;
        self.pipelines = pipelines;
        self.backend = Some(backend);
        self.window = Some(window);
        eprintln!("simple-3d: ready (surface {surface})");
    }

    fn current_input(&self) -> MoveInput {
        let has = |code: KeyCode| self.keys.contains(&code);
        MoveInput {
            forward: has(KeyCode::KeyW),
            back: has(KeyCode::KeyS),
            left: has(KeyCode::KeyA),
            right: has(KeyCode::KeyD),
            jump: has(KeyCode::Space),
            sprint: has(KeyCode::ShiftLeft) || has(KeyCode::ShiftRight),
        }
    }

    fn render(&mut self, event_loop: &ActiveEventLoop) {
        let Some(backend) = &self.backend else { return };
        if self.surface == 0 || self.pipelines.is_empty() {
            return;
        }
        // Кадр: шаг физики + камера + сборка вершин.
        let now = Instant::now();
        let dt = now
            .duration_since(self.last_step)
            .as_secs_f32()
            .clamp(0.0, 0.05);
        self.last_step = now;
        let input = self.current_input();
        let yaw = self.yaw;
        if step_player(&mut self.world, self.player, input, yaw, dt.max(1e-4)) {
            self.jumps += 1;
        }
        let player_pos = self.world.get::<Pos3>(self.player).expect("player").0;
        let forward = Vec3::new(self.yaw.sin(), 0.0, -self.yaw.cos());
        let cam_dist = 9.0 * self.pitch.cos();
        let cam_pos = player_pos + Vec3::new(0.0, 1.5, 0.0) - forward * cam_dist
            + Vec3::Y * (9.0 * self.pitch.sin());
        let view = Mat4::look_at_rh(cam_pos, player_pos + forward * 2.0 + Vec3::Y * 0.5, Vec3::Y);
        let proj = Mat4::perspective_rh(
            std::f32::consts::FRAC_PI_3,
            self.aspect.max(0.1),
            0.1,
            200.0,
        );
        let view_proj = proj * view;

        let (verts, draws) = build_frame(&self.world, self.player, view_proj, cam_pos);
        if !verts.is_empty() {
            let bytes: &[u8] = unsafe {
                std::slice::from_raw_parts(
                    verts.as_ptr().cast::<u8>(),
                    verts.len() * std::mem::size_of::<f32>(),
                )
            };
            // SAFETY: bytes живёт дольше вызова, буфер создан выше.
            let code = unsafe {
                (backend.vtable().buffer_upload)(
                    self.vertex_buffer,
                    bytes.as_ptr(),
                    0,
                    bytes.len() as u64,
                )
            };
            if code != ERR_OK {
                self.fail(event_loop, format!("buffer_upload failed: code {code}"));
                return;
            }
        }

        let frame = (|| -> Result<(), FacadeError> {
            backend.begin_frame(self.surface)?;
            backend.clear(self.surface, [0.1, 0.15, 0.25, 1.0])?;
            for draw in &draws {
                backend.bind_pipeline(self.pipelines[draw.color])?;
                backend.draw_arrays(self.surface, draw.first, draw.count)?;
            }
            backend.end_frame(self.surface)?;
            Ok(())
        })();
        if let Err(e) = frame {
            self.fail(event_loop, format!("render failed: {e:?}"));
            return;
        }
        self.frames_done += 1;
        if self.frames_done % 60 == 0 {
            if std::env::var_os("FERRUM_GAME_DEBUG").is_some() {
                eprintln!(
                    "debug frame={} pos=({:.2},{:.2},{:.2}) yaw={:.2} pitch={:.2} keys={} draws={}",
                    self.frames_done,
                    player_pos.x,
                    player_pos.y,
                    player_pos.z,
                    self.yaw,
                    self.pitch,
                    self.keys.len(),
                    draws.len()
                );
            }
            if let Some(window) = &self.window {
                window.set_title(&format!(
                    "Ferrum simple-3d — pos ({:.1}, {:.1}, {:.1}) WASD+Mouse",
                    player_pos.x, player_pos.y, player_pos.z
                ));
            }
        }
        if self.target_frames > 0 && self.frames_done >= self.target_frames {
            self.print_summary();
            event_loop.exit();
        }
    }

    fn print_summary(&self) {
        let pos = self
            .world
            .get::<Pos3>(self.player)
            .map(|p| p.0)
            .unwrap_or(Vec3::ZERO);
        let (kind_name_str, stats_line) = match &self.backend {
            Some(b) => (
                kind_name(b.info().kind).to_string(),
                b.stats()
                    .map(|s| format!("draw_calls={} vertices={}", s.draw_calls, s.vertices_drawn))
                    .unwrap_or_else(|_| "stats=n/a".into()),
            ),
            None => ("none".into(), "stats=n/a".into()),
        };
        println!(
            "simple-3d: OK frames={} backend={} {} player=({:.2},{:.2},{:.2}) jumps={}",
            self.frames_done, kind_name_str, stats_line, pos.x, pos.y, pos.z, self.jumps
        );
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attrs = WindowAttributes::default()
            .with_title("Ferrum simple-3d — WASD move, Space jump, RMB-drag look, Esc quit")
            .with_inner_size(PhysicalSize::new(800, 600));
        match event_loop.create_window(attrs) {
            Ok(window) => self.setup(event_loop, window),
            Err(e) => self.fail(event_loop, format!("create_window failed: {e}")),
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::KeyboardInput { event: key, .. } => {
                let KeyEvent {
                    physical_key,
                    state,
                    ..
                } = key;
                let PhysicalKey::Code(code) = physical_key else {
                    return;
                };
                if code == KeyCode::Escape && state == ElementState::Pressed {
                    self.user_quit = true;
                    self.print_summary();
                    event_loop.exit();
                    return;
                }
                if code == KeyCode::KeyR && state == ElementState::Pressed {
                    if let Some(p) = self.world.get_mut::<Pos3>(self.player) {
                        p.0 = Vec3::new(0.0, PLAYER_HALF, 6.0);
                    }
                    if let Some(v) = self.world.get_mut::<Vel3>(self.player) {
                        v.0 = Vec3::ZERO;
                    }
                    self.yaw = 0.0;
                }
                match state {
                    ElementState::Pressed => {
                        self.keys.insert(code);
                    }
                    ElementState::Released => {
                        self.keys.remove(&code);
                    }
                }
                // Стрелки — обзор с клавиатуры (непрерывно, в about_to_wait).
            }
            WindowEvent::MouseInput { state, button, .. } => {
                if button == MouseButton::Right {
                    self.right_mouse = state == ElementState::Pressed;
                    if !self.right_mouse {
                        self.last_cursor = None;
                    }
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let pos: (f64, f64) = (position.x, position.y);
                if self.right_mouse {
                    if let Some((lx, ly)) = self.last_cursor {
                        let dx = (pos.0 - lx) as f32;
                        let dy = (pos.1 - ly) as f32;
                        self.yaw += dx * 0.005;
                        self.pitch = (self.pitch - dy * 0.005).clamp(-0.2, 1.3);
                    }
                }
                self.last_cursor = Some(pos);
            }
            WindowEvent::Resized(size) => {
                if size.width > 0 && size.height > 0 {
                    self.aspect = size.width as f32 / size.height as f32;
                }
            }
            WindowEvent::RedrawRequested => self.render(event_loop),
            WindowEvent::CloseRequested => {
                self.user_quit = true;
                self.print_summary();
                event_loop.exit();
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, _event_loop: &ActiveEventLoop) {
        // Обзор стрелками — непрерывно по зажатым клавишам.
        let turn = 1.8 * self.last_step.elapsed().as_secs_f32().min(0.05).max(0.016);
        if self.keys.contains(&KeyCode::ArrowLeft) {
            self.yaw -= turn;
        }
        if self.keys.contains(&KeyCode::ArrowRight) {
            self.yaw += turn;
        }
        if self.keys.contains(&KeyCode::ArrowUp) {
            self.pitch = (self.pitch + turn).clamp(-0.2, 1.3);
        }
        if self.keys.contains(&KeyCode::ArrowDown) {
            self.pitch = (self.pitch - turn).clamp(-0.2, 1.3);
        }
        if self.target_frames > 0 && self.started.elapsed() > Duration::from_secs(30) {
            // Страховочный таймаут только для автопрогонов --frames.
            eprintln!("simple-3d: FAIL: timeout");
            if self.failure.is_none() {
                self.failure = Some("timeout".into());
            }
            _event_loop.exit();
            return;
        }
        if let Some(window) = &self.window {
            window.request_redraw();
        }
    }
}

fn parse_target_frames() -> u32 {
    if let Ok(v) = std::env::var("FERRUM_GAME_FRAMES") {
        if let Ok(n) = v.parse() {
            return n;
        }
    }
    for arg in std::env::args().skip(1) {
        if let Some(v) = arg.strip_prefix("--frames=") {
            if let Ok(n) = v.parse() {
                return n;
            }
        }
    }
    0
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (world, player) = new_game_world();
    let target_frames = parse_target_frames();
    let event_loop = EventLoop::new()?;
    let mut app = App {
        window: None,
        backend: None,
        surface: 0,
        vertex_buffer: 0,
        pipelines: Vec::new(),
        world,
        player,
        keys: HashSet::new(),
        right_mouse: false,
        last_cursor: None,
        yaw: 0.0,
        pitch: 0.35,
        aspect: 4.0 / 3.0,
        frames_done: 0,
        target_frames,
        jumps: 0,
        last_step: Instant::now(),
        started: Instant::now(),
        user_quit: false,
        failure: None,
    };
    event_loop.run_app(&mut app)?;
    if let Some(failure) = &app.failure {
        return Err(failure.clone().into());
    }
    if app.target_frames > 0 && app.frames_done < app.target_frames && !app.user_quit {
        return Err(format!(
            "only {} of {} frames rendered",
            app.frames_done, app.target_frames
        )
        .into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cube_has_twelve_triangles() {
        let tris = cube_triangles(Vec3::ZERO, Vec3::ONE);
        assert_eq!(tris.len(), 12);
        for tri in &tris {
            for v in tri {
                assert!(v.x.abs() <= 1.0 && v.y.abs() <= 1.0 && v.z.abs() <= 1.0);
            }
        }
    }

    #[test]
    fn project_keeps_in_front_triangle_in_ndc() {
        let vp = Mat4::perspective_rh(1.0, 4.0 / 3.0, 0.1, 100.0)
            * Mat4::look_at_rh(Vec3::new(0.0, 0.0, 5.0), Vec3::ZERO, Vec3::Y);
        let verts = project_triangle(
            [
                Vec3::new(-0.5, -0.5, 0.0),
                Vec3::new(0.5, -0.5, 0.0),
                Vec3::ZERO,
            ],
            vp,
        );
        assert_eq!(verts.len(), 3);
        for [x, y] in verts {
            assert!(
                x.abs() <= 1.0 && y.abs() <= 1.0,
                "NDC out of range: {x},{y}"
            );
        }
        // Треугольник целиком за камерой — клиппится в пустоту.
        let behind = project_triangle(
            [
                Vec3::new(-0.5, -0.5, 10.0),
                Vec3::new(0.5, -0.5, 10.0),
                Vec3::new(0.0, 0.5, 10.0),
            ],
            vp,
        );
        assert!(behind.is_empty());
    }

    #[test]
    fn landing_on_obstacle_top_grounds_player() {
        let obstacles = vec![(Vec3::new(0.0, 0.5, 0.0), Vec3::splat(0.5))];
        let mut pos = Vec3::new(0.0, 0.9, 0.0);
        let mut vel = Vec3::new(0.0, -3.0, 0.0);
        let mut grounded = false;
        resolve_obstacles(&mut pos, &mut vel, &obstacles, &mut grounded);
        assert!(grounded);
        assert!(
            (pos.y - 1.5).abs() < 1e-6,
            "resting on crate top: {}",
            pos.y
        );
        assert_eq!(vel.y, 0.0);
    }

    #[test]
    fn spawn_camera_sees_player_and_ground() {
        // Регрессия: камера первого кадра обязана видеть игрока по центру
        // и большую часть земли (раньше в буфер уезжало 24 байта из-за
        // size_of_val(&Vec) — на экране был один треугольник).
        let player_pos = Vec3::new(0.0, 0.5, 6.0);
        let yaw = 0.0f32;
        let pitch = 0.35f32;
        let forward = Vec3::new(yaw.sin(), 0.0, -yaw.cos());
        let cam_pos = player_pos + Vec3::Y * 1.5 - forward * (9.0 * pitch.cos())
            + Vec3::Y * (9.0 * pitch.sin());
        let view = Mat4::look_at_rh(cam_pos, player_pos + forward * 2.0 + Vec3::Y * 0.5, Vec3::Y);
        let proj = Mat4::perspective_rh(std::f32::consts::FRAC_PI_3, 4.0 / 3.0, 0.1, 200.0);
        let vp = proj * view;

        let clip = vp * Vec4::new(player_pos.x, player_pos.y, player_pos.z, 1.0);
        assert!(clip.w > 0.0, "player must be in front of camera");
        let (ndc_x, ndc_y) = (clip.x / clip.w, clip.y / clip.w);
        assert!(ndc_x.abs() < 0.1, "player horizontally centred: {ndc_x}");
        assert!(
            (-0.4..0.0).contains(&ndc_y),
            "player slightly below centre: {ndc_y}"
        );

        let tris = cube_triangles(player_pos, Vec3::splat(PLAYER_HALF));
        let total: usize = tris.iter().map(|t| project_triangle(*t, vp).len()).sum();
        assert_eq!(total, 36, "whole player cube must project");

        let gtris = ground_triangles();
        let gtotal: usize = gtris.iter().map(|t| project_triangle(*t, vp).len()).sum();
        assert!(
            gtotal > 200,
            "most of the ground must be visible: {gtotal} verts"
        );
    }

    #[test]
    fn step_moves_player_right_and_jumps() {
        let (mut world, player) = new_game_world();
        let start = world.get::<Pos3>(player).unwrap().0;
        let input = MoveInput {
            right: true,
            ..Default::default()
        };
        step_player(&mut world, player, input, 0.0, 0.1);
        let after = world.get::<Pos3>(player).unwrap().0;
        assert!(
            after.x > start.x,
            "D key (yaw=0) moves +X: {start:?} -> {after:?}"
        );

        // Прыжок с земли.
        let (mut world, player) = new_game_world();
        // Даём отстояться на земле один шаг без ввода.
        step_player(&mut world, player, MoveInput::default(), 0.0, 1.0 / 60.0);
        let jumped = step_player(
            &mut world,
            player,
            MoveInput {
                jump: true,
                ..Default::default()
            },
            0.0,
            1.0 / 60.0,
        );
        assert!(jumped);
        let vel = world.get::<Vel3>(player).unwrap().0;
        assert!(vel.y > 5.0, "jump velocity after gravity step: {}", vel.y);
    }
}
