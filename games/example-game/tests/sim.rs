//! Level 3 behaviour: game systems + two independent extensions through
//! one host, plus each extension connecting on its own.

use example_game::systems::{FINISH_LINE_X, GameState, Score, setup_host};
use ferrum_core::Transform;
use ferrum_ext_telemetry::{FrameTick, PerfStats, TelemetryExtension};
use ferrum_extension_api::ExtensionHost;

#[test]
fn sixty_frames_produce_expected_simulation() {
    let (mut host, hero) = setup_host().expect("setup");
    // Регистрация: оба расширения и обе игровые системы в одном хосте.
    let names: Vec<&str> = host.systems().iter().map(|s| s.name).collect();
    assert_eq!(
        names,
        vec![
            "motion_integrate",
            "telemetry_tick",
            "player_input",
            "score_system"
        ]
    );
    assert_eq!(host.extension_infos().len(), 2);

    for _ in 0..60 {
        host.run_systems(1.0 / 60.0);
    }

    // Порядок систем: интеграция бежит ДО player_input, поэтому скорость
    // применяется со следующего кадра: 59 движений по 3.0/60 = 2.95.
    let pos = host.world().get::<Transform>(hero).unwrap().0.translation;
    assert!((pos.x - 2.95).abs() < 1e-3, "hero x = {}", pos.x);
    assert!(pos.y.abs() < 1e-6);
    assert!(pos.x > FINISH_LINE_X);

    assert_eq!(host.world().get::<FrameTick>(hero).map(|t| t.0), Some(60));
    assert_eq!(
        host.world().resource::<PerfStats>(),
        Some(&PerfStats {
            frames: 60,
            entities_tracked: 1
        })
    );
    assert_eq!(
        host.world().resource::<GameState>().map(|g| g.frames),
        Some(60)
    );
    // События движения за линией 1.47: движения 30..=59 (x≈1.50..2.95) = 30 шт.
    assert_eq!(host.world().resource::<Score>().map(|s| s.0), Some(30));
}

#[test]
fn telemetry_connects_without_motion() {
    let mut host = ExtensionHost::new();
    host.register_extension(&TelemetryExtension).unwrap();
    let e = host.world_mut().spawn();
    host.world_mut().insert(e, FrameTick(0));
    host.run_systems(1.0 / 60.0);
    host.run_systems(1.0 / 60.0);
    assert_eq!(host.world().get::<FrameTick>(e).map(|t| t.0), Some(2));
}

#[test]
fn motion_connects_without_telemetry() {
    use ferrum_core::math::Vec3;
    use ferrum_ext_motion::{MotionExtension, Velocity};
    let mut host = ExtensionHost::new();
    host.register_extension(&MotionExtension).unwrap();
    let e = host.world_mut().spawn();
    host.world_mut().insert(
        e,
        Transform::new(ferrum_core::math::Transform::from_translation(Vec3::ZERO)),
    );
    host.world_mut().insert(e, Velocity::new(6.0, 0.0));
    host.run_systems(0.5);
    let pos = host.world().get::<Transform>(e).unwrap().0.translation;
    assert!((pos.x - 3.0).abs() < 1e-6, "x = {}", pos.x);
}
