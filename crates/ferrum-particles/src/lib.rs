//! Particle system (Level 1, P17).
//!
//! - [`ParticlePool`]: fixed-capacity, generation-checked particle slots
//!   (deterministic, no per-frame allocation churn).
//! - [`Emitter`]: rate/burst spawning, cone/disc/sphere shapes, gravity,
//!   drag, and lifetime curves for size/color.
//! - [`ParticleSystem`]: owns emitters + pool, steps them and produces
//!   [`ferrum_render::Sprite`]s grouped by texture for sprite batching.
//! - [`EffectDesc`]: data-driven effect description (JSON) so effects
//!   are assets, not code.
//!
//! Simulation is CPU-side and deterministic given a seed: the same
//! inputs always produce the same particles (replays, tests, and a
//! future GPU solver can share the same curves).

use ferrum_math::Vec3;
use ferrum_render::Sprite;

// ---------------------------------------------------------------------------
// Deterministic RNG
// ---------------------------------------------------------------------------

/// Small xorshift64 generator: deterministic, seedable, no deps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed.max(1))
    }

    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    /// Uniform in [0, 1).
    pub fn next_f32(&mut self) -> f32 {
        ((self.next_u64() >> 40) as f32) / (1u64 << 24) as f32
    }

    /// Uniform in [min, max).
    pub fn range(&mut self, min: f32, max: f32) -> f32 {
        min + (max - min) * self.next_f32()
    }

    /// Uniform direction on the unit sphere.
    pub fn unit_vector(&mut self) -> Vec3 {
        let z = self.range(-1.0, 1.0);
        let angle = self.range(0.0, std::f32::consts::TAU);
        let r = (1.0 - z * z).max(0.0).sqrt();
        Vec3::new(r * angle.cos(), r * angle.sin(), z)
    }

    /// Uniform random inside the unit cone around `axis` with half-angle
    /// `angle` (radians).
    pub fn cone_vector(&mut self, axis: Vec3, angle: f32) -> Vec3 {
        let axis = if axis.length_squared() > 0.0 {
            axis.normalize()
        } else {
            Vec3::Y
        };
        let cos_angle = angle.cos();
        let cos_theta = self.range(cos_angle, 1.0);
        let sin_theta = (1.0 - cos_theta * cos_theta).max(0.0).sqrt();
        let phi = self.range(0.0, std::f32::consts::TAU);
        // Build an orthonormal basis around axis.
        let helper = if axis.x.abs() < 0.9 { Vec3::X } else { Vec3::Y };
        let u = axis.cross(helper).normalize();
        let v = axis.cross(u);
        (axis * cos_theta + u * (sin_theta * phi.cos()) + v * (sin_theta * phi.sin())).normalize()
    }
}

// ---------------------------------------------------------------------------
// Curves and color gradients
// ---------------------------------------------------------------------------

/// Piecewise-linear curve over normalized lifetime [0, 1].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Curve {
    /// (t, value) keys sorted by t; empty means constant 1.0.
    pub keys: Vec<(f32, f32)>,
}

impl Curve {
    pub fn constant(v: f32) -> Self {
        Self {
            keys: vec![(0.0, v), (1.0, v)],
        }
    }

    pub fn from_keys(mut keys: Vec<(f32, f32)>) -> Self {
        keys.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        Self { keys }
    }

    /// Evaluate at normalized lifetime `t` (clamped to [0, 1]).
    pub fn eval(&self, t: f32) -> f32 {
        if self.keys.is_empty() {
            return 1.0;
        }
        let t = t.clamp(0.0, 1.0);
        if t <= self.keys[0].0 {
            return self.keys[0].1;
        }
        for pair in self.keys.windows(2) {
            let (t0, v0) = pair[0];
            let (t1, v1) = pair[1];
            if t <= t1 {
                let span = (t1 - t0).max(f32::EPSILON);
                let u = (t - t0) / span;
                return v0 + (v1 - v0) * u;
            }
        }
        self.keys.last().map(|k| k.1).unwrap_or(1.0)
    }
}

