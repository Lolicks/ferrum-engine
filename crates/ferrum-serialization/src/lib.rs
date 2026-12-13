//! Serialization primitives (Level 1, Phase 7): binary save/load with
//! schema versioning and per-component migrations, scene files and prefabs.
//!
//! Format invariants:
//! - Components serialize only through the [`ComponentRegistry`], keyed by
//!   stable [`ComponentId`]s — auto (runtime-only) IDs are rejected at
//!   registration, never written.
//! - Only component *values* are serialized: no pointers, no ECS memory
//!   layout, no archetype internals. Entity restoration preserves
//!   id+generation via `World::spawn_with_id`.
//! - Unknown components on load are skipped (forward compatibility);
//!   known components with older payload versions are migrated stepwise
//!   through registered migration functions.
//! - All reads are bounds-checked; malformed input yields errors, never UB.

use std::any::Any;
use std::collections::HashMap;

use ferrum_core::ecs::{Component, ComponentId, Entity, World};
use ferrum_core::{ChildOf, Children};

// ---------------------------------------------------------------------------
// Binary reader/writer (little-endian primitives)
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum ReadError {
    Truncated { needed: usize, remaining: usize },
    InvalidBool(u8),
    InvalidUtf8,
    TrailingBytes(usize),
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Truncated { needed, remaining } => {
                write!(
                    f,
                    "truncated data: needed {needed} bytes, {remaining} remain"
                )
            }
            Self::InvalidBool(v) => write!(f, "invalid bool byte {v}"),
            Self::InvalidUtf8 => write!(f, "invalid UTF-8"),
            Self::TrailingBytes(n) => write!(f, "{n} trailing bytes"),
        }
    }
}

impl std::error::Error for ReadError {}

#[derive(Debug, Default)]
pub struct BinWriter {
    buf: Vec<u8>,
}

