//! World: archetype storage, entity slab, migration, deferred commands.
//!
//! Entities live in exactly one archetype; an archetype is a struct-of-arrays
//! over a sorted component signature. Adding/removing a component migrates
//! the entity row to the matching archetype (values are bitwise-moved via
//! per-type descriptor function pointers, no double-drop). Iteration order is
//! archetype creation order, then row order — deterministic for a given
//! operation history, which replay/network determinism relies on.

use std::any::{Any, TypeId};
use std::collections::HashMap;

use smallvec::SmallVec;

use crate::query::{QueryData, QueryIter};
use crate::storage::{Column, Descriptor, ErasedColumn};
use crate::{Component, ComponentId};

/// Entity handle: slab index + generation (stale handles are detected).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Entity {
    pub id: u32,
    pub generation: u32,
}

#[derive(Debug, Clone, Copy)]
struct EntityRecord {
    generation: u32,
    archetype: u32,
    row: u32,
    alive: bool,
}

/// One archetype: sorted signature + one contiguous column per component.
pub struct Archetype {
    signature: Vec<ComponentId>,
    columns: Vec<Box<dyn ErasedColumn>>,
    entities: Vec<Entity>,
}

impl Archetype {
    pub fn signature(&self) -> &[ComponentId] {
        &self.signature
    }

    pub fn entity_count(&self) -> usize {
        self.entities.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entities.is_empty()
    }

    pub(crate) fn column_index(&self, id: ComponentId) -> Option<usize> {
        self.signature.binary_search(&id).ok()
    }

    pub(crate) fn column_slice<T: Component>(&self, idx: usize) -> Option<&[T]> {
        let col = self.columns.get(idx)?;
        let typed = col.as_any().downcast_ref::<Column<T>>()?;
        Some(&typed.data)
    }

    pub(crate) fn column_slice_mut<T: Component>(&mut self, idx: usize) -> Option<&mut [T]> {
        let col = self.columns.get_mut(idx)?;
        let typed = col.as_any_mut().downcast_mut::<Column<T>>()?;
        Some(&mut typed.data)
    }

    pub(crate) fn column_versions<T: Component>(&self, idx: usize) -> Option<&[u64]> {
        let col = self.columns.get(idx)?;
        let typed = col.as_any().downcast_ref::<Column<T>>()?;
        Some(&typed.versions)
    }

    pub(crate) fn bump_version<T: Component>(&mut self, idx: usize, row: usize, tick: u64) {
        if let Some(col) = self.columns.get_mut(idx) {
            if let Some(typed) = col.as_any_mut().downcast_mut::<Column<T>>() {
                if row < typed.versions.len() {
                    typed.versions[row] = tick;
                }
            }
        }
    }

    pub(crate) fn bump_all_versions<T: Component>(&mut self, idx: usize, tick: u64) {
        if let Some(col) = self.columns.get_mut(idx) {
            if let Some(typed) = col.as_any_mut().downcast_mut::<Column<T>>() {
                typed.versions.fill(tick);
            }
        }
    }
}

/// Iterator over entities whose `T` changed after `since` (change detection).
/// Zero-allocation index walk over archetypes (like `QueryIter`).
pub struct ChangedIter<'a, T: Component> {
    world: &'a World,
    id: ComponentId,
    since: u64,
    arch_idx: usize,
    current: Option<(&'a [T], &'a [u64], &'a [Entity])>,
    row: usize,
}

impl<'a, T: Component> ChangedIter<'a, T> {
    fn new(world: &'a World, id: ComponentId, since: u64) -> Self {
        Self {
            world,
            id,
            since,
            arch_idx: 0,
            current: None,
            row: 0,
        }
    }

    fn advance(&mut self) -> bool {
        while self.arch_idx < self.world.archetypes.len() {
            let arch = &self.world.archetypes[self.arch_idx];
            self.arch_idx += 1;
            if let Some(col) = arch.column_index(self.id) {
                if let (Some(data), Some(versions)) =
                    (arch.column_slice::<T>(col), arch.column_versions::<T>(col))
                {
                    self.current = Some((data, versions, &arch.entities));
                    self.row = 0;
                    return true;
                }
            }
        }
        false
    }
}

impl<'a, T: Component> Iterator for ChangedIter<'a, T> {
    type Item = (Entity, &'a T);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.current.is_none() && !self.advance() {
                return None;
            }
            let (data, versions, entities) = self.current.unwrap();
            while self.row < data.len() {
                let row = self.row;
                self.row += 1;
                if versions[row] > self.since {
                    return Some((entities[row], &data[row]));
                }
            }
            self.current = None;
        }
    }
}

/// Iterator for `(A, Option<B>)` queries: requires `A`, `B` optional.
pub struct OptionalIter2<'a, A: Component, B: Component> {
    world: &'a World,
    ida: ComponentId,
    idb: ComponentId,
    arch_idx: usize,
    current: Option<(&'a [A], Option<&'a [B]>)>,
    row: usize,
}

impl<'a, A: Component, B: Component> OptionalIter2<'a, A, B> {
    fn new(world: &'a World, ida: ComponentId, idb: ComponentId) -> Self {
        Self {
            world,
            ida,
            idb,
            arch_idx: 0,
            current: None,
            row: 0,
        }
    }

    fn advance(&mut self) -> bool {
        while self.arch_idx < self.world.archetypes.len() {
            let arch = &self.world.archetypes[self.arch_idx];
            self.arch_idx += 1;
            if let Some(col_a) = arch.column_index(self.ida) {
                let Some(data_a) = arch.column_slice::<A>(col_a) else {
                    continue;
                };
                let data_b = arch
                    .column_index(self.idb)
                    .and_then(|col_b| arch.column_slice::<B>(col_b));
                self.current = Some((data_a, data_b));
                self.row = 0;
                return true;
            }
        }
        false
    }
}

impl<'a, A: Component, B: Component> Iterator for OptionalIter2<'a, A, B> {
    type Item = (&'a A, Option<&'a B>);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.current.is_none() && !self.advance() {
                return None;
            }
            let (data_a, data_b) = self.current.unwrap();
            if self.row < data_a.len() {
                let row = self.row;
                self.row += 1;
                return Some((&data_a[row], data_b.and_then(|b| b.get(row))));
            }
            self.current = None;
        }
    }
}