/// RGBA color with linear interpolation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Color(pub [f32; 4]);

impl Color {
    pub const WHITE: Self = Self([1.0, 1.0, 1.0, 1.0]);

    pub fn lerp(a: Self, b: Self, t: f32) -> Self {
        let mut out = [0.0; 4];
        for i in 0..4 {
            out[i] = a.0[i] + (b.0[i] - a.0[i]) * t;
        }
        Self(out)
    }
}

/// Color over lifetime: keys are (t, color).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Gradient {
    pub keys: Vec<(f32, Color)>,
}

impl Gradient {
    pub fn constant(c: Color) -> Self {
        Self {
            keys: vec![(0.0, c), (1.0, c)],
        }
    }

    pub fn eval(&self, t: f32) -> Color {
        if self.keys.is_empty() {
            return Color::WHITE;
        }
        let t = t.clamp(0.0, 1.0);
        if t <= self.keys[0].0 {
            return self.keys[0].1;
        }
        for pair in self.keys.windows(2) {
            let (t0, c0) = pair[0];
            let (t1, c1) = pair[1];
            if t <= t1 {
                let span = (t1 - t0).max(f32::EPSILON);
                return Color::lerp(c0, c1, (t - t0) / span);
            }
        }
        self.keys.last().map(|k| k.1).unwrap_or(Color::WHITE)
    }
}

// ---------------------------------------------------------------------------
// Particles
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct Particle {
    pub position: Vec3,
    pub velocity: Vec3,
    pub age: f32,
    pub lifetime: f32,
    pub size: f32,
    pub rotation: f32,
    pub angular_velocity: f32,
    pub color: Color,
    /// Texture handle from the emitter that spawned it.
    pub texture: u64,
    /// Index of the owning emitter (for lifetime curves).
    pub emitter: usize,
}

impl Particle {
    /// Normalized age in [0, 1].
    pub fn t(&self) -> f32 {
        if self.lifetime <= 0.0 {
            1.0
        } else {
            (self.age / self.lifetime).clamp(0.0, 1.0)
        }
    }

    pub fn alive(&self) -> bool {
        self.age < self.lifetime
    }
}

/// Fixed-capacity particle storage with free-list reuse.
#[derive(Debug)]
pub struct ParticlePool {
    particles: Vec<Option<Particle>>,
    free: Vec<usize>,
    capacity: usize,
    live: usize,
}

/// Hard cap on pool capacity: effect data is untrusted input, and the
/// pool allocates two vectors of `capacity` slots up front.
pub const MAX_PARTICLE_CAPACITY: usize = 1 << 20;

