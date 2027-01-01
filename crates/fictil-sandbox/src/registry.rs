use crate::driver::SandboxDriver;
use crate::win_userland::WinUserlandSandbox;
use fictil_core::{IsolationLevel, Settings};
use std::collections::HashMap;
use std::sync::{Arc, RwLock};

pub const DRIVER_ID_WIN_USERLAND: &str = "win-userland";
pub const DRIVER_ID_WIN_APPCONTAINER: &str = "win-appcontainer";
pub const DRIVER_ID_HOST_TOOL: &str = "host-tool";

/// Multi-driver registry allowing Fictil to run heterogeneous sandbox drivers
/// (e.g. `win-appcontainer`, `win-userland`, `host-tool`, and future `wsl2-microvm`
/// or `cloud-sandbox` backends) concurrently within the same daemon.
pub struct SandboxDriverRegistry {
    drivers: RwLock<HashMap<String, Arc<dyn SandboxDriver>>>,
    default_id: RwLock<Option<String>>,
    win_userland: RwLock<Option<Arc<WinUserlandSandbox>>>,
}

impl Default for SandboxDriverRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl SandboxDriverRegistry {
    pub fn new() -> Self {
        Self {
            drivers: RwLock::new(HashMap::new()),
            default_id: RwLock::new(None),
            win_userland: RwLock::new(None),
        }
    }

    pub fn with_win_userland(driver: Arc<WinUserlandSandbox>) -> Self {
        let registry = Self::new();
        registry.register_win_userland(driver);
        registry
    }

    pub fn register(&self, driver: Arc<dyn SandboxDriver>) {
        let id = driver.id().to_string();
        {
            let mut map = self
                .drivers
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            map.insert(id.clone(), driver);
        }
        let mut def = self
            .default_id
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if def.is_none() {
            *def = Some(id);
        }
    }

    pub fn register_win_userland(&self, driver: Arc<WinUserlandSandbox>) {
        {
            let mut slot = self
                .win_userland
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            *slot = Some(Arc::clone(&driver));
        }
        let as_trait: Arc<dyn SandboxDriver> = driver;
        self.register(as_trait);
    }

    pub fn set_default(&self, driver_id: &str) -> bool {
        let exists = self
            .drivers
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains_key(driver_id);
        if !exists {
            return false;
        }
        *self
            .default_id
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(driver_id.to_string());
        true
    }

    pub fn get(&self, driver_id: &str) -> Option<Arc<dyn SandboxDriver>> {
        self.drivers
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(driver_id)
            .cloned()
    }

    pub fn default_driver(&self) -> Option<Arc<dyn SandboxDriver>> {
        let def_id = self
            .default_id
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()?;
        self.get(&def_id)
    }

    /// Resolves the best registered driver for the requested `IsolationLevel`,
    /// falling back gracefully to the default driver when a stronger backend
    /// (such as `win-appcontainer` or `host-tool`) is not yet registered.
    pub fn resolve_for_isolation(&self, level: IsolationLevel) -> Option<Arc<dyn SandboxDriver>> {
        let preferred_id = match level {
            IsolationLevel::AppContainer => DRIVER_ID_WIN_APPCONTAINER,
            IsolationLevel::UserlandCompat => DRIVER_ID_WIN_USERLAND,
            IsolationLevel::HostUser | IsolationLevel::HostAdmin => DRIVER_ID_HOST_TOOL,
        };
        self.get(preferred_id).or_else(|| self.default_driver())
    }

    /// Resolves a driver by explicit local-state `driver_id` override first,
    /// then by `IsolationLevel`, then falling back to the default driver.
    pub fn resolve_for_app(
        &self,
        explicit_driver_id: Option<&str>,
        level: IsolationLevel,
    ) -> Option<Arc<dyn SandboxDriver>> {
        if let Some(id) = explicit_driver_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Some(driver) = self.get(id) {
                return Some(driver);
            }
        }
        self.resolve_for_isolation(level)
    }

    pub fn list_driver_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .drivers
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .keys()
            .cloned()
            .collect();
        ids.sort();
        ids
    }

    /// Broadcasts updated `Settings` to all registered drivers.
    pub fn update_settings(&self, next: Settings) {
        let drivers: Vec<Arc<dyn SandboxDriver>> = self
            .drivers
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .cloned()
            .collect();
        for driver in drivers {
            driver.update_settings(next.clone());
        }
    }

    /// Returns the concrete `WinUserlandSandbox` instance when registered
    /// (for transitional callers that need `RuntimeManager` or legacy APIs).
    pub fn win_userland(&self) -> Option<Arc<WinUserlandSandbox>> {
        self.win_userland
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}
