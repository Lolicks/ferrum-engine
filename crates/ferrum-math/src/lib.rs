//! Math for ferrum-engine (ADR-0005).
//!
//! `glam` types are re-exported; engine types (`Transform`, `Aabb`, `Plane`,
//! `Frustum`) add semantics and batch kernels. Batch kernels use `wide`
//! SIMD when the `wide-simd` feature is on and always have a scalar
//! reference implementation used by equivalence tests (ADR-0001).

mod batch;
mod bounds;
mod frustum;
mod transform;

pub use glam::{EulerRot, Mat3, Mat4, Quat, Vec2, Vec3, Vec4};

pub use bounds::{Aabb, Plane};
pub use frustum::Frustum;
pub use transform::Transform;

pub use batch::{cull_aabbs_scalar_into, transform_points_soa, transform_points_soa_scalar};
