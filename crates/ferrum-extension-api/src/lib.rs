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
//! # Scheduler (Phase 2)
//!
//! Systems run inside **stages** (`PreUpdate` → `Update` → `PostUpdate`),
//! ordered by priority (higher first) then registration order — always
//! deterministic for a given registration sequence. Every system declares
//! component **access** (reads/writes by type): the scheduler groups
//! non-conflicting *parallel* systems into batches executed concurrently
//! on the job system through [`ParWorld`], which only allows in-place
//! access to declared components. Sequential systems (the legacy
//! `register_system`) always run alone — they hold `&mut World` and may
//! structurally mutate it. Conflicting systems are **never** parallel.
//! Per-system profiling (runs/last/total/max ns) is collected when
//! profiling is enabled (default on; disable via `set_profiling_enabled`).
//!
//! Registration is transactional for systems, profiles, event stores and
//! newly inserted resources: if `register` returns `Err`, everything it
//! added through the context is rolled back. (Component type registrations
//! and replacements of pre-existing resource values cannot be rolled back
//! — those Core operations are intentionally not transactional.)

use std::any::{Any, TypeId};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

pub use ferrum_core::ecs::{Component, ComponentId, Entity, World};
pub use ferrum_core::events::EventQueue;
pub use ferrum_core::{FixedLoop, LoopAdvance};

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
    /// Extensions that must be registered before this one.
    pub dependencies: &'static [&'static str],
    /// Extensions used when present, not required.
    pub optional_dependencies: &'static [&'static str],
}

impl ExtensionInfo {
    pub const fn new(name: &'static str, version: &'static str) -> Self {
        Self {
            name,
            version,
            core_major: REQUIRED_CORE_MAJOR,
            dependencies: &[],
            optional_dependencies: &[],
        }
    }

    /// Declare a different required Core major (compatibility testing).
    pub const fn with_required_major(mut self, core_major: u32) -> Self {
        self.core_major = core_major;
        self
    }

    /// Declare required peer extensions (must register first).
    pub const fn with_dependencies(mut self, dependencies: &'static [&'static str]) -> Self {
        self.dependencies = dependencies;
        self
    }

    /// Declare optional peer extensions (used when available).
    pub const fn with_optional_dependencies(
        mut self,
        dependencies: &'static [&'static str],
    ) -> Self {
        self.optional_dependencies = dependencies;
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
    /// A required peer extension is not registered yet.
    MissingDependency {
        extension: &'static str,
        dependency: &'static str,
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
            Self::MissingDependency {
                extension,
                dependency,
            } => write!(
                f,
                "extension '{extension}' requires '{dependency}' to be registered first"
            ),
            Self::Registration(msg) => write!(f, "extension registration failed: {msg}"),
        }
    }
}

impl std::error::Error for ExtensionError {}

// ---------------------------------------------------------------------------
// Access declarations & stages
// ---------------------------------------------------------------------------

/// Component access declaration of a system (by type).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Access {
    reads: Vec<TypeId>,
    writes: Vec<TypeId>,
}

impl Access {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn read<T: 'static>(mut self) -> Self {
        let id = TypeId::of::<T>();
        if !self.reads.contains(&id) {
            self.reads.push(id);
        }
        self
    }

    pub fn write<T: 'static>(mut self) -> Self {
        let id = TypeId::of::<T>();
        if !self.writes.contains(&id) {
            self.writes.push(id);
        }
        self
    }

    pub fn reads(&self) -> &[TypeId] {
        &self.reads
    }

    pub fn writes(&self) -> &[TypeId] {
        &self.writes
    }

    fn allows_read(&self, id: TypeId) -> bool {
        self.reads.contains(&id) || self.writes.contains(&id)
    }

    /// True if `self` and `other` cannot run concurrently:
    /// any write of one side intersects read-or-write of the other.
    pub fn conflicts_with(&self, other: &Access) -> bool {
        self.writes.iter().any(|w| other.allows_read(*w))
            || other.writes.iter().any(|w| self.allows_read(*w))
    }
}

/// Execution stage of a system. Stages run in declaration order.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Stage {
    PreUpdate = 0,
    #[default]
    Update = 1,
    PostUpdate = 2,
}

impl Stage {
    pub const ALL: [Stage; 3] = [Stage::PreUpdate, Stage::Update, Stage::PostUpdate];
}

/// Sequential system function: full world access (runs alone).
pub type SystemFn = fn(&mut RunContext, f32);

/// Parallel system function: restricted to declared component access
/// through [`ParWorld`] (in-place reads/writes only, no structural
/// world mutation), safe to run concurrently with non-conflicting peers.
/// The view is passed by value: each invocation owns its view, and
/// mutable access goes through `&mut ParWorld`, which the borrow
/// checker makes exclusive for the duration of every access closure.
pub type ParSystemFn = fn(ParWorld, f32);

