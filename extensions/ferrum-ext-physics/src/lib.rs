//! `ferrum-ext-physics` — reference CPU physics implementation behind the
//! Core [`PhysicsWorld`] API (Level 2 extension).
//!
//! Scope (honest MVP): sphere–sphere, sphere–AABB and sphere–plane contacts
//! with positional correction and simple restitution impulses; box–box and
//! rotational dynamics are **not** simulated (documented limitation, not
//! silently wrong). Gravity integration is semi-implicit Euler. This is a
//! genuinely usable small-world physics, and the extension point where a
//! full engine (Rapier/PhysX-class) would plug in unchanged.

use std::sync::Arc;

use ferrum_core::math::Vec3;
use ferrum_core::physics::{
    BodyDesc, BodyKind, CollisionEvent, CollisionShape, PhysicsWorld, RayHit, should_collide,
};
use ferrum_extension_api::{
    Extension, ExtensionContext, ExtensionError, ExtensionInfo, RunContext,
};

#[derive(Debug)]
struct Body {
    desc: BodyDesc,
    position: Vec3,
    velocity: Vec3,
}

/// Simple CPU physics world: dynamic spheres against static/dynamic
/// spheres, AABBs and planes, with contact events.
#[derive(Debug)]
pub struct SimplePhysicsWorld {
    bodies: Vec<Option<Body>>,
    pub gravity: Vec3,
    events: Vec<CollisionEvent>,
}

impl Default for SimplePhysicsWorld {
    fn default() -> Self {
        Self::with_gravity(Vec3::new(0.0, -9.81, 0.0))
    }
}

impl SimplePhysicsWorld {
    pub fn with_gravity(gravity: Vec3) -> Self {
        Self {
            bodies: Vec::new(),
            gravity,
            events: Vec::new(),
        }
    }

    /// Closest point on the (already world-aligned) AABB to `p`.
    fn closest_on_aabb(center: Vec3, half: Vec3, p: Vec3) -> Vec3 {
        Vec3::new(
            p.x.clamp(center.x - half.x, center.x + half.x),
            p.y.clamp(center.y - half.y, center.y + half.y),
            p.z.clamp(center.z - half.z, center.z + half.z),
        )
    }

    fn ray_sphere(
        &self,
        id: u32,
        center: Vec3,
        radius: f32,
        origin: Vec3,
        dir: Vec3,
        max: f32,
    ) -> Option<RayHit> {
        let oc = origin - center;
        let b = oc.dot(dir);
        let c = oc.length_squared() - radius * radius;
        let disc = b * b - c;
        if disc < 0.0 {
            return None;
        }
        let t = -b - disc.sqrt();
        if t < 0.0 || t > max {
            return None;
        }
        let point = origin + dir * t;
        Some(RayHit {
            body: id,
            point,
            normal: (point - center).normalize(),
            distance: t,
            toi: t,
        })
    }

    fn ray_aabb(
        &self,
        id: u32,
        center: Vec3,
        half: Vec3,
        origin: Vec3,
        dir: Vec3,
        max: f32,
    ) -> Option<RayHit> {
        let mins = center - half;
        let maxs = center + half;
        let mut tmin = 0.0f32;
        let mut tmax = max;
        let mut hit_normal = Vec3::ZERO;
        for axis in 0..3 {
            let (o, d, lo, hi) = match axis {
                0 => (origin.x, dir.x, mins.x, maxs.x),
                1 => (origin.y, dir.y, mins.y, maxs.y),
                _ => (origin.z, dir.z, mins.z, maxs.z),
            };
            if d.abs() < 1e-8 {
                if o < lo || o > hi {
                    return None;
                }
                continue;
            }
            let inv = 1.0 / d;
            let mut t0 = (lo - o) * inv;
            let mut t1 = (hi - o) * inv;
            let mut n = Vec3::ZERO;
            if axis == 0 {
                n.x = -1.0;
            } else if axis == 1 {
                n.y = -1.0;
            } else {
                n.z = -1.0;
            }
            if t0 > t1 {
                std::mem::swap(&mut t0, &mut t1);
                n = -n;
            }
            if t0 > tmin {
                tmin = t0;
                hit_normal = n;
            }
            tmax = tmax.min(t1);
            if tmax < tmin {
                return None;
            }
        }
        if tmin < 0.0 || tmin > max {
            return None;
        }
        Some(RayHit {
            body: id,
            point: origin + dir * tmin,
            normal: hit_normal,
            distance: tmin,
            toi: tmin,
        })
    }
}

impl PhysicsWorld for SimplePhysicsWorld {
    fn add_body(&mut self, desc: BodyDesc, position: Vec3) -> u32 {
        let id = self.bodies.len() as u32;
        self.bodies.push(Some(Body {
            desc,
            position,
            velocity: Vec3::ZERO,
        }));
        id
    }

