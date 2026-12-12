//! Batch kernels: frustum culling over many AABBs and SoA point transform.
//!
//! Каждый путь имеет скалярную эталонную реализацию; wide-путь включается
//! фичей `wide-simd` и обязан совпадать со скаляром побитово по видимости
//! и с точностью float — по координатам (ADR-0001).

use glam::{Mat4, Vec3};

use crate::{Aabb, Frustum};

// ---------------------------------------------------------------------------
// Frustum culling
// ---------------------------------------------------------------------------

/// Scalar reference: writes per-AABB visibility into `out`.
pub fn cull_aabbs_scalar_into(frustum: &Frustum, aabbs: &[Aabb], out: &mut [bool]) {
    assert_eq!(
        aabbs.len(),
        out.len(),
        "cull output length must match input length"
    );
    for (aabb, slot) in aabbs.iter().zip(out.iter_mut()) {
        *slot = frustum.intersects_aabb(aabb);
    }
}

impl Frustum {
    /// Culls `aabbs` into `out` (same length). Uses the wide SIMD path when
    /// the `wide-simd` feature is enabled, scalar otherwise.
    pub fn cull_aabbs_into(&self, aabbs: &[Aabb], out: &mut [bool]) {
        assert_eq!(
            aabbs.len(),
            out.len(),
            "cull output length must match input length"
        );
        #[cfg(feature = "wide-simd")]
        {
            cull_aabbs_wide_into(self, aabbs, out);
        }
        #[cfg(not(feature = "wide-simd"))]
        {
            cull_aabbs_scalar_into(self, aabbs, out);
        }
    }

    pub fn cull_aabbs(&self, aabbs: &[Aabb]) -> Vec<bool> {
        let mut out = vec![false; aabbs.len()];
        self.cull_aabbs_into(aabbs, &mut out);
        out
    }
}

#[cfg(feature = "wide-simd")]
fn cull_aabbs_wide_into(frustum: &Frustum, aabbs: &[Aabb], out: &mut [bool]) {
    use wide::f32x8;

    let mut chunks = aabbs.chunks_exact(8);
    let mut out_chunks = out.chunks_exact_mut(8);
    for (group, vis) in (&mut chunks).zip(&mut out_chunks) {
        let mut visible = [true; 8];
        for plane in &frustum.planes {
            let n = plane.normal;
            // Собираем p-вершины по линиям: для каждой компоненты выбираем
            // max, если нормаль неотрицательна, иначе min (AoS-газер скаляром,
            // арифметика дистанций — вектором).
            let mut px = [0.0f32; 8];
            let mut py = [0.0f32; 8];
            let mut pz = [0.0f32; 8];
            for (i, aabb) in group.iter().enumerate() {
                px[i] = if n.x >= 0.0 { aabb.max.x } else { aabb.min.x };
                py[i] = if n.y >= 0.0 { aabb.max.y } else { aabb.min.y };
                pz[i] = if n.z >= 0.0 { aabb.max.z } else { aabb.min.z };
            }
            let dist = f32x8::splat(n.x) * f32x8::new(px)
                + f32x8::splat(n.y) * f32x8::new(py)
                + f32x8::splat(n.z) * f32x8::new(pz)
                + f32x8::splat(plane.d);
            let lanes = dist.to_array();
            for i in 0..8 {
                visible[i] &= lanes[i] >= 0.0;
            }
        }
        vis.copy_from_slice(&visible);
    }
    // Хвост скаляром (семантика та же, что в intersects_aabb).
    let rem_start = aabbs.len() - chunks.remainder().len();
    for (aabb, slot) in aabbs[rem_start..].iter().zip(out[rem_start..].iter_mut()) {
        *slot = frustum.intersects_aabb(aabb);
    }
}

// ---------------------------------------------------------------------------
// SoA point transform
// ---------------------------------------------------------------------------

/// Scalar reference transform of SoA points by `mat` (affine, w=1).
pub fn transform_points_soa_scalar(mat: &Mat4, xs: &mut [f32], ys: &mut [f32], zs: &mut [f32]) {
    assert_eq!(xs.len(), ys.len());
    assert_eq!(xs.len(), zs.len());
    for i in 0..xs.len() {
        let p = mat.transform_point3(Vec3::new(xs[i], ys[i], zs[i]));
        xs[i] = p.x;
        ys[i] = p.y;
        zs[i] = p.z;
    }
}

/// Transforms SoA points in place. Uses wide SIMD chunks when available,
/// scalar tail otherwise.
pub fn transform_points_soa(mat: &Mat4, xs: &mut [f32], ys: &mut [f32], zs: &mut [f32]) {
    assert_eq!(xs.len(), ys.len());
    assert_eq!(xs.len(), zs.len());
    #[cfg(feature = "wide-simd")]
    {
        transform_points_soa_wide(mat, xs, ys, zs);
    }
    #[cfg(not(feature = "wide-simd"))]
    {
        transform_points_soa_scalar(mat, xs, ys, zs);
    }
}

