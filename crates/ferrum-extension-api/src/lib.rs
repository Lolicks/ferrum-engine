//! Public extension points of Ferrum Core (Level 2 contract, ADR-0006).
//!
//! Extensions are independent crates that depend only on the public API of
//! Ferrum Core (`ferrum-core` + this crate). They never touch Core-private
//! modules, never depend on games or on each other, and are versioned
//! independently — the host checks the declared Core major version at
//! registration time.
//!
//! # Writing an extension
//!
//! ```ignore
//! use ferrum_extension_api::*;
//!
//! pub struct MyExtension;
//!
//! impl Extension for MyExtension {
//!     fn info(&self) -> ExtensionInfo {
//!         ExtensionInfo::new("my-extension", "0.1.0")
//!     }
//!     fn register(&self, ctx: &mut ExtensionContext) -> Result<(), ExtensionError> {
//!         ctx.register_component::<MyComponent>();
//!         ctx.register_system("my_system", my_system);
//!         ctx.insert_resource(MyConfig::default());
//!         Ok(())
//!     }
//! }
//! ```
//!
//! Systems are plain function pointers `fn(&mut RunContext, dt_seconds)`;
//! they get the world, typed event queues and resources through the
//! context, and may queue deferred ECS commands (applied by the host
//! after every system).

use std::any::{Any, TypeId};
use std::collections::HashMap;

pub use ferrum_core::ecs::{Component, ComponentId, Entity, World};
pub use ferrum_core::events::EventQueue;

/// Core major version this extension-api build targets.
pub const REQUIRED_CORE_MAJOR: u32 = ferrum_core::CORE_MAJOR_VERSION;

/// Parse the major component of a semver string like `"1.2.3"`.
pub fn major_of(version: &str) -> Option<u32> {
    version.split('.').next()?.parse().ok()
}

/// Major version of the linked Ferrum Core, parsed from `CORE_VERSION`.
pub fn linked_core_major() -> u32 {
    major_of(ferrum_core::CORE_VERSION).unwrap_or(0)
}

/// Identity and compatibility declaration of an extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExtensionInfo {
    pub name: &'static str,
    /// The extension's own semver string (independent of Core versioning).
    pub version: &'static str,
    /// Core major version required by this extension.
    pub core_major: u32,
}

impl ExtensionInfo {
    pub const fn new(name: &'static str, version: &'static str) -> Self {
        Self {
            name,
            version,
            core_major: REQUIRED_CORE_MAJOR,
        }
    }

    /// Declare a different required Core major (compatibility testing).
    pub const fn with_required_major(mut self, core_major: u32) -> Self {
        self.core_major = core_major;
        self
    }
}

/// Registration-time failures.
#[derive(Debug)]
pub enum ExtensionError {
    /// Extension requires a different Core major than the linked one.
    IncompatibleCore {
        extension: &'static str,
        required: u32,
        found: u32,
    },
    /// Extension-specific registration failure.
    Registration(String),
}

impl std::fmt::Display for ExtensionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::IncompatibleCore {
                extension,
                required,
                found,
            } => write!(
                f,
                "extension '{extension}' requires Ferrum Core major {required}, linked major is {found}"
            ),
            Self::Registration(msg) => write!(f, "extension registration failed: {msg}"),
        }
    }
}

impl std::error::Error for ExtensionError {}

/// Storage for typed event queues keyed by event type.
pub type EventStores = HashMap<TypeId, Box<dyn Any + Send + Sync>>;

fn event_queue_mut<E: Send + Sync + 'static>(stores: &mut EventStores) -> &mut EventQueue<E> {
    stores
        .entry(TypeId::of::<E>())
        .or_insert_with(|| Box::new(EventQueue::<E>::new()) as Box<dyn Any + Send + Sync>)
        .downcast_mut::<EventQueue<E>>()
        .expect("event store type mismatch (internal invariant)")
}

/// A registered named system.
#[derive(Debug, Clone, Copy)]
pub struct NamedSystem {
    pub name: &'static str,
    pub f: SystemFn,
}

/// System function signature: run one fixed step of `dt` seconds.
pub type SystemFn = fn(&mut RunContext, f32);

