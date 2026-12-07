//! Process-wide environment lock and RAII guard for tests that share a binary.

use std::ffi::{OsStr, OsString};
use std::sync::{Mutex, MutexGuard};

static ENV_LOCK: Mutex<()> = Mutex::new(());

/// Serialize tests that read or mutate process-wide environment variables.
pub fn lock() -> MutexGuard<'static, ()> {
    ENV_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Restores a set of environment variables when dropped.
pub struct EnvGuard {
    _lock: MutexGuard<'static, ()>,
    saved: Vec<(&'static str, Option<OsString>)>,
}

impl EnvGuard {
    /// Hold the shared environment lock and set each `(key, value)` pair,
    /// restoring previous values on drop.
    pub fn set(vars: &[(&'static str, &OsStr)]) -> Self {
        let lock = lock();
        let mut saved = Vec::with_capacity(vars.len());
        for &(key, value) in vars {
            saved.push((key, std::env::var_os(key)));
            // SAFETY: serialized by `ENV_LOCK` across all tests that touch env.
            unsafe { std::env::set_var(key, value) };
        }
        Self { _lock: lock, saved }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (key, prev) in self.saved.drain(..).rev() {
            // SAFETY: still holding `self._lock`.
            unsafe {
                match prev {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }
}