/// Kind of a registered system.
#[derive(Debug, Clone, Copy)]
pub enum SystemKind {
    Sequential(SystemFn),
    Parallel(ParSystemFn),
}

/// A registered named system with its scheduling metadata.
#[derive(Debug, Clone)]
pub struct NamedSystem {
    pub name: &'static str,
    pub stage: Stage,
    /// Higher runs earlier (within the stage/batch planning).
    pub priority: i32,
    /// Declared access; `None` means exclusive (unknown access —
    /// always scheduled alone, conservatively ordered).
    pub access: Option<Access>,
    pub kind: SystemKind,
}

/// Per-system profiling counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SystemProfile {
    pub name: &'static str,
    pub stage: Stage,
    pub runs: u64,
    pub last_ns: u64,
    pub total_ns: u64,
    pub max_ns: u64,
}

// ---------------------------------------------------------------------------
// ParWorld: restricted parallel access view
// ---------------------------------------------------------------------------

/// Restricted world view for parallel systems.
///
/// Only in-place component access is exposed, and only for component
/// types declared in the system's [`Access`] — undeclared access panics
/// (a programming error caught in tests/CI). Structural changes
/// (spawn/despawn/insert/remove) are deliberately NOT available here:
/// they mutate shared world topology and belong to sequential systems
/// (deferred commands remain the bridge).
///
/// Aliasing safety is structural, not contractual: references into the
/// world never escape an access closure. Reads go through
/// [`ParWorld::with`] (`&self`, shared references may coexist), writes
/// through [`ParWorld::with_mut`] (`&mut self`, so the borrow checker
/// forbids overlapping or nested mutable access), and iteration
/// through `for_each`/`for_each_mut1` closures. There is deliberately
/// no `get_mut(&self) -> &mut T` API: handing out `&mut` from a shared
/// view would let safe code create two simultaneous `&mut` to the
/// same component — instant UB.
pub struct ParWorld<'a> {
    ptr: *mut World,
    reads: &'a [TypeId],
    writes: &'a [TypeId],
}

// SAFETY: a ParWorld view is handed by value to exactly one system
// invocation; the scheduler only runs views concurrently when their
// declared accesses are disjoint (proved in plan()), and every access
// is re-checked against the declaration before touching the world.
// `&ParWorld` is not Sync (raw pointer field), so a view cannot be
// shared across threads; moving it is the only cross-thread transfer.
unsafe impl Send for ParWorld<'_> {}

/// Send-обёртка над указателем на профили: каждый job пишет только свой
/// индекс профиля (индексы систем в батче различны), Vec не растёт во время scope.
#[derive(Clone, Copy)]
struct ProfilePtr(*mut SystemProfile);
// SAFETY: см. выше — непересекающиеся индексы, Vec стабилен на время scope.
unsafe impl Send for ProfilePtr {}

impl ProfilePtr {
    fn ptr(self) -> *mut SystemProfile {
        self.0
    }
}

impl<'a> ParWorld<'a> {
    fn check_read<T: 'static>(&self) {
        let id = TypeId::of::<T>();
        assert!(
            self.reads.contains(&id) || self.writes.contains(&id),
            "ParWorld: read of undeclared component {}",
            std::any::type_name::<T>()
        );
    }

    fn check_write<T: 'static>(&self) {
        let id = TypeId::of::<T>();
        assert!(
            self.writes.contains(&id),
            "ParWorld: write of undeclared component {}",
            std::any::type_name::<T>()
        );
    }

    /// Read one component inside a closure. The `&T` cannot escape the
    /// closure (higher-ranked binder), so shared reads may nest freely.
    pub fn with<T: Component, R>(&self, entity: Entity, f: impl FnOnce(&T) -> R) -> Option<R> {
        self.check_read::<T>();
        // SAFETY: scheduler guarantees no concurrent system writes this
        // component type while this closure runs (disjoint declared
        // access); `&T` is confined to the closure call.
        unsafe { &*self.ptr }.get::<T>(entity).map(f)
    }

    /// Mutate one component inside a closure. `&mut self` makes this
    /// access exclusive for the whole closure call: overlapping or
    /// nested `with_mut` on the same view is a borrow-checker error,
    /// and an outer closure cannot capture `&self` to re-enter.
    pub fn with_mut<T: Component, R>(
        &mut self,
        entity: Entity,
        f: impl FnOnce(&mut T) -> R,
    ) -> Option<R> {
        self.check_write::<T>();
        // SAFETY: as `with`, plus exclusivity from `&mut self` above.
        let world = unsafe { &mut *self.ptr };
        world.get_mut::<T>(entity).map(f)
    }

    /// Read-only iteration; each `&T` is confined to its closure call.
    pub fn for_each<T: Component>(&self, f: impl FnMut(&T)) {
        self.check_read::<T>();
        // SAFETY: as `with`; iteration is sequential on this thread.
        unsafe { &*self.ptr }.iter_component::<T>().for_each(f);
    }

    /// Mutating iteration over all components of one type (sequential
    /// on this thread; `&mut self` excludes concurrent view access).
    pub fn for_each_mut1<T: Component>(&mut self, f: impl FnMut(&mut T)) {
        self.check_write::<T>();
        // SAFETY: as `with_mut`.
        unsafe { &mut *self.ptr }.for_each_mut1::<T>(f)
    }

    /// Read-only resource access (mutable resources are sequential-only).
    pub fn resource<T: Sync + 'static>(&self) -> Option<&T> {
        // SAFETY: чтение через разделяемую ссылку; T: Sync гарантирует
        // безопасное параллельное чтение.
        unsafe { &*self.ptr }.resource::<T>()
    }
}

