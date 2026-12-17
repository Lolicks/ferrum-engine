use super::*;

/// Assemble an isolated host from owned extensions in any input order.
/// Required dependencies take precedence. Optional providers start first
/// when possible. Ties and optional cycles use insertion order.
///
/// A game can wire systems through a shared event type and a world resource.
/// Registration order is independent of the order of calls to `with` for
/// required providers. Frame execution still follows scheduler stages and
/// priorities. Draining an event queue consumes its messages.
///
/// ```
/// use ferrum_extension_api::*;
///
/// struct Hit(u32);
/// struct Combat;
/// struct Score;
///
/// impl Extension for Combat {
///     fn info(&self) -> ExtensionInfo {
///         ExtensionInfo::new("combat", "1.0.0")
///     }
///     fn register(&self, ctx: &mut ExtensionContext) -> Result<(), ExtensionError> {
///         ctx.register_system("hit", |ctx, _| ctx.emit(Hit(3)));
///         Ok(())
///     }
/// }
///
/// impl Extension for Score {
///     fn info(&self) -> ExtensionInfo {
///         ExtensionInfo::new("score", "1.0.0").with_dependencies(&["combat"])
///     }
///     fn register(&self, ctx: &mut ExtensionContext) -> Result<(), ExtensionError> {
///         ctx.insert_resource(0u32);
///         ctx.register_system("score", |ctx, _| {
///             let points: u32 = ctx.events_mut::<Hit>().drain().map(|h| h.0).sum();
///             *ctx.resource_mut::<u32>().unwrap() += points;
///         });
///         Ok(())
///     }
/// }
///
/// let mut host = ExtensionBuilder::default().with(Score).with(Combat).build().unwrap();
/// host.run_systems(1.0 / 60.0);
/// assert_eq!(host.world().resource::<u32>(), Some(&3));
/// ```
#[derive(Default)]
pub struct ExtensionBuilder {
    pending: Vec<(ExtensionInfo, Box<dyn Extension>)>,
}

impl ExtensionBuilder {
    #[must_use]
    pub fn with(mut self, module: impl Extension + 'static) -> Self {
        self.pending.push((module.info(), Box::new(module)));
        self
    }

    /// Validate the entire graph before running any registration hooks.
    /// A failed hook discards the private world and shuts down successful
    /// registrations. The failing module must undo its own external effects.
    pub fn build(mut self) -> Result<ExtensionHost, ExtensionError> {
        let mut names = HashSet::new();
        for (info, _) in &self.pending {
            check_core(info)?;
            if !names.insert(info.name) {
                return Err(duplicate(info.name));
            }
        }
        for (info, _) in &self.pending {
            for &dependency in info.dependencies {
                if !names.contains(dependency) {
                    return Err(ExtensionError::MissingDependency {
                        extension: info.name,
                        dependency,
                    });
                }
            }
        }
        let mut ordered = Vec::with_capacity(names.len());
        while !self.pending.is_empty() {
            let mut choice = None;
            for (index, (info, _)) in self.pending.iter().enumerate() {
                if info.dependencies.iter().any(|d| names.contains(d)) {
                    continue;
                }
                choice.get_or_insert(index);
                if !info.optional_dependencies.iter().any(|d| names.contains(d)) {
                    choice = Some(index);
                    break;
                }
            }
            let index = choice.ok_or_else(|| {
                let blocked: Vec<_> = self.pending.iter().map(|(info, _)| info.name).collect();
                ExtensionError::Registration(format!("dependency cycle blocks {blocked:?}"))
            })?;
            let entry = self.pending.remove(index);
            names.remove(entry.0.name);
            ordered.push(entry);
        }
        let mut host = ExtensionHost::new();
        host.managed = true;
        for (info, module) in ordered {
            host.register_inner(info, |ctx| module.register(ctx))?;
            host.owned_extensions.push((info.name, module));
        }
        Ok(host)
    }
}

pub(super) fn duplicate(name: &str) -> ExtensionError {
    ExtensionError::Registration(format!("duplicate extension '{name}'"))
}

impl Drop for ExtensionHost {
    fn drop(&mut self) {
        if self.managed {
            while let Some((_, module)) = self.owned_extensions.pop() {
                module.shutdown();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    type Log = Arc<Mutex<Vec<String>>>;

    struct Probe(ExtensionInfo, Log);

    impl Extension for Probe {
        fn info(&self) -> ExtensionInfo {
            self.0
        }

        fn register(&self, _: &mut ExtensionContext) -> Result<(), ExtensionError> {
            self.1.lock().unwrap().push(self.0.name.into());
            if self.0.name == "fail" {
                return Err(ExtensionError::Registration("fail".into()));
            }
            Ok(())
        }

        fn shutdown(&self) {
            self.1.lock().unwrap().push(format!("-{}", self.0.name));
        }
    }

    fn probe(name: &'static str, deps: &'static [&'static str], log: &Log) -> Probe {
        let info = ExtensionInfo::new(name, "1.0.0").with_dependencies(deps);
        Probe(info, log.clone())
    }

    #[test]
    fn preflight_has_no_side_effects() {
        let log = Log::default();
        for bad in [
            probe("a", &[], &log),
            probe("b", &["missing"], &log),
            probe("b", &["b"], &log),
        ] {
            let result = ExtensionBuilder::default()
                .with(probe("a", &[], &log))
                .with(bad)
                .build();
            assert!(result.is_err());
        }
        assert!(log.lock().unwrap().is_empty());
    }

    #[test]
    fn optional_cycle_uses_input_order_and_allows_unload() {
        let log = Log::default();
        let mut a = probe("a", &[], &log);
        let mut b = probe("b", &[], &log);
        a.0.optional_dependencies = &["b"];
        b.0.optional_dependencies = &["a"];
        let mut host = ExtensionBuilder::default().with(b).with(a).build().unwrap();
        assert!(
            host.register_extension_owned(probe("a", &[], &log))
                .is_err()
        );
        host.unregister_extension("b").unwrap();
        drop(host);
        assert_eq!(*log.lock().unwrap(), ["b", "a", "-b", "-a"]);
    }

    #[test]
    fn dependency_order_and_cleanup() {
        let log = Log::default();
        let mut host = ExtensionBuilder::default()
            .with(probe("c", &["b"], &log))
            .with(probe("b", &["a"], &log))
            .with(probe("a", &[], &log))
            .build()
            .unwrap();
        assert!(host.unregister_extension("a").is_err());
        host.unregister_extension("c").unwrap();
        drop(host);
        assert_eq!(*log.lock().unwrap(), ["a", "b", "c", "-c", "-b", "-a"]);
    }

    #[test]
    fn optional_order_and_failed_start() {
        let log = Log::default();
        let mut b = probe("b", &[], &log);
        b.0.optional_dependencies = &["a", "absent"];
        let result = ExtensionBuilder::default()
            .with(b)
            .with(probe("a", &[], &log))
            .with(probe("fail", &["b"], &log))
            .build();
        assert!(result.is_err());
        assert_eq!(*log.lock().unwrap(), ["a", "b", "fail", "-b", "-a"]);
    }
}