impl BinWriter {
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.buf
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    pub fn write_raw(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    pub fn write_u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    pub fn write_u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_i32(&mut self, v: i32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_f32(&mut self, v: f32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_f64(&mut self, v: f64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub fn write_bool(&mut self, v: bool) {
        self.buf.push(if v { 1 } else { 0 });
    }

    pub fn write_string(&mut self, s: &str) {
        self.write_u32(s.len() as u32);
        self.buf.extend_from_slice(s.as_bytes());
    }

    pub fn write_bytes(&mut self, b: &[u8]) {
        self.write_u32(b.len() as u32);
        self.buf.extend_from_slice(b);
    }
}

pub struct BinReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> BinReader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    pub fn remaining(&self) -> usize {
        self.buf.len() - self.pos
    }

    pub fn is_empty(&self) -> bool {
        self.remaining() == 0
    }

    pub fn take(&mut self, n: usize) -> Result<&'a [u8], ReadError> {
        if self.remaining() < n {
            return Err(ReadError::Truncated {
                needed: n,
                remaining: self.remaining(),
            });
        }
        let out = &self.buf[self.pos..self.pos + n];
        self.pos += n;
        Ok(out)
    }

    pub fn read_u8(&mut self) -> Result<u8, ReadError> {
        Ok(self.take(1)?[0])
    }

    pub fn read_u16(&mut self) -> Result<u16, ReadError> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }

    pub fn read_u32(&mut self) -> Result<u32, ReadError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    pub fn read_u64(&mut self) -> Result<u64, ReadError> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    pub fn read_i32(&mut self) -> Result<i32, ReadError> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    pub fn read_f32(&mut self) -> Result<f32, ReadError> {
        Ok(f32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    pub fn read_f64(&mut self) -> Result<f64, ReadError> {
        Ok(f64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    pub fn read_bool(&mut self) -> Result<bool, ReadError> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            v => Err(ReadError::InvalidBool(v)),
        }
    }

    pub fn read_string(&mut self) -> Result<String, ReadError> {
        let len = self.read_u32()? as usize;
        let bytes = self.take(len)?;
        String::from_utf8(bytes.to_vec()).map_err(|_| ReadError::InvalidUtf8)
    }

    pub fn read_bytes(&mut self) -> Result<&'a [u8], ReadError> {
        let len = self.read_u32()? as usize;
        self.take(len)
    }
}

// ---------------------------------------------------------------------------
// Serializable components & registry
// ---------------------------------------------------------------------------

/// A component that can be serialized with a stable schema version.
pub trait SerializableComponent: Component {
    const SCHEMA_VERSION: u32 = 1;

    fn serialize(&self, w: &mut BinWriter);

    fn deserialize(r: &mut BinReader) -> Result<Self, ReadError>
    where
        Self: Sized;
}

type SerializerFn = fn(&dyn Any, &mut BinWriter);
type DeserializerFn = fn(&mut BinReader) -> Result<Box<dyn Any + Send + Sync>, ReadError>;
/// Payload-level migration: transforms body bytes from version N to N+1.
pub type MigrationFn = fn(Vec<u8>) -> Result<Vec<u8>, LoadError>;

#[derive(Default)]
pub struct ComponentRegistry {
    serializers: HashMap<ComponentId, SerializerFn>,
    deserializers: HashMap<ComponentId, DeserializerFn>,
    versions: HashMap<ComponentId, u32>,
    migrations: HashMap<(ComponentId, u32), MigrationFn>,
    world_registrars: HashMap<ComponentId, fn(&mut World)>,
}

fn assert_serializable_id(id: ComponentId) {
    assert!(
        id.is_reserved() || id.is_explicit(),
        "serializable components need a stable explicit/reserved ID, got {id:?} (auto IDs are runtime-only)"
    );
}

impl ComponentRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a serializable component type.
    pub fn register<T: SerializableComponent>(&mut self) {
        let id = ComponentId(T::ID);
        assert_serializable_id(id);
        self.serializers.insert(id, |value, w| {
            let typed = value
                .downcast_ref::<T>()
                .expect("serializer called with wrong component type (internal invariant)");
            typed.serialize(w);
        });
        self.deserializers.insert(id, |r| {
            let value = T::deserialize(r)?;
            Ok(Box::new(value) as Box<dyn Any + Send + Sync>)
        });
        self.versions.insert(id, T::SCHEMA_VERSION);
        self.world_registrars.insert(id, |world| {
            world.register::<T>();
        });
    }

    /// Register every registered component type in `world` (idempotent) —
    /// required before erased inserts during loading.
    fn register_all_in_world(&self, world: &mut World) {
        for registrar in self.world_registrars.values() {
            registrar(world);
        }
    }

    /// Register a one-step payload migration `from_version → from_version+1`
    /// for component type `T` (identified by its stable ID).
    pub fn register_migration<T: SerializableComponent>(
        &mut self,
        from_version: u32,
        f: MigrationFn,
    ) {
        let id = ComponentId(T::ID);
        assert_serializable_id(id);
        self.migrations.insert((id, from_version), f);
    }

    pub fn has(&self, id: ComponentId) -> bool {
        self.serializers.contains_key(&id)
    }

    pub fn version_of(&self, id: ComponentId) -> Option<u32> {
        self.versions.get(&id).copied()
    }

    pub fn ids(&self) -> impl Iterator<Item = ComponentId> + '_ {
        self.serializers.keys().copied()
    }
}

// Serializable impls for core hierarchy components (orphan rule allows them
// here: trait is local, types are Core's).
impl SerializableComponent for ChildOf {
    fn serialize(&self, w: &mut BinWriter) {
        match self.0 {
            Some(e) => {
                w.write_bool(true);
                w.write_u32(e.id);
                w.write_u32(e.generation);
            }
            None => w.write_bool(false),
        }
    }

    fn deserialize(r: &mut BinReader) -> Result<Self, ReadError> {
        if r.read_bool()? {
            let id = r.read_u32()?;
            let generation = r.read_u32()?;
            Ok(Self(Some(Entity { id, generation })))
        } else {
            Ok(Self(None))
        }
    }
}