    fn remove_body(&mut self, id: u32) -> bool {
        match self.bodies.get_mut(id as usize) {
            Some(slot) => slot.take().is_some(),
            None => false,
        }
    }

    fn set_velocity(&mut self, id: u32, velocity: Vec3) {
        if let Some(Some(body)) = self.bodies.get_mut(id as usize) {
            body.velocity = velocity;
        }
    }

    fn velocity(&self, id: u32) -> Option<Vec3> {
        self.bodies
            .get(id as usize)
            .and_then(|b| b.as_ref().map(|b| b.velocity))
    }

    fn position(&self, id: u32) -> Option<Vec3> {
        self.bodies
            .get(id as usize)
            .and_then(|b| b.as_ref().map(|b| b.position))
    }

    fn step(&mut self, dt: f32) {
        // Интеграция динамики.
        for body in self.bodies.iter_mut().flatten() {
            if body.desc.kind == BodyKind::Dynamic {
                body.velocity += self.gravity * dt;
                body.position += body.velocity * dt;
            } else if body.desc.kind == BodyKind::Kinematic {
                body.position += body.velocity * dt;
            }
        }
        // Контакты (пары; порядок фиксирован индексами — детерминированно).
        let n = self.bodies.len();
        for i in 0..n {
            for j in (i + 1)..n {
                let (a, b) = {
                    let ba = match &self.bodies[i] {
                        Some(b) => b,
                        None => continue,
                    };
                    let bb = match &self.bodies[j] {
                        Some(b) => b,
                        None => continue,
                    };
                    if !should_collide(&ba.desc, &bb.desc) {
                        continue;
                    }
                    (ba, bb)
                };
                // Вычисляем контакт (нормаль от a к b, глубина, точка).
                let contact = sphere_contact(self, i as u32, a, j as u32, b);
                let Some((normal, penetration, point)) = contact else {
                    continue;
                };
                self.events.push(CollisionEvent {
                    a: i as u32,
                    b: j as u32,
                    point,
                    normal,
                    penetration,
                });
                resolve_contact(&mut self.bodies, i, j, normal, penetration);
            }
        }
    }

    fn raycast(
        &self,
        origin: Vec3,
        direction: Vec3,
        max_distance: f32,
        mask: u32,
    ) -> Option<RayHit> {
        let dir = direction.normalize();
        let mut best: Option<RayHit> = None;
        for (id, slot) in self.bodies.iter().enumerate() {
            let Some(body) = slot else { continue };
            if body.desc.layer & mask == 0 {
                continue;
            }
            let hit = match body.desc.shape {
                CollisionShape::Sphere { radius } => {
                    self.ray_sphere(id as u32, body.position, radius, origin, dir, max_distance)
                }
                CollisionShape::Box { half_extents } => self.ray_aabb(
                    id as u32,
                    body.position,
                    half_extents,
                    origin,
                    dir,
                    max_distance,
                ),
                CollisionShape::Plane { normal, constant } => {
                    let denom = normal.dot(dir);
                    if denom.abs() < 1e-8 {
                        None
                    } else {
                        let t = -(normal.dot(origin) + constant) / denom;
                        if t < 0.0 || t > max_distance {
                            None
                        } else {
                            Some(RayHit {
                                body: id as u32,
                                point: origin + dir * t,
                                normal,
                                distance: t,
                                toi: t,
                            })
                        }
                    }
                }
            };
            if let Some(hit) = hit {
                if best.as_ref().is_none_or(|b| hit.distance < b.distance) {
                    best = Some(hit);
                }
            }
        }
        best
    }

    fn sphere_cast(
        &self,
        center: Vec3,
        radius: f32,
        direction: Vec3,
        max_distance: f32,
        mask: u32,
    ) -> Option<RayHit> {
        // Расширяем сферы/плоскости радиусом каста; AABB — через slab с расширенным half.
        let dir = direction.normalize();
        let mut best: Option<RayHit> = None;
        for (id, slot) in self.bodies.iter().enumerate() {
            let Some(body) = slot else { continue };
            if body.desc.layer & mask == 0 {
                continue;
            }
            let hit = match body.desc.shape {
                CollisionShape::Sphere { radius: r } => self.ray_sphere(
                    id as u32,
                    body.position,
                    r + radius,
                    center,
                    dir,
                    max_distance,
                ),
                CollisionShape::Box { half_extents } => self.ray_aabb(
                    id as u32,
                    body.position,
                    half_extents + Vec3::splat(radius),
                    center,
                    dir,
                    max_distance,
                ),
                CollisionShape::Plane { normal, constant } => {
                    let denom = normal.dot(dir);
                    if denom.abs() < 1e-8 {
                        None
                    } else {
                        let t = -(normal.dot(center) + constant - radius) / denom;
                        if t < 0.0 || t > max_distance {
                            None
                        } else {
                            Some(RayHit {
                                body: id as u32,
                                point: center + dir * t,
                                normal,
                                distance: t,
                                toi: t,
                            })
                        }
                    }
                }
            };
            if let Some(mut hit) = hit {
                // Точка/нормаль — не расширять: только расстояние/TOI честны для каста.
                hit.distance = hit.toi;
                if best.as_ref().is_none_or(|b| hit.distance < b.distance) {
                    best = Some(hit);
                }
            }
        }
        best
    }