enum Deferred {
    Despawn(Entity),
    Insert {
        entity: Entity,
        id: ComponentId,
        value: Box<dyn Any + Send + Sync>,
    },
    Remove {
        entity: Entity,
        id: ComponentId,
    },
}

/// ECS world.
pub struct World {
    records: Vec<EntityRecord>,
    free_ids: Vec<u32>,
    alive_count: usize,
    archetypes: Vec<Archetype>,
    archetype_by_signature: HashMap<SmallVec<[ComponentId; 8]>, u32>,
    descriptors: HashMap<ComponentId, Descriptor>,
    descriptor_by_type: HashMap<TypeId, ComponentId>,
    next_auto_id: u32,
    commands: Vec<Deferred>,
    resources: HashMap<TypeId, Box<dyn Any + Send + Sync>>,
    change_tick: u64,
}

/// Hard cap on entity slots (records vector length). Bounds memory
/// that a single crafted id from an untrusted save/scene file can
/// force the world to allocate: dense records at 4M slots ≈ 64 MiB.
pub const MAX_ENTITY_SLOTS: usize = 1 << 22;

impl Default for World {
    fn default() -> Self {
        Self::new()
    }
}

impl World {
    pub fn new() -> Self {
        let mut world = Self {
            records: Vec::new(),
            free_ids: Vec::new(),
            alive_count: 0,
            archetypes: Vec::new(),
            archetype_by_signature: HashMap::new(),
            descriptors: HashMap::new(),
            descriptor_by_type: HashMap::new(),
            next_auto_id: ComponentId::AUTO_START,
            commands: Vec::new(),
            resources: HashMap::new(),
            change_tick: 0,
        };
        // Корневой архетип с пустой сигнатурой — всегда индекс 0.
        let root = world.get_or_create_archetype(&[]);
        debug_assert_eq!(root, 0);
        world
    }

    // -- регистрация -------------------------------------------------------

    /// Register component type `T`, returning its stable/runtime ID.
    /// Explicit IDs (trait const != 0) are validated for duplicates;
    /// auto IDs (const == 0) are assigned from the runtime range in
    /// registration order. Registering twice is idempotent.
    pub fn register<T: Component>(&mut self) -> ComponentId {
        let type_id = TypeId::of::<T>();
        if let Some(id) = self.descriptor_by_type.get(&type_id) {
            return *id;
        }
        let id = if T::ID == 0 {
            let id = ComponentId(self.next_auto_id);
            self.next_auto_id += 1;
            id
        } else {
            let id = ComponentId(T::ID);
            assert!(
                !id.is_invalid() && !id.is_auto(),
                "component {} has invalid explicit ID {:?} (allowed: 1..=65535)",
                std::any::type_name::<T>(),
                id
            );
            id
        };
        if let Some(existing) = self.descriptors.get(&id) {
            panic!(
                "duplicate component ID {id:?}: {} and {}",
                existing.type_name,
                std::any::type_name::<T>()
            );
        }
        let descriptor = crate::storage::descriptor_for::<T>(id);
        self.descriptors.insert(id, descriptor);
        self.descriptor_by_type.insert(type_id, id);
        id
    }

    fn ensure_registered<T: Component>(&mut self) -> ComponentId {
        match self.descriptor_by_type.get(&TypeId::of::<T>()) {
            Some(id) => *id,
            None => self.register::<T>(),
        }
    }

    /// Register every component submitted via `#[derive(Component)]` +
    /// inventory, in type-name order so auto IDs are deterministic for a
    /// given binary (ADR-0003). Duplicate explicit IDs panic here.
    pub fn register_all_inventory(&mut self) {
        let mut entries: Vec<&crate::ComponentRegistration> =
            inventory::iter::<crate::ComponentRegistration>().collect();
        entries.sort_by(|a, b| (a.name)().cmp((b.name)()));
        for entry in entries {
            (entry.register)(self);
        }
    }

    /// ID of a registered component type. Panics if not registered —
    /// fail fast at startup rather than silently querying nothing.
    pub fn component_id<T: Component>(&self) -> ComponentId {
        self.try_component_id::<T>().unwrap_or_else(|| {
            panic!(
                "component {} is not registered; call world.register::<{}>() \
                 or insert it once before querying",
                std::any::type_name::<T>(),
                std::any::type_name::<T>()
            )
        })
    }

    pub fn try_component_id<T: Component>(&self) -> Option<ComponentId> {
        self.descriptor_by_type.get(&TypeId::of::<T>()).copied()
    }

    fn descriptor(&self, id: ComponentId) -> Descriptor {
        *self
            .descriptors
            .get(&id)
            .expect("component descriptor missing (internal invariant)")
    }

    // -- служебное по сущностям -------------------------------------------

    fn location(&self, entity: Entity) -> Option<(u32, u32)> {
        let rec = self.records.get(entity.id as usize)?;
        if rec.alive && rec.generation == entity.generation {
            Some((rec.archetype, rec.row))
        } else {
            None
        }
    }

    fn expect_alive(&self, entity: Entity) -> (u32, u32) {
        self.location(entity)
            .unwrap_or_else(|| panic!("entity {entity:?} is not alive"))
    }

    pub fn is_alive(&self, entity: Entity) -> bool {
        self.location(entity).is_some()
    }

    pub fn entity_count(&self) -> usize {
        self.alive_count
    }

    pub fn archetype_count(&self) -> usize {
        self.archetypes.len()
    }

    /// Entity counts per archetype, in creation order (diagnostics/benches).
    pub fn archetype_entity_counts(&self) -> Vec<usize> {
        self.archetypes.iter().map(|a| a.entity_count()).collect()
    }

    pub fn signature_of(&self, entity: Entity) -> Option<&[ComponentId]> {
        let (arch, _) = self.location(entity)?;
        Some(&self.archetypes[arch as usize].signature)
    }