// ---------------------------------------------------------------------------
// Contexts
// ---------------------------------------------------------------------------

/// Storage for typed event queues keyed by event type.
pub type EventStores = HashMap<TypeId, Box<dyn Any + Send + Sync>>;

fn event_queue_mut<E: Send + Sync + 'static>(stores: &mut EventStores) -> &mut EventQueue<E> {
    stores
        .entry(TypeId::of::<E>())
        .or_insert_with(|| Box::new(EventQueue::<E>::new()) as Box<dyn Any + Send + Sync>)
        .downcast_mut::<EventQueue<E>>()
        .expect("event store type mismatch (internal invariant)")
}

/// Runtime context handed to sequential systems.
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

fn push_system(
    systems: &mut Vec<NamedSystem>,
    profiles: &mut Vec<SystemProfile>,
    owners: &mut Vec<&'static str>,
    owner: &'static str,
    system: NamedSystem,
) {
    profiles.push(SystemProfile {
        name: system.name,
        stage: system.stage,
        ..Default::default()
    });
    owners.push(owner);
    systems.push(system);
}

/// Registration-time context given to an extension being registered.
pub struct ExtensionContext<'a> {
    world: &'a mut World,
    systems: &'a mut Vec<NamedSystem>,
    profiles: &'a mut Vec<SystemProfile>,
    owners: &'a mut Vec<&'static str>,
    events: &'a mut EventStores,
    owner_name: &'static str,
}

impl<'a> ExtensionContext<'a> {
    /// Register a component type with the world; returns its ID
    /// (explicit IDs are validated by Core, duplicates panic — a
    /// programming error surfaced at startup, by Core design).
    pub fn register_component<T: Component>(&mut self) -> ComponentId {
        self.world.register::<T>()
    }

    /// Register a sequential system (legacy form: Update stage, priority 0,
    /// exclusive access — always scheduled alone, in registration order).
    pub fn register_system(&mut self, name: &'static str, f: SystemFn) {
        push_system(
            self.systems,
            self.profiles,
            self.owners,
            self.owner_name,
            NamedSystem {
                name,
                stage: Stage::Update,
                priority: 0,
                access: None,
                kind: SystemKind::Sequential(f),
            },
        );
    }

    /// Register a sequential system with stage/priority/access metadata.
    /// Sequential systems still execute alone (they hold `&mut World`),
    /// but their declared access participates in deterministic ordering.
    pub fn register_system_scheduled(
        &mut self,
        name: &'static str,
        stage: Stage,
        priority: i32,
        access: Access,
        f: SystemFn,
    ) {
        push_system(
            self.systems,
            self.profiles,
            self.owners,
            self.owner_name,
            NamedSystem {
                name,
                stage,
                priority,
                access: Some(access),
                kind: SystemKind::Sequential(f),
            },
        );
    }

    /// Register a parallel system: receives only [`ParWorld`] access to
    /// its declared components; may run concurrently with other parallel
    /// systems whose access does not conflict.
    pub fn register_par_system(
        &mut self,
        name: &'static str,
        stage: Stage,
        priority: i32,
        access: Access,
        f: ParSystemFn,
    ) {
        push_system(
            self.systems,
            self.profiles,
            self.owners,
            self.owner_name,
            NamedSystem {
                name,
                stage,
                priority,
                access: Some(access),
                kind: SystemKind::Parallel(f),
            },
        );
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
    /// Cleanup hook invoked by the host on unregister (owned registrations only).
    fn shutdown(&self) {}
}

/// One planned batch within a stage (indices into `systems`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedBatch {
    pub stage: Stage,
    pub indices: Vec<usize>,
}

// ---------------------------------------------------------------------------
// ExtensionHost + scheduler
// ---------------------------------------------------------------------------

mod builder;
pub use builder::ExtensionBuilder;

