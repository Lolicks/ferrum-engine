//! `ferrum-ext-telemetry` — Level 2 extension: frame ticks + stats resource.
//!
//! Registers a `FrameTick` component and a `PerfStats` world resource at
//! registration time; its system bumps ticks and refreshes the resource
//! every frame. Depends only on the public Ferrum Core API (ADR-0006),
//! independently of other extensions and of any game.

use ferrum_core::ecs::Component;
use ferrum_extension_api::{
    Extension, ExtensionContext, ExtensionError, ExtensionInfo, RunContext,
};

/// Per-entity count of frames lived under the telemetry system.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FrameTick(pub u64);

// Ручная реализация вместо derive — см. комментарий в ferrum-ext-motion.
#[cfg(not(feature = "stable-id"))]
impl Component for FrameTick {
    const ID: u32 = 0; // auto (runtime-only)
}

#[cfg(feature = "stable-id")]
impl Component for FrameTick {
    const ID: u32 = 701; // явный стабильный ID для сейвов/сети
}

/// Singleton resource maintained by the telemetry system.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PerfStats {
    pub frames: u64,
    pub entities_tracked: u64,
}

/// Refresh `PerfStats` and bump every `FrameTick`.
pub fn tick(ctx: &mut RunContext, _dt: f32) {
    let tracked = ctx.world().iter_component::<FrameTick>().count() as u64;
    if let Some(stats) = ctx.resource_mut::<PerfStats>() {
        stats.frames += 1;
        stats.entities_tracked = tracked;
    }
    ctx.world_mut()
        .for_each_mut1::<FrameTick>(|tick| tick.0 += 1);
}

/// The telemetry extension.
pub struct TelemetryExtension;

impl Extension for TelemetryExtension {
    fn info(&self) -> ExtensionInfo {
        ExtensionInfo::new("ferrum-ext-telemetry", env!("CARGO_PKG_VERSION"))
    }

    fn register(&self, ctx: &mut ExtensionContext) -> Result<(), ExtensionError> {
        ctx.register_component::<FrameTick>();
        ctx.insert_resource(PerfStats::default());
        ctx.register_system("telemetry_tick", tick);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_extension_api::ExtensionHost;

    #[test]
    fn ticks_and_stats_resource_update_each_frame() {
        let mut host = ExtensionHost::new();
        host.register_extension(&TelemetryExtension).unwrap();
        assert_eq!(
            host.world().resource::<PerfStats>(),
            Some(&PerfStats::default())
        );

        let mut entities = Vec::new();
        for _ in 0..3 {
            let e = host.world_mut().spawn();
            host.world_mut().insert(e, FrameTick(0));
            entities.push(e);
        }
        for _ in 0..3 {
            host.run_systems(1.0 / 60.0);
        }
        for e in &entities {
            assert_eq!(host.world().get::<FrameTick>(*e).map(|t| t.0), Some(3));
        }
        let stats = host.world().resource::<PerfStats>().unwrap();
        assert_eq!(stats.frames, 3);
        assert_eq!(stats.entities_tracked, 3);
    }

    #[test]
    fn registers_without_other_extensions() {
        // Независимость: хост только с телеметрией, без motion.
        let mut host = ExtensionHost::new();
        host.register_extension(&TelemetryExtension).unwrap();
        assert_eq!(host.systems().len(), 1);
        assert_eq!(host.systems()[0].name, "telemetry_tick");
        assert_eq!(host.extension_infos().len(), 1);
    }
}
