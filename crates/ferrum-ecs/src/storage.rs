//! Type-erased component columns и дескрипторы компонентов.
//!
//! Колонка архетипа — `Column<T>` (континуальный `Vec<T>`, struct-of-arrays),
//! скрытая за `dyn ErasedColumn`. Все тип-специфичные операции миграции между
//! архетипами выносятся в function-pointer дескриптор, созданный дженериком
//! `descriptor_for::<T>()` при регистрации компонента: виртуальных вызовов
//! в горячем пути итерации нет, потому что запросы даункастят колонки
//! напрямую к `Column<T>` и проходят по срезам.

use std::any::Any;
use std::ptr;

use crate::{Component, ComponentId};

/// Type-erased column of one component type inside an archetype.
pub trait ErasedColumn: Any + Send + Sync {
    fn as_any(&self) -> &dyn Any;
    fn as_any_mut(&mut self) -> &mut dyn Any;
    /// Значение компонента на строке `row` как `&dyn Any` (для сериализации).
    fn value_as_any(&self, row: usize) -> &dyn Any;
}

pub struct Column<T> {
    pub data: Vec<T>,
    /// Per-instance change version (world tick of last write), parallel to `data`.
    pub versions: Vec<u64>,
}

impl<T> Column<T> {
    pub fn new() -> Self {
        Self {
            data: Vec::new(),
            versions: Vec::new(),
        }
    }
}

impl<T: 'static + Send + Sync> ErasedColumn for Column<T> {
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
    fn value_as_any(&self, row: usize) -> &dyn Any {
        &self.data[row]
    }
}

/// Per-component function table created at registration time.
/// `id`/`type_id` kept for diagnostics and future save migration checks.
#[derive(Debug, Clone, Copy)]
#[allow(dead_code)]
pub struct Descriptor {
    pub id: ComponentId,
    pub type_id: std::any::TypeId,
    pub type_name: &'static str,
    pub new_column: fn() -> Box<dyn ErasedColumn>,
    /// Переместить значение из src[row] в конец dst (src-слот становится дыркой).
    pub move_component: fn(&mut dyn ErasedColumn, usize, &mut dyn ErasedColumn),
    /// Удалить строку `row` swap-remove'ом; `drop_value` — дропать ли
    /// значение на месте (false для уже перемещённых), строки не дропаются.
    pub remove_swap: fn(&mut dyn ErasedColumn, usize, bool),
    /// Запушить boxed-значение в конец колонки с версией `tick`.
    pub push_boxed: fn(&mut dyn ErasedColumn, Box<dyn Any + Send + Sync>, u64),
    /// Заменить значение на строке `row` boxed-значением с версией `tick`.
    pub replace_boxed: fn(&mut dyn ErasedColumn, usize, Box<dyn Any + Send + Sync>, u64),
}

fn downcast_mut<T: 'static>(col: &mut dyn ErasedColumn) -> &mut Column<T> {
    col.as_any_mut()
        .downcast_mut::<Column<T>>()
        .expect("archetype column type mismatch (internal invariant)")
}

fn new_column<T: Component>() -> Box<dyn ErasedColumn> {
    Box::new(Column::<T>::new())
}

fn move_component<T: Component>(
    src: &mut dyn ErasedColumn,
    row: usize,
    dst: &mut dyn ErasedColumn,
) {
    let src_col = downcast_mut::<T>(src);
    let dst_col = downcast_mut::<T>(dst);
    debug_assert!(row < src_col.data.len());
    // SAFETY: значение читается побитово из src[row]; dst получает владение.
    // Слот src помечается вызывающим кодом как moved-out и будет удалён
    // remove_swap с drop_value=false, поэтому двойного дропа не будет.
    let value = unsafe { ptr::read(src_col.data.as_ptr().add(row)) };
    let version = src_col.versions[row];
    dst_col.data.push(value);
    dst_col.versions.push(version);
}

fn remove_swap<T: Component>(col: &mut dyn ErasedColumn, row: usize, drop_value: bool) {
    let typed = downcast_mut::<T>(col);
    let len = typed.data.len();
    debug_assert!(row < len);
    let last = len - 1;
    // SAFETY: все указатели внутри Vec, row/last валидны. Логика:
    // - drop_value=true: значение на row уничтожается, последняя строка
    //   копируется побитово на row (владение переходит), хвост забывается.
    // - drop_value=false: значение на row уже перемещено (дырка) — просто
    //   перезаписываем её последней строкой, хвост забываем без дропа.
    unsafe {
        let ptr = typed.data.as_mut_ptr();
        if row != last {
            if drop_value {
                ptr::drop_in_place(ptr.add(row));
            }
            ptr::copy_nonoverlapping(ptr.add(last), ptr.add(row), 1);
        } else if drop_value {
            ptr::drop_in_place(ptr.add(row));
        }
        typed.data.set_len(last);
    }
    if row != last {
        typed.versions[row] = typed.versions[last];
    }
    typed.versions.pop();
}

fn push_boxed<T: Component>(
    col: &mut dyn ErasedColumn,
    value: Box<dyn Any + Send + Sync>,
    tick: u64,
) {
    let typed_value = value
        .downcast::<T>()
        .expect("boxed value type mismatch for component push (internal invariant)");
    let typed = downcast_mut::<T>(col);
    typed.data.push(*typed_value);
    typed.versions.push(tick);
}

fn replace_boxed<T: Component>(
    col: &mut dyn ErasedColumn,
    row: usize,
    value: Box<dyn Any + Send + Sync>,
    tick: u64,
) {
    let typed_value = value
        .downcast::<T>()
        .expect("boxed value type mismatch for component replace (internal invariant)");
    let typed = downcast_mut::<T>(col);
    debug_assert!(row < typed.data.len());
    typed.data[row] = *typed_value;
    typed.versions[row] = tick;
}

pub fn descriptor_for<T: Component>(id: ComponentId) -> Descriptor {
    Descriptor {
        id,
        type_id: std::any::TypeId::of::<T>(),
        type_name: T::type_name(),
        new_column: new_column::<T>,
        move_component: move_component::<T>,
        remove_swap: remove_swap::<T>,
        push_boxed: push_boxed::<T>,
        replace_boxed: replace_boxed::<T>,
    }
}