fn check_core(info: &ExtensionInfo) -> Result<(), ExtensionError> {
    let found = linked_core_major();
    if info.core_major != REQUIRED_CORE_MAJOR || found != REQUIRED_CORE_MAJOR {
        return Err(ExtensionError::IncompatibleCore {
            extension: info.name,
            required: REQUIRED_CORE_MAJOR,
            found,
        });
    }
    Ok(())
}

/// Owns the world, the ordered system list and the event stores;
/// extensions register into it, the game drives it per frame.
#[derive(Default)]
pub struct ExtensionHost {
    managed: bool,
    world: World,
    systems: Vec<NamedSystem>,
    profiles: Vec<SystemProfile>,
    owners: Vec<&'static str>,
    owned_extensions: Vec<(&'static str, Box<dyn Extension>)>,
    events: EventStores,
    extensions: Vec<ExtensionInfo>,
    jobs: Option<ferrum_core::jobs::JobSystem>,
    fixed_loop: Option<FixedLoop>,
    profiling: bool,
}

impl ExtensionHost {
    pub fn new() -> Self {
        let mut host = Self::default();
        host.set_profiling_enabled(true);
        host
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

    pub fn profiles(&self) -> &[SystemProfile] {
        &self.profiles
    }

    pub fn set_profiling_enabled(&mut self, enabled: bool) {
        self.profiling = enabled;
    }

    pub fn profiling_enabled(&self) -> bool {
        self.profiling
    }

    /// Register a game-side sequential system (Update stage, exclusive).
    pub fn register_system(&mut self, name: &'static str, f: SystemFn) {
        push_system(
            &mut self.systems,
            &mut self.profiles,
            &mut self.owners,
            "",
            NamedSystem {
                name,
                stage: Stage::Update,
                priority: 0,
                access: None,
                kind: SystemKind::Sequential(f),
            },
        );
    }

    /// Register a parallel system with scheduling metadata.
    pub fn register_par_system(
        &mut self,
        name: &'static str,
        stage: Stage,
        priority: i32,
        access: Access,
        f: ParSystemFn,
    ) {
        push_system(
            &mut self.systems,
            &mut self.profiles,
            &mut self.owners,
            "",
            NamedSystem {
                name,
                stage,
                priority,
                access: Some(access),
                kind: SystemKind::Parallel(f),
            },
        );
    }

    /// Typed event queue owned by the host (for game-side consumers).
    pub fn events_mut<E: Send + Sync + 'static>(&mut self) -> &mut EventQueue<E> {
        event_queue_mut::<E>(&mut self.events)
    }

    /// Configure fixed-timestep execution for [`ExtensionHost::run_frame`].
    pub fn set_fixed_timestep(&mut self, fixed_dt: Duration, max_frame: Duration, max_steps: u32) {
        self.fixed_loop =
            Some(FixedLoop::new(fixed_dt, max_frame).with_max_steps(max_steps.max(1)));
    }

    fn register_inner<F>(
        &mut self,
        info: ExtensionInfo,
        register: F,
    ) -> Result<ExtensionInfo, ExtensionError>
    where
        F: FnOnce(&mut ExtensionContext) -> Result<(), ExtensionError>,
    {
        check_core(&info)?;
        if self.managed && self.extensions.iter().any(|e| e.name == info.name) {
            return Err(builder::duplicate(info.name));
        }
        for dep in info.dependencies {
            if !self.extensions.iter().any(|i| i.name == *dep) {
                return Err(ExtensionError::MissingDependency {
                    extension: info.name,
                    dependency: dep,
                });
            }
        }
        let systems_len = self.systems.len();
        let profiles_len = self.profiles.len();
        let owners_len = self.owners.len();
        let event_keys: HashSet<TypeId> = self.events.keys().copied().collect();
        let resource_keys: HashSet<TypeId> = self.world.resource_type_ids().collect();
        let mut ctx = ExtensionContext {
            world: &mut self.world,
            systems: &mut self.systems,
            profiles: &mut self.profiles,
            owners: &mut self.owners,
            events: &mut self.events,
            owner_name: info.name,
        };
        match register(&mut ctx) {
            Ok(()) => {
                self.extensions.push(info);
                Ok(info)
            }
            Err(e) => {
                self.systems.truncate(systems_len);
                self.profiles.truncate(profiles_len);
                self.owners.truncate(owners_len);
                self.events.retain(|k, _| event_keys.contains(k));
                self.world.retain_resources(&resource_keys);
                Err(e)
            }
        }
    }

    /// Register an extension after checking Core-major compatibility and
    /// declared dependencies. Transactional: on `Err` from `register`,
    /// systems/profiles/owners/events added by the extension and resources
    /// it newly inserted are rolled back (component registrations and
    /// replaced resource values are not — see crate docs).
    pub fn register_extension<E: Extension>(
        &mut self,
        extension: &E,
    ) -> Result<ExtensionInfo, ExtensionError> {
        let info = extension.info();
        self.register_inner(info, |ctx| extension.register(ctx))
    }

