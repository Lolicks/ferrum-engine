//! Serialization throughput: save_world/load_world round-trip on a
//! 10k-entity world (2 components each). Run with reduced criterion
//! settings for quick local numbers, defaults for CI baseline.

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use ferrum_core::ecs::{Component, World};
use ferrum_core::math::Vec3;
use ferrum_serialization::{
    BinReader, BinWriter, ComponentRegistry, ReadError, SerializableComponent, load_world,
    save_world,
};

#[derive(Clone, Copy)]
struct BPos(Vec3);
impl Component for BPos {
    const ID: u32 = 9101;
}
impl SerializableComponent for BPos {
    fn serialize(&self, w: &mut BinWriter) {
        w.write_f32(self.0.x);
        w.write_f32(self.0.y);
        w.write_f32(self.0.z);
    }
    fn deserialize(r: &mut BinReader) -> Result<Self, ReadError> {
        Ok(Self(Vec3::new(r.read_f32()?, r.read_f32()?, r.read_f32()?)))
    }
}

#[derive(Clone, Copy)]
struct BVel(Vec3);
impl Component for BVel {
    const ID: u32 = 9102;
}
impl SerializableComponent for BVel {
    fn serialize(&self, w: &mut BinWriter) {
        w.write_f32(self.0.x);
        w.write_f32(self.0.y);
        w.write_f32(self.0.z);
    }
    fn deserialize(r: &mut BinReader) -> Result<Self, ReadError> {
        Ok(Self(Vec3::new(r.read_f32()?, r.read_f32()?, r.read_f32()?)))
    }
}

fn bench_serialization(c: &mut Criterion) {
    let mut reg = ComponentRegistry::new();
    reg.register::<BPos>();
    reg.register::<BVel>();

    let mut world = World::new();
    for i in 0..10_000u32 {
        let e = world.spawn();
        world.insert(
            e,
            BPos(Vec3::new(i as f32, (i % 7) as f32, -(i as f32) * 0.5)),
        );
        world.insert(e, BVel(Vec3::new(1.0, 2.0, 3.0)));
    }
    let bytes = save_world(&world, &reg).expect("seed save");
    eprintln!(
        "serialization bench world saved size: {} bytes",
        bytes.len()
    );

    c.bench_function("serialization/save_10k_entities", |b| {
        b.iter(|| black_box(save_world(&world, &reg).expect("save")));
    });
    c.bench_function("serialization/load_10k_entities", |b| {
        b.iter(|| black_box(load_world(&bytes, &reg).expect("load")));
    });
}

criterion_group!(benches, bench_serialization);
criterion_main!(benches);
