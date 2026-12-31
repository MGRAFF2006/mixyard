//! Mixyard: which computer this is, for the devices that come back by themselves after a start
//! (`known_devices` in the profile). A profile that was copied to another computer must not open
//! that one's microphone.

use sha1::{Digest, Sha1};
use std::fs;

const FILES: [&str; 2] = ["/etc/machine-id", "/var/lib/dbus/machine-id"];

/// A mark that is the same at every start of this computer; none if it has no id. It is not the id
/// itself, which programs should keep to themselves (machine-id(5)).
pub fn mark() -> Option<String> {
    // Test only: the audio suite plays another computer.
    #[cfg(feature = "fault-injection")]
    if let Some(file) = std::env::var_os("MIXYARD_FAULT_MACHINE_ID") {
        return fs::read_to_string(file).ok().and_then(|id| mark_of(&id));
    }
    let ids = FILES
        .iter()
        .filter_map(|file| fs::read_to_string(file).ok());
    ids.filter_map(|id| mark_of(&id)).next()
}

fn mark_of(id: &str) -> Option<String> {
    let id = id.trim();
    let valid = id.len() == 32 && id.chars().all(|c| c.is_ascii_hexdigit());
    if !valid || id.chars().all(|c| c == '0') {
        return None; // "uninitialized", say
    }
    let hash = Sha1::digest(format!("mixyard known devices {id}"));
    Some(hash.iter().map(|byte| format!("{byte:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::mark_of;

    #[test]
    fn a_mark_tells_computers_apart_and_does_not_show_the_id() {
        let id = "0123456789abcdef0123456789abcdef";
        let mark = mark_of(&format!("{id}\n")).unwrap();
        assert_eq!(mark_of(id), Some(mark.clone()));
        assert!(!mark.contains(id));
        assert_ne!(
            mark_of("0123456789abcdef0123456789abcdee"),
            Some(mark.clone())
        );
        for none in ["", "uninitialized", &"0".repeat(32), &id[1..]] {
            assert_eq!(mark_of(none), None, "{none}");
        }
    }
}