    /// Spawn an empty entity (root archetype).
    pub fn spawn(&mut self) -> Entity {
        let row = self.archetypes[0].entities.len() as u32;
        let (id, generation) = if let Some(id) = self.free_ids.pop() {
            let rec = &mut self.records[id as usize];
            rec.generation = rec.generation.wrapping_add(1);
            rec.archetype = 0;
            rec.row = row;
            rec.alive = true;
            (id, rec.generation)
        } else {
            let id = self.records.len() as u32;
            self.records.push(EntityRecord {
                generation: 0,
                archetype: 0,
                row,
                alive: true,
            });
            (id, 0)
        };
        let entity = Entity { id, generation };
        self.archetypes[0].entities.push(entity);
        self.alive_count += 1;
        entity
    }

    /// Despawn immediately: all components are dropped.
    pub fn despawn(&mut self, entity: Entity) {
        let Some((arch_idx, row)) = self.location(entity) else {
            return; // повторный despawn — no-op
        };
        let descriptors: Vec<Descriptor> = self.archetypes[arch_idx as usize]
            .signature
            .iter()
            .map(|id| self.descriptor(*id))
            .collect();
        let arch = &mut self.archetypes[arch_idx as usize];
        // swap_remove возвращает УДАЛЁННУЮ сущность; вытесненная последняя
        // (если row не последняя) — отдельная запись, её row обновляем сами.
        let displaced = if (row as usize) != arch.entities.len() - 1 {
            Some(*arch.entities.last().unwrap())
        } else {
            None
        };
        let removed = arch.entities.swap_remove(row as usize);
        debug_assert_eq!(removed, entity);
        if let Some(d) = displaced {
            self.records[d.id as usize].row = row;
        }
        for (i, desc) in descriptors.iter().enumerate() {
            (desc.remove_swap)(arch.columns[i].as_mut(), row as usize, true);
        }
        let rec = &mut self.records[entity.id as usize];
        rec.alive = false;
        self.free_ids.push(entity.id);
        self.alive_count -= 1;
    }

    // -- архетипы и миграция ----------------------------------------------

    fn get_or_create_archetype(&mut self, signature: &[ComponentId]) -> u32 {
        let key: SmallVec<[ComponentId; 8]> = signature.iter().copied().collect();
        if let Some(idx) = self.archetype_by_signature.get(&key) {
            return *idx;
        }
        let mut columns: Vec<Box<dyn ErasedColumn>> = Vec::with_capacity(signature.len());
        for id in signature {
            let desc = self.descriptor(*id);
            columns.push((desc.new_column)());
        }
        let idx = self.archetypes.len() as u32;
        self.archetypes.push(Archetype {
            signature: signature.to_vec(),
            columns,
            entities: Vec::new(),
        });
        self.archetype_by_signature.insert(key, idx);
        idx
    }

    /// Move `entity`'s row to the archetype of `new_signature`.
    /// Common components are bitwise-moved; components absent from the new
    /// signature are dropped. Returns the new row.
    fn migrate(&mut self, entity: Entity, new_signature: Vec<ComponentId>) -> (u32, u32) {
        let (old_idx, old_row) = self.expect_alive(entity);
        let old_signature = self.archetypes[old_idx as usize].signature.clone();
        let old_descs: Vec<Descriptor> = old_signature
            .iter()
            .map(|id| self.descriptor(*id))
            .collect();
        let new_idx = self.get_or_create_archetype(&new_signature);
        assert_ne!(old_idx, new_idx, "migration to the same archetype");

        // После get_or_create_archetype Vec<Archetype> больше не растёт на
        // время миграции, поэтому сырые указатели на элементы стабильны.
        let base = self.archetypes.as_mut_ptr();
        let old_ptr = unsafe { base.add(old_idx as usize) };
        let new_ptr = unsafe { base.add(new_idx as usize) };

        // SAFETY: old_idx != new_idx, обе ссылки — на разные элементы Vec,
        // Vec<Archetype> не растёт до конца миграции.
        let old_arch: &mut Archetype = unsafe { &mut *old_ptr };
        let new_arch: &mut Archetype = unsafe { &mut *new_ptr };

        // 1) Перемещаем общие компоненты в новую строку.
        for (old_id, desc) in old_signature.iter().zip(old_descs.iter()) {
            if new_signature.binary_search(old_id).is_ok() {
                let oc = old_arch.signature.binary_search(old_id).unwrap();
                let nc = new_arch.signature.binary_search(old_id).unwrap();
                (desc.move_component)(
                    old_arch.columns[oc].as_mut(),
                    old_row as usize,
                    new_arch.columns[nc].as_mut(),
                );
            }
        }
        // 2) Целевая строка: сначала фиксируем индекс, потом сущностей.
        let new_row = new_arch.entities.len() as u32;
        new_arch.entities.push(entity);
        // 3) Удаляем старую строку: перемещённые слоты не дропаем,
        //    отсутствующие в новой сигнатуре — дропаем.
        // swap_remove возвращает мигрирующую сущность; вытесненная последняя
        // сущность архетипа получает row мигрирующей — обновляем её запись.
        let displaced = if (old_row as usize) != old_arch.entities.len() - 1 {
            Some(*old_arch.entities.last().unwrap())
        } else {
            None
        };
        let removed = old_arch.entities.swap_remove(old_row as usize);
        debug_assert_eq!(removed, entity);
        if let Some(d) = displaced {
            self.records[d.id as usize].row = old_row;
        }
        for (i, (old_id, desc)) in old_signature.iter().zip(old_descs.iter()).enumerate() {
            let drop_value = new_signature.binary_search(old_id).is_err();
            (desc.remove_swap)(old_arch.columns[i].as_mut(), old_row as usize, drop_value);
        }
        let rec = &mut self.records[entity.id as usize];
        rec.archetype = new_idx;
        rec.row = new_row;
        (new_idx, new_row)
    }

    fn has_id(&self, entity: Entity, id: ComponentId) -> bool {
        let Some((arch, _)) = self.location(entity) else {
            return false;
        };
        self.archetypes[arch as usize]
            .signature
            .binary_search(&id)
            .is_ok()
    }