impl SerializableComponent for Children {
    fn serialize(&self, w: &mut BinWriter) {
        w.write_u32(self.0.len() as u32);
        for e in &self.0 {
            w.write_u32(e.id);
            w.write_u32(e.generation);
        }
    }

    fn deserialize(r: &mut BinReader) -> Result<Self, ReadError> {
        let count = r.read_u32()? as usize;
        // Never trust `count` for allocation: each entity needs 8 bytes
        // and the remaining buffer bounds what can actually be there.
        if count.saturating_mul(8) > r.remaining() {
            return Err(ReadError::Truncated {
                needed: count.saturating_mul(8),
                remaining: r.remaining(),
            });
        }
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(Entity {
                id: r.read_u32()?,
                generation: r.read_u32()?,
            });
        }
        Ok(Self(out))
    }
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum SaveError {
    UnregisteredComponent { entity: Entity, id: ComponentId },
}

impl std::fmt::Display for SaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnregisteredComponent { entity, id } => {
                write!(
                    f,
                    "entity {entity:?} has unregistered component {id:?} for saving"
                )
            }
        }
    }
}

impl std::error::Error for SaveError {}

#[derive(Debug)]
pub enum LoadError {
    Read(ReadError),
    BadMagic,
    UnsupportedVersion(u32),
    MissingMigration {
        component: ComponentId,
        from: u32,
        current: u32,
    },
    DuplicateEntity(u32),
    /// Entity id at/above the world's slot cap — crafted files must
    /// not force dense records allocation proportional to the id.
    EntityIdOutOfRange(u32),
    TrailingBytes {
        component: Option<ComponentId>,
        remaining: usize,
    },
    Internal(String),
}

impl From<ReadError> for LoadError {
    fn from(e: ReadError) -> Self {
        Self::Read(e)
    }
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Read(e) => write!(f, "read error: {e}"),
            Self::BadMagic => write!(f, "bad save magic"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported save version {v}"),
            Self::MissingMigration {
                component,
                from,
                current,
            } => write!(
                f,
                "missing migration for component {component:?}: v{from} -> v{current}"
            ),
            Self::DuplicateEntity(id) => write!(f, "duplicate entity id {id} in save"),
            Self::EntityIdOutOfRange(id) => {
                write!(f, "entity id {id} exceeds slot limit in save")
            }
            Self::TrailingBytes {
                component,
                remaining,
            } => {
                write!(
                    f,
                    "{remaining} trailing bytes{}",
                    match component {
                        Some(id) => format!(" in component {id:?}"),
                        None => String::new(),
                    }
                )
            }
            Self::Internal(m) => write!(f, "load internal error: {m}"),
        }
    }
}

impl std::error::Error for LoadError {}

// ---------------------------------------------------------------------------
// Save / Load worlds
// ---------------------------------------------------------------------------

const SAVE_MAGIC: &[u8; 8] = b"FERSAVE1";
const SAVE_VERSION: u32 = 1;

fn encode_component_payload(
    registry: &ComponentRegistry,
    world: &World,
    entity: Entity,
    id: ComponentId,
) -> Result<Vec<u8>, SaveError> {
    let serializer = registry
        .serializers
        .get(&id)
        .ok_or(SaveError::UnregisteredComponent { entity, id })?;
    let version = registry.versions.get(&id).copied().unwrap_or(1);
    let mut payload = BinWriter::new();
    payload.write_u32(version);
    let found = world.with_component_erased(entity, id, |value| {
        serializer(value, &mut payload);
    });
    if !found {
        return Err(SaveError::UnregisteredComponent { entity, id });
    }
    Ok(payload.into_bytes())
}