/// Runtime context handed to systems.
pub struct RunContext<'a> {
    world: &'a mut World,
    events: &'a mut EventStores,
}

impl<'a> RunContext<'a> {
    pub fn world(&self) -> &World {
        self.world
    }

    pub fn world_mut(&mut self) -> &mut World {
        self.world
    }

    pub fn insert_resource<T: Send + Sync + 'static>(&mut self, value: T) {
        self.world.insert_resource(value);
    }

    pub fn resource<T: 'static>(&self) -> Option<&T> {
        self.world.resource::<T>()
    }

    pub fn resource_mut<T: 'static>(&mut self) -> Option<&mut T> {
        self.world.resource_mut::<T>()
    }

    /// Typed event queue for `E` (created on first use).
    pub fn events_mut<E: Send + Sync + 'static>(&mut self) -> &mut EventQueue<E> {
        event_queue_mut::<E>(self.events)
    }

    /// Emit an event for consumers subscribed to type `E`.
    pub fn emit<E: Send + Sync + 'static>(&mut self, event: E) {
        self.events_mut::<E>().send(event);
    }
}

/// Registration-time context given to an extension being registered.
pub struct ExtensionContext<'a> {
    world: &'a mut World,
    systems: &'a mut Vec<NamedSystem>,
    events: &'a mut EventStores,
}

impl<'a> ExtensionContext<'a> {
    /// Register a component type with the world; returns its ID
    /// (explicit IDs are validated by Core, duplicates panic — a
    /// programming error surfaced at startup, by Core design).
    pub fn register_component<T: Component>(&mut self) -> ComponentId {
        self.world.register::<T>()
    }

    /// Register a named system (run in registration order).
    pub fn register_system(&mut self, name: &'static str, f: SystemFn) {
        self.systems.push(NamedSystem { name, f });
    }

    pub fn world(&self) -> &World {
        self.world
    }

    pub fn world_mut(&mut self) -> &mut World {
        self.world
    }

    pub fn insert_resource<T: Send + Sync + 'static>(&mut self, value: T) {
        self.world.insert_resource(value);
    }

    pub fn resource<T: 'static>(&self) -> Option<&T> {
        self.world.resource::<T>()
    }

    pub fn resource_mut<T: 'static>(&mut self) -> Option<&mut T> {
        self.world.resource_mut::<T>()
    }

    pub fn events_mut<E: Send + Sync + 'static>(&mut self) -> &mut EventQueue<E> {
        event_queue_mut::<E>(self.events)
    }

    pub fn emit<E: Send + Sync + 'static>(&mut self, event: E) {
        self.events_mut::<E>().send(event);
    }
}

/// An independent Level-2 extension.
pub trait Extension: Send + Sync {
    fn info(&self) -> ExtensionInfo;
    fn register(&self, ctx: &mut ExtensionContext) -> Result<(), ExtensionError>;
}

/// Owns the world, the ordered system list and the event stores;
/// extensions register into it, the game drives it per frame.
#[derive(Default)]
pub struct ExtensionHost {
    world: World,
    systems: Vec<NamedSystem>,
    events: EventStores,
    extensions: Vec<ExtensionInfo>,
}

impl ExtensionHost {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn world(&self) -> &World {
        &self.world
    }

    pub fn world_mut(&mut self) -> &mut World {
        &mut self.world
    }

    pub fn systems(&self) -> &[NamedSystem] {
        &self.systems
    }

    pub fn extension_infos(&self) -> &[ExtensionInfo] {
        &self.extensions
    }

    /// Register a game-side system directly (same ordering namespace as
    /// extension systems: registration order is execution order).
    pub fn register_system(&mut self, name: &'static str, f: SystemFn) {
        self.systems.push(NamedSystem { name, f });
    }

