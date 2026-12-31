use std::path::Path;

use atomcode_capabilities::cc_hooks::HookConfig;
use atomcode_capabilities::skills::TemplateDirectory;

/// What the installed plugins bring to a runtime working in `project`, read again for
/// every generation of it.
pub trait PluginHookSource: Send + Sync {
    fn load(&self, project: &Path) -> Result<Vec<HookConfig>, String>;

    /// Their skill directories. `None` leaves the ones the driver named.
    fn skill_dirs(&self, _project: &Path) -> Option<Vec<TemplateDirectory>> {
        None
    }
}

#[derive(Clone, Default)]
pub struct StaticPluginHookSource {
    hooks: Vec<HookConfig>,
}

impl StaticPluginHookSource {
    pub fn new(hooks: Vec<HookConfig>) -> Self {
        Self { hooks }
    }
}

impl PluginHookSource for StaticPluginHookSource {
    fn load(&self, _project: &Path) -> Result<Vec<HookConfig>, String> {
        Ok(self.hooks.clone())
    }
}