fn decode_component_payload(
    registry: &ComponentRegistry,
    id: ComponentId,
    payload: &[u8],
) -> Result<Option<Box<dyn Any + Send + Sync>>, LoadError> {
    let Some(deserializer) = registry.deserializers.get(&id) else {
        return Ok(None); // forward compatibility: unknown components are skipped
    };
    let current = registry.versions.get(&id).copied().unwrap_or(1);
    let mut reader = BinReader::new(payload);
    let mut version = reader.read_u32()?;
    // `read_u32` succeeded, so 4 bytes exist; get() keeps it panic-free
    // even if that ordering ever changes.
    let mut body = payload.get(4..).unwrap_or_default().to_vec();
    while version < current {
        let migration =
            registry
                .migrations
                .get(&(id, version))
                .ok_or(LoadError::MissingMigration {
                    component: id,
                    from: version,
                    current,
                })?;
        body = migration(body)?;
        version += 1;
    }
    if version != current {
        return Err(LoadError::UnsupportedVersion(version));
    }
    let mut body_reader = BinReader::new(&body);
    let value = deserializer(&mut body_reader)?;
    if !body_reader.is_empty() {
        return Err(LoadError::TrailingBytes {
            component: Some(id),
            remaining: body_reader.remaining(),
        });
    }
    Ok(Some(value))
}

/// Serialize a whole world deterministically (entities sorted by id).
/// Every component present must be registered, otherwise Err.
pub fn save_world(world: &World, registry: &ComponentRegistry) -> Result<Vec<u8>, SaveError> {
    let mut entities = world.entities();
    entities.sort_by_key(|e| (e.id, e.generation));
    // Валидация до записи чего-либо.
    for &entity in &entities {
        if let Some(sig) = world.signature_of(entity) {
            for id in sig {
                if !registry.has(*id) {
                    return Err(SaveError::UnregisteredComponent { entity, id: *id });
                }
            }
        }
    }
    let mut w = BinWriter::new();
    w.write_raw(SAVE_MAGIC);
    w.write_u32(SAVE_VERSION);
    w.write_u32(entities.len() as u32);
    for &entity in &entities {
        w.write_u32(entity.id);
        w.write_u32(entity.generation);
        let sig = world.signature_of(entity).unwrap_or(&[]);
        w.write_u32(sig.len() as u32);
        for id in sig {
            let payload = encode_component_payload(registry, world, entity, *id)?;
            w.write_u32(id.0);
            w.write_u32(payload.len() as u32);
            w.write_raw(&payload);
        }
    }
    Ok(w.into_bytes())
}

/// Load a world saved by [`save_world`] into a fresh `World`
/// (entity ids/generations restored exactly).
pub fn load_world(bytes: &[u8], registry: &ComponentRegistry) -> Result<World, LoadError> {
    let mut r = BinReader::new(bytes);
    if r.take(8)? != SAVE_MAGIC {
        return Err(LoadError::BadMagic);
    }
    let version = r.read_u32()?;
    if version != SAVE_VERSION {
        return Err(LoadError::UnsupportedVersion(version));
    }
    let entity_count = r.read_u32()? as usize;
    let mut world = World::new();
    registry.register_all_in_world(&mut world);
    for _ in 0..entity_count {
        let id = r.read_u32()?;
        if (id as usize) >= ferrum_core::ecs::MAX_ENTITY_SLOTS {
            return Err(LoadError::EntityIdOutOfRange(id));
        }
        let generation = r.read_u32()?;
        let entity = world
            .spawn_with_id(id, generation)
            .ok_or(LoadError::DuplicateEntity(id))?;
        let comp_count = r.read_u32()? as usize;
        for _ in 0..comp_count {
            let cid = ComponentId(r.read_u32()?);
            let len = r.read_u32()? as usize;
            let payload = r.take(len)?.to_vec();
            if let Some(value) = decode_component_payload(registry, cid, &payload)? {
                if !world.insert_erased(entity, cid, value) {
                    return Err(LoadError::Internal(format!(
                        "insert of component {cid:?} failed during load"
                    )));
                }
            }
        }
    }
    if !r.is_empty() {
        return Err(LoadError::TrailingBytes {
            component: None,
            remaining: r.remaining(),
        });
    }
    Ok(world)
}

// ---------------------------------------------------------------------------
// Scenes & prefabs
// ---------------------------------------------------------------------------

