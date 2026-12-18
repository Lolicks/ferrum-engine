//! Game composition for windowed apps and deterministic simulation.
//! App owns the clock. Input runs once per frame, simulation zero or more
//! times, then rendering sees the same world. Queue one-shot input as events
//! so it survives a frame without a fixed tick.
#![forbid(unsafe_code)]

pub use ferrum_app::{App, AppConfig, Frame, RunSummary};
pub use ferrum_extension_api::{
    Extension, ExtensionBuilder, ExtensionContext, ExtensionError, ExtensionHost, ExtensionInfo,
    RunContext, SystemFn, World,
};
pub use ferrum_input::{InputState, KeyCode};

type Startup = Box<dyn FnOnce(&mut World) -> Result<(), String> + Send>;
type Input = Box<dyn FnMut(&mut ExtensionHost, &InputState) + Send>;
type Draw = Box<dyn FnMut(&World, &mut Frame<'_>) -> Result<(), String> + Send>;

/// Configure a game without opening a window or loading graphics drivers.
#[must_use]
pub struct Game {
    config: AppConfig,
    modules: ExtensionBuilder,
    startup: Vec<Startup>,
    systems: Vec<(&'static str, SystemFn)>,
    input: Vec<Input>,
    draw: Vec<Draw>,
    transforms: bool,
}

impl Game {
    pub fn new(config: AppConfig) -> Self {
        Self {
            config,
            modules: ExtensionBuilder::default(),
            startup: Vec::new(),
            systems: Vec::new(),
            input: Vec::new(),
            draw: Vec::new(),
            transforms: false,
        }
    }

    pub fn with_module(mut self, module: impl Extension + 'static) -> Self {
        self.modules = self.modules.with(module);
        self
    }

    pub fn startup(
        mut self,
        init: impl FnOnce(&mut World) -> Result<(), String> + Send + 'static,
    ) -> Self {
        self.startup.push(Box::new(init));
        self
    }

    pub fn system(mut self, name: &'static str, system: SystemFn) -> Self {
        self.systems.push((name, system));
        self
    }

    pub fn input(
        mut self,
        input: impl FnMut(&mut ExtensionHost, &InputState) + Send + 'static,
    ) -> Self {
        self.input.push(Box::new(input));
        self
    }

    pub fn draw(
        mut self,
        draw: impl FnMut(&World, &mut Frame<'_>) -> Result<(), String> + Send + 'static,
    ) -> Self {
        self.draw.push(Box::new(draw));
        self
    }

    /// Propagate the scene hierarchy after startup and each simulation tick.
    pub fn with_transforms(mut self) -> Self {
        self.transforms = true;
        self
    }

    pub fn build(self) -> Result<Session, ExtensionError> {
        let mut host = self.modules.build()?;
        for (name, system) in self.systems {
            host.register_system(name, system);
        }
        for init in self.startup {
            init(host.world_mut()).map_err(ExtensionError::Registration)?;
        }
        let mut session = Session {
            host,
            config: self.config,
            input: self.input,
            draw: self.draw,
            transforms: self.transforms,
        };
        session.sync_transforms();
        Ok(session)
    }

    pub fn run(self) -> Result<Option<RunSummary>, Box<dyn std::error::Error>> {
        self.build()?.into_app().run()
    }
}

/// A live game. Manual ticks need neither a window nor a graphics backend.
pub struct Session {
    host: ExtensionHost,
    config: AppConfig,
    input: Vec<Input>,
    draw: Vec<Draw>,
    transforms: bool,
}

impl Session {
    pub fn world(&self) -> &World {
        self.host.world()
    }

    pub fn host_mut(&mut self) -> &mut ExtensionHost {
        &mut self.host
    }

    fn sync_transforms(&mut self) {
        if self.transforms {
            ferrum_core::scene::propagate_world_transforms(self.host.world_mut());
        }
    }

    pub fn sample_input(&mut self, state: &InputState) {
        for handler in &mut self.input {
            handler(&mut self.host, state);
        }
    }

    pub fn tick(&mut self, dt: std::time::Duration) {
        self.host.run_systems(dt.as_secs_f32());
        self.sync_transforms();
    }

    pub fn frame(&mut self, frame: &mut Frame<'_>) -> Result<(), String> {
        let (steps, dt) = if frame.fixed_dt > 0.0 {
            (frame.fixed_steps, frame.fixed_dt)
        } else {
            (1, frame.dt)
        };
        let dt = std::time::Duration::try_from_secs_f32(dt)
            .map_err(|_| "invalid game timestep".to_owned())?;
        self.sample_input(frame.input);
        for _ in 0..steps {
            self.tick(dt);
        }
        for draw in &mut self.draw {
            draw(self.host.world(), frame)?;
        }
        Ok(())
    }

    pub fn into_app(mut self) -> App {
        App::new(self.config.clone(), move |frame| self.frame(frame))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_input::InputMap;
    use std::time::Duration;

    #[test]
    fn manual_ticks_share_startup_resources_and_consume_input_once() {
        let mut session = Game::new(AppConfig::new("test", 64, 64))
            .startup(|world| {
                world.insert_resource(1_u32);
                Ok(())
            })
            .input(|host, _| host.events_mut::<u32>().send(7))
            .system("score", |ctx, _| {
                let points: u32 = ctx.events_mut::<u32>().drain().sum();
                *ctx.resource_mut::<u32>().unwrap() += points;
            })
            .build()
            .unwrap();
        session.sample_input(&InputState::new(InputMap::new()));
        session.tick(Duration::from_millis(16));
        session.tick(Duration::from_millis(16));
        assert_eq!(session.world().resource::<u32>(), Some(&8));
    }

    #[test]
    fn failed_startup_never_opens_a_window() {
        let result = Game::new(AppConfig::new("test", 64, 64))
            .startup(|_| Err("missing scene".into()))
            .build();
        assert!(matches!(result, Err(ExtensionError::Registration(_))));
    }
}
