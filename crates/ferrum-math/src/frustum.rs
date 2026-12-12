use glam::{Mat4, Vec3};

use crate::{Aabb, Plane};

/// View frustum from a view-projection matrix, planes inward-facing:
/// a point is inside when `distance_to_point(p) >= 0` for every plane.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Frustum {
    pub planes: [Plane; 6],
}

impl Frustum {
    /// Plane indices: 0 left, 1 right, 2 bottom, 3 top, 4 near, 5 far.
    pub fn from_view_projection(m: &Mat4) -> Self {
        // Строки матрицы в column-major хранении glam:
        // row i = (m[0][i], m[1][i], m[2][i], m[3][i]).
        let c = m.to_cols_array();
        let row = |i: usize| [c[i], c[4 + i], c[8 + i], c[12 + i]];
        let r0 = row(0);
        let r1 = row(1);
        let r2 = row(2);
        let r3 = row(3);
        let combine = |a: [f32; 4], b: [f32; 4]| Plane {
            normal: glam::Vec3::new(a[0] + b[0], a[1] + b[1], a[2] + b[2]),
            d: a[3] + b[3],
        };
        let neg = |a: [f32; 4]| [-a[0], -a[1], -a[2], -a[3]];
        let mut planes = [
            combine(r3, r0),      // left:   w + x >= 0
            combine(r3, neg(r0)), // right:  w - x >= 0
            combine(r3, r1),      // bottom: w + y >= 0
            combine(r3, neg(r1)), // top:    w - y >= 0
            combine(r3, r2),      // near:   w + z >= 0 (RH, NDC z ∈ [-1,1])
            combine(r3, neg(r2)), // far:    w - z >= 0
        ];
        for p in &mut planes {
            let len = p.normal.length();
            if len > 0.0 {
                p.normal /= len;
                p.d /= len;
            }
        }
        Self { planes }
    }

    pub fn contains_point(&self, point: Vec3) -> bool {
        self.planes
            .iter()
            .all(|p| p.distance_to_point(point) >= 0.0)
    }

    pub fn intersects_aabb(&self, aabb: &Aabb) -> bool {
        self.planes.iter().all(|p| p.intersects_aabb(aabb))
    }

    pub fn intersects_sphere(&self, center: Vec3, radius: f32) -> bool {
        self.planes
            .iter()
            .all(|p| p.intersects_sphere(center, radius))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frustum_from_projection_contains_center_not_far_side() {
        let proj = glam::Mat4::perspective_rh(std::f32::consts::FRAC_PI_3, 16.0 / 9.0, 0.1, 100.0);
        let view = glam::Mat4::look_at_rh(glam::Vec3::ZERO, -glam::Vec3::Z, glam::Vec3::Y);
        let frustum = Frustum::from_view_projection(&(proj * view));
        // Точка прямо перед камерой на разумной дистанции — внутри.
        assert!(frustum.contains_point(glam::Vec3::new(0.0, 0.0, -5.0)));
        let box_ahead = Aabb::new(
            glam::Vec3::new(-1.0, -1.0, -6.0),
            glam::Vec3::new(1.0, 1.0, -4.0),
        );
        assert!(frustum.intersects_aabb(&box_ahead));
        // Позади камеры и далеко сбоку — снаружи.
        assert!(!frustum.contains_point(glam::Vec3::new(0.0, 0.0, 5.0)));
        assert!(!frustum.contains_point(glam::Vec3::new(500.0, 0.0, -5.0)));
        // За дальней плоскостью (100) — снаружи.
        assert!(!frustum.contains_point(glam::Vec3::new(0.0, 0.0, -500.0)));
        let behind = Aabb::new(
            glam::Vec3::new(-1.0, -1.0, 4.0),
            glam::Vec3::new(1.0, 1.0, 6.0),
        );
        assert!(!frustum.intersects_aabb(&behind));
    }
}