    fn insert_erased_inner(
        &mut self,
        entity: Entity,
        id: ComponentId,
        value: Box<dyn Any + Send + Sync>,
    ) -> bool {
        let Some((arch_idx, row)) = self.location(entity) else {
            return false;
        };
        if self.has_id(entity, id) {
            let desc = self.descriptor(id);
            let tick = self.next_tick();
            let arch = &mut self.archetypes[arch_idx as usize];
            let col = arch.signature.binary_search(&id).unwrap();
            (desc.replace_boxed)(arch.columns[col].as_mut(), row as usize, value, tick);
            return true;
        }
        let mut new_sig = self.archetypes[arch_idx as usize].signature.clone();
        let pos = new_sig.binary_search(&id).unwrap_err();
        new_sig.insert(pos, id);
        let (new_arch, _new_row) = self.migrate(entity, new_sig);
        let desc = self.descriptor(id);
        let tick = self.next_tick();
        let arch = &mut self.archetypes[new_arch as usize];
        let col = arch.signature.binary_search(&id).unwrap();
        (desc.push_boxed)(arch.columns[col].as_mut(), value, tick);
        true
    }

    fn remove_erased(&mut self, entity: Entity, id: ComponentId) -> bool {
        if !self.has_id(entity, id) {
            return false;
        }
        let (arch_idx, _) = self.location(entity).unwrap();
        let new_sig: Vec<ComponentId> = self.archetypes[arch_idx as usize]
            .signature
            .iter()
            .copied()
            .filter(|c| *c != id)
            .collect();
        self.migrate(entity, new_sig);
        true
    }

    // -- публичный CRUD -----------------------------------------------------

    /// Insert (or replace) a component value, migrating the entity's
    /// archetype if needed. Panics if the entity is not alive.
    pub fn insert<T: Component>(&mut self, entity: Entity, value: T) {
        let id = self.ensure_registered::<T>();
        if self.has_id(entity, id) {
            *self
                .get_mut::<T>(entity)
                .expect("component present after has_id check") = value;
            return;
        }
        let boxed: Box<dyn Any + Send + Sync> = Box::new(value);
        self.insert_erased_inner(entity, id, boxed);
    }

    /// Insert a type-erased component value by stable/runtime ID
    /// (serialization/prefab loading extension point).
    pub fn insert_erased(
        &mut self,
        entity: Entity,
        id: ComponentId,
        value: Box<dyn Any + Send + Sync>,
    ) -> bool {
        self.insert_erased_inner(entity, id, value)
    }

    /// All alive entities in archetype order (deterministic for a given history).
    pub fn entities(&self) -> Vec<Entity> {
        self.archetypes
            .iter()
            .flat_map(|a| a.entities.iter().copied())
            .collect()
    }

    /// Access a component value type-erased (serialization extension point).
    /// Returns false if the entity is dead or lacks the component.
    pub fn with_component_erased<F: FnOnce(&dyn Any)>(
        &self,
        entity: Entity,
        id: ComponentId,
        f: F,
    ) -> bool {
        let Some((arch_idx, row)) = self.location(entity) else {
            return false;
        };
        let arch = &self.archetypes[arch_idx as usize];
        let Some(col) = arch.column_index(id) else {
            return false;
        };
        f(arch.columns[col].value_as_any(row as usize));
        true
    }

    /// Restore an entity with an explicit id/generation (save loading into
    /// a fresh world). Gaps below `id` become permanently reserved dead
    /// records. Returns None if that id is currently alive or at/above
    /// [`MAX_ENTITY_SLOTS`] (resource-exhaustion guard for untrusted ids).
    pub fn spawn_with_id(&mut self, id: u32, generation: u32) -> Option<Entity> {
        let idx = id as usize;
        // Records storage is dense by slot id: an attacker-controlled
        // id (e.g. from a crafted save file) must not force allocation
        // of billions of records. 4M slots (~64 MiB of records) is far
        // beyond any realistic live world (spawn() reuses free slots,
        // so this bounds peak simultaneous entities, not churn).
        if idx >= MAX_ENTITY_SLOTS {
            return None;
        }
        if idx < self.records.len() && self.records[idx].alive {
            return None;
        }
        while self.records.len() <= idx {
            self.records.push(EntityRecord {
                generation: 0,
                archetype: 0,
                row: 0,
                alive: false,
            });
        }
        let row = self.archetypes[0].entities.len() as u32;
        self.records[idx] = EntityRecord {
            generation,
            archetype: 0,
            row,
            alive: true,
        };
        let entity = Entity { id, generation };
        self.archetypes[0].entities.push(entity);
        self.alive_count += 1;
        Some(entity)
    }

    pub fn insert_default<T: Component + Default>(&mut self, entity: Entity) {
        self.insert(entity, T::default());
    }

    pub fn remove_component<T: Component>(&mut self, entity: Entity) -> bool {
        let Some(id) = self.try_component_id::<T>() else {
            return false;
        };
        self.remove_erased(entity, id)
    }

    pub fn get<T: Component>(&self, entity: Entity) -> Option<&T> {
        let id = self.try_component_id::<T>()?;
        let (arch_idx, row) = self.location(entity)?;
        let arch = &self.archetypes[arch_idx as usize];
        let col = arch.column_index(id)?;
        arch.column_slice::<T>(col)?.get(row as usize)
    }

    pub fn get_mut<T: Component>(&mut self, entity: Entity) -> Option<&mut T> {
        let id = self.try_component_id::<T>()?;
        let (arch_idx, row) = self.location(entity)?;
        let tick = self.next_tick();
        let arch = &mut self.archetypes[arch_idx as usize];
        let col = arch.column_index(id)?;
        arch.bump_version::<T>(col, row as usize, tick);
        arch.column_slice_mut::<T>(col)?.get_mut(row as usize)
    }

    pub fn has<T: Component>(&self, entity: Entity) -> bool {
        match self.try_component_id::<T>() {
            Some(id) => self.has_id(entity, id),
            None => false,
        }
    }

    /// Текущий тик изменений мира (монотонный; снимок для change detection).
    pub fn change_tick(&self) -> u64 {
        self.change_tick
    }

    fn next_tick(&mut self) -> u64 {
        self.change_tick += 1;
        self.change_tick
    }

    // -- ресурсы (extension point Level 1) ------------------------------------

