use std::sync::Mutex;
use tauri::{
    plugin::{Builder, TauriPlugin},
    Manager, Runtime,
};

/// Holds active OS power/sleep inhibition guard while offload jobs are running.
pub struct PowerLockState {
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    guard: Mutex<Option<keepawake::KeepAwake>>,
    #[cfg(any(target_os = "android", target_os = "ios"))]
    active: Mutex<bool>,
}

impl Default for PowerLockState {
    fn default() -> Self {
        Self {
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            guard: Mutex::new(None),
            #[cfg(any(target_os = "android", target_os = "ios"))]
            active: Mutex::new(false),
        }
    }
}

impl PowerLockState {
    /// Prevents system idle sleep and disk spin-down during active camera card offloads.
    pub fn acquire(&self) {
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            if let Ok(mut slot) = self.guard.lock() {
                if slot.is_none() {
                    let handle = keepawake::Builder::default()
                        .display(false)
                        .idle(true)
                        .sleep(true)
                        .reason("koalacopy camera card offload & verification in progress")
                        .app_name("koalacopy")
                        .create()
                        .ok();
                    *slot = handle;
                }
            }
        }

        #[cfg(any(target_os = "android", target_os = "ios"))]
        {
            if let Ok(mut active) = self.active.lock() {
                *active = true;
            }
        }
    }

    pub fn release(&self) {
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        {
            if let Ok(mut slot) = self.guard.lock() {
                *slot = None;
            }
        }

        #[cfg(any(target_os = "android", target_os = "ios"))]
        {
            if let Ok(mut active) = self.active.lock() {
                *active = false;
            }
        }
    }
}

/// Initializes the cross-platform host integration plugin.
pub fn init<R: Runtime>() -> TauriPlugin<R> {
    Builder::new("koalacopy-host")
        .setup(|app, _api| {
            app.manage(PowerLockState::default());
            Ok(())
        })
        .build()
}
