//! Device passwords live in Windows Credential Manager, keyed by device id.

const SERVICE: &str = "mt-overseer";

fn entry(device_id: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new(SERVICE, device_id).map_err(|e| e.to_string())
}

pub fn set_password(device_id: &str, password: &str) -> Result<(), String> {
    entry(device_id)?
        .set_password(password)
        .map_err(|e| e.to_string())
}

/// `Ok(None)` when no password has been stored for this device.
pub fn get_password(device_id: &str) -> Result<Option<String>, String> {
    match entry(device_id)?.get_password() {
        Ok(p) => Ok(Some(p)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

pub fn delete_password(device_id: &str) {
    if let Ok(e) = entry(device_id) {
        let _ = e.delete_credential();
    }
}

/// Credential Manager key of the Basic tab's preset user password.
pub const BASIC_USER_KEY: &str = "basic-preset-user";
