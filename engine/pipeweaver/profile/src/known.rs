//! Mixyard: which real devices the user allowed, so that they can come back after a start.
//!
//! The session's own choices (attachments, consent, arming) end with the daemon, as before
//! (`session.rs`). What stays is this list: for each device the user allowed, where it was attached
//! and what tells it from any other device. It allows nothing by itself. The daemon (`known.rs`
//! there) offers these devices again, and takes one without asking only if the user wants that
//! ([`KnownDevice::at_start`]) and it is for certain the same one ([`Likeness::Same`]).
//!
//! A USB device is told from another of its kind only by the serial number in its hardware, and many
//! have none. An output without one still comes back at the same port; a microphone does not, as
//! listening to the wrong one cannot be taken back ([`KnownDevices::why_unsure`]).
//!
//! What the user does, and what it means here:
//!
//! - allows a microphone or arms an output that a strip lists: it is known from then on. An output
//!   comes back by itself unless the user says no, a microphone only if the user says yes.
//! - revokes or disarms: it is not known any more. An output that was not to come back by itself
//!   keeps that choice for the next time it is armed.
//! - detaches it, or removes the strip: it is forgotten there, and altogether once no strip is left.
//! - unplugs it: nothing changes.

use crate::Profile;
use pipeweaver_shared::{DeviceHardware, DeviceType};
use serde::{Deserialize, Serialize};
use ulid::Ulid;

/// The devices the user allowed, and the computer it was on.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownDevices {
    /// A mark of the computer. The built-in microphone of another one can have the same name and
    /// place. None: it cannot be told, so nothing comes back by itself.
    #[serde(default)]
    pub machine: Option<String>,
    #[serde(default)]
    pub list: Vec<KnownDevice>,
}

/// At most one for each direction and node name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownDevice {
    /// `Source`: a microphone. `Target`: an output.
    pub direction: DeviceType,
    /// Its `node.name`.
    pub name: String,
    pub description: Option<String>,
    /// None: PipeWire said nothing that tells it from another device.
    pub identity: Option<HardwareIdentity>,
    /// The strips it was attached to.
    pub strips: Vec<Ulid>,
    /// Allowed when it was last there. False only for an output the user disarmed that was not to
    /// come back by itself: that choice stays, the device is not offered.
    pub allowed: bool,
    /// "Allow at every start".
    pub at_start: bool,
}

/// What tells a device from every other one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HardwareIdentity {
    /// Its address.
    Bluetooth(String),
    /// Where it is plugged in or built in, and what it says it is.
    Wired {
        place: String,
        vendor: Option<String>,
        product: Option<String>,
        /// udev's, which can be there without `usb_serial`.
        serial: Option<String>,
        /// The one in the hardware.
        #[serde(default)]
        usb_serial: Option<String>,
    },
}

/// Whether a device is the known one.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum Likeness {
    Same,
    /// It may be: at another USB port (or a second one of its kind), without an identity, or a USB
    /// microphone without a serial number.
    Unsure,
    /// It is other hardware.
    Different,
}

impl HardwareIdentity {
    pub fn of(hardware: &DeviceHardware) -> Option<Self> {
        if let Some(address) = &hardware.bluetooth_address {
            let bytes: Vec<&str> = address.split(':').collect();
            let is_byte = |b: &&str| b.len() == 2 && b.chars().all(|c| c.is_ascii_hexdigit());
            let known = bytes.len() == 6 && bytes.iter().all(is_byte);
            return (known && bytes.iter().any(|b| *b != "00"))
                .then(|| Self::Bluetooth(address.to_ascii_uppercase()));
        }
        let (place, usb) = place(hardware.sysfs_path.as_deref()?)?;
        // Anything can be plugged into a USB port, so it has to say what it is.
        if usb && (hardware.vendor_id.is_none() || hardware.product_id.is_none()) {
            return None;
        }
        Some(Self::Wired {
            place,
            vendor: hardware.vendor_id.clone(),
            product: hardware.product_id.clone(),
            serial: hardware.serial.clone(),
            usb_serial: hardware.usb_serial.clone().filter(|_| usb),
        })
    }

