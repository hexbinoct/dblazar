//! Where saved passwords live: the OS credential store (Windows Credential Manager, or the
//! Secret Service on Linux: GNOME Keyring, KWallet, KeePassXC), keyed by profile id. Never in
//! a file of ours.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use uuid::Uuid;

use crate::legacy::OLD_NAME;

const SERVICE: &str = "dblazar";

pub trait SecretStore: Send + Sync {
    fn get(&self, id: &Uuid) -> Result<Option<String>, String>;
    fn set(&self, id: &Uuid, password: &str) -> Result<(), String>;
    fn delete(&self, id: &Uuid) -> Result<(), String>;
    /// What the UI calls the place passwords are saved in; None if they don't outlive the app.
    fn saved_in(&self) -> Option<&'static str>;
}

/// The operating system's credential store.
#[derive(Debug, Default)]
pub struct OsKeyring;

/// Install the platform store into keyring-core once.
fn init_store() -> Result<(), String> {
    static INIT: OnceLock<Result<(), String>> = OnceLock::new();
    INIT.get_or_init(|| {
        #[cfg(target_os = "windows")]
        {
            let store = windows_native_keyring_store::Store::new().map_err(|e| e.to_string())?;
            keyring_core::set_default_store(store);
            Ok(())
        }
        #[cfg(target_os = "linux")]
        {
            // Fails when no D-Bus session or no keyring service is running.
            let store = zbus_secret_service_keyring_store::Store::new().map_err(|e| e.to_string())?;
            keyring_core::set_default_store(store);
            Ok(())
        }
        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
        {
            Err("no OS credential store is configured on this platform".to_string())
        }
    })
    .clone()
}

fn entry(service: &str, id: &Uuid) -> Result<keyring_core::Entry, String> {
    init_store()?;
    keyring_core::Entry::new(service, &id.to_string()).map_err(|e| e.to_string())
}

fn read(service: &str, id: &Uuid) -> Result<Option<String>, String> {
    match entry(service, id)?.get_password() {
        Ok(p) => Ok(Some(p)),
        Err(keyring_core::Error::NoEntry) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

impl SecretStore for OsKeyring {
    /// Passwords saved under the app's old name are copied over the first time they are read.
    fn get(&self, id: &Uuid) -> Result<Option<String>, String> {
        if let Some(p) = read(SERVICE, id)? {
            return Ok(Some(p));
        }
        let old = read(OLD_NAME, id)?;
        if let Some(p) = &old
            && let Err(e) = self.set(id, p)
        {
            log::warn!("could not copy a saved password: {e}");
        }
        Ok(old)
    }

    fn set(&self, id: &Uuid, password: &str) -> Result<(), String> {
        entry(SERVICE, id)?.set_password(password).map_err(|e| e.to_string())
    }

    /// Also deletes the old copy: a password the user removed must not come back.
    fn delete(&self, id: &Uuid) -> Result<(), String> {
        for service in [SERVICE, OLD_NAME] {
            match entry(service, id)?.delete_credential() {
                Ok(()) | Err(keyring_core::Error::NoEntry) => {}
                Err(e) => return Err(e.to_string()),
            }
        }
        Ok(())
    }

    fn saved_in(&self) -> Option<&'static str> {
        Some(if cfg!(windows) {
            "Windows Credential Manager"
        } else {
            "the system keyring"
        })
    }
}

/// In-memory store: used by tests, and as the fallback when the OS store is unavailable
/// (passwords then last only for the session).
#[derive(Debug, Default)]
pub struct MemorySecrets(Mutex<HashMap<Uuid, String>>);

impl SecretStore for MemorySecrets {
    fn get(&self, id: &Uuid) -> Result<Option<String>, String> {
        Ok(self.0.lock().map_err(|e| e.to_string())?.get(id).cloned())
    }

    fn set(&self, id: &Uuid, password: &str) -> Result<(), String> {
        self.0
            .lock()
            .map_err(|e| e.to_string())?
            .insert(*id, password.to_string());
        Ok(())
    }

    fn delete(&self, id: &Uuid) -> Result<(), String> {
        self.0.lock().map_err(|e| e.to_string())?.remove(id);
        Ok(())
    }

    fn saved_in(&self) -> Option<&'static str> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_store_round_trip() {
        let s = MemorySecrets::default();
        let id = Uuid::new_v4();
        assert_eq!(s.get(&id), Ok(None));
        assert!(s.set(&id, "pw").is_ok());
        assert_eq!(s.get(&id), Ok(Some("pw".into())));
        assert!(s.delete(&id).is_ok());
        assert_eq!(s.get(&id), Ok(None));
    }

    /// Touches the real credential store (creates and removes one entry). On Linux that needs a
    /// running, unlocked keyring: `packaging/linux/test-keyring.sh` starts a private one.
    #[test]
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    #[cfg_attr(
        target_os = "linux",
        ignore = "needs a Secret Service; run packaging/linux/test-keyring.sh"
    )]
    fn os_keyring_round_trip() {
        let s = OsKeyring;
        let id = Uuid::new_v4();
        assert!(s.set(&id, "secret-ü").is_ok());
        assert_eq!(s.get(&id), Ok(Some("secret-ü".into())));
        assert!(s.delete(&id).is_ok());
        assert_eq!(s.get(&id), Ok(None));
    }

    #[test]
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    #[cfg_attr(
        target_os = "linux",
        ignore = "needs a Secret Service; run packaging/linux/test-keyring.sh"
    )]
    fn passwords_saved_under_the_old_name_are_found_and_deleted() {
        let s = OsKeyring;
        let id = Uuid::new_v4();
        assert!(entry(OLD_NAME, &id).is_ok_and(|e| e.set_password("old").is_ok()));
        assert_eq!(s.get(&id), Ok(Some("old".into())));
        assert_eq!(read(SERVICE, &id), Ok(Some("old".into())), "copied");
        assert_eq!(read(OLD_NAME, &id), Ok(Some("old".into())), "the original stays");
        assert!(s.set(&id, "new").is_ok());
        assert_eq!(s.get(&id), Ok(Some("new".into())), "the new one wins");
        assert!(s.delete(&id).is_ok());
        assert_eq!(s.get(&id), Ok(None));
    }
}