    /// Typed event queue owned by the host (for game-side consumers).
    pub fn events_mut<E: Send + Sync + 'static>(&mut self) -> &mut EventQueue<E> {
        event_queue_mut::<E>(&mut self.events)
    }

    /// Register an extension after checking Core-major compatibility.
    pub fn register_extension<E: Extension>(
        &mut self,
        extension: &E,
    ) -> Result<ExtensionInfo, ExtensionError> {
        let info = extension.info();
        let found = linked_core_major();
        if info.core_major != REQUIRED_CORE_MAJOR || found != REQUIRED_CORE_MAJOR {
            return Err(ExtensionError::IncompatibleCore {
                extension: info.name,
                required: REQUIRED_CORE_MAJOR,
                found,
            });
        }
        let mut ctx = ExtensionContext {
            world: &mut self.world,
            systems: &mut self.systems,
            events: &mut self.events,
        };
        extension.register(&mut ctx)?;
        self.extensions.push(info);
        Ok(info)
    }

    /// Run all registered systems once with the given fixed `dt`,
    /// applying deferred ECS commands after each system.
    pub fn run_systems(&mut self, dt: f32) {
        for i in 0..self.systems.len() {
            let f = self.systems[i].f;
            {
                let mut ctx = RunContext {
                    world: &mut self.world,
                    events: &mut self.events,
                };
                f(&mut ctx, dt);
            }
            self.world.apply_deferred();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Default)]
    struct Inc(u32);
    impl Component for Inc {
        const ID: u32 = 0; // auto
    }

    #[derive(Debug)]
    struct Ping(u32);

    fn inc_system(ctx: &mut RunContext, _dt: f32) {
        let total: u32 = ctx.world().iter_component::<Inc>().map(|v| v.0).sum();
        ctx.emit(Ping(total));
        ctx.world_mut().for_each_mut1::<Inc>(|v| v.0 += 1);
    }

    struct TestExt;
    impl Extension for TestExt {
        fn info(&self) -> ExtensionInfo {
            ExtensionInfo::new("test-ext", "0.1.0")
        }
        fn register(&self, ctx: &mut ExtensionContext) -> Result<(), ExtensionError> {
            ctx.register_component::<Inc>();
            ctx.register_system("inc", inc_system);
            ctx.insert_resource(7u32);
            Ok(())
        }
    }

    struct BadExt;
    impl Extension for BadExt {
        fn info(&self) -> ExtensionInfo {
            ExtensionInfo::new("bad-ext", "0.1.0").with_required_major(999)
        }
        fn register(&self, ctx: &mut ExtensionContext) -> Result<(), ExtensionError> {
            ctx.register_system("never", inc_system);
            Ok(())
        }
    }

    #[test]
    fn registers_and_runs_systems_with_events_and_resources() {
        let mut host = ExtensionHost::new();
        let info = host.register_extension(&TestExt).expect("register ok");
        assert_eq!(info.name, "test-ext");
        assert_eq!(host.systems().len(), 1);
        assert_eq!(host.systems()[0].name, "inc");
        assert_eq!(host.world().resource::<u32>(), Some(&7));

        let e = host.world_mut().spawn();
        host.world_mut().insert(e, Inc(10));

        host.run_systems(1.0 / 60.0);
        host.run_systems(1.0 / 60.0);
        assert_eq!(host.world().get::<Inc>(e).map(|v| v.0), Some(12));

        let mut pings: Vec<u32> = host.events_mut::<Ping>().drain().map(|p| p.0).collect();
        assert_eq!(pings, vec![10, 11]);
        pings.clear();
    }

    #[test]
    fn incompatible_core_major_is_rejected() {
        let mut host = ExtensionHost::new();
        let err = host.register_extension(&BadExt).unwrap_err();
        match err {
            ExtensionError::IncompatibleCore {
                extension,
                required,
                found,
            } => {
                assert_eq!(extension, "bad-ext");
                assert_eq!(required, REQUIRED_CORE_MAJOR);
                assert_eq!(found, REQUIRED_CORE_MAJOR);
            }
            other => panic!("unexpected error: {other:?}"),
        }
        assert!(host.systems().is_empty());
        assert!(host.extension_infos().is_empty());
    }

    #[test]
    fn major_parsing() {
        assert_eq!(major_of("1.2.3"), Some(1));
        assert_eq!(major_of("12.0.0"), Some(12));
        assert_eq!(major_of("bogus"), None);
        assert_eq!(linked_core_major(), REQUIRED_CORE_MAJOR);
    }
}