    fn is_usb(&self) -> bool {
        matches!(self, Self::Wired { place, .. } if place.split('/').any(|part| part == "usb"))
    }
}

/// Where in sysfs a sound card is, without what can change from one start to the next (its number,
/// and that of the USB bus), and whether it is a USB device.
fn place(path: &str) -> Option<(String, bool)> {
    let (at, _card) = path.split_once("/sound/card")?;
    let at = at.strip_prefix("/sys").unwrap_or(at);
    if !at.starts_with("/devices/") {
        return None;
    }
    let digits = |text: &str| !text.is_empty() && text.chars().all(|c| c.is_ascii_digit());
    let mut usb = false;
    let parts: Vec<&str> = (at.split('/'))
        .map(|part| {
            if part.strip_prefix("usb").is_some_and(digits) {
                usb = true;
                return "usb";
            }
            match part.split_once('-') {
                Some((bus, port)) if usb && digits(bus) => port,
                _ => part,
            }
        })
        .collect();
    Some((parts.join("/"), usb))
}

impl KnownDevice {
    pub fn is(&self, direction: DeviceType, name: &str) -> bool {
        self.direction == direction && self.name == name
    }

    /// The computer's own sound card: its microphone or speakers and its jack can be one device,
    /// between which the desktop switches. (Not a screen's speakers, which have no jack.)
    pub fn is_built_in(&self) -> bool {
        matches!(&self.identity, Some(identity @ HardwareIdentity::Wired { .. }) if !identity.is_usb())
            && !self.name.to_ascii_lowercase().contains("hdmi")
    }

    /// Why it cannot be told from every other device; none if it can.
    fn why_unsure(&self) -> Option<&'static str> {
        match &self.identity {
            None => Some(
                "it says nothing that sets it apart, so it cannot be told from another of its kind",
            ),
            Some(HardwareIdentity::Wired {
                usb_serial: None, ..
            }) if self.direction == DeviceType::Source
                && self.identity.as_ref().is_some_and(HardwareIdentity::is_usb) =>
            {
                Some("it has no serial number, so it cannot be told from another of its kind")
            }
            _ => None,
        }
    }

    /// Whether a device of its name with this identity is the known one.
    pub fn likeness(&self, now: Option<&HardwareIdentity>) -> Likeness {
        use HardwareIdentity::*;
        let differ = |a: &Option<String>, b: &Option<String>| a.is_some() && b.is_some() && a != b;
        match (self.identity.as_ref(), now) {
            (Some(known), Some(now)) if known == now => match self.why_unsure() {
                None => Likeness::Same,
                Some(_) => Likeness::Unsure,
            },
            (Some(Bluetooth(_)), Some(_)) | (Some(_), Some(Bluetooth(_))) => Likeness::Different,
            (
                Some(Wired {
                    vendor,
                    product,
                    serial,
                    usb_serial,
                    ..
                }),
                Some(Wired {
                    vendor: v,
                    product: p,
                    serial: s,
                    usb_serial: u,
                    ..
                }),
            ) if differ(vendor, v)
                || differ(product, p)
                || differ(serial, s)
                || differ(usb_serial, u) =>
            {
                Likeness::Different
            }
            _ => Likeness::Unsure,
        }
    }
}

impl KnownDevices {
    pub fn get(&self, direction: DeviceType, name: &str) -> Option<&KnownDevice> {
        self.list.iter().find(|known| known.is(direction, name))
    }

