use crate::Profile;

impl Profile {
    /// Mixyard: drop every attachment to a real (non-Mixyard) device (physical sources and
    /// targets, and virtual targets linked to a real sink) and every application assignment.
    /// Called when the daemon starts, so real devices are only linked, and application streams
    /// only moved, after the user set that up in the running session.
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
    fn a_new_session_moves_no_application() {
        let mut profile = Profile::base_settings();
        profile.application_mapping[DeviceType::Source].insert(
            "firefox".into(),
            HashMap::from([("Firefox".into(), Ulid::generate())]),
        );
        profile.forget_session_choices();
        for mapping in profile.application_mapping.values() {
            assert!(mapping.is_empty());
        }
    }
}