    /// Insert (or replace) a singleton resource value keyed by type.
    /// Resources are the public extension point for shared mutable state
    /// (configuration, scores, service handles) without components.
    pub fn insert_resource<T: Send + Sync + 'static>(&mut self, value: T) {
        self.resources.insert(
            TypeId::of::<T>(),
            Box::new(value) as Box<dyn Any + Send + Sync>,
        );
    }

    pub fn resource<T: 'static>(&self) -> Option<&T> {
        self.resources
            .get(&TypeId::of::<T>())
            .and_then(|boxed| boxed.downcast_ref::<T>())
    }

    pub fn resource_mut<T: 'static>(&mut self) -> Option<&mut T> {
        self.resources
            .get_mut(&TypeId::of::<T>())
            .and_then(|boxed| boxed.downcast_mut::<T>())
    }

    pub fn remove_resource<T: 'static>(&mut self) -> Option<T> {
        self.resources
            .remove(&TypeId::of::<T>())
            .and_then(|boxed| boxed.downcast::<T>().ok())
            .map(|boxed| *boxed)
    }

    pub fn has_resource<T: 'static>(&self) -> bool {
        self.resources.contains_key(&TypeId::of::<T>())
    }

    /// Type keys of all currently stored resources (rollback snapshots).
    pub fn resource_type_ids(&self) -> impl Iterator<Item = TypeId> + '_ {
        self.resources.keys().copied()
    }

    /// Drop every resource whose type is not in `keep`
    /// (transactional registration rollback in extension-api).
    pub fn retain_resources(&mut self, keep: &std::collections::HashSet<TypeId>) {
        self.resources.retain(|k, _| keep.contains(k));
    }

    // -- deferred commands ---------------------------------------------------

    /// Queue a despawn; the entity stays alive until [`World::apply_deferred`].
    pub fn defer_despawn(&mut self, entity: Entity) {
        self.commands.push(Deferred::Despawn(entity));
    }

    pub fn defer_insert<T: Component>(&mut self, entity: Entity, value: T) {
        let id = self.ensure_registered::<T>();
        let boxed: Box<dyn Any + Send + Sync> = Box::new(value);
        self.commands.push(Deferred::Insert {
            entity,
            id,
            value: boxed,
        });
    }

    pub fn defer_remove<T: Component>(&mut self, entity: Entity) {
        if let Some(id) = self.try_component_id::<T>() {
            self.commands.push(Deferred::Remove { entity, id });
        }
    }

    pub fn pending_commands(&self) -> usize {
        self.commands.len()
    }

    /// Apply queued commands in submission order. Commands referencing
    /// entities that died in the meantime (e.g. despawned earlier in the
    /// same batch) are skipped.
    pub fn apply_deferred(&mut self) {
        let commands = std::mem::take(&mut self.commands);
        for cmd in commands {
            match cmd {
                Deferred::Despawn(e) => self.despawn(e),
                Deferred::Insert { entity, id, value } => {
                    self.insert_erased_inner(entity, id, value);
                }
                Deferred::Remove { entity, id } => {
                    self.remove_erased(entity, id);
                }
            }
        }
    }

    // -- запросы -------------------------------------------------------------

    pub(crate) fn archetype_slice<'a, T: Component>(
        &'a self,
        arch: &'a Archetype,
    ) -> Option<&'a [T]> {
        let id = self.component_id::<T>();
        let col = arch.column_index(id)?;
        arch.column_slice::<T>(col)
    }

    pub(crate) fn archetype_at(&self, idx: usize) -> &Archetype {
        &self.archetypes[idx]
    }

    /// Read-only query over a tuple of 1..=8 components.
    /// Zero-allocation in steady state (see QueryIter).
    pub fn query<'a, Q: QueryData<'a>>(&'a self) -> QueryIter<'a, Q> {
        let ids = Q::required_ids(self);
        QueryIter::new(self, ids)
    }

    /// Convenience single-component iteration.
    pub fn iter_component<'a, T: Component + 'a>(&'a self) -> impl Iterator<Item = &'a T> + 'a {
        self.query::<(T,)>().map(|(v,)| v)
    }

    /// Change detection: entities whose `T` was written after `since`
    /// (snapshot taken via [`World::change_tick`]). Writes through
    /// `insert`/`get_mut`/`for_each_mut*` bump per-instance versions;
    /// migration between archetypes preserves them.
    pub fn iter_changed<'a, T: Component + 'a>(&'a self, since: u64) -> ChangedIter<'a, T> {
        ChangedIter::new(self, self.component_id::<T>(), since)
    }

    /// Optional-component query: every entity with `A`, plus `B` where present.
    pub fn iter_optional2<'a, A: Component + 'a, B: Component + 'a>(
        &'a self,
    ) -> OptionalIter2<'a, A, B> {
        OptionalIter2::new(self, self.component_id::<A>(), self.component_id::<B>())
    }

    /// Mutable single-component iteration over archetype chunks.
    /// Zero-allocation in steady state (same contract as queries).
    pub fn for_each_mut1<T: Component>(&mut self, mut f: impl FnMut(&mut T)) {
        let id = self.ensure_registered::<T>();
        let tick = self.next_tick();
        for idx in 0..self.archetypes.len() {
            let pos = match self.archetypes[idx].column_index(id) {
                Some(p) => p,
                None => continue,
            };
            let arch = &mut self.archetypes[idx];
            arch.bump_all_versions::<T>(pos, tick);
            if let Some(slice) = arch.column_slice_mut::<T>(pos) {
                for value in slice.iter_mut() {
                    f(value);
                }
            }
        }
    }

    /// Mutable pair iteration over archetype chunks (hot system path).
    pub fn for_each_mut2<A: Component, B: Component>(&mut self, mut f: impl FnMut(&mut A, &mut B)) {
        let ida = self.ensure_registered::<A>();
        let idb = self.ensure_registered::<B>();
        assert_ne!(ida, idb, "for_each_mut2 requires two distinct components");
        let tick = self.next_tick();
        for idx in 0..self.archetypes.len() {
            let (posa, posb) = {
                let arch = &self.archetypes[idx];
                match (arch.column_index(ida), arch.column_index(idb)) {
                    (Some(a), Some(b)) => (a, b),
                    _ => continue,
                }
            };
            self.archetypes[idx].bump_all_versions::<A>(posa, tick);
            self.archetypes[idx].bump_all_versions::<B>(posb, tick);
            let arch_ptr = unsafe { self.archetypes.as_mut_ptr().add(idx) };
            // SAFETY: колонки A и B различны (ida != idb), поэтому две
            // мутабельные ссылки на срезы не пересекаются; указатель на
            // Archetype стабилен (Vec<Archetype> не растёт в этом цикле).
            let slice_a: &mut [A] = unsafe { column_mut_raw::<A>(arch_ptr, posa) };
            let slice_b: &mut [B] = unsafe { column_mut_raw::<B>(arch_ptr, posb) };
            for (a, b) in slice_a.iter_mut().zip(slice_b.iter_mut()) {
                f(a, b);
            }
        }
    }

    /// Mutable pair iteration that also yields each row's [`Entity`]
    /// (for event emission and per-entity logic in systems).
    pub fn for_each_mut2_with_entity<A: Component, B: Component>(
        &mut self,
        mut f: impl FnMut(Entity, &mut A, &mut B),
    ) {
        let ida = self.ensure_registered::<A>();
        let idb = self.ensure_registered::<B>();
        assert_ne!(
            ida, idb,
            "for_each_mut2_with_entity requires two distinct components"
        );
        let tick = self.next_tick();
        for idx in 0..self.archetypes.len() {
            let (posa, posb) = {
                let arch = &self.archetypes[idx];
                match (arch.column_index(ida), arch.column_index(idb)) {
                    (Some(a), Some(b)) => (a, b),
                    _ => continue,
                }
            };
            self.archetypes[idx].bump_all_versions::<A>(posa, tick);
            self.archetypes[idx].bump_all_versions::<B>(posb, tick);
            let arch_ptr = unsafe { self.archetypes.as_mut_ptr().add(idx) };
            // SAFETY: как в for_each_mut2 — разные колонки; entities читаем
            // по индексу строки через тот же стабильный указатель архетипа.
            let slice_a: &mut [A] = unsafe { column_mut_raw::<A>(arch_ptr, posa) };
            let slice_b: &mut [B] = unsafe { column_mut_raw::<B>(arch_ptr, posb) };
            let entities: &[Entity] = unsafe { &(*arch_ptr).entities };
            for row in 0..slice_a.len() {
                f(entities[row], &mut slice_a[row], &mut slice_b[row]);
            }
        }
    }

    /// Parallel mutable iteration over a single component column across
    /// all matching archetypes (sequentially per archetype, in parallel
    /// within each archetype's column).
    pub fn par_for_each_column<T: Component, F>(&mut self, jobs: &ferrum_jobs::JobSystem, f: &F)
    where
        F: Fn(&mut T) + Sync + Send,
    {
        let id = self.ensure_registered::<T>();
        let tick = self.next_tick();
        for idx in 0..self.archetypes.len() {
            let pos = match self.archetypes[idx].column_index(id) {
                Some(p) => p,
                None => continue,
            };
            let arch = &mut self.archetypes[idx];
            arch.bump_all_versions::<T>(pos, tick);
            if let Some(slice) = arch.column_slice_mut::<T>(pos) {
                jobs.parallel_for_each(slice, f);
            }
        }
    }

    /// Parallel mutable pair iteration: archetype chunks are split into
    /// segments and executed as scoped jobs.
    pub fn par_for_each_mut2<A: Component, B: Component, F>(
        &mut self,
        jobs: &ferrum_jobs::JobSystem,
        f: &F,
    ) where
        F: Fn(&mut A, &mut B) + Sync + Send,
    {
        let ida = self.ensure_registered::<A>();
        let idb = self.ensure_registered::<B>();
        assert_ne!(
            ida, idb,
            "par_for_each_mut2 requires two distinct components"
        );
        let tick = self.next_tick();
        let min_chunk = (jobs.num_threads() * 4).max(1);
        let arch_len = self.archetypes.len();
        let arch_base = self.archetypes.as_mut_ptr();
        jobs.scope(|scope| {
            for idx in 0..arch_len {
                let arch_ptr = unsafe { arch_base.add(idx) };
                let (posa, posb) = {
                    // SAFETY: arch_ptr валиден в течение scope (Vec не растёт).
                    let arch = unsafe { &*arch_ptr };
                    match (arch.column_index(ida), arch.column_index(idb)) {
                        (Some(a), Some(b)) => (a, b),
                        _ => continue,
                    }
                };
                // SAFETY: как в for_each_mut2 — разные колонки одного архетипа;
                // задачи scope завершаются до выхода из jobs.scope, поэтому
                // срезы не переживают этот цикл.
                unsafe {
                    (&mut *arch_ptr).bump_all_versions::<A>(posa, tick);
                    (&mut *arch_ptr).bump_all_versions::<B>(posb, tick);
                }
                let slice_a: &mut [A] = unsafe { column_mut_raw::<A>(arch_ptr, posa) };
                let slice_b: &mut [B] = unsafe { column_mut_raw::<B>(arch_ptr, posb) };
                let len = slice_a.len();
                let chunk = (len / min_chunk).max(1);
                let mut rest_a = slice_a;
                let mut rest_b = slice_b;
                while !rest_a.is_empty() {
                    let take = chunk.min(rest_a.len());
                    let (head_a, tail_a) = std::mem::take(&mut rest_a).split_at_mut(take);
                    let (head_b, tail_b) = std::mem::take(&mut rest_b).split_at_mut(take);
                    rest_a = tail_a;
                    rest_b = tail_b;
                    if rest_a.is_empty() {
                        for (a, b) in head_a.iter_mut().zip(head_b.iter_mut()) {
                            f(a, b);
                        }
                    } else {
                        scope.spawn(move || {
                            for (a, b) in head_a.iter_mut().zip(head_b.iter_mut()) {
                                f(a, b);
                            }
                        });
                    }
                }
            }
        });
    }
}