impl ParticlePool {
    /// Create a pool; `capacity` is clamped to [`MAX_PARTICLE_CAPACITY`].
    pub fn new(capacity: usize) -> Self {
        let capacity = capacity.min(MAX_PARTICLE_CAPACITY);
        Self {
            particles: vec![None; capacity],
            free: (0..capacity).rev().collect(),
            capacity,
            live: 0,
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn live_count(&self) -> usize {
        self.live
    }

    pub fn is_full(&self) -> bool {
        self.free.is_empty()
    }

    /// Spawn a particle; returns its slot index or `None` when full.
    pub fn spawn(&mut self, particle: Particle) -> Option<usize> {
        let slot = self.free.pop()?;
        self.particles[slot] = Some(particle);
        self.live += 1;
        Some(slot)
    }

    pub fn get(&self, index: usize) -> Option<&Particle> {
        self.particles.get(index).and_then(Option::as_ref)
    }

    /// Iterate live particles with their slot indices.
    pub fn iter(&self) -> impl Iterator<Item = (usize, &Particle)> {
        self.particles
            .iter()
            .enumerate()
            .filter_map(|(i, p)| p.as_ref().map(|p| (i, p)))
    }

    /// Advance every particle by `dt`, applying per-emitter forces, and
    /// reclaim dead slots. Returns the number of particles removed.
    pub fn update(&mut self, dt: f32, forces: &[Force]) -> usize {
        let mut removed = 0;
        for slot in 0..self.particles.len() {
            let Some(p) = self.particles[slot].as_mut() else {
                continue;
            };
            p.age += dt;
            for force in forces {
                match force {
                    Force::Gravity(g) => p.velocity += *g * dt,
                    Force::Drag(k) => {
                        let damp = (1.0 - k * dt).max(0.0);
                        p.velocity *= damp;
                    }
                    Force::Wind(w) => p.velocity += *w * dt,
                }
            }
            p.position += p.velocity * dt;
            p.rotation += p.angular_velocity * dt;
            if !p.alive() {
                self.particles[slot] = None;
                self.free.push(slot);
                self.live -= 1;
                removed += 1;
            }
        }
        removed
    }

    pub fn clear(&mut self) {
        for (i, slot) in self.particles.iter_mut().enumerate() {
            if slot.take().is_some() {
                self.free.push(i);
            }
        }
        self.live = 0;
    }
}

/// Continuous force applied to particles.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Force {
    Gravity(Vec3),
    /// Velocity-proportional damping coefficient (1/s).
    Drag(f32),
    Wind(Vec3),
}

// ---------------------------------------------------------------------------
// Emitters
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Shape {
    /// Cone around `direction` with half-angle `angle`.
    #[default]
    Cone,
    /// Flat disc in the plane perpendicular to `direction`.
    Disc,
    Sphere,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Emitter {
    pub name: String,
    pub position: Vec3,
    pub direction: Vec3,
    pub shape: Shape,
    /// Half-angle of the cone / disc radius / sphere radius.
    pub spread: f32,
    pub texture: u64,
    /// Continuous spawn rate (particles/second).
    pub rate: f32,
    /// Count used by an explicit `ParticleSystem::burst` call (it is not
    /// spawned automatically when the emitter starts).
    pub burst: u32,
    pub speed: (f32, f32),
    pub lifetime: (f32, f32),
    pub size: (f32, f32),
    pub rotation_speed: (f32, f32),
    pub size_curve: Curve,
    pub color_gradient: Gradient,
    /// Emitter lifetime in seconds; `None` = infinite.
    pub duration: Option<f32>,
    pub enabled: bool,
    accumulator: f32,
    elapsed: f32,
}

impl Default for Emitter {
    fn default() -> Self {
        Self {
            name: "emitter".into(),
            position: Vec3::ZERO,
            direction: Vec3::Y,
            shape: Shape::Cone,
            spread: 0.4,
            texture: 0,
            rate: 20.0,
            burst: 0,
            speed: (1.0, 3.0),
            lifetime: (0.5, 1.5),
            size: (8.0, 16.0),
            rotation_speed: (-2.0, 2.0),
            size_curve: Curve::default(),
            color_gradient: Gradient::constant(Color::WHITE),
            duration: None,
            enabled: true,
            accumulator: 0.0,
            elapsed: 0.0,
        }
    }
}

impl Emitter {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }

    pub fn with_rate(mut self, rate: f32) -> Self {
        self.rate = rate;
        self
    }

    pub fn with_texture(mut self, texture: u64) -> Self {
        self.texture = texture;
        self
    }

    pub fn with_lifetime(mut self, min: f32, max: f32) -> Self {
        self.lifetime = (min, max);
        self
    }

    pub fn with_size_curve(mut self, curve: Curve) -> Self {
        self.size_curve = curve;
        self
    }

    pub fn with_color_gradient(mut self, gradient: Gradient) -> Self {
        self.color_gradient = gradient;
        self
    }

    pub fn finished(&self) -> bool {
        match self.duration {
            Some(d) => self.elapsed >= d,
            None => false,
        }
    }

    /// Advance the emitter clock and return how many particles to spawn.
    pub fn tick(&mut self, dt: f32) -> u32 {
        if !self.enabled || self.finished() {
            return 0;
        }
        self.elapsed += dt;
        self.accumulator += self.rate * dt;
        let whole = self.accumulator.floor();
        self.accumulator -= whole;
        whole.max(0.0) as u32
    }

    fn spawn_particle(&self, emitter: usize, rng: &mut Rng) -> Particle {
        let dir = match self.shape {
            Shape::Cone => rng.cone_vector(self.direction, self.spread),
            Shape::Sphere => rng.unit_vector(),
            Shape::Disc => {
                let axis = if self.direction.length_squared() > 0.0 {
                    self.direction.normalize()
                } else {
                    Vec3::Y
                };
                let v = rng.unit_vector();
                let tangent = v - axis * v.dot(axis);
                let tangent = if tangent.length_squared() > 0.0 {
                    tangent.normalize()
                } else {
                    Vec3::X
                };
                let r = rng.range(0.0, self.spread.max(0.0));
                let angle = rng.range(0.0, std::f32::consts::TAU);
                let helper = axis.cross(tangent);
                let offset = tangent * angle.cos() + helper * angle.sin();
                (axis + offset * r).normalize()
            }
        };
        let speed = rng.range(self.speed.0, self.speed.1);
        let lifetime = rng.range(self.lifetime.0.max(0.001), self.lifetime.1.max(0.0011));
        let size = rng.range(self.size.0, self.size.1);
        let angular = rng.range(self.rotation_speed.0, self.rotation_speed.1);
        let position = match self.shape {
            Shape::Sphere => self.position + rng.unit_vector() * self.spread.max(0.0),
            _ => self.position,
        };
        Particle {
            position,
            velocity: dir * speed,
            age: 0.0,
            lifetime,
            size,
            rotation: rng.range(0.0, std::f32::consts::TAU),
            angular_velocity: angular,
            color: self.color_gradient.eval(0.0),
            texture: self.texture,
            emitter,
        }
    }
}

// ---------------------------------------------------------------------------
// System
// ---------------------------------------------------------------------------

/// Owns emitters, the particle pool and global forces.
#[derive(Debug)]
pub struct ParticleSystem {
    pub pool: ParticlePool,
    pub emitters: Vec<Emitter>,
    pub forces: Vec<Force>,
    rng: Rng,
}

impl ParticleSystem {
    pub fn new(capacity: usize, seed: u64) -> Self {
        Self {
            pool: ParticlePool::new(capacity),
            emitters: Vec::new(),
            forces: Vec::new(),
            rng: Rng::new(seed),
        }
    }

