//! Telling machines apart.

use sha2::{Digest, Sha256};

/// Identifies this machine among others, or `None` where the system has no
/// identity of its own. A hash, so what is told to others is not the
/// identifier other software uses.
pub fn id() -> Option<String> {
    let id = system_id()?;
    let id = id.trim();
    if id.is_empty() {
        return None;
    }
    let hash = Sha256::new()
        .chain_update("localrouter machine ")
        .chain_update(id)
        .finalize();
    Some(format!("{hash:x}"))
}

#[cfg(target_os = "macos")]
fn system_id() -> Option<String> {
    let mut id = [0u8; 16];
    let wait = libc::timespec {
        tv_sec: 1,
        tv_nsec: 0,
    };
    // SAFETY: both pointers are valid for the call, and `id` has the 16 bytes
    // of a `uuid_t`.
    let failed = unsafe { libc::gethostuuid(id.as_mut_ptr(), &wait) } != 0;
    (!failed).then(|| id.iter().map(|byte| format!("{byte:02x}")).collect())
}

#[cfg(target_os = "linux")]
fn system_id() -> Option<String> {
    ["/etc/machine-id", "/var/lib/dbus/machine-id"]
        .iter()
        .find_map(|path| std::fs::read_to_string(path).ok())
}

#[cfg(windows)]
fn system_id() -> Option<String> {
    use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY};
    winreg::RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey_with_flags(
            "SOFTWARE\\Microsoft\\Cryptography",
            KEY_READ | KEY_WOW64_64KEY,
        )
        .ok()?
        .get_value("MachineGuid")
        .ok()
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn system_id() -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn it_is_stable_and_not_the_systems_own() {
        let id = super::id();
        assert_eq!(id, super::id());
        if let Some(id) = id {
            assert_eq!(id.len(), 64);
            assert_ne!(Some(id), super::system_id());
        }
    }
}
