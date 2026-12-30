use crate::Profile;

impl Profile {
    /// Mixyard: drop every attachment to a real (non-Mixyard) device (physical sources and
    /// targets, and virtual targets linked to a real sink) and every application assignment
    /// from before users made any (their own are `application_routes` and stay).
    /// Called when the daemon starts, so that no strip has a real device then. What the user
    /// allowed stays in `known_devices` (`known.rs`), which allows nothing by itself: the daemon
    /// asks before it uses those devices again, or takes the ones the user wants at every start.
    pub fn forget_session_choices(&mut self) {
        for dev in &mut self.devices.sources.physical_devices {
            dev.attached_devices.clear();
            dev.attached_port_maps.clear();
        }
        for dev in &mut self.devices.targets.physical_devices {
            dev.attached_devices.clear();
            dev.attached_port_maps.clear();
        }
        for dev in &mut self.devices.targets.virtual_devices {
            dev.attached_devices.clear();
            dev.attached_port_maps.clear();
        }
        for mapping in self.application_mapping.values_mut() {
            mapping.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::Profile;
    use pipeweaver_shared::DeviceType;
    use std::collections::HashMap;
    use ulid::Ulid;

    #[test]
    fn a_new_session_moves_only_applications_the_user_chose() {
        let mut profile = Profile::base_settings();
        profile.application_mapping[DeviceType::Source].insert(
            "firefox".into(),
            HashMap::from([("Firefox".into(), Ulid::generate())]),
        );
        let own = HashMap::from([(
            "obs".into(),
            HashMap::from([("OBS".into(), Ulid::generate())]),
        )]);
        profile.application_routes[DeviceType::Target] = own.clone();
        profile.forget_session_choices();
        assert_eq!(profile.application_routes[DeviceType::Target], own);
        for mapping in profile.application_mapping.values() {
            assert!(mapping.is_empty());
        }
    }
}
