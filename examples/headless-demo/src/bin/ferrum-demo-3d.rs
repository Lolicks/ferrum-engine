//! ferrum-demo-3d — deterministic headless 3D slice.
//!
//! Exercises in one pass: the editor scene document applied to an ECS
//! world (hierarchy + world-transform propagation), camera-frustum
//! visibility of the crate, FABRIK IK on a three-bone chain, and a
//! small gravity-vs-ground-plane integration for the crate.
//! Prints a single OK line; assertion failures exit non-zero (CI gate).
//!
//! Run: cargo run --bin ferrum-demo-3d -p ferrum-example-headless

use ferrum_core::animation::{Bone, Skeleton, compute_world_poses, solve_chain_fabrik};
use ferrum_core::ecs::World;
use ferrum_core::editor::EditorSession;
use ferrum_core::math::{Aabb, Frustum, Mat4, Transform, Vec3};
use ferrum_core::scene::world_transform_of;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // 1) Editor document -> ECS world with propagated hierarchy.
    let mut session = EditorSession::new();
    let root = session.add_node(None, "World").expect("root node");
    let crate_node = session.add_node(Some(root), "Crate").expect("crate node");
    session.set_transform(
        root,
        Vec3::new(1.0, 0.0, 0.0),
        ferrum_core::math::Quat::IDENTITY,
        Vec3::ONE,
    );
    session.set_transform(
        crate_node,
        Vec3::new(0.0, 2.0, 0.0),
        ferrum_core::math::Quat::IDENTITY,
        Vec3::ONE,
    );
    let info = session
        .document()
        .inspect(crate_node)
        .expect("crate inspector info");
    assert_eq!(info.path, "World/Crate");

    let mut world = World::new();
    let pairs = session.document().apply_to_world(&mut world);
    let crate_entity = pairs
        .iter()
        .find(|(id, _)| *id == crate_node)
        .map(|(_, e)| *e)
        .expect("crate entity");
    let crate_world = world_transform_of(&world, crate_entity).expect("world transform");
    assert_eq!(crate_world.translation, Vec3::new(1.0, 2.0, 0.0));

    // 2) Frustum visibility: crate AABB inside a camera looking at it.
    let view = Mat4::look_at_rh(Vec3::new(1.0, 2.0, 6.0), Vec3::new(1.0, 2.0, 0.0), Vec3::Y);
    let proj = Mat4::perspective_rh(std::f32::consts::FRAC_PI_3, 16.0 / 9.0, 0.1, 100.0);
    let frustum = Frustum::from_view_projection(&(proj * view));
    let crate_bounds = Aabb::from_center_half_extents(crate_world.translation, Vec3::splat(0.5));
    assert!(
        frustum.intersects_aabb(&crate_bounds),
        "crate must be visible"
    );
    let far_bounds = Aabb::from_center_half_extents(Vec3::new(-80.0, 0.0, -50.0), Vec3::splat(0.5));
    assert!(
        !frustum.intersects_aabb(&far_bounds),
        "far box must be culled"
    );

    // 3) FABRIK IK on a 3-bone chain hanging off a root at the origin.
    let skeleton = Skeleton::new(vec![
        Bone {
            name: "root".into(),
            parent: None,
            rest_local: Transform::IDENTITY,
        },
        Bone {
            name: "mid".into(),
            parent: Some(0),
            rest_local: Transform::from_translation(Vec3::X),
        },
        Bone {
            name: "tip".into(),
            parent: Some(1),
            rest_local: Transform::from_translation(Vec3::X),
        },
    ])?;
    let mut locals = skeleton.rest_locals();
    let target = Vec3::new(0.0, 1.0, 0.0);
    assert!(solve_chain_fabrik(
        &skeleton,
        &mut locals,
        &[0, 1, 2],
        target,
        32,
        1e-3
    ));
    let posed = compute_world_poses(&skeleton, &locals);
    let tip = posed[2].translation;
    assert!(
        (tip - target).length() < 1e-3,
        "IK tip {tip:?} != {target:?}"
    );

    // 4) Crate falls under gravity onto the ground plane (rest y = 0.5).
    let (mut pos, mut vel) = (crate_world.translation, Vec3::ZERO);
    let dt = 1.0f32 / 60.0;
    for _ in 0..180 {
        vel.y += -9.81 * dt;
        pos += vel * dt;
        if pos.y < 0.5 {
            pos.y = 0.5;
            vel = Vec3::ZERO;
        }
    }
    assert!((pos.y - 0.5).abs() < 1e-4, "crate rest height: {}", pos.y);

    println!(
        "demo3d: OK crate_world=({:.1},{:.1},{:.1}) ik_tip=({:.3},{:.3},{:.3}) crate_final=({:.1},{:.2},{:.1}) frustum=true path={}",
        crate_world.translation.x,
        crate_world.translation.y,
        crate_world.translation.z,
        tip.x,
        tip.y,
        tip.z,
        pos.x,
        pos.y,
        pos.z,
        info.path,
    );
    Ok(())
}