/// # Safety
/// Caller must guarantee: `arch` points to a live `Archetype`, column `col`
/// exists and holds `T`, and no other live `&mut [T]` aliases the returned
/// slice for the chosen lifetime.
unsafe fn column_mut_raw<'x, T: Component>(arch: *mut Archetype, col: usize) -> &'x mut [T] {
    let columns = unsafe { &mut (*arch).columns };
    let column = &mut columns[col];
    let typed = column
        .as_any_mut()
        .downcast_mut::<Column<T>>()
        .expect("archetype column type mismatch (internal invariant)");
    &mut typed.data
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Default, PartialEq)]
    struct Position {
        x: f32,
        y: f32,
    }
    impl Component for Position {
        const ID: u32 = 300;
    }
    #[derive(Debug, Default, PartialEq)]
    struct Velocity {
        x: f32,
        y: f32,
    }
    impl Component for Velocity {
        const ID: u32 = 301;
    }
    #[derive(Debug, Default)]
    struct Health(u32);
    impl Component for Health {
        const ID: u32 = 0; // auto
    }

    #[test]
    fn spawn_insert_get_remove_despawn() {
        let mut world = World::new();
        let e = world.spawn();
        assert!(world.is_alive(e));
        assert!(!world.has::<Position>(e));
        world.insert(e, Position { x: 1.0, y: 2.0 });
        assert_eq!(world.get::<Position>(e), Some(&Position { x: 1.0, y: 2.0 }));
        *world.get_mut::<Position>(e).unwrap() = Position { x: 3.0, y: 4.0 };
        assert_eq!(world.get::<Position>(e).unwrap().x, 3.0);
        world.insert_default::<Velocity>(e);
        assert!(world.has::<Velocity>(e));
        assert!(world.remove_component::<Velocity>(e));
        assert!(!world.has::<Velocity>(e));
        assert!(!world.remove_component::<Velocity>(e));
        // Компонент остался на месте после миграции при удалении.
        assert_eq!(world.get::<Position>(e).unwrap().x, 3.0);
        world.despawn(e);
        assert!(!world.is_alive(e));
        assert_eq!(world.get::<Position>(e), None);
        world.despawn(e); // повторный despawn — no-op, не паника
    }

    #[test]
    fn stale_handle_detected_after_slot_reuse() {
        let mut world = World::new();
        let e1 = world.spawn();
        world.despawn(e1);
        let e2 = world.spawn(); // переиспользует id с новым поколением
        assert_eq!(e1.id, e2.id);
        assert_ne!(e1.generation, e2.generation);
        assert!(!world.is_alive(e1));
        assert!(world.is_alive(e2));
        assert_eq!(world.get::<Position>(e1), None);
    }

    #[test]
    fn migration_moves_values_and_drops_removed() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Counted(u32);
        static DROPS: AtomicUsize = AtomicUsize::new(0);
        impl Drop for Counted {
            fn drop(&mut self) {
                DROPS.fetch_add(1, Ordering::Relaxed);
            }
        }
        impl Component for Counted {
            const ID: u32 = 302;
        }
        let mut world = World::new();
        let e = world.spawn();
        let before = DROPS.load(Ordering::Relaxed);
        world.insert(e, Counted(7));
        world.insert(e, Position { x: 5.0, y: 6.0 }); // миграция: Counted перемещается, не дропается
        assert_eq!(DROPS.load(Ordering::Relaxed), before);
        assert_eq!(world.get::<Counted>(e).map(|c| c.0), Some(7));
        assert!(world.remove_component::<Counted>(e)); // теперь дропнется
        assert_eq!(DROPS.load(Ordering::Relaxed), before + 1);
        assert_eq!(world.get::<Position>(e).unwrap().x, 5.0);
        world.despawn(e);
    }

    #[test]
    fn replace_existing_component_in_place() {
        let mut world = World::new();
        let e = world.spawn();
        world.insert(e, Position { x: 1.0, y: 0.0 });
        world.insert(e, Position { x: 9.0, y: 0.0 });
        assert_eq!(world.get::<Position>(e).unwrap().x, 9.0);
        assert_eq!(world.entity_count(), 1);
    }

    #[test]
    fn queries_iterate_matching_archetypes() {
        let mut world = World::new();
        let mut with_vel = Vec::new();
        for i in 0..10 {
            let e = world.spawn();
            world.insert(
                e,
                Position {
                    x: i as f32,
                    y: 0.0,
                },
            );
            if i % 2 == 0 {
                world.insert(e, Velocity { x: 1.0, y: 0.0 });
                with_vel.push(e);
            }
        }
        let positions: Vec<f32> = world.iter_component::<Position>().map(|p| p.x).collect();
        assert_eq!(positions.len(), 10);
        let pairs: Vec<(f32, f32)> = world
            .query::<(Position, Velocity)>()
            .map(|(p, v)| (p.x, v.x))
            .collect();
        assert_eq!(pairs.len(), with_vel.len());
        let sig = world.signature_of(with_vel[0]).unwrap();
        assert_eq!(sig.len(), 2);
    }

    #[test]
    fn deferred_commands_apply_in_order() {
        let mut world = World::new();
        let e = world.spawn();
        world.insert(e, Position { x: 1.0, y: 0.0 });
        world.defer_insert(e, Velocity { x: 2.0, y: 0.0 });
        world.defer_remove::<Position>(e);
        // До apply ничего не изменилось.
        assert!(world.has::<Position>(e));
        assert!(!world.has::<Velocity>(e));
        assert_eq!(world.pending_commands(), 2);
        world.apply_deferred();
        assert!(!world.has::<Position>(e));
        assert!(world.has::<Velocity>(e));
        // Deferred despawn: сущность жива до apply.
        world.defer_despawn(e);
        assert!(world.is_alive(e));
        world.apply_deferred();
        assert!(!world.is_alive(e));
    }

    #[test]
    fn erased_access_entities_and_spawn_with_id() {
        let mut world = World::new();
        let e = world.spawn_with_id(5, 3).expect("restore id 5");
        assert_eq!(
            e,
            Entity {
                id: 5,
                generation: 3
            }
        );
        assert!(
            world.spawn_with_id(5, 0).is_none(),
            "живой id не перезаписываем"
        );
        world.insert(e, Position { x: 4.0, y: 0.0 });
        let pid = world.component_id::<Position>();
        let mut seen = None;
        assert!(world.with_component_erased(e, pid, |v| {
            seen = v.downcast_ref::<Position>().map(|p| p.x);
        }));
        assert_eq!(seen, Some(4.0));
        assert!(!world.with_component_erased(e, ComponentId(999), |_| {}));
        assert_eq!(world.entities(), vec![e]);
    }

    #[test]
    fn displaced_entity_row_updated_on_migrate_and_despawn() {
        // Регрессия: swap_remove возвращает удалённую сущность, а вытесненная
        // последняя должна получить её row (иначе stale row -> паника/порча).
        let mut world = World::new();
        let a = world.spawn();
        let b = world.spawn();
        let c = world.spawn();
        world.insert(a, Position { x: 1.0, y: 0.0 }); // c вытесняется в row 0 корня
        world.insert(c, Position { x: 3.0, y: 0.0 }); // не должна паниковать
        assert_eq!(world.get::<Position>(c).map(|p| p.x), Some(3.0));
        assert_eq!(world.get::<Position>(a).map(|p| p.x), Some(1.0));
        // Despawn вытесняет последнюю сущность в архетипе [Position]: a,b,c -> despawn a
        world.insert(b, Position { x: 2.0, y: 0.0 });
        world.despawn(a);
        assert_eq!(world.get::<Position>(c).map(|p| p.x), Some(3.0));
        assert_eq!(world.get::<Position>(b).map(|p| p.x), Some(2.0));
        assert!(!world.is_alive(a));
    }

    #[test]
    fn change_detection_tracks_writes() {
        let mut world = World::new();
        let e1 = world.spawn();
        let e2 = world.spawn();
        world.insert(e1, Position { x: 1.0, y: 0.0 });
        world.insert(e2, Position { x: 2.0, y: 0.0 });
        let snapshot = world.change_tick();

        // Без записей после снимка — пусто.
        assert_eq!(world.iter_changed::<Position>(snapshot).count(), 0);

        // Запись через get_mut помечается.
        world.get_mut::<Position>(e1).unwrap().x = 10.0;
        let changed: Vec<Entity> = world
            .iter_changed::<Position>(snapshot)
            .map(|(e, _)| e)
            .collect();
        assert_eq!(changed, vec![e1]);

        // Новый снимок + for_each_mut помечает всех.
        let snapshot2 = world.change_tick();
        world.for_each_mut1::<Position>(|p| p.x += 1.0);
        let changed2: Vec<Entity> = world
            .iter_changed::<Position>(snapshot2)
            .map(|(e, _)| e)
            .collect();
        assert_eq!(changed2.len(), 2);
        assert!(changed2.contains(&e1) && changed2.contains(&e2));

        // Миграция (добавление Velocity) сохраняет версию Position:
        // после снимка только сам insert Velocity не трогает Position.
        let snapshot3 = world.change_tick();
        world.insert(e2, Velocity { x: 5.0, y: 0.0 });
        assert_eq!(world.iter_changed::<Position>(snapshot3).count(), 0);
        assert_eq!(world.iter_changed::<Velocity>(snapshot3).count(), 1);
    }

    #[test]
    fn optional_query_yields_none_where_absent() {
        let mut world = World::new();
        let e1 = world.spawn();
        world.insert(e1, Position { x: 1.0, y: 0.0 });
        let e2 = world.spawn();
        world.insert(e2, Position { x: 2.0, y: 0.0 });
        world.insert(e2, Velocity { x: 9.0, y: 0.0 });

        let results: Vec<(f32, Option<f32>)> = world
            .iter_optional2::<Position, Velocity>()
            .map(|(p, v)| (p.x, v.map(|v| v.x)))
            .collect();
        assert_eq!(results.len(), 2);
        assert!(results.contains(&(1.0, None)));
        assert!(results.contains(&(2.0, Some(9.0))));
    }

    #[test]
    fn resources_roundtrip() {
        struct Score(u32);
        let mut world = World::new();
        assert!(!world.has_resource::<Score>());
        assert!(world.resource::<Score>().is_none());
        world.insert_resource(Score(7));
        assert!(world.has_resource::<Score>());
        assert_eq!(world.resource::<Score>().map(|s| s.0), Some(7));
        *world.resource_mut::<Score>().unwrap() = Score(9);
        world.insert_resource(Score(11)); // замена
        assert_eq!(world.resource::<Score>().map(|s| s.0), Some(11));
        assert_eq!(world.remove_resource::<Score>().map(|s| s.0), Some(11));
        assert!(!world.has_resource::<Score>());
        assert!(world.remove_resource::<Score>().is_none());
    }

    #[test]
    fn auto_and_explicit_ids_coexist() {
        let mut world = World::new();
        let pid = world.register::<Position>();
        let hid = world.register::<Health>();
        assert_eq!(pid, ComponentId(300));
        assert!(hid.is_auto());
        assert_eq!(world.register::<Position>(), pid, "idempotent");
        let e = world.spawn();
        world.insert(e, Health(9));
        assert_eq!(world.get::<Health>(e).map(|h| h.0), Some(9));
    }

    #[test]
    fn for_each_mut2_and_parallel_mutate() {
        let mut world = World::new();
        for i in 0..1000 {
            let e = world.spawn();
            world.insert(
                e,
                Position {
                    x: i as f32,
                    y: 0.0,
                },
            );
            world.insert_default::<Velocity>(e);
        }
        world.for_each_mut2::<Position, Velocity>(|p, v| {
            p.x += v.x + 1.0;
        });
        let jobs = ferrum_jobs::JobSystem::with_threads(4);
        world.par_for_each_mut2::<Position, Velocity, _>(&jobs, &|p, v| {
            p.x += v.x + 1.0;
            v.x += 1.0;
        });
        let sum: f32 = world.iter_component::<Position>().map(|p| p.x).sum();
        // i=0..999: после первого прохода x=i+1; после второго x=i+2
        let expected: f32 = (0..1000).map(|i| i as f32 + 2.0).sum();
        assert!((sum - expected).abs() < 0.01, "{sum} vs {expected}");
    }
}