    /// Register an owned extension: the host stores the boxed trait object
    /// so `shutdown` can be called on unregister.
    pub fn register_extension_owned<E: Extension + 'static>(
        &mut self,
        extension: E,
    ) -> Result<ExtensionInfo, ExtensionError> {
        let info = extension.info();
        let result = self.register_inner(info, |ctx| extension.register(ctx));
        if result.is_ok() {
            self.owned_extensions
                .push((info.name, Box::new(extension) as Box<dyn Extension>));
        }
        result
    }

    /// Unregister an extension by name: calls its `shutdown` hook (owned
    /// registrations only), removes its systems/profiles and its info.
    /// Does not cascade to extensions that declared it as a dependency.
    pub fn unregister_extension(&mut self, name: &str) -> Result<(), ExtensionError> {
        if !self.extensions.iter().any(|i| i.name == name) {
            return Err(ExtensionError::Registration(format!(
                "unknown extension '{name}'"
            )));
        }
        if self.managed {
            for info in &self.extensions {
                if info.dependencies.contains(&name) {
                    return Err(ExtensionError::Registration(format!(
                        "'{}' still requires '{name}'",
                        info.name
                    )));
                }
            }
        }
        if let Some(pos) = self.owned_extensions.iter().position(|(n, _)| *n == name) {
            let (_, boxed) = self.owned_extensions.remove(pos);
            boxed.shutdown();
        }
        let keep: Vec<bool> = self.owners.iter().map(|o| *o != name).collect();
        let old_systems = std::mem::take(&mut self.systems);
        let old_profiles = std::mem::take(&mut self.profiles);
        let old_owners = std::mem::take(&mut self.owners);
        for (i, keep_sys) in keep.iter().enumerate() {
            if *keep_sys {
                self.systems.push(old_systems[i].clone());
                self.profiles.push(old_profiles[i]);
                self.owners.push(old_owners[i]);
            }
        }
        self.extensions.retain(|i| i.name != name);
        Ok(())
    }

    /// Human-readable diagnostics: extensions, per-owner system counts and
    /// the three slowest systems by total time.
    pub fn diagnostics(&self) -> String {
        let mut lines: Vec<String> = Vec::new();
        for info in &self.extensions {
            let n = self.owners.iter().filter(|o| **o == info.name).count();
            lines.push(format!(
                "extension {}@{} (core major {}, systems: {}, deps: {:?})",
                info.name, info.version, info.core_major, n, info.dependencies
            ));
        }
        lines.push(format!("total systems: {}", self.systems.len()));
        let mut slowest: Vec<&SystemProfile> = self.profiles.iter().collect();
        slowest.sort_by_key(|p| std::cmp::Reverse(p.total_ns));
        for p in slowest.iter().take(3) {
            lines.push(format!(
                "slowest: {} runs={} total_ns={}",
                p.name, p.runs, p.total_ns
            ));
        }
        lines.join("\n")
    }

    /// Compute the deterministic execution plan (stages in order;
    /// within a stage: priority desc, registration order; greedy
    /// conflict-free batches for parallel systems, singletons otherwise).
    pub fn plan(&self) -> Vec<PlannedBatch> {
        let mut batches = Vec::new();
        for stage in Stage::ALL {
            let mut order: Vec<usize> = self
                .systems
                .iter()
                .enumerate()
                .filter(|(_, s)| s.stage == stage)
                .map(|(i, _)| i)
                .collect();
            order.sort_by(|&a, &b| {
                self.systems[b]
                    .priority
                    .cmp(&self.systems[a].priority)
                    .then(a.cmp(&b))
            });
            let mut stage_batches: Vec<PlannedBatch> = Vec::new();
            for idx in order {
                let sys = &self.systems[idx];
                let par_access = match (&sys.kind, &sys.access) {
                    (SystemKind::Parallel(_), Some(access)) => Some(access),
                    _ => None,
                };
                let mut placed = false;
                if let Some(access) = par_access {
                    for batch in &mut stage_batches {
                        let conflict = batch.indices.iter().any(|&other| {
                            let other_sys = &self.systems[other];
                            match (&other_sys.kind, &other_sys.access) {
                                (SystemKind::Parallel(_), Some(other_access)) => {
                                    access.conflicts_with(other_access)
                                }
                                _ => true,
                            }
                        });
                        if !conflict {
                            batch.indices.push(idx);
                            placed = true;
                            break;
                        }
                    }
                }
                if !placed {
                    stage_batches.push(PlannedBatch {
                        stage,
                        indices: vec![idx],
                    });
                }
            }
            batches.extend(stage_batches);
        }
        batches
    }