    /// Why this one cannot come back without asking, in the user's words; none if it can.
    pub fn why_unsure(&self, known: &KnownDevice) -> Option<&'static str> {
        match self.machine {
            None => {
                Some("this computer has no id of its own, so it could be another computer's device")
            }
            Some(_) => known.why_unsure(),
        }
    }

    /// Those that come back without asking.
    pub fn by_themselves(&self) -> impl Iterator<Item = &KnownDevice> {
        (self.list.iter())
            .filter(|known| known.allowed && known.at_start && self.why_unsure(known).is_none())
    }
}

impl Profile {
    /// Called when the daemon starts. `machine` is the mark of this computer: what was allowed on
    /// another one is forgotten. So is every device the file lists twice: which entry holds what the
    /// user last said is not known. Says which.
    pub fn start_known_devices(&mut self, machine: Option<String>) -> Vec<String> {
        if self.known_devices.machine != machine {
            self.known_devices = KnownDevices {
                machine,
                list: vec![],
            };
        }
        let mut twice: Vec<(DeviceType, String)> = vec![];
        let list = &self.known_devices.list;
        for (index, known) in list.iter().enumerate() {
            let key = (known.direction, known.name.clone());
            if !twice.contains(&key) && list[..index].iter().any(|k| k.is(key.0, &key.1)) {
                twice.push(key);
            }
        }
        for (direction, name) in &twice {
            self.device_forgotten(*direction, name);
        }
        self.known_strips_gone();
        (twice.iter())
            .map(|(_, name)| format!("{name:?} was listed twice as a device you allowed, so it was forgotten: attach and allow it again"))
            .collect()
    }

    /// The strips of this direction with the names of their devices.
    fn strips_with_devices(
        &self,
        direction: DeviceType,
    ) -> impl Iterator<Item = (Ulid, &[crate::PhysicalDeviceDescriptor])> {
        let (sources, targets) = (&self.devices.sources, &self.devices.targets);
        let is_source = direction == DeviceType::Source;
        let sources = (sources.physical_devices.iter())
            .map(|d| (d.description.id, d.attached_devices.as_slice()));
        let physical = (targets.physical_devices.iter())
            .map(|d| (d.description.id, d.attached_devices.as_slice()));
        let virtuals = (targets.virtual_devices.iter())
            .map(|d| (d.description.id, d.attached_devices.as_slice()));
        (sources.filter(move |_| is_source))
            .chain(physical.chain(virtuals).filter(move |_| !is_source))
    }

    /// Whether a strip lists the device.
    pub fn strip_lists(&self, strip: Ulid, direction: DeviceType, name: &str) -> bool {
        (self.strips_with_devices(direction)).any(|(id, devices)| {
            id == strip && devices.iter().any(|d| d.name.as_deref() == Some(name))
        })
    }

    /// The names of a strip's devices, in its order.
    pub fn attached_names(&self, strip: Ulid) -> Vec<Option<String>> {
        let mut strips = (self.strips_with_devices(DeviceType::Source))
            .chain(self.strips_with_devices(DeviceType::Target));
        let devices = strips.find(|(id, _)| *id == strip);
        devices.map_or(vec![], |(_, devices)| {
            devices.iter().map(|device| device.name.clone()).collect()
        })
    }

    /// The user allowed this device, or attached one that is allowed.
    pub fn device_used(
        &mut self,
        direction: DeviceType,
        name: &str,
        description: Option<String>,
        identity: Option<HardwareIdentity>,
    ) {
        let strips: Vec<Ulid> = (self.strips_with_devices(direction))
            .filter(|(_, devices)| devices.iter().any(|d| d.name.as_deref() == Some(name)))
            .map(|(id, _)| id)
            .collect();
        if strips.is_empty() {
            return;
        }
        let output = direction == DeviceType::Target;
        let at_start = match self.known_devices.get(direction, name) {
            None => output,
            Some(known) if known.likeness(identity.as_ref()) == Likeness::Same => known.at_start,
            // The user's yes was for another microphone. A no to an output stays one.
            Some(known) => output && known.at_start,
        };
        self.device_forgotten(direction, name);
        self.known_devices.list.push(KnownDevice {
            direction,
            name: name.into(),
            description,
            identity,
            strips,
            allowed: true,
            at_start,
        });
    }

