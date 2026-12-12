//! Read-only queries over archetypes.
//!
//! `QueryData` is implemented for tuples of 1..=8 components via macro.
//! Iteration walks contiguous column slices archetype by archetype —
//! no virtual calls and no per-entity allocation in the hot path.

use smallvec::SmallVec;

use crate::world::Archetype;
use crate::{Component, ComponentId, World};

/// Data needed to iterate one archetype chunk for a query.
pub trait QueryData<'a> {
    type Item: 'a;
    type Slices: 'a;

    fn required_ids(world: &World) -> SmallVec<[ComponentId; 8]>;

    fn fetch(world: &'a World, arch: &'a Archetype) -> Option<Self::Slices>;

    fn get(slices: &Self::Slices, row: usize) -> Self::Item;

    fn len(slices: &Self::Slices) -> usize;
}

/// Iterator over all rows of all archetypes matching a query, in
/// archetype creation order (deterministic for a given op history).
///
/// Zero-allocation: walks archetype indices on the fly (no chunk list),
/// `ids` is a stack SmallVec for queries of up to 8 components.
pub struct QueryIter<'a, Q: QueryData<'a>> {
    world: &'a World,
    ids: SmallVec<[ComponentId; 8]>,
    arch_idx: usize,
    current: Option<Q::Slices>,
    row: usize,
}

impl<'a, Q: QueryData<'a>> QueryIter<'a, Q> {
    pub(crate) fn new(world: &'a World, ids: SmallVec<[ComponentId; 8]>) -> Self {
        Self {
            world,
            ids,
            arch_idx: 0,
            current: None,
            row: 0,
        }
    }

    fn advance_to_chunk(&mut self) -> bool {
        while self.arch_idx < self.world.archetype_count() {
            let arch = self.world.archetype_at(self.arch_idx);
            self.arch_idx += 1;
            if self
                .ids
                .iter()
                .all(|id| arch.signature().binary_search(id).is_ok())
            {
                if let Some(slices) = Q::fetch(self.world, arch) {
                    self.current = Some(slices);
                    self.row = 0;
                    return true;
                }
            }
        }
        false
    }
}

impl<'a, Q: QueryData<'a>> Iterator for QueryIter<'a, Q> {
    type Item = Q::Item;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.current.is_none() && !self.advance_to_chunk() {
                return None;
            }
            let slices = self.current.as_ref().unwrap();
            if self.row < Q::len(slices) {
                let item = Q::get(slices, self.row);
                self.row += 1;
                return Some(item);
            }
            self.current = None;
        }
    }
}

impl<'a, Q: QueryData<'a>> std::iter::FusedIterator for QueryIter<'a, Q> {}

macro_rules! query_data_impl {
    ($(($T:ident, $idx:tt)),+ $(,)?) => {
        impl<'a, $($T),+> QueryData<'a> for ($($T,)+)
        where
            $($T: Component),+
        {
            type Item = ($(&'a $T,)+);
            type Slices = ($(&'a [$T],)+);

            fn required_ids(world: &World) -> SmallVec<[ComponentId; 8]> {
                let mut ids = SmallVec::new();
                $(ids.push(world.component_id::<$T>());)+
                ids
            }

            fn fetch(world: &'a World, arch: &'a Archetype) -> Option<Self::Slices> {
                Some(($(world.archetype_slice::<$T>(arch)?,)+))
            }

            fn get(slices: &Self::Slices, row: usize) -> Self::Item {
                // SAFETY: вызывающий QueryIter гарантирует row < len(slices),
                // где len — длина slices.0; все колонки архетипа имеют ровно
                // entity_count строк (инвариант миграции), поэтому каждый
                // срез длиннее row. Проверка бенчмарком на этапе 1 показала
                // выигрыш на 8-компонентном запросе (см. отчёт этапа 1).
                unsafe { ($(&*slices.$idx.get_unchecked(row),)+) }
            }

            fn len(slices: &Self::Slices) -> usize {
                slices.0.len()
            }
        }
    };
}

query_data_impl!((A, 0));
query_data_impl!((A, 0), (B, 1));
query_data_impl!((A, 0), (B, 1), (C, 2));
query_data_impl!((A, 0), (B, 1), (C, 2), (D, 3));
query_data_impl!((A, 0), (B, 1), (C, 2), (D, 3), (E, 4));
query_data_impl!((A, 0), (B, 1), (C, 2), (D, 3), (E, 4), (F, 5));
query_data_impl!((A, 0), (B, 1), (C, 2), (D, 3), (E, 4), (F, 5), (G, 6));
query_data_impl!(
    (A, 0),
    (B, 1),
    (C, 2),
    (D, 3),
    (E, 4),
    (F, 5),
    (G, 6),
    (H, 7)
);