    fn record_profile(&mut self, idx: usize, elapsed_ns: u64) {
        if !self.profiling {
            return;
        }
        if let Some(p) = self.profiles.get_mut(idx) {
            p.runs += 1;
            p.last_ns = elapsed_ns;
            p.total_ns += elapsed_ns;
            p.max_ns = p.max_ns.max(elapsed_ns);
        }
    }

    /// Raw pointer to the lazily created job system.
    // SAFETY: the pointer is only re-acquired as a shared `&JobSystem`
    // for `scope` submission; `JobSystem` is internally synchronized
    // (shared injectors/state behind atomics and channels). The
    // `jobs` field itself is never mutated while the pointer is used:
    // lazy init happens here, before any batch runs, and parallel
    // batches only submit scoped jobs through it.
    fn jobs_ptr(&mut self) -> *mut ferrum_core::jobs::JobSystem {
        if self.jobs.is_none() {
            self.jobs = Some(ferrum_core::jobs::JobSystem::new());
        }
        self.jobs.as_ref().unwrap() as *const _ as *mut _
    }

    fn run_batch(&mut self, batch: &[usize], dt: f32) {
        if batch.len() == 1 {
            let idx = batch[0];
            match self.systems[idx].kind {
                SystemKind::Sequential(f) => {
                    let start = Instant::now();
                    {
                        let mut ctx = RunContext {
                            world: &mut self.world,
                            events: &mut self.events,
                        };
                        f(&mut ctx, dt);
                    }
                    let elapsed = start.elapsed().as_nanos() as u64;
                    self.record_profile(idx, elapsed);
                }
                SystemKind::Parallel(f) => {
                    let access = self.systems[idx].access.clone().unwrap_or_default();
                    let start = Instant::now();
                    {
                        let pw = ParWorld {
                            ptr: &mut self.world as *mut World,
                            reads: &access.reads,
                            writes: &access.writes,
                        };
                        f(pw, dt);
                    }
                    let elapsed = start.elapsed().as_nanos() as u64;
                    self.record_profile(idx, elapsed);
                }
            }
            self.world.apply_deferred();
            return;
        }
        // Параллельный батч: все системы — Parallel с объявленным доступом
        // (гарантирует plan()), исполняются на job system.
        let jobs_ptr = self.jobs_ptr();
        let jobs: &ferrum_core::jobs::JobSystem = unsafe { &*jobs_ptr };
        let world_ptr = &mut self.world as *mut World;
        let profiles_ptr = ProfilePtr(if self.profiling {
            self.profiles.as_mut_ptr()
        } else {
            std::ptr::null_mut()
        });
        let profiling = self.profiling;
        jobs.scope(|scope| {
            for &idx in batch {
                let sys = &self.systems[idx];
                let SystemKind::Parallel(f) = sys.kind else {
                    unreachable!("parallel batch contains a sequential system");
                };
                let access = sys.access.as_ref().expect("par system has access");
                let pw = ParWorld {
                    ptr: world_ptr,
                    reads: &access.reads,
                    writes: &access.writes,
                };
                scope.spawn(move || {
                    let start = Instant::now();
                    f(pw, dt);
                    if profiling && !profiles_ptr.ptr().is_null() {
                        let elapsed = start.elapsed().as_nanos() as u64;
                        // SAFETY: каждый индекс профиля принадлежит ровно одной
                        // системе батча — параллельные записи не пересекаются.
                        unsafe {
                            let p = profiles_ptr.ptr().add(idx);
                            (*p).runs += 1;
                            (*p).last_ns = elapsed;
                            (*p).total_ns += elapsed;
                            if elapsed > (*p).max_ns {
                                (*p).max_ns = elapsed;
                            }
                        }
                    }
                });
            }
        });
        self.world.apply_deferred();
    }

    /// Run all registered systems once with the given fixed `dt`,
    /// applying deferred ECS commands after each system/batch.
    pub fn run_systems(&mut self, dt: f32) {
        for batch in self.plan() {
            self.run_batch(&batch.indices, dt);
        }
    }