    /// The user revoked or disarmed this device.
    pub fn device_refused(&mut self, direction: DeviceType, name: &str) {
        self.known_devices.list.retain_mut(|known| {
            if !known.is(direction, name) {
                return true;
            }
            known.allowed = false;
            direction == DeviceType::Target && !known.at_start
        });
    }

    /// The device does not belong to this strip any more.
    pub fn device_detached(&mut self, direction: DeviceType, name: &str, strip: Ulid) {
        for known in &mut self.known_devices.list {
            if known.is(direction, name) {
                known.strips.retain(|id| *id != strip);
            }
        }
        self.known_strips_gone();
    }

    pub fn device_forgotten(&mut self, direction: DeviceType, name: &str) {
        (self.known_devices.list).retain(|known| !known.is(direction, name));
    }

    /// Forgets what belonged only to strips that are gone.
    pub fn known_strips_gone(&mut self) {
        let mut list = std::mem::take(&mut self.known_devices.list);
        for known in &mut list {
            let there: Vec<Ulid> = (self.strips_with_devices(known.direction))
                .map(|(id, _)| id)
                .collect();
            known.strips.retain(|id| there.contains(id));
        }
        list.retain(|known| !known.strips.is_empty());
        self.known_devices.list = list;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PhysicalDeviceDescriptor, PhysicalSourceDevice, PhysicalTargetDevice};
    use DeviceType::{Source, Target};

    const HEADSET: &str = "alsa_output.usb-headset";
    const MIC: &str = "alsa_input.usb-mic";

    fn usb(bus: u8, port: &str, card: u8, product: &str, serial: Option<&str>) -> DeviceHardware {
        let pci = "/devices/pci0000:00/0000:00:14.0";
        DeviceHardware {
            sysfs_path: Some(format!(
                "{pci}/usb{bus}/{bus}-{port}/{bus}-{port}:1.0/sound/card{card}"
            )),
            vendor_id: Some("0x0d8c".into()),
            product_id: Some(product.into()),
            // As udev makes it: always there.
            serial: Some(format!("C-Media_USB_Audio_{}", serial.unwrap_or_default())),
            usb_serial: serial.map(Into::into),
            ..DeviceHardware::default()
        }
    }

    fn bluetooth(address: &str) -> DeviceHardware {
        DeviceHardware {
            bluetooth_address: Some(address.into()),
            ..DeviceHardware::default()
        }
    }

    fn onboard(path: &str) -> DeviceHardware {
        DeviceHardware {
            sysfs_path: Some(path.into()),
            ..DeviceHardware::default()
        }
    }

    fn compare(known: &DeviceHardware, now: &DeviceHardware) -> Likeness {
        compare_as(Target, known, now)
    }

    fn compare_as(direction: DeviceType, known: &DeviceHardware, now: &DeviceHardware) -> Likeness {
        let known = KnownDevice {
            direction,
            name: HEADSET.into(),
            description: None,
            identity: HardwareIdentity::of(known),
            strips: vec![],
            allowed: true,
            at_start: true,
        };
        known.likeness(HardwareIdentity::of(now).as_ref())
    }

    #[test]
    fn a_usb_device_is_the_same_only_at_its_port_with_its_ids() {
        let known = usb(1, "4", 1, "0x0014", Some("C-Media_A1"));
        assert_eq!(compare(&known, &known.clone()), Likeness::Same);
        // The kernel counts cards and buses anew at each start.
        let renumbered = usb(3, "4", 2, "0x0014", Some("C-Media_A1"));
        assert_eq!(compare(&known, &renumbered), Likeness::Same);

        let other_port = usb(1, "4.2", 1, "0x0014", Some("C-Media_A1"));
        assert_eq!(compare(&known, &other_port), Likeness::Unsure);
        let other_serial = usb(1, "4", 1, "0x0014", Some("C-Media_B2"));
        assert_eq!(compare(&known, &other_serial), Likeness::Different);
        let other_model = usb(1, "4", 1, "0x0099", None);
        assert_eq!(compare(&known, &other_model), Likeness::Different);
        let mut no_serial = known.clone();
        no_serial.usb_serial = None;
        assert_eq!(compare(&known, &no_serial), Likeness::Unsure);
        assert_eq!(
            compare(&known, &bluetooth("80:C3:BA:00:00:01")),
            Likeness::Different
        );
    }