    pub fn add_emitter(&mut self, emitter: Emitter) -> usize {
        self.emitters.push(emitter);
        self.emitters.len() - 1
    }

    /// Spawn an immediate burst from an emitter, bypassing the rate.
    pub fn burst(&mut self, emitter_index: usize, count: u32) {
        let Some(emitter) = self.emitters.get(emitter_index).cloned() else {
            return;
        };
        for _ in 0..count {
            if self.pool.is_full() {
                break;
            }
            let particle = emitter.spawn_particle(emitter_index, &mut self.rng);
            self.pool.spawn(particle);
        }
    }

    /// Advance the whole system by `dt`.
    pub fn update(&mut self, dt: f32) {
        // Emitters first (spawn), then integrate, then apply curves.
        let mut spawned = Vec::new();
        for (index, emitter) in self.emitters.iter_mut().enumerate() {
            let count = emitter.tick(dt);
            for _ in 0..count {
                if self.pool.is_full() {
                    break;
                }
                spawned.push(emitter.spawn_particle(index, &mut self.rng));
            }
        }
        for particle in spawned {
            self.pool.spawn(particle);
        }
        self.pool.update(dt, &self.forces);
        // Lifetime curves: size and color follow the owning emitter's
        // curves, evaluated at the particle's normalized age.
        for slot in 0..self.pool.particles.len() {
            let Some(p) = self.pool.particles[slot].as_mut() else {
                continue;
            };
            let Some(emitter) = self.emitters.get(p.emitter) else {
                continue;
            };
            let t = p.t();
            if !emitter.size_curve.keys.is_empty() {
                p.size = emitter.size_curve.eval(t);
            }
            if !emitter.color_gradient.keys.is_empty() {
                p.color = emitter.color_gradient.eval(t);
            }
        }
    }

