//! `ferrum-core` — meta-crate of ferrum-engine (ADR-0005).
//!
//! Re-exports the leaf crates so a game can depend on `ferrum-core` alone,
//! plus the fixed-timestep loop and built-in reserved components.
//! Backends depend on `ferrum-facade` + `ferrum-math` directly, not here.

pub use ferrum_alloc as alloc;
pub use ferrum_ecs as ecs;
pub use ferrum_jobs as jobs;
pub use ferrum_math as math;

pub mod builtin;
pub mod fixed_loop;

pub use builtin::{Health, Name, Transform};
pub use fixed_loop::{Clock, FixedLoop, LoopAdvance, SystemClock};
