//! System credentials, with an explicitly session-only fallback.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{LazyLock, Mutex};

use anyhow::Result;
use sha2::{Digest, Sha256};

pub const SESSION_ONLY: &str =
    "The OS keychain is unavailable. The API key is kept for this session only.";

pub(crate) trait Store {
    fn set(&self, account: &str, key: &str) -> Result<()>;
    fn get(&self, account: &str) -> Result<Option<String>>;
}

struct System;

impl Store for System {
    fn set(&self, account: &str, key: &str) -> Result<()> {
        keyring::Entry::new("RPGMrt", account)?.set_password(key)?;
        Ok(())
    }

    fn get(&self, account: &str) -> Result<Option<String>> {
        match keyring::Entry::new("RPGMrt", account)?.get_password() {
            Ok(key) => Ok(Some(key)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
}

struct Credentials<S> {
    store: S,
    session: Mutex<HashMap<String, String>>,
}

impl<S: Store> Credentials<S> {
    fn set(&self, account: &str, key: &str) -> bool {
        let mut session = self.session.lock().expect("credential lock");
        if self.store.set(account, key).is_ok() {
            session.remove(account);
            true
        } else {
            session.insert(account.into(), key.into());
            false
        }
    }

    fn get(&self, account: &str) -> Result<Option<String>> {
        let session = self.session.lock().expect("credential lock");
        if let Some(key) = session.get(account) {
            return Ok(Some(key.clone()));
        }
        self.store.get(account)
    }

    fn session_only(&self, account: &str) -> bool {
        self.session
            .lock()
            .expect("credential lock")
            .contains_key(account)
    }
}

static CREDENTIALS: LazyLock<Credentials<System>> = LazyLock::new(|| Credentials {
    store: System,
    session: Mutex::default(),
});

fn account(path: &Path, profile: &str) -> String {
    let canonical = path
        .parent()
        .and_then(|parent| parent.canonicalize().ok())
        .and_then(|parent| path.file_name().map(|name| parent.join(name)))
        .unwrap_or_else(|| path.to_path_buf());
    format!(
        "{:x}/{profile}",
        Sha256::digest(canonical.as_os_str().as_encoded_bytes())
    )
}

pub(crate) fn set(path: &Path, profile: &str, key: &str) -> bool {
    CREDENTIALS.set(&account(path, profile), key)
}

pub(crate) fn get(path: &Path, profile: &str) -> Result<Option<String>> {
    CREDENTIALS.get(&account(path, profile))
}

pub(crate) fn session_only(path: &Path, profile: &str) -> bool {
    CREDENTIALS.session_only(&account(path, profile))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Mock(bool, Mutex<HashMap<String, String>>);

    impl Store for Mock {
        fn set(&self, account: &str, key: &str) -> Result<()> {
            anyhow::ensure!(self.0, "mock unavailable");
            self.1.lock().unwrap().insert(account.into(), key.into());
            Ok(())
        }

        fn get(&self, account: &str) -> Result<Option<String>> {
            anyhow::ensure!(self.0, "mock unavailable");
            Ok(self.1.lock().unwrap().get(account).cloned())
        }
    }

    #[test]
    fn unavailable_keychain_keeps_the_key_in_memory_for_this_instance() {
        let credentials = || Credentials {
            store: Mock(false, Mutex::default()),
            session: Mutex::default(),
        };
        let first = credentials();
        assert!(!first.set("profile-a", "fixture-key"));
        assert!(first.session_only("profile-a"));
        assert_eq!(
            first.get("profile-a").unwrap().as_deref(),
            Some("fixture-key")
        );
        assert!(first.get("profile-b").is_err());
        assert!(credentials().get("profile-a").is_err());
    }

    #[test]
    fn available_keychain_stores_keys_by_account_without_using_memory_fallback() {
        let credentials = Credentials {
            store: Mock(true, Mutex::default()),
            session: Mutex::default(),
        };
        assert!(credentials.set("profile-a", "fixture-key"));
        assert!(!credentials.session_only("profile-a"));
        assert_eq!(
            credentials.get("profile-a").unwrap().as_deref(),
            Some("fixture-key")
        );
        assert_eq!(credentials.get("profile-b").unwrap(), None);
    }

    /// Live OS keychain round-trip check under a test-only service name.
    ///
    /// Never touches real RPGT entries (`RPGMrt`). Run explicitly on a machine with
    /// an unlocked Secret Service (Linux) or Credential Manager (Windows):
    ///
    ///     cargo test -p rpgt-core --lib keychain::tests::live_keychain_round_trip -- --ignored --nocapture
    #[test]
    #[ignore = "requires a live OS keychain (Secret Service on Linux, Credential Manager on Windows)"]
    fn live_keychain_round_trip() {
        const SERVICE: &str = "rpgt-keyring-migration-test";
        const ACCOUNT: &str = "round-trip-check";
        const SECRET: &str = "rpgt-round-trip-fixture-value";

        let entry = keyring::Entry::new(SERVICE, ACCOUNT).expect("create test keyring entry");
        entry.set_password(SECRET).expect("store test key");
        let read_back = entry.get_password().expect("read back test key");
        assert_eq!(read_back, SECRET);
        entry.delete_credential().expect("delete test key");
        assert!(matches!(entry.get_password(), Err(keyring::Error::NoEntry)));
    }
}