    fn drain_events(&mut self) -> Vec<CollisionEvent> {
        std::mem::take(&mut self.events)
    }
}

fn sphere_contact(
    _world: &SimplePhysicsWorld,
    _ia: u32,
    a: &Body,
    _ib: u32,
    b: &Body,
) -> Option<(Vec3, f32, Vec3)> {
    match (a.desc.shape, b.desc.shape) {
        (CollisionShape::Sphere { radius: ra }, CollisionShape::Sphere { radius: rb }) => {
            let delta = b.position - a.position;
            let dist = delta.length();
            let min_dist = ra + rb;
            if dist >= min_dist || dist == 0.0 {
                return None;
            }
            let normal = delta / dist;
            Some((normal, min_dist - dist, a.position + normal * ra))
        }
        (CollisionShape::Sphere { radius: r }, CollisionShape::Box { half_extents }) => {
            let closest = SimplePhysicsWorld::closest_on_aabb(b.position, half_extents, a.position);
            let delta = a.position - closest;
            let dist = delta.length();
            if dist >= r || dist == 0.0 {
                return None;
            }
            // Нормаль от b(box) к a(sphere) — в терминах пары (a,b) это -normal;
            // resolve_contact использует normal как направление от a к b для сфер,
            // поэтому инвертируем здесь и она будет «от сферы к боксу».
            Some((-delta / dist, r - dist, closest))
        }
        (CollisionShape::Box { half_extents }, CollisionShape::Sphere { radius: r }) => {
            let closest = SimplePhysicsWorld::closest_on_aabb(a.position, half_extents, b.position);
            let delta = b.position - closest;
            let dist = delta.length();
            if dist >= r || dist == 0.0 {
                return None;
            }
            Some((delta / dist, r - dist, closest))
        }
        (CollisionShape::Sphere { radius: r }, CollisionShape::Plane { normal, constant }) => {
            let dist = normal.dot(a.position) + constant;
            if dist >= r {
                return None;
            }
            // Нормаль пары (sphere -> plane) = -normal плоскости.
            Some((-normal, r - dist, a.position - normal * dist))
        }
        (CollisionShape::Plane { normal, constant }, CollisionShape::Sphere { radius: r }) => {
            let dist = normal.dot(b.position) + constant;
            if dist >= r {
                return None;
            }
            Some((normal, r - dist, b.position - normal * dist))
        }
        _ => None, // box-box и plane-plane в MVP не моделируются (задокументировано)
    }
}

fn resolve_contact(
    bodies: &mut [Option<Body>],
    i: usize,
    j: usize,
    normal: Vec3, // от i к j
    penetration: f32,
) {
    let (a, b) = {
        let (left, right) = bodies.split_at_mut(j);
        (left[i].as_mut().unwrap(), right[0].as_mut().unwrap())
    };
    let a_dyn = a.desc.kind == BodyKind::Dynamic;
    let b_dyn = b.desc.kind == BodyKind::Dynamic;
    if !a_dyn && !b_dyn {
        return;
    }
    // Позиционная коррекция: статическое тело не двигаем.
    match (a_dyn, b_dyn) {
        (true, true) => {
            a.position -= normal * (penetration * 0.5);
            b.position += normal * (penetration * 0.5);
        }
        (true, false) => a.position -= normal * penetration,
        (false, true) => b.position += normal * penetration,
        (false, false) => unreachable!(),
    }
    // Импульс по нормали с restitution: относительная скорость вдоль нормали.
    let rel_vel = (b.velocity - a.velocity).dot(normal);
    if rel_vel < 0.0 {
        let restitution = (a.desc.restitution + b.desc.restitution) * 0.5;
        let impulse = -(1.0 + restitution) * rel_vel;
        let share = match (a_dyn, b_dyn) {
            (true, true) => 0.5,
            _ => 1.0,
        };
        if a_dyn {
            a.velocity -= normal * impulse * share;
        }
        if b_dyn {
            b.velocity += normal * impulse * share;
        }
    }
}