    #[test]
    fn without_a_serial_number_an_output_is_told_by_its_port_and_a_microphone_never() {
        let known = usb(1, "4", 1, "0x0014", None);
        assert!(known.serial.is_some(), "udev's own is no serial number");
        let twin = usb(1, "5", 2, "0x0014", None);
        assert_eq!(compare(&known, &known.clone()), Likeness::Same);
        assert_eq!(compare(&known, &twin), Likeness::Unsure);
        // A twin of the microphone in its port looks exactly like it.
        assert_eq!(compare_as(Source, &known, &known.clone()), Likeness::Unsure);
        assert_eq!(compare_as(Source, &known, &twin), Likeness::Unsure);
        let numbered = usb(1, "4", 1, "0x0014", Some("A1"));
        assert_eq!(
            compare_as(Source, &numbered, &numbered.clone()),
            Likeness::Same
        );
    }

    #[test]
    fn a_microphone_without_a_serial_number_never_comes_back_by_itself() {
        let (mut profile, ..) = profile();
        let nameless = HardwareIdentity::of(&usb(1, "5", 1, "0x0014", None));
        profile.device_used(Source, MIC, None, nameless.clone());
        // Even if the file says so.
        at_start(&mut profile, MIC, true);
        assert!(by_themselves(&profile).is_empty());
        let known = &profile.known_devices;
        let why = known.why_unsure(known.get(Source, MIC).unwrap()).unwrap();
        assert!(why.contains("no serial number"), "{why}");
        profile.device_used(Target, HEADSET, None, nameless);
        assert_eq!(by_themselves(&profile), [HEADSET]);
    }

    #[test]
    fn a_device_the_file_lists_twice_is_forgotten() {
        let (mut profile, ..) = profile();
        profile.device_used(Source, MIC, None, identity("5"));
        profile.device_used(Target, HEADSET, None, identity("4"));
        let mut other = profile.known_devices.get(Target, HEADSET).unwrap().clone();
        other.at_start = false;
        profile.known_devices.list.extend([other.clone(), other]);
        let notes = profile.start_known_devices(Some("here".into()));
        assert_eq!(notes.len(), 1);
        assert!(notes[0].contains(HEADSET));
        assert!(profile.known_devices.get(Target, HEADSET).is_none());
        assert!(profile.known_devices.get(Source, MIC).is_some());
    }

    #[test]
    fn a_bluetooth_device_is_told_by_its_address() {
        let known = bluetooth("80:c3:ba:00:00:0a");
        assert_eq!(
            compare(&known, &bluetooth("80:C3:BA:00:00:0A")),
            Likeness::Same
        );
        assert_eq!(
            compare(&known, &bluetooth("80:C3:BA:00:00:0B")),
            Likeness::Different
        );
        for useless in [
            "",
            "00:00:00:00:00:00",
            "80:C3:BA:00:00",
            "not:an:ad:dr:es:s!",
        ] {
            assert_eq!(HardwareIdentity::of(&bluetooth(useless)), None, "{useless}");
        }
    }