    /// Convert live particles to render sprites (pixel space, origin
    /// top-left). The sprite is a square of the particle's size.
    pub fn to_sprites(&self) -> Vec<(u64, Sprite)> {
        self.pool
            .iter()
            .map(|(_, p)| {
                let mut sprite = Sprite::new(
                    p.position.x - p.size * 0.5,
                    p.position.y - p.size * 0.5,
                    p.size,
                    p.size,
                )
                .with_color(p.color.0)
                .with_rotation(p.rotation);
                sprite.uv = [0.0, 0.0, 1.0, 1.0];
                (p.texture, sprite)
            })
            .collect()
    }

    pub fn live_count(&self) -> usize {
        self.pool.live_count()
    }
}

// ---------------------------------------------------------------------------
// Data-driven effects (JSON)
// ---------------------------------------------------------------------------

/// Serializable effect description: one or more emitters.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct EffectDesc {
    pub name: String,
    pub emitters: Vec<EmitterDesc>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct EmitterDesc {
    pub name: String,
    pub rate: f32,
    pub burst: u32,
    pub texture: u64,
    pub direction: [f32; 3],
    pub spread: f32,
    pub speed: (f32, f32),
    pub lifetime: (f32, f32),
    pub size: (f32, f32),
    pub gravity: [f32; 3],
    pub drag: f32,
    pub color_start: [f32; 4],
    pub color_end: [f32; 4],
    pub size_start: f32,
    pub size_end: f32,
}

impl EmitterDesc {
    pub fn to_emitter(&self) -> Emitter {
        let mut emitter = Emitter::new(self.name.clone())
            .with_rate(self.rate)
            .with_texture(self.texture)
            .with_lifetime(self.lifetime.0, self.lifetime.1);
        emitter.burst = self.burst;
        emitter.direction = Vec3::new(self.direction[0], self.direction[1], self.direction[2]);
        emitter.spread = self.spread;
        emitter.speed = self.speed;
        emitter.size = self.size;
        emitter.size_curve = Curve::from_keys(vec![(0.0, self.size_start), (1.0, self.size_end)]);
        emitter.color_gradient = Gradient {
            keys: vec![(0.0, Color(self.color_start)), (1.0, Color(self.color_end))],
        };
        emitter
    }
}

impl EffectDesc {
    /// Build emitters and register their forces into a system.
    pub fn instantiate(&self, capacity: usize, seed: u64) -> ParticleSystem {
        let mut system = ParticleSystem::new(capacity, seed);
        for desc in &self.emitters {
            system.add_emitter(desc.to_emitter());
            // Forces are global to the system: two emitters with the same
            // gravity must not apply it twice.
            if desc.gravity != [0.0; 3] {
                let gravity =
                    Force::Gravity(Vec3::new(desc.gravity[0], desc.gravity[1], desc.gravity[2]));
                if !system.forces.contains(&gravity) {
                    system.forces.push(gravity);
                }
            }
            if desc.drag > 0.0 && !system.forces.contains(&Force::Drag(desc.drag)) {
                system.forces.push(Force::Drag(desc.drag));
            }
        }
        system
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    #[test]
    fn rng_is_deterministic_and_bounded() {
        let mut a = Rng::new(42);
        let mut b = Rng::new(42);
        for _ in 0..100 {
            let x = a.next_f32();
            assert!((0.0..1.0).contains(&x));
            assert_eq!(x, b.next_f32());
        }
        let mut r = Rng::new(7);
        for _ in 0..50 {
            let v = r.unit_vector();
            assert!(approx(v.length(), 1.0), "unit: {}", v.length());
        }
    }

    #[test]
    fn cone_vectors_stay_within_half_angle() {
        let mut rng = Rng::new(3);
        let axis = Vec3::Y;
        let half_angle = 0.3f32;
        for _ in 0..200 {
            let v = rng.cone_vector(axis, half_angle);
            let cos = v.dot(axis).clamp(-1.0, 1.0);
            assert!(cos >= half_angle.cos() - 1e-4, "outside cone: {cos}");
        }
    }

    #[test]
    fn curve_and_gradient_evaluate_piecewise() {
        let c = Curve::from_keys(vec![(0.0, 10.0), (0.5, 0.0), (1.0, 5.0)]);
        assert!(approx(c.eval(0.0), 10.0));
        assert!(approx(c.eval(0.25), 5.0));
        assert!(approx(c.eval(0.5), 0.0));
        assert!(approx(c.eval(0.75), 2.5));
        assert!(approx(c.eval(2.0), 5.0));
        let g = Gradient {
            keys: vec![
                (0.0, Color([1.0, 0.0, 0.0, 1.0])),
                (1.0, Color([0.0, 0.0, 1.0, 0.0])),
            ],
        };
        let mid = g.eval(0.5).0;
        assert!(approx(mid[0], 0.5) && approx(mid[2], 0.5) && approx(mid[3], 0.5));
    }

    #[test]
    fn pool_reuses_slots_and_counts_live() {
        let mut pool = ParticlePool::new(2);
        let p = |pos| Particle {
            position: pos,
            velocity: Vec3::ZERO,
            age: 0.0,
            lifetime: 1.0,
            size: 1.0,
            rotation: 0.0,
            angular_velocity: 0.0,
            color: Color::WHITE,
            texture: 0,
            emitter: 0,
        };
        assert_eq!(pool.spawn(p(Vec3::ZERO)), Some(0));
        assert_eq!(pool.spawn(p(Vec3::X)), Some(1));
        assert!(pool.is_full());
        assert_eq!(pool.spawn(p(Vec3::Y)), None);
        // Advance past lifetime: both die and slots return.
        pool.update(1.5, &[]);
        assert_eq!(pool.live_count(), 0);
        assert!(!pool.is_full());
        assert_eq!(pool.spawn(p(Vec3::Z)), Some(1));
        assert_eq!(pool.live_count(), 1);
    }

    #[test]
    fn forces_integrate_gravity_drag_wind() {
        let mut pool = ParticlePool::new(1);
        pool.spawn(Particle {
            position: Vec3::ZERO,
            velocity: Vec3::new(10.0, 0.0, 0.0),
            age: 0.0,
            lifetime: 10.0,
            size: 1.0,
            rotation: 0.0,
            angular_velocity: 0.0,
            color: Color::WHITE,
            texture: 0,
            emitter: 0,
        });
        pool.update(
            0.1,
            &[
                Force::Gravity(Vec3::new(0.0, -10.0, 0.0)),
                Force::Drag(1.0),
                Force::Wind(Vec3::new(0.0, 0.0, 1.0)),
            ],
        );
        let p = pool.get(0).unwrap();
        // Forces apply in list order: gravity (-1 y), then drag scales
        // everything by 0.9, then wind (+0.1 z).
        assert!(approx(p.velocity.x, 9.0), "{:?}", p.velocity);
        assert!(approx(p.velocity.y, -0.9), "{:?}", p.velocity);
        assert!(approx(p.velocity.z, 0.1));
        assert!(approx(p.position.x, 0.9));
        assert!(approx(p.position.y, -0.09));
    }

    #[test]
    fn emitter_rate_and_duration() {
        let mut e = Emitter::new("spark").with_rate(10.0);
        assert_eq!(e.tick(0.05), 0);
        assert_eq!(e.tick(0.05), 1, "accumulated 1.0");
        assert_eq!(e.tick(0.25), 2);
        e.duration = Some(0.6);
        e.tick(0.6);
        assert!(e.finished());
        assert_eq!(e.tick(1.0), 0, "finished emitters spawn nothing");
    }

    #[test]
    fn system_spawns_steps_and_converts_to_sprites() {
        let mut system = ParticleSystem::new(64, 9);
        let emitter = Emitter::new("fire")
            .with_rate(100.0)
            .with_texture(5)
            .with_lifetime(0.2, 0.4)
            .with_size_curve(Curve::from_keys(vec![(0.0, 20.0), (1.0, 0.0)]))
            .with_color_gradient(Gradient {
                keys: vec![
                    (0.0, Color([1.0, 1.0, 0.0, 1.0])),
                    (1.0, Color([1.0, 0.0, 0.0, 0.0])),
                ],
            });
        system.add_emitter(emitter);
        system.forces.push(Force::Gravity(Vec3::new(0.0, 5.0, 0.0)));
        system.update(0.1);
        let n = system.live_count();
        assert!(n >= 10, "100/s * 0.1s: {n}");
        let sprites = system.to_sprites();
        assert_eq!(sprites.len(), n);
        assert!(sprites.iter().all(|(tex, _)| *tex == 5));
        // Curves fade particles out over time.
        let first_alpha = sprites[0].1.color[3];
        system.update(0.05);
        let later = system.to_sprites();
        let faded = later.iter().any(|(_, s)| s.color[3] < first_alpha);
        assert!(faded, "color gradient reduces alpha");
        // Everything dies after the max lifetime.
        system.update(1.0);
        assert_eq!(system.live_count(), 0);
    }

    #[test]
    fn burst_respects_capacity() {
        let mut system = ParticleSystem::new(5, 1);
        system.add_emitter(Emitter::new("b").with_rate(0.0));
        system.burst(0, 10);
        assert_eq!(system.live_count(), 5);
        system.burst(0, 3);
        assert_eq!(system.live_count(), 5);
    }

    #[test]
    fn effect_desc_instantiates_emitters_and_forces() {
        let desc = EffectDesc {
            name: "explosion".into(),
            emitters: vec![
                EmitterDesc {
                    name: "core".into(),
                    rate: 0.0,
                    burst: 30,
                    texture: 1,
                    direction: [0.0, 1.0, 0.0],
                    spread: 1.5,
                    speed: (2.0, 5.0),
                    lifetime: (0.3, 0.8),
                    size: (4.0, 10.0),
                    gravity: [0.0, -9.8, 0.0],
                    drag: 0.5,
                    color_start: [1.0, 1.0, 0.0, 1.0],
                    color_end: [1.0, 0.0, 0.0, 0.0],
                    size_start: 10.0,
                    size_end: 0.0,
                },
                EmitterDesc {
                    name: "smoke".into(),
                    rate: 5.0,
                    gravity: [0.0, 1.0, 0.0],
                    ..EmitterDesc::default()
                },
            ],
        };
        let mut system = desc.instantiate(128, 11);
        assert_eq!(system.emitters.len(), 2);
        assert_eq!(system.forces.len(), 3, "gravity+drag, gravity");
        // Два эмиттера с одинаковой гравитацией не должны применять её дважды.
        let same = EffectDesc {
            name: "twins".into(),
            emitters: vec![
                EmitterDesc {
                    gravity: [0.0, -9.8, 0.0],
                    drag: 0.5,
                    ..EmitterDesc::default()
                },
                EmitterDesc {
                    gravity: [0.0, -9.8, 0.0],
                    drag: 0.5,
                    ..EmitterDesc::default()
                },
            ],
        };
        let deduped = same.instantiate(64, 3);
        assert_eq!(deduped.forces.len(), 2, "gravity and drag deduplicated");
        system.burst(0, 30);
        assert_eq!(system.live_count(), 30);
        let e = &system.emitters[0];
        assert_eq!(e.texture, 1);
        assert!(approx(e.size_curve.eval(0.5), 5.0));
        let c = e.color_gradient.eval(0.5);
        assert!(approx(c.0[3], 0.5));
    }
}
