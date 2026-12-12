use glam::Vec3;

/// Axis-aligned bounding box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Aabb {
    pub min: Vec3,
    pub max: Vec3,
}

impl Aabb {
    pub fn new(min: Vec3, max: Vec3) -> Self {
        debug_assert!(
            min.x <= max.x && min.y <= max.y && min.z <= max.z,
            "Aabb min must be <= max component-wise"
        );
        Self { min, max }
    }

    pub fn from_center_half_extents(center: Vec3, half_extents: Vec3) -> Self {
        Self {
            min: center - half_extents,
            max: center + half_extents,
        }
    }

    pub fn center(&self) -> Vec3 {
        (self.min + self.max) * 0.5
    }

    /// Full size along each axis.
    pub fn extents(&self) -> Vec3 {
        self.max - self.min
    }

    pub fn half_extents(&self) -> Vec3 {
        self.extents() * 0.5
    }

    pub fn contains_point(&self, point: Vec3) -> bool {
        point.x >= self.min.x
            && point.x <= self.max.x
            && point.y >= self.min.y
            && point.y <= self.max.y
            && point.z >= self.min.z
            && point.z <= self.max.z
    }

    pub fn intersects_aabb(&self, other: &Aabb) -> bool {
        self.min.x <= other.max.x
            && self.max.x >= other.min.x
            && self.min.y <= other.max.y
            && self.max.y >= other.min.y
            && self.min.z <= other.max.z
            && self.max.z >= other.min.z
    }

    pub fn union(&self, other: &Aabb) -> Aabb {
        Aabb {
            min: self.min.min(other.min),
            max: self.max.max(other.max),
        }
    }

    pub fn transformed(&self, m: &glam::Mat4) -> Aabb {
        // Трансформируем 8 углов и берём внешний AABB (консервативно, для поворотов).
        let mut min = Vec3::splat(f32::INFINITY);
        let mut max = Vec3::splat(f32::NEG_INFINITY);
        for &x in &[self.min.x, self.max.x] {
            for &y in &[self.min.y, self.max.y] {
                for &z in &[self.min.z, self.max.z] {
                    let p = m.transform_point3(Vec3::new(x, y, z));
                    min = min.min(p);
                    max = max.max(p);
                }
            }
        }
        Aabb { min, max }
    }
}

/// Plane with equation `normal·p + d = 0`; normal is expected normalized.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Plane {
    pub normal: Vec3,
    pub d: f32,
}

impl Plane {
    pub fn from_normal_and_point(normal: Vec3, point: Vec3) -> Self {
        Self {
            normal,
            d: -normal.dot(point),
        }
    }

    /// Signed distance (positive on the normal side).
    pub fn distance_to_point(&self, point: Vec3) -> f32 {
        self.normal.dot(point) + self.d
    }

    /// True if the box is not entirely on the negative side (p-vertex test).
    pub fn intersects_aabb(&self, aabb: &Aabb) -> bool {
        // p-vertex: дальняя по нормали точка бокса.
        let p = Vec3::new(
            if self.normal.x >= 0.0 {
                aabb.max.x
            } else {
                aabb.min.x
            },
            if self.normal.y >= 0.0 {
                aabb.max.y
            } else {
                aabb.min.y
            },
            if self.normal.z >= 0.0 {
                aabb.max.z
            } else {
                aabb.min.z
            },
        );
        self.distance_to_point(p) >= 0.0
    }

    pub fn intersects_sphere(&self, center: Vec3, radius: f32) -> bool {
        self.distance_to_point(center) >= -radius
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aabb_basics() {
        let a = Aabb::from_center_half_extents(Vec3::new(1.0, 2.0, 3.0), Vec3::ONE);
        assert_eq!(a.min, Vec3::ZERO + Vec3::new(0.0, 1.0, 2.0));
        assert_eq!(a.center(), Vec3::new(1.0, 2.0, 3.0));
        assert_eq!(a.extents(), Vec3::splat(2.0));
        assert!(a.contains_point(Vec3::new(2.0, 3.0, 4.0)));
        assert!(!a.contains_point(Vec3::new(2.1, 3.0, 4.0)));
        let b = Aabb::new(Vec3::splat(1.5), Vec3::splat(5.0));
        assert!(a.intersects_aabb(&b));
        let c = Aabb::new(Vec3::splat(10.0), Vec3::splat(11.0));
        assert!(!a.intersects_aabb(&c));
        let u = a.union(&c);
        assert_eq!(u.min, a.min);
        assert_eq!(u.max, c.max);
    }

    #[test]
    fn plane_aabb_tests() {
        // Плоскость x = 0, нормаль +x: бокс целиком при x<0 не пересекается.
        let plane = Plane::from_normal_and_point(Vec3::X, Vec3::ZERO);
        let left = Aabb::new(Vec3::new(-3.0, -1.0, -1.0), Vec3::new(-1.0, 1.0, 1.0));
        assert!(!plane.intersects_aabb(&left));
        let touching = Aabb::new(Vec3::new(-1.0, -1.0, -1.0), Vec3::new(0.0, 1.0, 1.0));
        assert!(
            plane.intersects_aabb(&touching),
            "касание считается пересечением"
        );
        assert!(plane.intersects_sphere(Vec3::new(-0.5, 0.0, 0.0), 1.0));
        assert!(!plane.intersects_sphere(Vec3::new(-2.0, 0.0, 0.0), 1.0));
        assert_eq!(plane.distance_to_point(Vec3::new(2.0, 9.0, 9.0)), 2.0);
    }
}
