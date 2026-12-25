//! Mixyard (#184): the revision of what a client decides on: the profile, and which device has
//! which node id. The engine's own loop counts it, between the messages it handles, so that no
//! change can come between the comparison with a command's revision and the command.

use enum_map::EnumMap;
use pipeweaver_ipc::commands::PhysicalDevice;
use pipeweaver_profile::Profile;
use pipeweaver_shared::DeviceType;
use serde_json::Value;
use std::sync::atomic::{AtomicU64, Ordering};

/// Counted over every engine of this daemon: one started again never repeats a number.
static LAST: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
pub(crate) struct Revision {
    number: u64,
    seen: Option<(Value, Vec<Device>)>,
}

/// A device as commands name it (its node id), and what tells it from the next with that id.
type Device = (DeviceType, u32, u32, Option<String>, bool);

impl Revision {
    /// The revision of this profile and these devices: a new one if they are not the last seen.
    pub(crate) fn of(
        &mut self,
        profile: &Profile,
        devices: &EnumMap<DeviceType, Vec<PhysicalDevice>>,
    ) -> u64 {
        let devices = devices.iter().flat_map(|(direction, list)| {
            list.iter()
                .map(move |d| (direction, d.node_id, d.serial, d.name.clone(), d.is_usable))
        });
        // As JSON values, where the order in the profile's maps does not count.
        let profile = serde_json::to_value(profile).unwrap_or_default();
        let now = Some((profile, devices.collect()));
        if self.seen != now {
            self.seen = now;
            self.number = LAST.fetch_add(1, Ordering::Relaxed) + 1;
        }
        self.number
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_change_of_the_profile_or_of_a_device_is_a_new_revision() {
        let (mut revision, mut profile) = (Revision::default(), Profile::default());
        let mut devices = EnumMap::<DeviceType, Vec<PhysicalDevice>>::default();
        let first = revision.of(&profile, &devices);
        assert_eq!(revision.of(&profile, &devices), first);

        profile.audio_node_quantum = Some(pipeweaver_shared::Quantum::Quantum256);
        let second = revision.of(&profile, &devices);
        assert!(second > first);

        devices[DeviceType::Target].push(PhysicalDevice {
            node_id: 40,
            serial: 100,
            ..PhysicalDevice::default()
        });
        let third = revision.of(&profile, &devices);
        assert!(third > second);

        // Its volume is not part of what a command names.
        devices[DeviceType::Target][0].volume = 30;
        assert_eq!(revision.of(&profile, &devices), third);

        // Another device took over the node id.
        devices[DeviceType::Target][0].serial = 101;
        let fourth = revision.of(&profile, &devices);
        assert!(fourth > third);

        // The next engine of this daemon, with the same state.
        assert!(Revision::default().of(&profile, &devices) > fourth);
    }
}
