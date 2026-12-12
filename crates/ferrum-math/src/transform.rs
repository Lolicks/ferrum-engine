use glam::{EulerRot, Mat4, Quat, Vec3};

/// TRS transform (translation / rotation / scale), no shear by construction.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform {
    pub translation: Vec3,
    pub rotation: Quat,
    pub scale: Vec3,
}

impl Transform {
    pub const IDENTITY: Self = Self {
        translation: Vec3::ZERO,
        rotation: Quat::IDENTITY,
        scale: Vec3::ONE,
    };

    pub fn new(translation: Vec3, rotation: Quat, scale: Vec3) -> Self {
        Self {
            translation,
            rotation,
            scale,
        }
    }

    pub fn from_translation(translation: Vec3) -> Self {
        Self {
            translation,
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
        }
    }

    pub fn from_trs(translation: Vec3, rotation: Quat, scale: Vec3) -> Self {
        Self::new(translation, rotation, scale)
    }

    /// Euler angles in radians, XYZ application order.
    pub fn from_euler_xyz(angles: Vec3) -> Self {
        Self {
            translation: Vec3::ZERO,
            rotation: Quat::from_euler(EulerRot::XYZ, angles.x, angles.y, angles.z),
            scale: Vec3::ONE,
        }
    }

    pub fn matrix(&self) -> Mat4 {
        Mat4::from_scale_rotation_translation(self.scale, self.rotation, self.translation)
    }

    pub fn transform_point(&self, point: Vec3) -> Vec3 {
        self.matrix().transform_point3(point)
    }

    pub fn transform_direction(&self, direction: Vec3) -> Vec3 {
        self.matrix().transform_vector3(direction)
    }

    /// Composition: `self ∘ other` — applies `other` first, then `self`.
    ///
    /// Decomposed composition is exact only when the combined result has no
    /// shear (e.g. uniform scale on one side). For matrix-exact results use
    /// `self.matrix() * other.matrix()` in rendering code.
    pub fn compose(&self, other: &Self) -> Self {
        Self {
            translation: self.transform_point(other.translation),
            rotation: self.rotation * other.rotation,
            scale: self.scale * other.scale,
        }
    }

    /// Exact inverse as a matrix. This is the general path: the inverse of a
    /// non-uniformly scaled, rotated TRS is *not* itself a TRS (it contains
    /// shear), so `inverted()` below is only valid for uniform scale.
    pub fn inverse_matrix(&self) -> Mat4 {
        // Матричная инверсия glam: точна для любого невырожденного TRS.
        self.matrix().inverse()
    }

    /// Inverse TRS. Preconditions: uniform scale (`scale.x == scale.y ==
    /// scale.z`, checked in debug) and non-zero. For non-uniform scale the
    /// true inverse is not representable as TRS — use `inverse_matrix()`.
    pub fn inverted(&self) -> Self {
        debug_assert!(
            (self.scale.x - self.scale.y).abs() <= 1e-6 * self.scale.x.abs().max(1.0)
                && (self.scale.x - self.scale.z).abs() <= 1e-6 * self.scale.x.abs().max(1.0),
            "Transform::inverted requires uniform scale; use inverse_matrix() otherwise"
        );
        let inv_rotation = self.rotation.inverse();
        let inv_scale = Vec3::splat(1.0) / self.scale; // равномерный масштаб — скаляр по компонентам
        // При uniform scale S и R коммутируют, поэтому TRS-инверсия точна:
        // p = R^-1 * S^-1 * (p' - t).
        Self {
            translation: -(inv_rotation * (inv_scale * self.translation)),
            rotation: inv_rotation,
            scale: inv_scale,
        }
    }

    pub fn lerp(&self, other: &Self, t: f32) -> Self {
        Self {
            translation: self.translation.lerp(other.translation, t),
            rotation: self.rotation.slerp(other.rotation, t),
            scale: self.scale.lerp(other.scale, t),
        }
    }
}

impl Default for Transform {
    fn default() -> Self {
        Self::IDENTITY
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Vec3;

    fn assert_vec3_approx(a: Vec3, b: Vec3, eps: f32) {
        assert!(
            (a - b).length() <= eps,
            "vectors differ: {a:?} vs {b:?} (eps {eps})"
        );
    }

    #[test]
    fn compose_matches_matrix_product() {
        let a = Transform::from_trs(
            Vec3::new(1.0, 2.0, 3.0),
            Quat::from_euler(EulerRot::YZX, 0.3, -0.2, 0.5),
            Vec3::splat(2.0),
        );
        let b = Transform::from_trs(
            Vec3::new(-1.0, 0.5, 2.0),
            Quat::from_euler(EulerRot::XYZ, -0.1, 0.7, 0.2),
            Vec3::splat(0.5),
        );
        let composed = a.compose(&b);
        let point = Vec3::new(0.25, -1.5, 3.0);
        assert_vec3_approx(
            composed.transform_point(point),
            (a.matrix() * b.matrix()).transform_point3(point),
            1e-4,
        );
    }

    #[test]
    fn inverted_roundtrips_points() {
        // Uniform scale: TRS-инверсия точна.
        let t = Transform::from_trs(
            Vec3::new(3.0, -2.0, 1.0),
            Quat::from_euler(EulerRot::YXZ, 0.4, 0.9, -0.3),
            Vec3::splat(2.0),
        );
        let inv = t.inverted();
        let p = Vec3::new(1.0, 2.0, -1.0);
        assert_vec3_approx(inv.transform_point(t.transform_point(p)), p, 1e-4);
        assert_vec3_approx(
            inv.transform_point(p),
            t.matrix().inverse().transform_point3(p),
            1e-4,
        );

        // Non-uniform scale: только матричная инверсия точна (TRS не представим).
        let t2 = Transform::from_trs(
            Vec3::new(3.0, -2.0, 1.0),
            Quat::from_euler(EulerRot::YXZ, 0.4, 0.9, -0.3),
            Vec3::new(2.0, 0.5, 1.5),
        );
        assert_vec3_approx(
            t2.inverse_matrix().transform_point3(t2.transform_point(p)),
            p,
            1e-4,
        );
    }

    #[test]
    fn lerp_endpoints() {
        let a = Transform::IDENTITY;
        let b = Transform::from_trs(
            Vec3::new(2.0, 4.0, 6.0),
            Quat::from_euler(EulerRot::XZY, 0.0, 1.0, 0.0),
            Vec3::splat(3.0),
        );
        assert_vec3_approx(a.lerp(&b, 0.0).translation, a.translation, 1e-6);
        assert_vec3_approx(a.lerp(&b, 1.0).translation, b.translation, 1e-6);
        assert!((a.lerp(&b, 1.0).rotation.dot(b.rotation) - 1.0).abs() <= 1e-6);
    }
}
