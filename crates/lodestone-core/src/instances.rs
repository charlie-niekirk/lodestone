//! `core.instances()`: list, create, rename, duplicate, delete and settings. Every change
//! emits [`CoreEvent::InstancesChanged`].

use crate::Core;
use crate::events::CoreEvent;
use crate::launch::LaunchState;
use crate::services::CoreServices;
use crate::task::CoreTask;
use crate::versions::{MANIFEST_MAX_AGE, manifest};
use lodestone_instance::{GlobalSettings, Instance, InstanceSettings, NewInstance};
use lodestone_types::{Error, InstanceId, Loader, Result};
use std::future::Future;
use std::sync::Arc;

#[derive(Clone)]
pub struct InstancesApi {
    services: Arc<CoreServices>,
}

impl Core {
    pub fn instances(&self) -> InstancesApi {
        InstancesApi {
            services: self.services().clone(),
        }
    }
}

impl InstancesApi {
    /// Run a change on the runtime (to completion, even if the task is dropped) and announce
    /// it when it succeeds.
    fn change<T, F>(&self, f: impl FnOnce(Arc<CoreServices>) -> F) -> CoreTask<T>
    where
        T: Send + 'static,
        F: Future<Output = Result<T>> + Send + 'static,
    {
        let services = self.services.clone();
        let work = f(services.clone());
        self.services.mutation(async move {
            let out = work.await?;
            services.emit(CoreEvent::InstancesChanged);
            Ok(out)
        })
    }

    /// Every readable instance, sorted by name.
    pub fn list(&self) -> CoreTask<Vec<Instance>> {
        let instances = self.services.instances.clone();
        self.services.task(async move { instances.list().await })
    }

    pub fn get(&self, id: &InstanceId) -> CoreTask<Instance> {
        let (instances, id) = (self.services.instances.clone(), id.clone());
        self.services.task(async move { instances.get(&id).await })
    }

    /// Create an instance. A vanilla instance's version must be in the version manifest.
    pub fn create(&self, new: NewInstance) -> CoreTask<Instance> {
        self.change(|services| async move {
            if new.loader == Loader::Vanilla {
                let versions = manifest(&services, MANIFEST_MAX_AGE).await?;
                if versions.find(new.game_version.as_str()).is_none() {
                    return Err(Error::NotFound(format!(
                        "Minecraft version `{}`",
                        new.game_version
                    )));
                }
            }
            services.instances.create(new).await
        })
    }

    /// Change the display name (the id stays).
    pub fn rename(&self, id: &InstanceId, name: String) -> CoreTask<Instance> {
        let id = id.clone();
        self.change(|s| async move { s.instances.rename(&id, &name).await })
    }

    /// Move to a group (`None` = ungrouped).
    pub fn set_group(&self, id: &InstanceId, group: Option<String>) -> CoreTask<Instance> {
        let id = id.clone();
        self.change(|s| async move { s.instances.update(&id, move |c| c.group = group).await })
    }

    /// Replace the instance's setting overrides.
    pub fn set_settings(&self, id: &InstanceId, settings: InstanceSettings) -> CoreTask<Instance> {
        let id = id.clone();
        self.change(|s| async move {
            s.instances
                .update(&id, move |c| c.settings = settings)
                .await
        })
    }

    /// Copy an instance under a new name.
    pub fn duplicate(&self, id: &InstanceId, name: String) -> CoreTask<Instance> {
        let id = id.clone();
        self.change(|s| async move { s.instances.duplicate(&id, &name).await })
    }

    /// Delete an instance and its files. Refused while it is launching or running.
    pub fn delete(&self, id: &InstanceId) -> CoreTask<()> {
        let id = id.clone();
        self.change(|s| async move {
            // Held until the deletion ends (or is cancelled): Play is refused meanwhile.
            let _reserved = LaunchState::reserve_for_delete(&s, &id)?;
            s.instances.delete(&id).await?;
            s.state::<LaunchState>().forget_logs(&id);
            Ok(())
        })
    }

    /// Every group name in use.
    pub fn groups(&self) -> CoreTask<Vec<String>> {
        let instances = self.services.instances.clone();
        self.services.task(async move { instances.groups().await })
    }

    /// Launcher-wide defaults (`settings.toml`).
    pub fn global_settings(&self) -> CoreTask<GlobalSettings> {
        let instances = self.services.instances.clone();
        self.services
            .task(async move { instances.load_global().await })
    }

    pub fn save_global_settings(&self, settings: GlobalSettings) -> CoreTask<()> {
        let instances = self.services.instances.clone();
        self.services
            .mutation(async move { instances.save_global(&settings).await })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::testing::TestCore;
    use futures::executor::block_on;
    use lodestone_types::{ErrorKind, McVersion};

    fn vanilla(name: &str, version: &str) -> NewInstance {
        NewInstance {
            name: name.into(),
            group: Some("Tests".into()),
            game_version: McVersion::new(version),
            loader: Loader::Vanilla,
            loader_version: None,
            icon: None,
        }
    }

    #[test]
    fn create_checks_the_version_and_announces_the_change() {
        let t = TestCore::start();
        let mut rx = t.core.subscribe();
        let created = block_on(t.core.instances().create(vanilla("Alpha", "26.3"))).unwrap();
        assert!(matches!(rx.try_recv(), Some(CoreEvent::InstancesChanged)));
        assert_eq!(created.config.game_version.as_str(), "26.3");
        assert!(
            t.dir
                .path()
                .join("instances")
                .join(created.id.as_str())
                .join("instance.toml")
                .is_file()
        );

        let err = block_on(t.core.instances().create(vanilla("Nope", "9.9.9"))).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::NotFound);
        assert!(rx.try_recv().is_none(), "failures announce nothing");

        let listed = block_on(t.core.instances().list()).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(block_on(t.core.instances().groups()).unwrap(), ["Tests"]);

        let renamed = block_on(t.core.instances().rename(&created.id, "Beta".into())).unwrap();
        assert_eq!(renamed.config.name, "Beta");
        block_on(t.core.instances().delete(&created.id)).unwrap();
        assert!(block_on(t.core.instances().list()).unwrap().is_empty());
    }

    #[test]
    fn the_version_list_comes_from_the_cache_when_offline() {
        let t = TestCore::start();
        let list = block_on(t.core.versions().list()).unwrap();
        assert_eq!(list.latest_release.as_str(), "26.3");
        let v = list.find("1.21.1").unwrap();
        assert!(v.is_release());
        assert_eq!(v.release_date, "2024-08-08");
        assert!(list.versions.iter().any(|v| !v.is_release()));
    }

    #[test]
    fn changes_finish_even_when_their_task_is_dropped() {
        let t = TestCore::start();
        let mut rx = t.core.subscribe();
        drop(t.core.instances().create(NewInstance {
            name: "Dropped".into(),
            group: None,
            game_version: McVersion::new("1.21.1"),
            loader: Loader::Vanilla,
            loader_version: None,
            icon: None,
        }));
        let changed = futures::executor::block_on(async {
            loop {
                match rx.recv().await {
                    Some(CoreEvent::InstancesChanged) => break true,
                    Some(_) => {}
                    None => break false,
                }
            }
        });
        assert!(changed);
        let list = futures::executor::block_on(t.core.instances().list()).unwrap();
        assert_eq!(list.len(), 1);
    }
}
