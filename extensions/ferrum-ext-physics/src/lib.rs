//! `ferrum-ext-physics` — reference CPU physics implementation behind the
//! Core [`PhysicsWorld`] API (Level 2 extension).
//!
//! Scope: sphere–sphere, sphere–AABB, AABB–AABB, sphere/box–plane contacts
//! with positional correction and simple restitution impulses; distance,
//! spring and fixed joints (with optional break force); and swept CCD
//! substepping for fast bodies. Rotational dynamics are **not** simulated
//! (documented limitation, not silently wrong): boxes are axis-aligned
//! and joint anchors are position offsets. Gravity integration is
//! semi-implicit Euler. This is a genuinely usable small-world physics,
//! and the extension point where a full engine (Rapier/PhysX-class)
//! would plug in unchanged.

use std::sync::Arc;

use ferrum_core::math::Vec3;
use ferrum_core::physics::{
    BodyDesc, BodyKind, CcdMode, CollisionEvent, CollisionShape, JointDesc, JointKind,
    PhysicsWorld, RayHit, should_collide,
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

#[derive(Debug, Clone, Copy)]
struct Joint {
    desc: JointDesc,
    /// Resolved rest length (for `Fixed`, captured at insertion time).
    rest_length: f32,
}

/// Simple CPU physics world: dynamic spheres/boxes against
/// static/dynamic spheres, AABBs and planes, joints and CCD, with
/// contact events.
#[derive(Debug)]
pub struct SimplePhysicsWorld {
    bodies: Vec<Option<Body>>,
    joints: Vec<Option<Joint>>,
    broken_joints: Vec<u32>,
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
            joints: Vec::new(),
            broken_joints: Vec::new(),
            gravity,
            events: Vec::new(),
        }
    }

    fn body(&self, id: u32) -> Option<&Body> {
        self.bodies.get(id as usize).and_then(Option::as_ref)
    }

    fn add_joint_inner(&mut self, joint: JointDesc) -> u32 {
        let (Some(a), Some(b)) = (self.body(joint.a), self.body(joint.b)) else {
            return u32::MAX;
        };
        let rest_length = match joint.kind {
            JointKind::Distance { rest_length, .. } => rest_length,
            JointKind::Spring { rest_length, .. } => rest_length,
            JointKind::Fixed { anchor_a, anchor_b } => {
                ((b.position + anchor_b) - (a.position + anchor_a)).length()
            }
        };
        let id = self.joints.len() as u32;
        self.joints.push(Some(Joint {
            desc: joint,
            rest_length,
        }));
        id
    }

    /// Add a joint (see [`crate::PhysicsWorld::add_joint`] for the trait
    /// entry point; this inherent wrapper needs no trait import).
    /// Returns `u32::MAX` when either body does not exist.
    pub fn add_joint(&mut self, joint: JointDesc) -> u32 {
        self.add_joint_inner(joint)
    }

    pub fn remove_joint(&mut self, id: u32) -> bool {
        match self.joints.get_mut(id as usize) {
            Some(slot) => slot.take().is_some(),
            None => false,
        }
    }

    pub fn joint_count(&self) -> usize {
        self.joints.iter().filter(|j| j.is_some()).count()
    }

    /// Joint ids broken by `break_force` since the last call.
    pub fn drain_broken_joints(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.broken_joints)
    }

    pub fn set_ccd(&mut self, id: u32, mode: CcdMode) {
        if let Some(Some(body)) = self.bodies.get_mut(id as usize) {
            body.desc.ccd = mode;
        }
    }

    /// Substep count so swept-CCD bodies move at most ~half their
    /// smallest extent per substep (capped at 128).
    fn ccd_substeps(&self, dt: f32) -> usize {
        let mut max_substeps = 1usize;
        for body in self.bodies.iter().flatten() {
            if body.desc.ccd != CcdMode::Swept || body.desc.kind == BodyKind::Static {
                continue;
            }
            let limit = match body.desc.shape {
                CollisionShape::Sphere { radius } => radius * 0.5,
                CollisionShape::Box { half_extents } => {
                    half_extents.x.min(half_extents.y).min(half_extents.z) * 0.5
                }
                CollisionShape::Capsule { radius, .. } => radius * 0.5,
                CollisionShape::Plane { .. } => continue,
            };
            if limit <= 1e-6 {
                continue;
            }
            let displacement = body.velocity.length() * dt;
            let n = ((displacement / limit).ceil() as usize).clamp(1, 128);
            max_substeps = max_substeps.max(n);
        }
        max_substeps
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
        if !radius.is_finite() || radius < 0.0 || !dir.is_finite() || !center.is_finite() {
            return None;
        }
        let oc = origin - center;
        let b = oc.dot(dir);
        let c = oc.length_squared() - radius * radius;
        if !b.is_finite() || !c.is_finite() {
            return None;
        }
        if c < 0.0 {
            // Origin inside the sphere: hit at distance 0 with the
            // outward radial normal (against -dir at the exact centre).
            let normal = if oc.length_squared() > 0.0 {
                oc.normalize()
            } else {
                -dir
            };
            return Some(RayHit {
                body: id,
                point: origin,
                normal,
                distance: 0.0,
                toi: 0.0,
            });
        }
        let disc = b * b - c;
        if disc < 0.0 || !disc.is_finite() {
            return None;
        }
        let t = -b - disc.sqrt();
        if t < 0.0 || t > max {
            return None;
        }
        let point = origin + dir * t;
        let radial = point - center;
        let normal = if radial.length_squared() > 0.0 {
            radial.normalize()
        } else {
            -dir
        };
        Some(RayHit {
            body: id,
            point,
            normal,
            distance: t,
            toi: t,
        })
    }

    /// Ray vs Y-aligned capsule: the cylinder side plus the two end
    /// hemispheres; the nearest valid hit wins.
    #[allow(clippy::too_many_arguments)]
    fn ray_capsule(
        &self,
        id: u32,
        center: Vec3,
        radius: f32,
        half_height: f32,
        origin: Vec3,
        dir: Vec3,
        max: f32,
    ) -> Option<RayHit> {
        if !radius.is_finite()
            || radius < 0.0
            || !half_height.is_finite()
            || half_height < 0.0
            || !center.is_finite()
        {
            return None;
        }
        let hh = half_height;
        let bottom = center - Vec3::new(0.0, hh, 0.0);
        let top = center + Vec3::new(0.0, hh, 0.0);
        let mut best: Option<RayHit> = None;
        // End hemispheres (a capsule of half_height 0 is a sphere).
        for cap in [bottom, top] {
            if let Some(hit) = self.ray_sphere(id, cap, radius, origin, dir, max) {
                if best.as_ref().is_none_or(|b| hit.distance < b.distance) {
                    best = Some(hit);
                }
            }
        }
        // Cylindrical side: solve in the XZ plane, then keep only hits
        // whose Y lies within the segment span.
        let oc = Vec3::new(origin.x - center.x, 0.0, origin.z - center.z);
        let d2 = Vec3::new(dir.x, 0.0, dir.z);
        let a = d2.dot(d2);
        if a > 1e-8 {
            let b = oc.dot(d2);
            let c = oc.dot(oc) - radius * radius;
            let disc = b * b - a * c;
            if disc >= 0.0 {
                let t = (-b - disc.sqrt()) / a;
                if t >= 0.0 && t <= max {
                    let point = origin + dir * t;
                    if point.y >= bottom.y && point.y <= top.y {
                        let radial = Vec3::new(point.x - center.x, 0.0, point.z - center.z);
                        let normal = if radial.length_squared() > 0.0 {
                            radial.normalize()
                        } else {
                            -dir
                        };
                        if best.as_ref().is_none_or(|b| t < b.distance) {
                            best = Some(RayHit {
                                body: id,
                                point,
                                normal,
                                distance: t,
                                toi: t,
                            });
                        }
                    }
                }
            }
        }
        best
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
        if !half.is_finite()
            || half.x < 0.0
            || half.y < 0.0
            || half.z < 0.0
            || !dir.is_finite()
            || dir.length_squared() <= 0.0
            || !center.is_finite()
        {
            return None;
        }
        let mins = center - half;
        let maxs = center + half;
        let inside = (mins.x..=maxs.x).contains(&origin.x)
            && (mins.y..=maxs.y).contains(&origin.y)
            && (mins.z..=maxs.z).contains(&origin.z);
        if inside {
            // Origin inside the box: hit at 0 with the exit-face
            // normal on the dominant direction axis (never zero —
            // the slab path below would otherwise emit ZERO normal).
            let (ax, ay, az) = (dir.x.abs(), dir.y.abs(), dir.z.abs());
            let normal = if ax >= ay && ax >= az {
                Vec3::new(dir.x.signum(), 0.0, 0.0)
            } else if ay >= az {
                Vec3::new(0.0, dir.y.signum(), 0.0)
            } else {
                Vec3::new(0.0, 0.0, dir.z.signum())
            };
            return Some(RayHit {
                body: id,
                point: origin,
                normal,
                distance: 0.0,
                toi: 0.0,
            });
        }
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
        if tmin < 0.0 || tmin > max || !tmin.is_finite() || hit_normal.length_squared() <= 0.0 {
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

impl SimplePhysicsWorld {
    /// Conservative AABB of a body (sphere/box/plane/capsule), used by
    /// the broadphase. Planes are infinite, so they get an astronomically
    /// large box: they are paired with everything, as before.
    fn body_bounds(body: &Body) -> (Vec3, Vec3) {
        let p = body.position;
        match body.desc.shape {
            CollisionShape::Sphere { radius } => {
                let r = Vec3::splat(radius.abs());
                (p - r, p + r)
            }
            CollisionShape::Box { half_extents } => {
                let h = Vec3::new(
                    half_extents.x.abs(),
                    half_extents.y.abs(),
                    half_extents.z.abs(),
                );
                (p - h, p + h)
            }
            CollisionShape::Capsule {
                radius,
                half_height,
            } => {
                let r = radius.abs();
                let h = Vec3::new(r, half_height.abs() + r, r);
                (p - h, p + h)
            }
            CollisionShape::Plane { .. } => {
                let big = Vec3::splat(1.0e30);
                (p - big, p + big)
            }
        }
    }

    /// Candidate pairs via a spatial hash grid (cell = the largest
    /// body extent, so every body spans at most 2x2x2 cells). Pairs are
    /// returned sorted and deduplicated: the same deterministic order the
    /// old O(n^2) loop produced. Planes skip the grid and pair with all.
    fn broadphase_pairs(&self) -> Vec<(usize, usize)> {
        let n = self.bodies.len();
        let mut bounds: Vec<Option<(Vec3, Vec3)>> = vec![None; n];
        let mut max_extent = 0.0f32;
        for i in 0..n {
            if let Some(body) = &self.bodies[i] {
                let (min, max) = Self::body_bounds(body);
                // Плоскости бесконечны: их «габарит» не должен задавать
                // размер ячейки (иначе сетка вырождается в одну ячейку и
                // broadphase снова O(n^2)). Их пары добавляются перебором.
                if !matches!(body.desc.shape, CollisionShape::Plane { .. }) {
                    let extent = (max - min).max_element();
                    if extent.is_finite() {
                        max_extent = max_extent.max(extent);
                    }
                }
                bounds[i] = Some((min, max));
            }
        }
        // Пустой/крошечный мир: полный перебор дешевле хэша.
        if n < 8 || max_extent <= 0.0 {
            let live: Vec<usize> = (0..n).filter(|&i| self.bodies[i].is_some()).collect();
            let mut pairs = Vec::new();
            for (a, &i) in live.iter().enumerate() {
                for &j in &live[a + 1..] {
                    pairs.push((i, j));
                }
            }
            return pairs;
        }
        let cell = max_extent.max(1e-4);
        let key = |p: Vec3| -> (i64, i64, i64) {
            (
                (p.x / cell).floor() as i64,
                (p.y / cell).floor() as i64,
                (p.z / cell).floor() as i64,
            )
        };
        let mut grid: std::collections::HashMap<(i64, i64, i64), Vec<usize>> =
            std::collections::HashMap::new();
        let mut planes: Vec<usize> = Vec::new();
        for i in 0..n {
            let Some((min, max)) = bounds[i] else {
                continue;
            };
            if matches!(
                self.bodies[i].as_ref().map(|b| &b.desc.shape),
                Some(CollisionShape::Plane { .. })
            ) {
                planes.push(i);
                continue;
            }
            let (lo, hi) = (key(min), key(max));
            for x in lo.0..=hi.0 {
                for y in lo.1..=hi.1 {
                    for z in lo.2..=hi.2 {
                        grid.entry((x, y, z)).or_default().push(i);
                    }
                }
            }
        }
        let mut pairs: Vec<(usize, usize)> = Vec::new();
        for mut cell_bodies in grid.into_values() {
            if cell_bodies.len() < 2 {
                continue;
            }
            cell_bodies.sort_unstable();
            for (a, &i) in cell_bodies.iter().enumerate() {
                for &j in &cell_bodies[a + 1..] {
                    if let (Some((amin, amax)), Some((bmin, bmax))) = (bounds[i], bounds[j]) {
                        if amin.x <= bmax.x
                            && bmin.x <= amax.x
                            && amin.y <= bmax.y
                            && bmin.y <= amax.y
                            && amin.z <= bmax.z
                            && bmin.z <= amax.z
                        {
                            pairs.push((i, j));
                        }
                    }
                }
            }
        }
        for &p in &planes {
            for (k, body) in self.bodies.iter().enumerate() {
                if k == p || body.is_none() {
                    continue;
                }
                pairs.push((p.min(k), p.max(k)));
            }
        }
        pairs.sort_unstable();
        pairs.dedup();
        pairs
    }

    fn resolve_pairs(&mut self) {
        // Контакты (пары; порядок фиксирован индексами — детерминированно).
        for (i, j) in self.broadphase_pairs() {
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

    fn break_joint(&mut self, index: usize) {
        if let Some(slot) = self.joints.get_mut(index) {
            if slot.take().is_some() {
                self.broken_joints.push(index as u32);
            }
        }
    }

    fn apply_joints(&mut self, dt: f32) {
        if self.joints.is_empty() {
            return;
        }
        // Фаза 1: пружины (один проход, силы как изменения скорости).
        for ji in 0..self.joints.len() {
            let Some(joint) = self.joints[ji] else {
                continue;
            };
            let JointKind::Spring {
                stiffness,
                damping,
                anchor_a,
                anchor_b,
                ..
            } = joint.desc.kind
            else {
                continue;
            };
            let (pa, pb, va, vb, a_dyn, b_dyn) =
                match (self.body(joint.desc.a), self.body(joint.desc.b)) {
                    (Some(a), Some(b)) => (
                        a.position,
                        b.position,
                        a.velocity,
                        b.velocity,
                        a.desc.kind == BodyKind::Dynamic,
                        b.desc.kind == BodyKind::Dynamic,
                    ),
                    _ => continue,
                };
            let delta = (pb + anchor_b) - (pa + anchor_a);
            let len = delta.length();
            if len < 1e-8 {
                continue;
            }
            let dir = delta / len;
            let rel = (vb - va).dot(dir);
            let force = stiffness * (len - joint.rest_length) + damping * rel;
            if joint.desc.break_force > 0.0 && force.abs() > joint.desc.break_force {
                self.break_joint(ji);
                continue;
            }
            let (wa, wb) = dynamic_weights(a_dyn, b_dyn);
            if wa > 0.0 {
                if let Some(Some(body)) = self.bodies.get_mut(joint.desc.a as usize) {
                    body.velocity += dir * (force * dt * wa);
                }
            }
            if wb > 0.0 {
                if let Some(Some(body)) = self.bodies.get_mut(joint.desc.b as usize) {
                    body.velocity -= dir * (force * dt * wb);
                }
            }
        }
        // Фаза 2: жёсткие дистанции (distance/fixed) — позиционная
        // проекция в 3 итерации + гашение радиальной скорости.
        for iteration in 0..3 {
            for ji in 0..self.joints.len() {
                let Some(joint) = self.joints[ji] else {
                    continue;
                };
                let (anchor_a, anchor_b) = match joint.desc.kind {
                    JointKind::Distance {
                        anchor_a, anchor_b, ..
                    } => (anchor_a, anchor_b),
                    JointKind::Fixed { anchor_a, anchor_b } => (anchor_a, anchor_b),
                    JointKind::Spring { .. } => continue,
                };
                let (pa, pb, va, vb, a_dyn, b_dyn) =
                    match (self.body(joint.desc.a), self.body(joint.desc.b)) {
                        (Some(a), Some(b)) => (
                            a.position,
                            b.position,
                            a.velocity,
                            b.velocity,
                            a.desc.kind == BodyKind::Dynamic,
                            b.desc.kind == BodyKind::Dynamic,
                        ),
                        _ => continue,
                    };
                let delta = (pb + anchor_b) - (pa + anchor_a);
                let len = delta.length();
                if len < 1e-8 {
                    continue;
                }
                let dir = delta / len;
                let diff = len - joint.rest_length;
                if iteration == 0
                    && joint.desc.break_force > 0.0
                    && diff.abs() / dt.max(1e-6) > joint.desc.break_force
                {
                    self.break_joint(ji);
                    continue;
                }
                let (wa, wb) = dynamic_weights(a_dyn, b_dyn);
                if wa > 0.0 {
                    if let Some(Some(body)) = self.bodies.get_mut(joint.desc.a as usize) {
                        body.position += dir * (diff * wa);
                    }
                }
                if wb > 0.0 {
                    if let Some(Some(body)) = self.bodies.get_mut(joint.desc.b as usize) {
                        body.position -= dir * (diff * wb);
                    }
                }
                if iteration == 0 && (wa > 0.0 || wb > 0.0) {
                    let rel = (vb - va).dot(dir);
                    if wa > 0.0 {
                        if let Some(Some(body)) = self.bodies.get_mut(joint.desc.a as usize) {
                            body.velocity += dir * (rel * wa);
                        }
                    }
                    if wb > 0.0 {
                        if let Some(Some(body)) = self.bodies.get_mut(joint.desc.b as usize) {
                            body.velocity -= dir * (rel * wb);
                        }
                    }
                }
            }
        }
    }
}

fn dynamic_weights(a_dyn: bool, b_dyn: bool) -> (f32, f32) {
    match (a_dyn, b_dyn) {
        (true, true) => (0.5, 0.5),
        (true, false) => (1.0, 0.0),
        (false, true) => (0.0, 1.0),
        (false, false) => (0.0, 0.0),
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
        // NaN passes `dt <= 0.0` as false; one NaN step would poison
        // every body's position/velocity permanently.
        if !dt.is_finite() || dt <= 0.0 {
            return;
        }
        // Гравитация — один раз на шаг; движение — сабстепами для CCD.
        for body in self.bodies.iter_mut().flatten() {
            if body.desc.kind == BodyKind::Dynamic {
                body.velocity += self.gravity * dt;
            }
        }
        let substeps = self.ccd_substeps(dt);
        let h = dt / substeps as f32;
        for _ in 0..substeps {
            for body in self.bodies.iter_mut().flatten() {
                if matches!(body.desc.kind, BodyKind::Dynamic | BodyKind::Kinematic) {
                    body.position += body.velocity * h;
                }
            }
            self.resolve_pairs();
            self.apply_joints(h);
        }
    }

    fn add_joint(&mut self, joint: JointDesc) -> u32 {
        self.add_joint_inner(joint)
    }

    fn remove_joint(&mut self, id: u32) -> bool {
        // Inherent helper under a trait-shaped name; delegate without
        // recursing into this trait method via the resolved inherent fn.
        match self.joints.get_mut(id as usize) {
            Some(slot) => slot.take().is_some(),
            None => false,
        }
    }

    fn joint_count(&self) -> usize {
        self.joints.iter().filter(|j| j.is_some()).count()
    }

    fn set_ccd(&mut self, id: u32, mode: CcdMode) {
        if let Some(Some(body)) = self.bodies.get_mut(id as usize) {
            body.desc.ccd = mode;
        }
    }

    fn raycast(
        &self,
        origin: Vec3,
        direction: Vec3,
        max_distance: f32,
        mask: u32,
    ) -> Option<RayHit> {
        // Zero/NaN/Inf directions normalize to NaN in glam and would
        // otherwise fall through every comparison into bogus hits.
        if !direction.is_finite()
            || direction.length_squared() <= 0.0
            || !max_distance.is_finite()
            || max_distance < 0.0
            || !origin.is_finite()
        {
            return None;
        }
        let dir = direction.normalize();
        if !dir.is_finite() {
            return None;
        }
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
                CollisionShape::Capsule {
                    radius,
                    half_height,
                } => self.ray_capsule(
                    id as u32,
                    body.position,
                    radius,
                    half_height,
                    origin,
                    dir,
                    max_distance,
                ),
                CollisionShape::Plane { normal, constant } => {
                    let denom = normal.dot(dir);
                    if !normal.is_finite() || normal.length_squared() <= 0.0 || denom.abs() < 1e-8 {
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
        if !direction.is_finite()
            || direction.length_squared() <= 0.0
            || !max_distance.is_finite()
            || max_distance < 0.0
            || !radius.is_finite()
            || radius < 0.0
            || !center.is_finite()
        {
            return None;
        }
        let dir = direction.normalize();
        if !dir.is_finite() {
            return None;
        }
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
                CollisionShape::Capsule {
                    radius: r,
                    half_height,
                } => self.ray_capsule(
                    id as u32,
                    body.position,
                    r + radius,
                    half_height,
                    center,
                    dir,
                    max_distance,
                ),
                CollisionShape::Plane { normal, constant } => {
                    let denom = normal.dot(dir);
                    if !normal.is_finite() || normal.length_squared() <= 0.0 || denom.abs() < 1e-8 {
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
            if dist >= r {
                return None;
            }
            if dist > 1e-8 {
                // Нормаль от b(box) к a(sphere) — в терминах пары (a,b) это -normal;
                // resolve_contact использует normal как направление от a к b для сфер,
                // поэтому инвертируем здесь и она будет «от сферы к боксу».
                return Some((-delta / dist, r - dist, closest));
            }
            // Центр сферы внутри бокса: выталкиваем через ближайшую грань.
            let (escape, depth, face) = sphere_box_escape(a.position, b.position, half_extents);
            Some((-escape, depth + r, face))
        }
        (CollisionShape::Box { half_extents }, CollisionShape::Sphere { radius: r }) => {
            let closest = SimplePhysicsWorld::closest_on_aabb(a.position, half_extents, b.position);
            let delta = b.position - closest;
            let dist = delta.length();
            if dist >= r {
                return None;
            }
            if dist > 1e-8 {
                return Some((delta / dist, r - dist, closest));
            }
            let (escape, depth, face) = sphere_box_escape(b.position, a.position, half_extents);
            Some((escape, depth + r, face))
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
        (CollisionShape::Box { half_extents: ha }, CollisionShape::Box { half_extents: hb }) => {
            // AABB–AABB: нормаль по оси минимального перекрытия.
            let d = b.position - a.position;
            let da = [d.x, d.y, d.z];
            let haa = [ha.x, ha.y, ha.z];
            let hba = [hb.x, hb.y, hb.z];
            let overlap = [
                haa[0] + hba[0] - da[0].abs(),
                haa[1] + hba[1] - da[1].abs(),
                haa[2] + hba[2] - da[2].abs(),
            ];
            if overlap.iter().any(|&o| o <= 0.0) {
                return None;
            }
            let mut axis = 0usize;
            for i in 1..3 {
                if overlap[i] < overlap[axis] {
                    axis = i;
                }
            }
            let sign = if da[axis] >= 0.0 { 1.0 } else { -1.0 };
            let normal = match axis {
                0 => Vec3::new(sign, 0.0, 0.0),
                1 => Vec3::new(0.0, sign, 0.0),
                _ => Vec3::new(0.0, 0.0, sign),
            };
            // Центр области перекрытия — точка контакта.
            let lo = (a.position - ha).max(b.position - hb);
            let hi = (a.position + ha).min(b.position + hb);
            Some((normal, overlap[axis], (lo + hi) * 0.5))
        }
        (CollisionShape::Box { half_extents }, CollisionShape::Plane { normal, constant }) => {
            let (s_min, corner) =
                box_deepest_plane_point(a.position, half_extents, normal, constant);
            if s_min >= 0.0 {
                return None;
            }
            // Нормаль пары (box -> plane) = -normal плоскости.
            Some((-normal, -s_min, corner - normal * s_min))
        }
        (CollisionShape::Plane { normal, constant }, CollisionShape::Box { half_extents }) => {
            let (s_min, corner) =
                box_deepest_plane_point(b.position, half_extents, normal, constant);
            if s_min >= 0.0 {
                return None;
            }
            Some((normal, -s_min, corner - normal * s_min))
        }
        (
            CollisionShape::Capsule {
                radius: ra,
                half_height: ha,
            },
            CollisionShape::Capsule {
                radius: rb,
                half_height: hb,
            },
        ) => {
            let (pa, pb) = closest_points_segments(
                a.position - Vec3::Y * ha,
                a.position + Vec3::Y * ha,
                b.position - Vec3::Y * hb,
                b.position + Vec3::Y * hb,
            );
            let delta = pb - pa;
            let dist = delta.length();
            let min_dist = ra + rb;
            if dist >= min_dist {
                return None;
            }
            let normal = if dist > 1e-8 { delta / dist } else { Vec3::Y };
            Some((normal, min_dist - dist, pa + normal * ra))
        }
        (
            CollisionShape::Capsule {
                radius: r,
                half_height: h,
            },
            CollisionShape::Sphere { radius: rs },
        ) => {
            let (pa, _) = closest_point_segment(
                b.position,
                a.position - Vec3::Y * h,
                a.position + Vec3::Y * h,
            );
            let delta = b.position - pa;
            let dist = delta.length();
            let min_dist = r + rs;
            if dist >= min_dist || dist == 0.0 {
                return None;
            }
            Some((delta / dist, min_dist - dist, pa + delta / dist * r))
        }
        (
            CollisionShape::Sphere { radius: rs },
            CollisionShape::Capsule {
                radius: r,
                half_height: h,
            },
        ) => {
            let (pa, _) = closest_point_segment(
                a.position,
                b.position - Vec3::Y * h,
                b.position + Vec3::Y * h,
            );
            let delta = a.position - pa;
            let dist = delta.length();
            let min_dist = r + rs;
            if dist >= min_dist || dist == 0.0 {
                return None;
            }
            // Normal from sphere(a) to capsule(b).
            Some((-delta / dist, min_dist - dist, pa - delta / dist * r))
        }
        (
            CollisionShape::Capsule {
                radius: r,
                half_height: h,
            },
            CollisionShape::Box { half_extents },
        ) => {
            let (axis_point, _) = closest_point_segment(
                b.position,
                a.position - Vec3::Y * h,
                a.position + Vec3::Y * h,
            );
            let closest = SimplePhysicsWorld::closest_on_aabb(b.position, half_extents, axis_point);
            let delta = axis_point - closest;
            let dist = delta.length();
            if dist >= r || dist == 0.0 {
                return None;
            }
            Some((-delta / dist, r - dist, closest))
        }
        (
            CollisionShape::Box { half_extents },
            CollisionShape::Capsule {
                radius: r,
                half_height: h,
            },
        ) => {
            let (axis_point, _) = closest_point_segment(
                a.position,
                b.position - Vec3::Y * h,
                b.position + Vec3::Y * h,
            );
            let closest = SimplePhysicsWorld::closest_on_aabb(a.position, half_extents, axis_point);
            let delta = axis_point - closest;
            let dist = delta.length();
            if dist >= r || dist == 0.0 {
                return None;
            }
            Some((delta / dist, r - dist, closest))
        }
        (
            CollisionShape::Capsule {
                radius: r,
                half_height: h,
            },
            CollisionShape::Plane { normal, constant },
        ) => {
            let (bottom, top) = (a.position - Vec3::Y * h, a.position + Vec3::Y * h);
            // Deepest signed distance among the segment endpoints.
            let sb = normal.dot(bottom) + constant;
            let st = normal.dot(top) + constant;
            let (s_min, point) = if sb < st { (sb, bottom) } else { (st, top) };
            if s_min >= r {
                return None;
            }
            Some((-normal, r - s_min, point - normal * s_min))
        }
        (
            CollisionShape::Plane { normal, constant },
            CollisionShape::Capsule {
                radius: r,
                half_height: h,
            },
        ) => {
            let (bottom, top) = (b.position - Vec3::Y * h, b.position + Vec3::Y * h);
            let sb = normal.dot(bottom) + constant;
            let st = normal.dot(top) + constant;
            let (s_min, point) = if sb < st { (sb, bottom) } else { (st, top) };
            if s_min >= r {
                return None;
            }
            Some((normal, r - s_min, point - normal * s_min))
        }
        _ => None, // plane-plane не моделируется
    }
}

/// Closest point on segment `[a, b]` to `p`, and the segment parameter.
fn closest_point_segment(p: Vec3, a: Vec3, b: Vec3) -> (Vec3, f32) {
    let ab = b - a;
    let len2 = ab.length_squared();
    if len2 <= 1e-12 {
        return (a, 0.0);
    }
    let t = ((p - a).dot(ab) / len2).clamp(0.0, 1.0);
    (a + ab * t, t)
}

/// Closest points between two segments `[p1,q1]` and `[p2,q2]`
/// (Ericson, Real-Time Collision Detection, 5.1.9).
fn closest_points_segments(p1: Vec3, q1: Vec3, p2: Vec3, q2: Vec3) -> (Vec3, Vec3) {
    let d1 = q1 - p1;
    let d2 = q2 - p2;
    let r = p1 - p2;
    let a = d1.dot(d1);
    let e = d2.dot(d2);
    let f = d2.dot(r);
    let (mut s, mut t);
    if a <= 1e-12 && e <= 1e-12 {
        return (p1, p2);
    }
    if a <= 1e-12 {
        s = 0.0;
        t = (f / e).clamp(0.0, 1.0);
    } else {
        let c = d1.dot(r);
        if e <= 1e-12 {
            t = 0.0;
            s = (-c / a).clamp(0.0, 1.0);
        } else {
            let b = d1.dot(d2);
            let denom = a * e - b * b;
            s = if denom > 1e-12 {
                ((b * f - c * e) / denom).clamp(0.0, 1.0)
            } else {
                0.0
            };
            t = (b * s + f) / e;
            if t < 0.0 {
                t = 0.0;
                s = (-c / a).clamp(0.0, 1.0);
            } else if t > 1.0 {
                t = 1.0;
                s = ((b - c) / a).clamp(0.0, 1.0);
            }
        }
    }
    (p1 + d1 * s, p2 + d2 * t)
}

/// Sphere centre inside an AABB: nearest face gives the escape
/// direction (box → sphere), escape distance and the face point.
fn sphere_box_escape(center: Vec3, box_center: Vec3, half: Vec3) -> (Vec3, f32, Vec3) {
    let faces: [(f32, Vec3); 6] = [
        ((box_center.x + half.x) - center.x, Vec3::X),
        (center.x - (box_center.x - half.x), -Vec3::X),
        ((box_center.y + half.y) - center.y, Vec3::Y),
        (center.y - (box_center.y - half.y), -Vec3::Y),
        ((box_center.z + half.z) - center.z, Vec3::Z),
        (center.z - (box_center.z - half.z), -Vec3::Z),
    ];
    let &(depth, normal) = faces
        .iter()
        .min_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal))
        .unwrap();
    (normal, depth.max(0.0), center + normal * depth.max(0.0))
}

/// Deepest (most negative signed distance) AABB corner against a plane
/// `normal·p + constant >= 0` free half-space.
fn box_deepest_plane_point(center: Vec3, half: Vec3, normal: Vec3, constant: f32) -> (f32, Vec3) {
    let mut best = (f32::INFINITY, center);
    for sx in [-1.0f32, 1.0] {
        for sy in [-1.0f32, 1.0] {
            for sz in [-1.0f32, 1.0] {
                let corner = center + Vec3::new(sx * half.x, sy * half.y, sz * half.z);
                let s = normal.dot(corner) + constant;
                if s < best.0 {
                    best = (s, corner);
                }
            }
        }
    }
    best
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
    fn broadphase_is_superset_of_brute_force_and_deterministic() {
        let mut world = SimplePhysicsWorld::with_gravity(Vec3::ZERO);
        // 40 тел вперемешку: плотная куча и далёкие одиночки.
        for i in 0..40 {
            let p = if i % 5 == 0 {
                Vec3::new(i as f32 * 50.0, 0.0, 0.0)
            } else {
                Vec3::new((i % 7) as f32 * 1.5, (i % 3) as f32, (i % 4) as f32 * 1.2)
            };
            world.add_body(BodyDesc::new(CollisionShape::Sphere { radius: 1.0 }), p);
        }
        world.add_body(
            BodyDesc::new(CollisionShape::Plane {
                normal: Vec3::Y,
                constant: 0.0,
            }),
            Vec3::ZERO,
        );
        let pairs = world.broadphase_pairs();
        // Детерминированный порядок: отсортировано и без дублей.
        let mut sorted = pairs.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(pairs, sorted, "pairs must be sorted and unique");
        // Каждая реально пересекающаяся AABB-пара найдена (grid-фальшивые
        // пары только шире, но не уже полного перебора).
        let n = world.bodies.len();
        for i in 0..n {
            for j in (i + 1)..n {
                let (Some(a), Some(b)) = (&world.bodies[i], &world.bodies[j]) else {
                    continue;
                };
                let (amin, amax) = SimplePhysicsWorld::body_bounds(a);
                let (bmin, bmax) = SimplePhysicsWorld::body_bounds(b);
                let overlaps = amin.x <= bmax.x
                    && bmin.x <= amax.x
                    && amin.y <= bmax.y
                    && bmin.y <= amax.y
                    && amin.z <= bmax.z
                    && bmin.z <= amax.z;
                if overlaps {
                    assert!(
                        pairs.contains(&(i, j)),
                        "broadphase missed overlapping pair ({i}, {j})"
                    );
                }
            }
        }
        // Два прогона дают одинаковый результат.
        assert_eq!(pairs, world.broadphase_pairs());
    }

    #[test]
    fn broadphase_pairs_everything_with_planes() {
        let mut world = SimplePhysicsWorld::with_gravity(Vec3::ZERO);
        let floor = world.add_body(
            BodyDesc::new(CollisionShape::Plane {
                normal: Vec3::Y,
                constant: 0.0,
            }),
            Vec3::ZERO,
        );
        let far = world.add_body(
            BodyDesc::new(CollisionShape::Sphere { radius: 0.5 }),
            Vec3::new(10_000.0, 5.0, -10_000.0),
        );
        let pairs = world.broadphase_pairs();
        let (a, b) = (floor as usize, far as usize);
        assert!(pairs.contains(&(a.min(b), a.max(b))));
    }

    #[test]
    fn plane_does_not_inflate_the_grid_cell() {
        // Регрессия: грань плоскости ±1e30 задавала размер ячейки, все тела
        // попадали в одну ячейку и broadphase вырождался в O(n^2).
        let mut with_plane = SimplePhysicsWorld::with_gravity(Vec3::ZERO);
        with_plane.add_body(
            BodyDesc::new(CollisionShape::Plane {
                normal: Vec3::Y,
                constant: 0.0,
            }),
            Vec3::ZERO,
        );
        let mut without_plane = SimplePhysicsWorld::with_gravity(Vec3::ZERO);
        for i in 0..40 {
            let p = Vec3::new((i % 10) as f32 * 2.0, (i / 10) as f32, (i % 3) as f32);
            let desc = BodyDesc::new(CollisionShape::Sphere { radius: 0.5 });
            with_plane.add_body(desc, p);
            without_plane.add_body(desc, p);
        }
        let n = 40usize;
        let with = with_plane.broadphase_pairs().len();
        let without = without_plane.broadphase_pairs().len();
        // Плоскость добавляет ровно n пар (со всеми телами), а сетка по шарам
        // должна остаться такой же мелкой.
        assert_eq!(with, without + n, "with={with} without={without}");
        assert!(without < n * (n - 1) / 2, "grid must prune distant pairs");
    }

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
    fn non_finite_dt_does_not_poison_bodies() {
        let mut world = SimplePhysicsWorld::with_gravity(Vec3::new(0.0, -10.0, 0.0));
        let ball = world.add_body(
            BodyDesc::new(CollisionShape::Sphere { radius: 0.5 }),
            Vec3::new(0.0, 2.0, 0.0),
        );
        world.step(f32::NAN);
        world.step(f32::INFINITY);
        let pos = world.position(ball).unwrap();
        assert!(pos.is_finite(), "position stayed finite: {pos:?}");
        assert_eq!(pos, Vec3::new(0.0, 2.0, 0.0));
        // Normal steps still work afterwards.
        world.step(0.05);
        assert!(world.position(ball).unwrap().is_finite());
    }

    #[test]
    fn capsule_falls_and_rests_on_ground_plane() {
        let mut world = SimplePhysicsWorld::with_gravity(Vec3::new(0.0, -10.0, 0.0));
        let ground = world.add_body(
            BodyDesc::new(CollisionShape::Plane {
                normal: Vec3::Y,
                constant: 0.0,
            })
            .with_kind(BodyKind::Static),
            Vec3::ZERO,
        );
        // Capsule: radius 0.4, half_height 0.6 -> lowest point is
        // position.y - (0.6 + 0.4) = y - 1.0.
        let capsule = world.add_body(
            BodyDesc::new(CollisionShape::Capsule {
                radius: 0.4,
                half_height: 0.6,
            }),
            Vec3::new(0.0, 3.0, 0.0),
        );
        let mut saw_contact = false;
        for _ in 0..80 {
            world.step(0.05);
            if world
                .drain_events()
                .iter()
                .any(|e| e.a == ground || e.b == ground)
            {
                saw_contact = true;
            }
        }
        assert!(saw_contact, "капсула должна коснуться земли");
        let y = world.position(capsule).unwrap().y;
        assert!((y - 1.0).abs() < 0.15, "капсула стоит на земле: y={y}");
    }

    #[test]
    fn capsule_collides_with_sphere_and_capsule() {
        let mut world = SimplePhysicsWorld::with_gravity(Vec3::ZERO);
        let ball = world.add_body(
            BodyDesc::new(CollisionShape::Sphere { radius: 0.5 }).with_kind(BodyKind::Static),
            Vec3::new(0.0, 0.0, 0.0),
        );
        // Capsule overlapping the sphere sideways (segment centre offset).
        let capsule = world.add_body(
            BodyDesc::new(CollisionShape::Capsule {
                radius: 0.3,
                half_height: 1.0,
            }),
            Vec3::new(0.5, 0.0, 0.0),
        );
        world.step(0.016);
        let events = world.drain_events();
        assert!(
            events
                .iter()
                .any(|e| (e.a == ball && e.b == capsule) || (e.a == capsule && e.b == ball)),
            "капсула-сфера контакт: {events:?}"
        );
        assert!(
            world.position(capsule).unwrap().x > 0.5,
            "капсулу вытолкнуло"
        );

        // Two capsules overlapping end-to-end.
        let mut w2 = SimplePhysicsWorld::with_gravity(Vec3::ZERO);
        let c1 = w2.add_body(
            BodyDesc::new(CollisionShape::Capsule {
                radius: 0.25,
                half_height: 0.5,
            })
            .with_kind(BodyKind::Static),
            Vec3::ZERO,
        );
        let c2 = w2.add_body(
            BodyDesc::new(CollisionShape::Capsule {
                radius: 0.25,
                half_height: 0.5,
            }),
            Vec3::new(0.0, 1.4, 0.0),
        );
        w2.step(0.016);
        let events = w2.drain_events();
        assert!(
            events
                .iter()
                .any(|e| (e.a == c1 && e.b == c2) || (e.a == c2 && e.b == c1)),
            "капсула-капсула контакт: {events:?}"
        );
    }

    #[test]
    fn raycast_hits_capsule_side_and_caps() {
        let mut world = SimplePhysicsWorld::default();
        let capsule = world.add_body(
            BodyDesc::new(CollisionShape::Capsule {
                radius: 0.5,
                half_height: 1.0,
            }),
            Vec3::ZERO,
        );
        // Side hit from +X at mid height: distance 0.5.
        let hit = world
            .raycast(Vec3::new(5.0, 0.0, 0.0), -Vec3::X, 100.0, u32::MAX)
            .expect("side hit");
        assert_eq!(hit.body, capsule);
        assert!((hit.distance - 4.5).abs() < 1e-4, "side: {}", hit.distance);
        // Top cap hit from +Y: distance 1.5 (half_height + radius).
        let hit = world
            .raycast(Vec3::new(0.0, 5.0, 0.0), -Vec3::Y, 100.0, u32::MAX)
            .expect("cap hit");
        assert!((hit.distance - 3.5).abs() < 1e-4, "cap: {}", hit.distance);
        // Miss beside the capsule.
        assert!(
            world
                .raycast(Vec3::new(5.0, 3.0, 0.0), -Vec3::X, 100.0, u32::MAX)
                .is_none()
        );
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
    fn raycast_from_inside_sphere_hits_at_zero() {
        let mut world = SimplePhysicsWorld::default();
        world.add_body(
            BodyDesc::new(CollisionShape::Sphere { radius: 2.0 }),
            Vec3::ZERO,
        );
        // Начало луча внутри сферы: хит в точке 0, нормаль валидна.
        let hit = world
            .raycast(Vec3::new(0.5, 0.0, 0.0), Vec3::X, 100.0, u32::MAX)
            .expect("inside-origin hit");
        assert_eq!(hit.distance, 0.0);
        assert!(hit.normal.length_squared() > 0.0, "normal must be valid");
        assert_eq!(hit.normal, Vec3::X); // радиальная, от центра к началу
        // Начало точно в центре: нормаль — против луча.
        let hit = world
            .raycast(Vec3::ZERO, Vec3::X, 100.0, u32::MAX)
            .expect("centre hit");
        assert_eq!(hit.normal, -Vec3::X);
    }

    #[test]
    fn raycast_from_inside_box_hits_at_zero_with_exit_normal() {
        let mut world = SimplePhysicsWorld::default();
        world.add_body(
            BodyDesc::new(CollisionShape::Box {
                half_extents: Vec3::ONE,
            })
            .with_kind(BodyKind::Static),
            Vec3::ZERO,
        );
        let hit = world
            .raycast(Vec3::new(0.25, 0.0, 0.0), Vec3::X, 100.0, u32::MAX)
            .expect("inside-box hit");
        assert_eq!(hit.distance, 0.0);
        assert_eq!(hit.normal, Vec3::X, "exit-face normal on dominant axis");
    }

    #[test]
    fn raycast_rejects_degenerate_inputs() {
        let mut world = SimplePhysicsWorld::default();
        world.add_body(
            BodyDesc::new(CollisionShape::Sphere { radius: 1.0 }),
            Vec3::ZERO,
        );
        // Нулевое и NaN направления, отрицательная дальность.
        assert!(
            world
                .raycast(Vec3::X * 5.0, Vec3::ZERO, 100.0, u32::MAX)
                .is_none()
        );
        assert!(
            world
                .raycast(
                    Vec3::X * 5.0,
                    Vec3::new(f32::NAN, 0.0, 0.0),
                    100.0,
                    u32::MAX
                )
                .is_none()
        );
        assert!(
            world
                .raycast(Vec3::ZERO, -Vec3::X, -1.0, u32::MAX)
                .is_none()
        );
        // Отрицательный радиус тела — не хит.
        let mut bad = SimplePhysicsWorld::default();
        bad.add_body(
            BodyDesc::new(CollisionShape::Sphere { radius: -1.0 }),
            Vec3::ZERO,
        );
        assert!(
            bad.raycast(Vec3::X * 5.0, -Vec3::X, 100.0, u32::MAX)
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

    fn sphere(r: f32) -> CollisionShape {
        CollisionShape::Sphere { radius: r }
    }

    fn static_box(center: Vec3, half: Vec3) -> (BodyDesc, Vec3) {
        (
            BodyDesc::new(CollisionShape::Box { half_extents: half }).with_kind(BodyKind::Static),
            center,
        )
    }

    #[test]
    fn falling_box_rests_on_static_box() {
        let mut world = SimplePhysicsWorld::with_gravity(Vec3::new(0.0, -10.0, 0.0));
        let (ground_desc, ground_pos) =
            static_box(Vec3::new(0.0, -0.5, 0.0), Vec3::new(5.0, 0.5, 5.0));
        let ground = world.add_body(ground_desc, ground_pos);
        let crate_body = world.add_body(
            BodyDesc::new(CollisionShape::Box {
                half_extents: Vec3::splat(0.5),
            }),
            Vec3::new(0.0, 2.0, 0.0),
        );
        let mut saw_contact = false;
        for _ in 0..80 {
            world.step(0.05);
            if world
                .drain_events()
                .iter()
                .any(|e| e.a == ground || e.b == ground)
            {
                saw_contact = true;
            }
        }
        assert!(saw_contact, "box-box контакт должен произойти");
        let pos = world.position(crate_body).unwrap();
        assert!((pos.y - 0.5).abs() < 0.15, "ящик rest y={}", pos.y);
    }

    #[test]
    fn distance_joint_holds_length_and_breaks_on_force() {
        let mut world = SimplePhysicsWorld::with_gravity(Vec3::ZERO);
        let a = world.add_body(BodyDesc::new(sphere(0.5)), Vec3::ZERO);
        let b = world.add_body(BodyDesc::new(sphere(0.5)), Vec3::new(3.0, 0.0, 0.0));
        world.set_velocity(b, Vec3::new(0.0, 3.0, 0.0));
        assert_eq!(world.add_joint(JointDesc::distance(a, b, 2.0)), 0);
        assert_eq!(world.joint_count(), 1);
        for _ in 0..60 {
            world.step(1.0 / 60.0);
        }
        let pa = world.position(a).unwrap();
        let pb = world.position(b).unwrap();
        let dist = (pb - pa).length();
        assert!((dist - 2.0).abs() < 0.1, "dist={dist} pa={pa:?} pb={pb:?}");

        // Крошечный break_force при большом растяжении — джойнт рвётся.
        let mut world = SimplePhysicsWorld::with_gravity(Vec3::ZERO);
        let a = world.add_body(BodyDesc::new(sphere(0.5)), Vec3::ZERO);
        let b = world.add_body(BodyDesc::new(sphere(0.5)), Vec3::new(10.0, 0.0, 0.0));
        let joint = world.add_joint(JointDesc::distance(a, b, 1.0).with_break_force(1.0));
        assert_ne!(joint, u32::MAX);
        world.step(1.0 / 60.0);
        assert_eq!(world.drain_broken_joints(), vec![joint]);
        assert_eq!(world.joint_count(), 0);
        assert!(!world.remove_joint(joint), "уже разорван");
    }

    #[test]
    fn spring_joint_pulls_bodies_together() {
        let mut world = SimplePhysicsWorld::with_gravity(Vec3::ZERO);
        let anchor = world.add_body(
            BodyDesc::new(sphere(0.5)).with_kind(BodyKind::Static),
            Vec3::ZERO,
        );
        let b = world.add_body(BodyDesc::new(sphere(0.5)), Vec3::new(3.0, 0.0, 0.0));
        world.add_joint(JointDesc::spring(anchor, b, 20.0, 2.0, 1.0));
        for _ in 0..60 {
            world.step(1.0 / 60.0);
        }
        let pos = world.position(b).unwrap();
        assert!(pos.x < 2.5, "пружина должна притянуть: x={}", pos.x);
        assert!(
            pos.x > 0.0,
            "не должна перескочить якорь за секунду: x={}",
            pos.x
        );
    }

    #[test]
    fn fixed_joint_keeps_relative_offset_while_falling() {
        let mut world = SimplePhysicsWorld::with_gravity(Vec3::new(0.0, -10.0, 0.0));
        let a = world.add_body(BodyDesc::new(sphere(0.5)), Vec3::ZERO);
        let b = world.add_body(BodyDesc::new(sphere(0.5)), Vec3::new(2.0, 0.0, 0.0));
        world.add_joint(JointDesc::fixed(a, b));
        for _ in 0..30 {
            world.step(1.0 / 60.0);
        }
        let pa = world.position(a).unwrap();
        let pb = world.position(b).unwrap();
        assert!((pb.x - pa.x - 2.0).abs() < 0.05, "dx={}", pb.x - pa.x);
        assert!(pa.y < -0.5, "оба падают вместе: y={}", pa.y);
    }

    #[test]
    fn ccd_swept_bullet_does_not_tunnel_thin_wall() {
        let make = |ccd: bool| {
            let mut world = SimplePhysicsWorld::with_gravity(Vec3::ZERO);
            let (wall_desc, wall_pos) = static_box(Vec3::ZERO, Vec3::new(0.1, 5.0, 5.0));
            world.add_body(wall_desc, wall_pos);
            let bullet = world.add_body(
                BodyDesc::new(sphere(0.25)).with_ccd(if ccd {
                    CcdMode::Swept
                } else {
                    CcdMode::Off
                }),
                Vec3::new(-5.0, 0.0, 0.0),
            );
            world.set_velocity(bullet, Vec3::new(100.0, 0.0, 0.0));
            world.step(0.1);
            (
                world.position(bullet).unwrap(),
                world.velocity(bullet).unwrap(),
            )
        };
        let (ccd_pos, ccd_vel) = make(true);
        assert!(
            ccd_pos.x < 0.0,
            "CCD пуля не должна пройти стену: {ccd_pos:?}"
        );
        assert!(
            ccd_vel.x.abs() < 1.0,
            "скорость гасится контактом: {ccd_vel:?}"
        );
        let (raw_pos, _) = make(false);
        assert!(
            raw_pos.x > 0.0,
            "без CCD та же пуля туннелирует: {raw_pos:?}"
        );
    }

    #[test]
    fn trait_joint_and_ccd_entry_points_delegate() {
        let mut world = SimplePhysicsWorld::with_gravity(Vec3::ZERO);
        let a = world.add_body(BodyDesc::new(sphere(0.5)), Vec3::ZERO);
        let b = world.add_body(BodyDesc::new(sphere(0.5)), Vec3::X);
        let joint = PhysicsWorld::add_joint(&mut world, JointDesc::fixed(a, b));
        assert_ne!(joint, u32::MAX);
        assert_eq!(PhysicsWorld::joint_count(&world), 1);
        PhysicsWorld::set_ccd(&mut world, a, CcdMode::Swept);
        assert!(PhysicsWorld::remove_joint(&mut world, joint));
        assert_eq!(PhysicsWorld::joint_count(&world), 0);
        assert_eq!(world.add_joint(JointDesc::distance(a, 999, 1.0)), u32::MAX);
    }
}