    /// Advance by a rendered frame: with a configured fixed timestep,
    /// runs `advance.steps` fixed steps; otherwise one variable step.
    pub fn run_frame(&mut self, frame_dt: Duration) -> LoopAdvance {
        match &mut self.fixed_loop {
            Some(lp) => {
                let advance = lp.advance(frame_dt);
                let step_dt = lp.fixed_dt().as_secs_f32();
                for _ in 0..advance.steps {
                    self.run_systems(step_dt);
                }
                advance
            }
            None => {
                self.run_systems(frame_dt.as_secs_f32());
                LoopAdvance {
                    steps: 1,
                    alpha: 0.0,
                }
            }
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

    #[derive(Debug, Default)]
    struct Other(u32);
    impl Component for Other {
        const ID: u32 = 0; // auto
    }

    #[derive(Debug)]
    struct Ping(u32);

    fn inc_system(ctx: &mut RunContext, _dt: f32) {
        let total: u32 = ctx.world().iter_component::<Inc>().map(|v| v.0).sum();
        ctx.emit(Ping(total));
        ctx.world_mut().for_each_mut1::<Inc>(|v| v.0 += 1);
    }

    fn par_inc(mut pw: ParWorld, _dt: f32) {
        pw.for_each_mut1::<Inc>(|v| v.0 += 1);
    }

    fn par_other(mut pw: ParWorld, _dt: f32) {
        pw.for_each_mut1::<Other>(|v| v.0 += 10);
    }

    fn par_inc_again(mut pw: ParWorld, _dt: f32) {
        pw.for_each_mut1::<Inc>(|v| v.0 += 100);
    }

    #[test]
    fn par_world_closure_access_reads_and_mutates() {
        // Аудит-регрессия: алиасинг через возвращаемые из &self
        // ссылки больше невозможен — доступ только замыканиями,
        // мутация — через &mut self на время вызова.
        let mut world = World::new();
        let e = world.spawn();
        let empty = world.spawn();
        world.insert(e, Inc(1));
        world.insert(e, Other(5));
        let access = Access::new()
            .read::<Inc>()
            .write::<Inc>()
            .read::<Other>()
            .write::<Other>();
        {
            let mut pw = ParWorld {
                ptr: &mut world as *mut World,
                reads: &access.reads,
                writes: &access.writes,
            };
            assert_eq!(pw.with::<Inc, u32>(e, |v| v.0), Some(1));
            assert_eq!(
                pw.with_mut::<Inc, u32>(e, |v| {
                    v.0 += 41;
                    v.0
                }),
                Some(42)
            );
            assert_eq!(pw.with::<Inc, u32>(empty, |v| v.0), None);
            let mut sum = 0u32;
            pw.for_each::<Inc>(|v| sum += v.0);
            assert_eq!(sum, 42);
            pw.for_each_mut1::<Other>(|v| v.0 += 1);
            assert_eq!(pw.with::<Other, u32>(e, |v| v.0), Some(6));
        }
        assert_eq!(world.get::<Inc>(e).unwrap().0, 42);
        assert_eq!(world.get::<Other>(e).unwrap().0, 6);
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

    struct RollbackExt;
    impl Extension for RollbackExt {
        fn info(&self) -> ExtensionInfo {
            ExtensionInfo::new("rollback-ext", "0.1.0")
        }
        fn register(&self, ctx: &mut ExtensionContext) -> Result<(), ExtensionError> {
            ctx.register_system("ghost", inc_system);
            ctx.insert_resource(String::from("ghost-resource"));
            ctx.emit(Ping(999));
            Err(ExtensionError::Registration("boom".to_string()))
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

        let pings: Vec<u32> = host.events_mut::<Ping>().drain().map(|p| p.0).collect();
        assert_eq!(pings, vec![10, 11]);
        assert_eq!(host.profiles()[0].runs, 2);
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
    fn failed_registration_rolls_back() {
        let mut host = ExtensionHost::new();
        host.world_mut().insert_resource(7u32);
        let err = host.register_extension(&RollbackExt).unwrap_err();
        assert!(matches!(err, ExtensionError::Registration(_)));
        assert!(host.systems().is_empty());
        assert!(host.extension_infos().is_empty());
        assert!(!host.world().has_resource::<String>());
        assert_eq!(host.world().resource::<u32>(), Some(&7));
        assert!(host.events_mut::<Ping>().is_empty());
    }

    #[test]
    fn scheduler_batches_disjoint_parallel_systems() {
        let mut host = ExtensionHost::new();
        host.world_mut().register::<Inc>();
        host.world_mut().register::<Other>();
        host.register_par_system(
            "inc",
            Stage::Update,
            10,
            Access::new().write::<Inc>(),
            par_inc,
        );
        host.register_par_system(
            "other",
            Stage::Update,
            5,
            Access::new().write::<Other>(),
            par_other,
        );
        // Конфликтующая с inc по Inc — обязана попасть в отдельный батч после.
        host.register_par_system(
            "inc_again",
            Stage::Update,
            1,
            Access::new().write::<Inc>(),
            par_inc_again,
        );
        let e = host.world_mut().spawn();
        host.world_mut().insert(e, Inc(0));
        host.world_mut().insert(e, Other(0));

        let plan = host.plan();
        let names: Vec<Vec<&str>> = plan
            .iter()
            .map(|b| b.indices.iter().map(|&i| host.systems()[i].name).collect())
            .collect();
        assert_eq!(names, vec![vec!["inc", "other"], vec!["inc_again"]]);

        host.run_systems(1.0 / 60.0);
        assert_eq!(host.world().get::<Inc>(e).map(|v| v.0), Some(101));
        assert_eq!(host.world().get::<Other>(e).map(|v| v.0), Some(10));
        assert!(host.profiles().iter().all(|p| p.runs == 1));
    }

    #[test]
    fn stages_run_in_order_regardless_of_registration() {
        static ORDER: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
        fn upd(_ctx: &mut RunContext, _dt: f32) {
            ORDER.lock().unwrap().push("update");
        }
        fn pre(_pw: ParWorld, _dt: f32) {
            ORDER.lock().unwrap().push("pre");
        }
        let mut host = ExtensionHost::new();
        // Порядок регистрации обратный стадиям — план обязан переупорядочить.
        host.register_system("upd", upd);
        host.register_par_system("pre", Stage::PreUpdate, 0, Access::new(), pre);
        host.run_systems(0.0);
        assert_eq!(*ORDER.lock().unwrap(), vec!["pre", "update"]);
        ORDER.lock().unwrap().clear();
    }

    #[test]
    fn fixed_timestep_host_counts_steps() {
        let mut host = ExtensionHost::new();
        host.register_extension(&TestExt).unwrap();
        let e = host.world_mut().spawn();
        host.world_mut().insert(e, Inc(0));
        host.set_fixed_timestep(Duration::from_millis(10), Duration::from_millis(100), 8);
        // 25 мс = 2 фикс-шага + остаток.
        let advance = host.run_frame(Duration::from_millis(25));
        assert_eq!(advance.steps, 2);
        assert_eq!(host.world().get::<Inc>(e).map(|v| v.0), Some(2));
        // 3 мс не хватает до шага — 0 шагов.
        let advance2 = host.run_frame(Duration::from_millis(3));
        assert_eq!(advance2.steps, 0);
        assert_eq!(host.world().get::<Inc>(e).map(|v| v.0), Some(2));
    }

    #[test]
    fn major_parsing() {
        assert_eq!(major_of("1.2.3"), Some(1));
        assert_eq!(major_of("12.0.0"), Some(12));
        assert_eq!(major_of("bogus"), None);
        assert_eq!(linked_core_major(), REQUIRED_CORE_MAJOR);
    }
    struct BaseExt;
    impl Extension for BaseExt {
        fn info(&self) -> ExtensionInfo {
            ExtensionInfo::new("base-ext", "0.1.0")
        }
        fn register(&self, ctx: &mut ExtensionContext) -> Result<(), ExtensionError> {
            ctx.register_system("base_sys", inc_system);
            Ok(())
        }
    }

    struct ChildExt;
    impl Extension for ChildExt {
        fn info(&self) -> ExtensionInfo {
            ExtensionInfo::new("child-ext", "0.2.0").with_dependencies(&["base-ext"])
        }
        fn register(&self, ctx: &mut ExtensionContext) -> Result<(), ExtensionError> {
            ctx.register_system("child_sys", inc_system);
            Ok(())
        }
    }

    struct OwnedExt {
        shut: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }
    impl Extension for OwnedExt {
        fn info(&self) -> ExtensionInfo {
            ExtensionInfo::new("owned-ext", "1.0.0")
        }
        fn register(&self, ctx: &mut ExtensionContext) -> Result<(), ExtensionError> {
            ctx.register_system("owned_sys", inc_system);
            Ok(())
        }
        fn shutdown(&self) {
            self.shut.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    #[test]
    fn dependency_order_and_unregister_lifecycle() {
        let mut host = ExtensionHost::new();
        // Ребёнок раньше родителя — MissingDependency, ничего не зарегистрировано.
        assert!(matches!(
            host.register_extension(&ChildExt),
            Err(ExtensionError::MissingDependency { .. })
        ));
        assert!(host.systems().is_empty());

        host.register_extension(&BaseExt).unwrap();
        host.register_extension(&ChildExt).unwrap();
        assert_eq!(host.systems().len(), 2);
        let diag = host.diagnostics();
        assert!(diag.contains("base-ext"), "{diag}");
        assert!(diag.contains("child-ext"), "{diag}");

        // Unregister родителя убирает только его системы.
        host.unregister_extension("base-ext").unwrap();
        assert_eq!(host.systems().len(), 1);
        assert_eq!(host.systems()[0].name, "child_sys");
        assert!(host.unregister_extension("base-ext").is_err());
    }

    #[test]
    fn owned_extension_shutdown_called_on_unregister() {
        use std::sync::atomic::AtomicBool;
        let flag = std::sync::Arc::new(AtomicBool::new(false));
        let mut host = ExtensionHost::new();
        host.register_extension_owned(OwnedExt {
            shut: std::sync::Arc::clone(&flag),
        })
        .unwrap();
        assert_eq!(host.systems().len(), 1);
        host.unregister_extension("owned-ext").unwrap();
        assert!(flag.load(std::sync::atomic::Ordering::SeqCst));
        assert!(host.systems().is_empty());
        assert!(host.extension_infos().is_empty());
    }
}
