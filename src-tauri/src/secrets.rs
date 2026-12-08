//! The system keychain (Windows Credential Manager, macOS Keychain, Secret Service on Linux): read, write and forget
//! a value by name. Which settings are secrets, and moving them in and out of a configuration, is `vault`'s job.

use std::cell::RefCell;
use std::collections::HashMap;

use anyhow::Result;

/// Keychain service name. Side-by-side development instances (NOD_CONFIG_DIR set) get their own namespace so
/// they never read or overwrite the real installation's secrets.
fn service() -> String {
    match std::env::var("NOD_CONFIG_DIR") {
        Ok(d) if !d.is_empty() => {
            use sha2::{Digest, Sha256};
            let h = Sha256::digest(d.as_bytes());
            format!(
                "nod-dev-{}",
                h.iter()
                    .take(4)
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>()
            )
        }
        _ => "nod".into(),
    }
}

thread_local! {
    /// Tests use an in-memory keychain instead of the real one.
    static FAKE: RefCell<Option<HashMap<String, String>>> = const { RefCell::new(None) };
}

#[cfg(test)]
pub fn fake_put(name: &str, value: &str) {
    FAKE.with(|f| {
        if let Some(m) = f.borrow_mut().as_mut() {
            m.insert(name.to_string(), value.to_string());
        }
    });
}

#[cfg(test)]
pub fn use_fake() {
    FAKE.with(|f| *f.borrow_mut() = Some(HashMap::new()));
}

/// Tests use the in-memory keychain on this thread: nothing may touch real files or the real keychain.
pub fn is_fake() -> bool {
    FAKE.with(|f| f.borrow().is_some())
}

pub fn get(name: &str) -> Option<String> {
    if let Some(v) = FAKE.with(|f| f.borrow().as_ref().map(|m| m.get(name).cloned())) {
        return v;
    }
    keyring::Entry::new(&service(), name)
        .ok()?
        .get_password()
        .ok()
        .filter(|s| !s.is_empty())
}

pub fn set(name: &str, value: &str) -> Result<()> {
    let faked = FAKE.with(|f| {
        f.borrow_mut().as_mut().map(|m| {
            m.insert(name.to_string(), value.to_string());
        })
    });
    if faked.is_some() {
        return Ok(());
    }
    keyring::Entry::new(&service(), name)?.set_password(value)?;
    Ok(())
}

pub fn forget(name: &str) {
    let faked = FAKE.with(|f| f.borrow_mut().as_mut().map(|m| m.remove(name)));
    if faked.is_some() {
        return;
    }
    if let Ok(e) = keyring::Entry::new(&service(), name) {
        let _ = e.delete_credential();
    }
}

/// A value kept only in the keychain (not mirrored from a config field), e.g. GitHub sign-in tokens.
pub fn get_value(name: &str) -> Option<String> {
    get(name)
}

pub fn set_value(name: &str, value: &str) -> Result<()> {
    set(name, value)
}

pub fn forget_value(name: &str) {
    forget(name)
}

/// Copy the value called `name` from another keychain service (the app's previous name) into this one, unless one is
/// already stored here. Returns whether it was copied.
pub fn copy_value_from(old_service: &str, name: &str) -> bool {
    if get(name).is_some() {
        return false;
    }
    let old = FAKE
        .with(|f| {
            f.borrow()
                .as_ref()
                .map(|m| m.get(&format!("{old_service}/{name}")).cloned())
        })
        .unwrap_or_else(|| {
            keyring::Entry::new(old_service, name)
                .ok()
                .and_then(|e| e.get_password().ok())
        })
        .filter(|s| !s.is_empty());
    old.is_some_and(|v| set(name, &v).is_ok())
}