/// Shared physics world handle stored as an ECS resource by the extension.
#[derive(Debug, Clone)]
pub struct PhysicsResource(pub Arc<std::sync::Mutex<SimplePhysicsWorld>>);

impl PhysicsResource {
    pub fn new(world: SimplePhysicsWorld) -> Self {
        Self(Arc::new(std::sync::Mutex::new(world)))
    }

    pub fn with<R>(&self, f: impl FnOnce(&mut SimplePhysicsWorld) -> R) -> R {
        f(&mut self.0.lock().unwrap())
    }
}

impl Default for PhysicsResource {
    fn default() -> Self {
        Self::new(SimplePhysicsWorld::default())
    }
}

fn step_system(ctx: &mut RunContext, dt: f32) {
    if let Some(resource) = ctx.resource_mut::<PhysicsResource>() {
        resource.with(|world| world.step(dt));
    }
}

/// The simple-physics extension (register its world as a resource + step system).
pub struct PhysicsExtension {
    pub gravity: Vec3,
}

impl Default for PhysicsExtension {
    fn default() -> Self {
        Self {
            gravity: Vec3::new(0.0, -9.81, 0.0),
        }
    }
}

impl Extension for PhysicsExtension {
    fn info(&self) -> ExtensionInfo {
        ExtensionInfo::new("ferrum-ext-physics", env!("CARGO_PKG_VERSION"))
    }

    fn register(&self, ctx: &mut ExtensionContext) -> Result<(), ExtensionError> {
        ctx.insert_resource(PhysicsResource::new(SimplePhysicsWorld::with_gravity(
            self.gravity,
        )));
        ctx.register_system("physics_step", step_system);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_extension_api::ExtensionHost;

    #[test]
    fn falling_sphere_rests_on_static_box() {
        let mut world = SimplePhysicsWorld::with_gravity(Vec3::new(0.0, -10.0, 0.0));
        let ground = world.add_body(
            BodyDesc::new(CollisionShape::Box {
                half_extents: Vec3::new(5.0, 0.5, 5.0),
            })
            .with_kind(BodyKind::Static),
            Vec3::new(0.0, -0.5, 0.0),
        );
        let ball = world.add_body(
            BodyDesc::new(CollisionShape::Sphere { radius: 0.5 }),
            Vec3::new(0.0, 2.0, 0.0),
        );
        let mut saw_contact = false;
        for _ in 0..60 {
            world.step(0.05);
            if world
                .drain_events()
                .iter()
                .any(|e| e.a == ground || e.b == ground)
            {
                saw_contact = true;
            }
        }
        assert!(saw_contact, "контакт с землёй должен произойти");
        let pos = world.position(ball).unwrap();
        assert!((pos.y - 0.5).abs() < 0.15, "шар_rest y={}", pos.y);
        let vel = world.velocity(ball).unwrap();
        assert!(vel.y.abs() < 1.0, "установившаяся скорость мала: {vel:?}");
    }

    #[test]
    fn raycast_hits_sphere_and_respects_mask() {
        let mut world = SimplePhysicsWorld::default();
        let ball = world.add_body(
            BodyDesc::new(CollisionShape::Sphere { radius: 1.0 }),
            Vec3::new(0.0, 0.0, -5.0),
        );
        let hit = world
            .raycast(Vec3::ZERO, -Vec3::Z, 100.0, u32::MAX)
            .expect("hit");
        assert_eq!(hit.body, ball);
        assert!((hit.distance - 4.0).abs() < 1e-4);
        assert_eq!(hit.normal, Vec3::Z);
        // Маска без бита слоя шара — мимо.
        assert!(world.raycast(Vec3::ZERO, -Vec3::Z, 100.0, 0).is_none());
        // Промах вбок.
        assert!(
            world
                .raycast(Vec3::new(10.0, 0.0, 0.0), -Vec3::Z, 100.0, u32::MAX)
                .is_none()
        );
    }

    #[test]
    fn extension_registers_resource_and_steps() {
        let mut host = ExtensionHost::new();
        host.register_extension(&PhysicsExtension::default())
            .unwrap();
        assert!(host.world().has_resource::<PhysicsResource>());
        let resource = host.world().resource::<PhysicsResource>().unwrap().clone();
        let ball = resource.with(|w| {
            w.add_body(
                BodyDesc::new(CollisionShape::Sphere { radius: 0.5 }),
                Vec3::new(0.0, 1.0, 0.0),
            )
        });
        host.run_systems(0.1);
        let y = resource.with(|w| w.position(ball)).unwrap().y;
        assert!(y < 1.0, "гравитация должна уронить шар: y={y}");
    }
}
