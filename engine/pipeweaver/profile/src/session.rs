use crate::Profile;

impl Profile {
    /// Mixyard: drop every attachment to a real (non-Mixyard) device: physical sources and
    /// targets, and virtual targets linked to a real sink. Called when a profile is loaded, so
    /// such links only exist after the user attached them in the running session.
    pub fn forget_device_attachments(&mut self) {
        for dev in &mut self.devices.sources.physical_devices {
            dev.attached_devices.clear();
        }
        for dev in &mut self.devices.targets.physical_devices {
            dev.attached_devices.clear();
        }
        for dev in &mut self.devices.targets.virtual_devices {
            dev.attached_devices.clear();
        }
    }
}