    #[test]
    fn an_onboard_card_is_told_by_its_place() {
        let known = onboard("/devices/pci0000:00/0000:00:1f.3/skl_hda_dsp_generic/sound/card0");
        let renumbered =
            onboard("/devices/pci0000:00/0000:00:1f.3/skl_hda_dsp_generic/sound/card1");
        assert_eq!(compare(&known, &renumbered), Likeness::Same);
        let elsewhere = onboard("/devices/pci0000:00/0000:03:00.1/sound/card0");
        assert_eq!(compare(&known, &elsewhere), Likeness::Unsure);

        // Its microphone too: with it the user allows whatever is in the jack.
        assert_eq!(compare_as(Source, &known, &renumbered), Likeness::Same);
        let device = |name: &str, hardware: &DeviceHardware| KnownDevice {
            direction: Source,
            name: name.into(),
            description: None,
            identity: HardwareIdentity::of(hardware),
            strips: vec![],
            allowed: true,
            at_start: true,
        };
        assert!(device("alsa_input.pci-0000_00_1f.3.analog-stereo", &known).is_built_in());
        assert!(!device("alsa_output.pci-0000_00_1f.3.hdmi-stereo", &known).is_built_in());
        assert!(!device(MIC, &usb(1, "4", 1, "0x0014", None)).is_built_in());
        assert!(!device(MIC, &bluetooth("80:C3:BA:00:00:01")).is_built_in());
    }

    #[test]
    fn what_says_nothing_certain_is_never_the_same() {
        let nothing = DeviceHardware::default();
        assert_eq!(compare(&nothing, &nothing), Likeness::Unsure);
        // A USB port alone: something else may be plugged in there.
        let mut unnamed = usb(1, "4", 1, "0x0014", None);
        unnamed.vendor_id = None;
        assert_eq!(HardwareIdentity::of(&unnamed), None);
        assert_eq!(HardwareIdentity::of(&onboard("/devices/virtual/x")), None);
        assert_eq!(HardwareIdentity::of(&onboard("card0")), None);
    }

    /// A microphone strip and two outputs, all with their device.
    fn profile() -> (Profile, Ulid, Ulid, Ulid) {
        let mut profile = Profile::base_settings();
        profile.start_known_devices(Some("here".into()));
        let device = |name: &str| {
            vec![PhysicalDeviceDescriptor {
                name: Some(name.into()),
                description: None,
            }]
        };
        let mut mic = PhysicalSourceDevice {
            attached_devices: device(MIC),
            ..PhysicalSourceDevice::default()
        };
        mic.description.id = Ulid::generate();
        let mut outputs = [(); 2].map(|()| PhysicalTargetDevice {
            attached_devices: device(HEADSET),
            ..PhysicalTargetDevice::default()
        });
        for output in &mut outputs {
            output.description.id = Ulid::generate();
        }
        let ids = (
            mic.description.id,
            outputs[0].description.id,
            outputs[1].description.id,
        );
        profile.devices.sources.physical_devices.push(mic);
        profile.devices.targets.physical_devices.extend(outputs);
        (profile, ids.0, ids.1, ids.2)
    }

    fn identity(port: &str) -> Option<HardwareIdentity> {
        HardwareIdentity::of(&usb(1, port, 1, "0x0014", Some("A1")))
    }

    fn by_themselves(profile: &Profile) -> Vec<&str> {
        let known = profile.known_devices.by_themselves();
        known.map(|known| known.name.as_str()).collect()
    }

    fn at_start(profile: &mut Profile, name: &str, on: bool) {
        let list = &mut profile.known_devices.list;
        let known = list.iter_mut().find(|known| known.name == name);
        known.unwrap().at_start = on;
    }

    #[test]
    fn an_output_comes_back_by_itself_and_a_microphone_only_when_told() {
        let (mut profile, _, one, two) = profile();
        assert!(by_themselves(&profile).is_empty());
        profile.device_used(Target, HEADSET, None, identity("4"));
        profile.device_used(Source, MIC, None, identity("5"));
        assert_eq!(by_themselves(&profile), [HEADSET]);
        let headset = profile.known_devices.get(Target, HEADSET).unwrap();
        assert_eq!(headset.strips, [one, two]);
        assert!(profile.known_devices.get(Source, HEADSET).is_none());

        at_start(&mut profile, MIC, true);
        assert_eq!(by_themselves(&profile), [HEADSET, MIC]);
        // Allowed again, as after a click: the choices stay.
        at_start(&mut profile, HEADSET, false);
        profile.device_used(Target, HEADSET, None, identity("4"));
        profile.device_used(Source, MIC, None, identity("5"));
        assert_eq!(by_themselves(&profile), [MIC]);
    }

