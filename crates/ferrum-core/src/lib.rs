//! `ferrum-core` — meta-crate of ferrum-engine (ADR-0005), Level 1 public API.
//!
//! Re-exports the leaf crates so a game or extension can depend on
//! `ferrum-core` alone, plus the fixed-timestep loop, built-in reserved
//! components and typed event queues.
//! Backends depend on `ferrum-facade` + `ferrum-math` directly, not here.
//!
//! # Stability policy
//!
//! Ferrum Core follows semver: breaking changes to this public API land
//! only in major versions and are documented in `CHANGELOG.md`.
//! Extensions declare the Core major they require (see
//! `ferrum-extension-api`); incompatible majors are rejected at
//! registration time.

/// Full semver string of this crate (`CARGO_PKG_VERSION`).
pub const CORE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Major component of [`CORE_VERSION`], derived at compile time so it can
/// never drift from the package version (the previous hand-kept `1` broke
/// extension registration after the 2.0.0 version bump).
pub const CORE_MAJOR_VERSION: u32 = major_of(CORE_VERSION);

const fn major_of(version: &str) -> u32 {
    let bytes = version.as_bytes();
    let mut major: u32 = 0;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'.' {
            break;
        }
        if b.is_ascii_digit() {
            major = major * 10 + (b - b'0') as u32;
        }
        i += 1;
    }
    major
}

pub use ferrum_alloc as alloc;
pub use ferrum_ecs as ecs;
pub use ferrum_jobs as jobs;
pub use ferrum_math as math;

pub mod animation;
pub mod builtin;
pub mod editor;
pub mod events;
pub mod fixed_loop;
pub mod network;
pub mod physics;
pub mod scene;

pub use builtin::{ChildOf, Children, Health, Name, Transform, WorldTransform};
pub use events::EventQueue;
pub use fixed_loop::{Clock, FixedLoop, LoopAdvance, SystemClock};
pub use scene::{
    SceneError, attach, attach_preserving_world, detach, detach_preserving_world,
    propagate_world_transforms, world_transform_of,
};