#[cfg(feature = "wide-simd")]
fn transform_points_soa_wide(mat: &Mat4, xs: &mut [f32], ys: &mut [f32], zs: &mut [f32]) {
    use wide::f32x8;

    let (m00, m01, m02, m03) = (mat.x_axis.x, mat.y_axis.x, mat.z_axis.x, mat.w_axis.x);
    let (m10, m11, m12, m13) = (mat.x_axis.y, mat.y_axis.y, mat.z_axis.y, mat.w_axis.y);
    let (m20, m21, m22, m23) = (mat.x_axis.z, mat.y_axis.z, mat.z_axis.z, mat.w_axis.z);

    let n = xs.len();
    let full = n / 8 * 8;
    for base in (0..full).step_by(8) {
        let lx: [f32; 8] = xs[base..base + 8].try_into().unwrap();
        let ly: [f32; 8] = ys[base..base + 8].try_into().unwrap();
        let lz: [f32; 8] = zs[base..base + 8].try_into().unwrap();
        let (x, y, z) = (f32x8::new(lx), f32x8::new(ly), f32x8::new(lz));
        let nx = f32x8::splat(m00) * x
            + f32x8::splat(m01) * y
            + f32x8::splat(m02) * z
            + f32x8::splat(m03);
        let ny = f32x8::splat(m10) * x
            + f32x8::splat(m11) * y
            + f32x8::splat(m12) * z
            + f32x8::splat(m13);
        let nz = f32x8::splat(m20) * x
            + f32x8::splat(m21) * y
            + f32x8::splat(m22) * z
            + f32x8::splat(m23);
        xs[base..base + 8].copy_from_slice(&nx.to_array());
        ys[base..base + 8].copy_from_slice(&ny.to_array());
        zs[base..base + 8].copy_from_slice(&nz.to_array());
    }
    if full < n {
        transform_points_soa_scalar(mat, &mut xs[full..], &mut ys[full..], &mut zs[full..]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::{Mat4, Quat, Vec3};

    // Простой детерминированный генератор для property-подобных тестов
    // без внешней зависимости в dev-сборке.
    struct Lcg(u64);
    impl Lcg {
        fn next_f32(&mut self, lo: f32, hi: f32) -> f32 {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let t = ((self.0 >> 40) as f32) / (1u64 << 24) as f32;
            lo + t * (hi - lo)
        }
    }

    #[test]
    fn cull_wide_matches_scalar() {
        let mut rng = Lcg(0x1234_5678_9abc_def0);
        let aabbs: Vec<Aabb> = (0..1000)
            .map(|_| {
                let c = Vec3::new(
                    rng.next_f32(-30.0, 30.0),
                    rng.next_f32(-30.0, 30.0),
                    rng.next_f32(-30.0, 5.0),
                );
                let h = Vec3::new(
                    rng.next_f32(0.0, 3.0),
                    rng.next_f32(0.0, 3.0),
                    rng.next_f32(0.0, 3.0),
                );
                Aabb::from_center_half_extents(c, h)
            })
            .collect();
        let proj = Mat4::perspective_rh(1.1, 1.5, 0.1, 80.0);
        let view = Mat4::look_at_rh(
            Vec3::new(2.0, 1.0, 5.0),
            Vec3::new(-3.0, 0.0, -8.0),
            Vec3::Y,
        );
        let frustum = Frustum::from_view_projection(&(proj * view));
        let mut expected = vec![false; aabbs.len()];
        cull_aabbs_scalar_into(&frustum, &aabbs, &mut expected);
        let got = frustum.cull_aabbs(&aabbs);
        assert_eq!(got, expected);
        // Обе крайности должны встречаться, иначе тест тривиален.
        assert!(expected.iter().any(|v| *v), "expected some visible");
        assert!(expected.iter().any(|v| !*v), "expected some culled");
    }

    #[test]
    fn transform_soa_matches_scalar() {
        let mut rng = Lcg(42);
        let n = 1000;
        let mut xs0 = Vec::new();
        let mut ys0 = Vec::new();
        let mut zs0 = Vec::new();
        for _ in 0..n {
            xs0.push(rng.next_f32(-10.0, 10.0));
            ys0.push(rng.next_f32(-10.0, 10.0));
            zs0.push(rng.next_f32(-10.0, 10.0));
        }
        let mat = Mat4::from_scale_rotation_translation(
            Vec3::new(1.5, 0.5, 2.0),
            Quat::from_euler(glam::EulerRot::YXZ, 0.3, -0.7, 1.1),
            Vec3::new(3.0, -2.0, 5.0),
        );
        let (mut xs, mut ys, mut zs) = (xs0.clone(), ys0.clone(), zs0.clone());
        transform_points_soa(&mat, &mut xs, &mut ys, &mut zs);
        transform_points_soa_scalar(&mat, &mut xs0, &mut ys0, &mut zs0);
        for i in 0..n {
            assert!(
                (xs[i] - xs0[i]).abs() <= 1e-4
                    && (ys[i] - ys0[i]).abs() <= 1e-4
                    && (zs[i] - zs0[i]).abs() <= 1e-4,
                "point {i}: ({}, {}, {}) vs scalar ({}, {}, {})",
                xs[i],
                ys[i],
                zs[i],
                xs0[i],
                ys0[i],
                zs0[i]
            );
        }
    }
}
