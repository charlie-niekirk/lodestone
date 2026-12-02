//! `core.java()`: Java runtimes on this machine, and installing the one a version needs.

use crate::Core;
use crate::services::CoreServices;
use crate::task::CoreTask;
use lodestone_java::{JavaInstall, JavaRequirement};
use lodestone_types::{Arch, JobId, JobKind};
use std::sync::Arc;

#[derive(Clone)]
pub struct JavaApi {
    services: Arc<CoreServices>,
}

impl Core {
    pub fn java(&self) -> JavaApi {
        JavaApi {
            services: self.services().clone(),
        }
    }
}

impl JavaApi {
    /// Java runtimes found on this machine (system JREs and Lodestone's own), probed.
    pub fn discover(&self) -> CoreTask<Vec<JavaInstall>> {
        let dirs = self.services.dirs.clone();
        self.services
            .task(async move { Ok(lodestone_java::discover(&dirs).await) })
    }

    /// Install (if needed) the runtime for `requirement` on `arch`, as a
    /// [`JobKind::DownloadJava`] job. The task resolves with the runtime.
    pub fn ensure(
        &self,
        requirement: JavaRequirement,
        arch: Arch,
    ) -> (JobId, CoreTask<JavaInstall>) {
        let java = self.services.java.clone();
        self.services.job(
            JobKind::DownloadJava,
            format!("Java {}", requirement.major),
            move |progress| async move { java.ensure(&requirement, arch, &progress).await },
        )
    }
}