const SCENE_MAGIC: &[u8; 8] = b"FERSCENE";
const PREFAB_MAGIC: &[u8; 8] = b"FERPREF1";

/// Save a named scene (a world's full snapshot plus its name).
pub fn save_scene(
    world: &World,
    registry: &ComponentRegistry,
    name: &str,
) -> Result<Vec<u8>, SaveError> {
    let mut w = BinWriter::new();
    w.write_raw(SCENE_MAGIC);
    w.write_string(name);
    w.write_raw(&save_world(world, registry)?);
    Ok(w.into_bytes())
}

/// Load a scene saved by [`save_scene`]: (name, fresh world).
pub fn load_scene(
    bytes: &[u8],
    registry: &ComponentRegistry,
) -> Result<(String, World), LoadError> {
    let mut r = BinReader::new(bytes);
    if r.take(8)? != SCENE_MAGIC {
        return Err(LoadError::BadMagic);
    }
    let name = r.read_string()?;
    let rest_len = r.remaining();
    let rest = r.take(rest_len)?.to_vec();
    Ok((name, load_world(&rest, registry)?))
}

/// Capture one entity's registered components as a prefab template.
pub fn capture_prefab(
    world: &World,
    registry: &ComponentRegistry,
    entity: Entity,
) -> Result<Vec<u8>, SaveError> {
    let sig = world.signature_of(entity).unwrap_or(&[]).to_vec();
    for id in &sig {
        if !registry.has(*id) {
            return Err(SaveError::UnregisteredComponent { entity, id: *id });
        }
    }
    let mut w = BinWriter::new();
    w.write_raw(PREFAB_MAGIC);
    w.write_u32(sig.len() as u32);
    for id in &sig {
        let payload = encode_component_payload(registry, world, entity, *id)?;
        w.write_u32(id.0);
        w.write_u32(payload.len() as u32);
        w.write_raw(&payload);
    }
    Ok(w.into_bytes())
}