    #[test]
    fn a_yes_to_one_microphone_is_none_to_the_next_of_its_name() {
        let (mut profile, ..) = profile();
        profile.device_used(Source, MIC, None, identity("5"));
        at_start(&mut profile, MIC, true);
        profile.device_used(Source, MIC, None, identity("6"));
        assert!(by_themselves(&profile).is_empty());
        assert_eq!(profile.known_devices.list.len(), 1);
    }

    #[test]
    fn a_refused_device_does_not_come_back() {
        let (mut profile, ..) = profile();
        for (direction, name) in [(Target, HEADSET), (Source, MIC)] {
            profile.device_used(direction, name, None, identity("4"));
            at_start(&mut profile, name, true);
            profile.device_refused(direction, name);
            assert!(profile.known_devices.get(direction, name).is_none());
            // Allowed anew, it is as the first time.
            profile.device_used(direction, name, None, identity("4"));
        }
        assert_eq!(by_themselves(&profile), [HEADSET]);

        // A no to "at every start" outlasts disarming, and offers nothing.
        at_start(&mut profile, HEADSET, false);
        profile.device_refused(Target, HEADSET);
        assert!(!profile.known_devices.get(Target, HEADSET).unwrap().allowed);
        profile.device_used(Target, HEADSET, None, identity("4"));
        assert!(by_themselves(&profile).is_empty());
    }

    #[test]
    fn a_detached_device_and_one_of_a_removed_strip_are_forgotten() {
        let (mut profile, _, one, two) = profile();
        profile.device_used(Target, HEADSET, None, identity("4"));
        profile.device_detached(Target, HEADSET, one);
        let headset = profile.known_devices.get(Target, HEADSET).unwrap();
        assert_eq!(headset.strips, [two]);
        profile.devices.targets.physical_devices.clear();
        profile.known_strips_gone();
        assert!(profile.known_devices.list.is_empty());
        // Allowed without a strip, there is nothing to bring back.
        profile.device_used(Target, HEADSET, None, identity("4"));
        assert!(profile.known_devices.list.is_empty());
    }

    #[test]
    fn a_start_keeps_the_list_but_not_on_another_computer() {
        let (mut profile, ..) = profile();
        profile.device_used(Target, HEADSET, None, identity("4"));
        let saved = serde_json::to_string(&profile).unwrap();
        let start = |machine: Option<&str>| {
            let mut profile: Profile = serde_json::from_str(&saved).unwrap();
            profile.forget_session_choices();
            profile.start_known_devices(machine.map(Into::into));
            by_themselves(&profile).len()
        };
        assert_eq!(start(Some("here")), 1);
        assert_eq!(start(Some("there")), 0);
        assert_eq!(start(None), 0);
        // Where the computer cannot be told, the device is known but asked for.
        profile.known_devices.machine = None;
        profile.start_known_devices(None);
        assert_eq!(profile.known_devices.list.len(), 1);
        assert!(by_themselves(&profile).is_empty());
    }

    #[test]
    fn a_profile_from_before_allows_nothing() {
        let (profile, ..) = profile();
        let mut old = serde_json::to_value(&profile).unwrap();
        old.as_object_mut().unwrap().remove("known_devices");
        let mut old: Profile = serde_json::from_value(old).unwrap();
        old.forget_session_choices();
        old.start_known_devices(Some("here".into()));
        assert!(old.known_devices.list.is_empty());
    }
}