/// Instantiate a prefab into `world` as a fresh entity.
pub fn spawn_prefab(
    world: &mut World,
    registry: &ComponentRegistry,
    bytes: &[u8],
) -> Result<Entity, LoadError> {
    let mut r = BinReader::new(bytes);
    if r.take(8)? != PREFAB_MAGIC {
        return Err(LoadError::BadMagic);
    }
    registry.register_all_in_world(world);
    let comp_count = r.read_u32()? as usize;
    let entity = world.spawn();
    for _ in 0..comp_count {
        let cid = ComponentId(r.read_u32()?);
        let len = r.read_u32()? as usize;
        let payload = r.take(len)?.to_vec();
        if let Some(value) = decode_component_payload(registry, cid, &payload)? {
            if !world.insert_erased(entity, cid, value) {
                return Err(LoadError::Internal(format!(
                    "prefab insert of component {cid:?} failed"
                )));
            }
        }
    }
    if !r.is_empty() {
        return Err(LoadError::TrailingBytes {
            component: None,
            remaining: r.remaining(),
        });
    }
    Ok(entity)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_core::scene;

    #[derive(Debug, Default, PartialEq)]
    struct PosS {
        x: f32,
        y: f32,
    }
    impl Component for PosS {
        const ID: u32 = 800;
    }
    impl SerializableComponent for PosS {
        fn serialize(&self, w: &mut BinWriter) {
            w.write_f32(self.x);
            w.write_f32(self.y);
        }
        fn deserialize(r: &mut BinReader) -> Result<Self, ReadError> {
            Ok(Self {
                x: r.read_f32()?,
                y: r.read_f32()?,
            })
        }
    }

    // Текущая (v2) и старая (v1) схемы одного компонента с ID 801.
    #[derive(Debug, Default, PartialEq)]
    struct VelV2 {
        x: f32,
        y: f32,
    }
    impl Component for VelV2 {
        const ID: u32 = 801;
    }
    impl SerializableComponent for VelV2 {
        const SCHEMA_VERSION: u32 = 2;
        fn serialize(&self, w: &mut BinWriter) {
            w.write_f32(self.x);
            w.write_f32(self.y);
        }
        fn deserialize(r: &mut BinReader) -> Result<Self, ReadError> {
            Ok(Self {
                x: r.read_f32()?,
                y: r.read_f32()?,
            })
        }
    }

    #[derive(Debug, Default, PartialEq)]
    struct VelV1 {
        x: f32,
    }
    impl Component for VelV1 {
        const ID: u32 = 801;
    }
    impl SerializableComponent for VelV1 {
        fn serialize(&self, w: &mut BinWriter) {
            w.write_f32(self.x);
        }
        fn deserialize(r: &mut BinReader) -> Result<Self, ReadError> {
            Ok(Self { x: r.read_f32()? })
        }
    }

    fn append_zero_y(mut body: Vec<u8>) -> Result<Vec<u8>, LoadError> {
        body.extend_from_slice(&0.0f32.to_le_bytes());
        Ok(body)
    }

    fn registry_v2() -> ComponentRegistry {
        let mut reg = ComponentRegistry::new();
        reg.register::<PosS>();
        reg.register::<VelV2>();
        reg.register::<ChildOf>();
        reg.register::<Children>();
        reg.register_migration::<VelV2>(1, append_zero_y);
        reg
    }

    #[test]
    fn world_save_load_roundtrip_preserves_ids_and_values() {
        let mut world = World::new();
        let e = world.spawn_with_id(7, 3).unwrap();
        world.insert(e, PosS { x: 1.5, y: -2.5 });
        world.insert(e, VelV2 { x: 3.0, y: 4.0 });
        let bytes = save_world(&world, &registry_v2()).unwrap();
        let loaded = load_world(&bytes, &registry_v2()).unwrap();
        assert!(loaded.is_alive(e));
        assert_eq!(loaded.get::<PosS>(e), Some(&PosS { x: 1.5, y: -2.5 }));
        assert_eq!(loaded.get::<VelV2>(e), Some(&VelV2 { x: 3.0, y: 4.0 }));
    }

    #[test]
    fn children_count_is_bounded_by_remaining_bytes() {
        // A crafted `count` must not trigger a giant preallocation.
        let mut payload = u32::MAX.to_le_bytes().to_vec();
        payload.extend_from_slice(&[0u8; 8]);
        let mut reader = BinReader::new(&payload);
        let err = <Children as SerializableComponent>::deserialize(&mut reader).unwrap_err();
        assert!(matches!(err, ReadError::Truncated { .. }), "{err:?}");
    }

    #[test]
    fn migration_upgrades_v1_payload() {
        // Сохраняем старой схемой (VelV1), грузим новой (VelV2 + миграция).
        let mut old_reg = ComponentRegistry::new();
        old_reg.register::<PosS>();
        old_reg.register::<VelV1>();

        let mut world = World::new();
        let e = world.spawn();
        world.insert(e, VelV1 { x: 9.0 });
        let bytes = save_world(&world, &old_reg).unwrap();

        let loaded = load_world(&bytes, &registry_v2()).unwrap();
        assert_eq!(loaded.get::<VelV2>(e), Some(&VelV2 { x: 9.0, y: 0.0 }));
    }

    #[test]
    fn load_rejects_truncated_and_bad_version() {
        let mut world = World::new();
        let e = world.spawn();
        world.insert(e, PosS { x: 1.0, y: 2.0 });
        let bytes = save_world(&world, &registry_v2()).unwrap();
        assert!(load_world(&bytes[..bytes.len() - 3], &registry_v2()).is_err());
        assert!(matches!(
            load_world(b"NOTASAVE........", &registry_v2()),
            Err(LoadError::BadMagic)
        ));
        let mut corrupt = bytes.clone();
        corrupt[8..12].copy_from_slice(&99u32.to_le_bytes());
        assert!(matches!(
            load_world(&corrupt, &registry_v2()),
            Err(LoadError::UnsupportedVersion(99))
        ));
    }

    #[test]
    fn unknown_components_are_skipped_on_load() {
        let mut world = World::new();
        let e = world.spawn();
        world.insert(e, PosS { x: 1.0, y: 1.0 });
        world.insert(e, VelV2 { x: 2.0, y: 2.0 });
        let bytes = save_world(&world, &registry_v2()).unwrap();

        let mut partial = ComponentRegistry::new();
        partial.register::<PosS>();
        let loaded = load_world(&bytes, &partial).unwrap();
        assert!(loaded.get::<PosS>(e).is_some());
        assert!(!loaded.has::<VelV2>(e));
    }

    #[test]
    fn save_rejects_unregistered_components() {
        let mut world = World::new();
        let e = world.spawn();
        world.insert(e, PosS { x: 0.0, y: 0.0 });
        let empty = ComponentRegistry::new();
        assert!(matches!(
            save_world(&world, &empty),
            Err(SaveError::UnregisteredComponent { .. })
        ));
    }

    #[test]
    fn scene_and_prefab_roundtrip_with_hierarchy() {
        let mut world = World::new();
        let parent = world.spawn();
        let child = world.spawn();
        world.insert(parent, PosS { x: 10.0, y: 0.0 });
        world.insert(child, PosS { x: 1.0, y: 1.0 });
        scene::attach(&mut world, parent, child).unwrap();

        let reg = registry_v2();
        let scene_bytes = save_scene(&world, &reg, "level-1").unwrap();
        let (name, loaded) = load_scene(&scene_bytes, &reg).unwrap();
        assert_eq!(name, "level-1");
        assert_eq!(scene::parent_of(&loaded, child), Some(parent));
        assert_eq!(scene::children_of(&loaded, parent), vec![child]);
        assert_eq!(loaded.get::<PosS>(child).map(|p| p.x), Some(1.0));

        // Prefab из child: новый экземпляр независим от оригинала.
        let prefab = capture_prefab(&loaded, &reg, child).unwrap();
        let mut target = World::new();
        let instance = spawn_prefab(&mut target, &reg, &prefab).unwrap();
        assert_eq!(target.get::<PosS>(instance).map(|p| p.x), Some(1.0));
        target.get_mut::<PosS>(instance).unwrap().x = 99.0;
        assert_eq!(loaded.get::<PosS>(child).map(|p| p.x), Some(1.0));
    }

    #[test]
    fn load_world_rejects_out_of_range_entity_id() {
        // Аудит-регрессия: id = u32::MAX в 20-байтном заголовке не
        // должен заставлять load раздувать плотный слот-массив мира.
        let mut w = BinWriter::new();
        w.write_raw(SAVE_MAGIC);
        w.write_u32(SAVE_VERSION);
        w.write_u32(1);
        w.write_u32(u32::MAX);
        w.write_u32(0);
        let bytes = w.into_bytes();
        let reg = registry_v2();
        assert!(matches!(
            load_world(&bytes, &reg),
            Err(LoadError::EntityIdOutOfRange(u32::MAX))
        ));
    }

    #[test]
    fn loaders_never_panic_on_random_bytes() {
        // Deterministic fuzz-lite (LCG) + every truncation of a real save.
        let reg = registry_v2();
        let mut state: u64 = 0x2545_f491_4f6c_dd1d;
        let mut next_byte = move || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 56) as u8
        };
        for _case in 0..200 {
            let len = (next_byte() as usize) * 2;
            let mut buf = vec![0u8; len];
            for b in &mut buf {
                *b = next_byte();
            }
            let _ = load_scene(&buf, &reg);
            let _ = load_world(&buf, &reg);
        }
        let mut world = World::new();
        let e = world.spawn();
        world.insert(e, PosS { x: 1.0, y: 2.0 });
        let bytes = save_world(&world, &reg).unwrap();
        for end in 0..bytes.len() {
            let _ = load_world(&bytes[..end], &reg);
            let _ = load_scene(&bytes[..end], &reg);
        }
    }
}
