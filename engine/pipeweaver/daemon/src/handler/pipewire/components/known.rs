//! Mixyard: brings back the real devices the user allowed before (`known_devices` in the profile,
//! whose rules are in the profile crate's `known.rs`).
//!
//! Every engine start begins without grants (`session.rs`). Then, and whenever a device appears,
//! [`KnownManagement::known_come_back`] takes the devices the user wants at every start, each only
//! if it is for certain the one the user allowed. All others are offered in the status, with why, and
//! come back when the user says so ([`KnownManagement::known_resume`]). Both go the way of a click on
//! "Allow microphone" or "Arm output": attached first, then granted, with that way's safeguards.
//!
//! Only commands change what is known. A grant the engine withdraws by itself (a link that failed,
//! a device that was unplugged) leaves it as it is.

use crate::handler::pipewire::components::matrix::MatrixManagement;
use crate::handler::pipewire::components::node::NodeManagement;
use crate::handler::pipewire::components::physical::PhysicalDevices;
use crate::handler::pipewire::components::session::{Grant, SessionGrants};
use crate::handler::pipewire::manager::PipewireManager;
use anyhow::{Result, anyhow, bail};
use log::{info, warn};
use pipeweaver_ipc::commands::{KnownDeviceState, KnownDeviceStatus};
use pipeweaver_pipewire::DeviceNode;
use pipeweaver_profile::{HardwareIdentity, KnownDevice, Likeness};
use pipeweaver_shared::{DeviceType, NodeType};
use ulid::Ulid;

/// What the user has to allow for a device of this direction.
fn grant(direction: DeviceType) -> Grant {
    match direction {
        DeviceType::Source => Grant::Capture,
        DeviceType::Target => Grant::Playback,
    }
}

pub(crate) trait KnownManagement {
    /// Takes the devices that come back by themselves and are there now. Each appearance of a
    /// device is tried once: one that PipeWire refuses waits for the user.
    async fn known_come_back(&mut self);
    /// The user wants these devices back, each as it was listed when they said so.
    async fn known_resume(&mut self, devices: Vec<(DeviceType, String, Ulid)>) -> Result<()>;
    fn known_set_at_start(&mut self, direction: DeviceType, name: &str, on: bool) -> Result<()>;
    /// Forgets a device that is not in use, for one strip or altogether.
    fn known_forget(
        &mut self,
        direction: DeviceType,
        name: &str,
        strip: Option<Ulid>,
    ) -> Result<()>;
    /// The user allowed the device, or attached it: if it is allowed, it is known from now on.
    fn known_used(&mut self, direction: DeviceType, node_id: u32);
    fn known_status(&self) -> Vec<KnownDeviceStatus>;
    /// The direction of the devices a strip takes.
    fn device_direction(&self, strip: Ulid) -> DeviceType;
}

impl KnownManagement for PipewireManager {
    async fn known_come_back(&mut self) {
        let wanted: Vec<KnownDevice> =
            (self.profile.known_devices.by_themselves().cloned()).collect();
        for known in wanted {
            let (KnownDeviceState::Waiting, Some(node)) = self.known_state(&known) else {
                continue;
            };
            let (node_id, serial) = (node.node_id, node.serial);
            if !self.returned_devices.insert((known.direction, serial)) {
                continue;
            }
            info!("{:?} comes back by itself", known.name);
            // As before a user's click (`handle_command`).
            let back = match self.matrix_wait_fade().await {
                Ok(()) => self.known_use(&known, node_id).await,
                Err(e) => Err(e),
            };
            match back {
                Ok(()) => self.grants.came_back(grant(known.direction), serial),
                Err(e) => warn!("{:?} did not come back by itself: {e}", known.name),
            }
        }
    }

    async fn known_resume(&mut self, devices: Vec<(DeviceType, String, Ulid)>) -> Result<()> {
        let mut errors = vec![];
        for (direction, name, listing) in devices {
            if let Err(e) = self.known_resume_one(direction, &name, listing).await {
                errors.push(format!("{name}: {e}"));
            }
        }
        if !errors.is_empty() {
            bail!(errors.join("; "));
        }
        Ok(())
    }

    fn known_set_at_start(&mut self, direction: DeviceType, name: &str, on: bool) -> Result<()> {
        let known = self.known_allowed(direction, name)?;
        let state = self.known_state(&known).0;
        if on && !matches!(state, KnownDeviceState::InUse | KnownDeviceState::Missing) {
            bail!("Allow the device first");
        }
        if on && !self.known_certain(&known) {
            bail!(
                "Mixyard cannot tell this device from another one for certain, so it asks at every start"
            );
        }
        for known in &mut self.profile.known_devices.list {
            if known.is(direction, name) {
                known.at_start = on;
            }
        }
        Ok(())
    }

    fn known_forget(
        &mut self,
        direction: DeviceType,
        name: &str,
        strip: Option<Ulid>,
    ) -> Result<()> {
        if let Some(strip) = strip {
            self.profile.device_detached(direction, name, strip);
            return Ok(());
        }
        let known = self.known_allowed(direction, name)?;
        if self.known_state(&known).0 == KnownDeviceState::InUse {
            bail!("This device is in use");
        }
        self.profile.device_forgotten(direction, name);
        Ok(())
    }

    fn known_used(&mut self, direction: DeviceType, node_id: u32) {
        let Some(node) = self.device_nodes.get(&node_id) else {
            return;
        };
        if let Some(name) = &node.name
            && self.grants.allows(grant(direction), node)
        {
            let identity = HardwareIdentity::of(&node.hardware);
            (self.profile).device_used(direction, name, node.description.clone(), identity);
        }
    }

    fn known_status(&self) -> Vec<KnownDeviceStatus> {
        let known = self.profile.known_devices.list.iter();
        known
            .filter(|known| known.allowed)
            .map(|known| {
                let (state, node) = self.known_state(known);
                let listing = node.and_then(|node| {
                    (self.node_list[known.direction].iter())
                        .find(|device| device.node_id == node.node_id)
                        .map(|device| device.id)
                });
                KnownDeviceStatus {
                    direction: known.direction,
                    name: known.name.clone(),
                    description: node
                        .and_then(|node| node.description.clone())
                        .or_else(|| known.description.clone()),
                    strips: known.strips.clone(),
                    state,
                    listing,
                    at_start: known.at_start && self.known_certain(known),
                    recognisable: self.known_certain(known),
                    by_itself: node.is_some_and(|node| {
                        (self.grants).is_back_by_itself(grant(known.direction), node)
                    }),
                }
            })
            .collect()
    }

    fn device_direction(&self, strip: Ulid) -> DeviceType {
        match self.get_node_type(strip) {
            Some(NodeType::PhysicalSource | NodeType::VirtualSource) => DeviceType::Source,
            _ => DeviceType::Target,
        }
    }
}

trait KnownManagementLocal {
    fn known_allowed(&self, direction: DeviceType, name: &str) -> Result<KnownDevice>;
    /// Whether Mixyard could tell this device from every other one.
    fn known_certain(&self, known: &KnownDevice) -> bool;
    /// What keeps it from coming back, and the device of its name, if there is just one.
    fn known_state(&self, known: &KnownDevice) -> (KnownDeviceState, Option<&DeviceNode>);
    async fn known_resume_one(
        &mut self,
        direction: DeviceType,
        name: &str,
        listing: Ulid,
    ) -> Result<()>;
    /// Attaches the device where it was, then allows it.
    async fn known_use(&mut self, known: &KnownDevice, node_id: u32) -> Result<()>;
}

impl KnownManagementLocal for PipewireManager {
    fn known_allowed(&self, direction: DeviceType, name: &str) -> Result<KnownDevice> {
        (self.profile.known_devices.get(direction, name))
            .filter(|known| known.allowed)
            .cloned()
            .ok_or_else(|| anyhow!("Mixyard does not know this device: attach and allow it first"))
    }

    fn known_certain(&self, known: &KnownDevice) -> bool {
        known.identity.is_some() && self.profile.known_devices.machine.is_some()
    }

    fn known_state(&self, known: &KnownDevice) -> (KnownDeviceState, Option<&DeviceNode>) {
        let ids = self.devices_named(&Some(known.name.clone()), known.direction);
        let nodes: Vec<_> = ids
            .iter()
            .filter_map(|id| self.device_nodes.get(id))
            .collect();
        let allowed = |node: &&&DeviceNode| self.grants.allows(grant(known.direction), node);
        if let Some(node) = nodes.iter().find(allowed) {
            return (KnownDeviceState::InUse, Some(node));
        }
        let node = match nodes[..] {
            [] => return (KnownDeviceState::Missing, None),
            [node] => node,
            _ => return (KnownDeviceState::Ambiguous, None),
        };
        let likeness = known.likeness(HardwareIdentity::of(&node.hardware).as_ref());
        let state = match likeness {
            _ if !node.is_usable => KnownDeviceState::Unusable,
            Likeness::Same if self.known_certain(known) => KnownDeviceState::Waiting,
            Likeness::Same | Likeness::Unsure => KnownDeviceState::Unsure,
            Likeness::Different => KnownDeviceState::Different,
        };
        (state, Some(node))
    }

    async fn known_resume_one(
        &mut self,
        direction: DeviceType,
        name: &str,
        listing: Ulid,
    ) -> Result<()> {
        let known = self.known_allowed(direction, name)?;
        let node_id = match self.known_state(&known) {
            (KnownDeviceState::InUse, _) => return Ok(()),
            (KnownDeviceState::Missing, _) => bail!("It is not connected"),
            (KnownDeviceState::Unusable, _) => bail!("PipeWire cannot use it"),
            (_, None) => bail!("More than one device has this name"),
            (_, Some(node)) => node.node_id,
        };
        if !self.is_listing(node_id, listing) {
            bail!("This device changed since it was listed; check it again");
        }
        self.known_use(&known, node_id).await?;
        self.known_used(direction, node_id);
        Ok(())
    }

    async fn known_use(&mut self, known: &KnownDevice, node_id: u32) -> Result<()> {
        let (direction, name) = (known.direction, known.name.as_str());
        let mut attached = false;
        for &strip in &known.strips {
            if !self.profile.strip_lists(strip, direction, name)
                && let Err(e) = self.add_device_to_node(strip, node_id).await
            {
                warn!("Attaching {name:?} to {strip} again failed: {e}");
                continue;
            }
            attached = true;
        }
        if !attached {
            bail!("It could not be attached to its channel again");
        }
        let listing = (self.node_list[direction].iter())
            .find(|device| device.node_id == node_id)
            .map(|device| device.id)
            .ok_or_else(|| anyhow!("The device has gone"))?;
        match direction {
            DeviceType::Source => self.set_mic_consent(node_id, listing, true).await,
            DeviceType::Target => self.set_output_armed(node_id, listing, true).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handler::pipewire::manager::PipewireManagerConfig;
    use enum_map::EnumMap;
    use pipeweaver_ipc::commands::PhysicalDevice;
    use pipeweaver_pipewire::MediaClass;
    use pipeweaver_profile::{PhysicalDeviceDescriptor, PhysicalTargetDevice, Profile};
    use pipeweaver_shared::DeviceHardware;
    use tokio::sync::{broadcast, mpsc};

    const NAME: &str = "bluez_output.phones";

    fn phones(node_id: u32, address: Option<&str>) -> DeviceNode {
        DeviceNode {
            node_id,
            serial: node_id + 1000,
            node_class: MediaClass::Sink,
            is_usable: true,
            name: Some(NAME.into()),
            nickname: None,
            description: Some("Phones".into()),
            hardware: DeviceHardware {
                bluetooth_address: address.map(Into::into),
                ..DeviceHardware::default()
            },
            volume: 100,
            muted: false,
            ports: EnumMap::default(),
        }
    }

    /// An engine without PipeWire, with an output that the headphones belong to.
    fn manager() -> PipewireManager {
        let mut profile = Profile::default();
        profile.known_devices.machine = Some("here".into());
        let mut output = PhysicalTargetDevice::default();
        output.description.id = Ulid::generate();
        output.attached_devices.push(PhysicalDeviceDescriptor {
            name: Some(NAME.into()),
            description: None,
        });
        profile.devices.targets.physical_devices.push(output);
        PipewireManager::new(PipewireManagerConfig {
            profile,
            command_receiver: mpsc::channel(1).1,
            worker_sender: mpsc::channel(1).0,
            meter_sender: broadcast::channel(1).0,
            ready_sender: None,
            owned_device_mutes: Default::default(),
        })
    }

    fn plug(manager: &mut PipewireManager, node: DeviceNode) {
        manager.node_list[DeviceType::Target].push(PhysicalDevice {
            id: Ulid::generate(),
            node_id: node.node_id,
            name: node.name.clone(),
            ..PhysicalDevice::default()
        });
        manager.device_nodes.insert(node.node_id, node);
    }

    fn unplug(manager: &mut PipewireManager, node_id: u32) {
        let node = manager.device_nodes.remove(&node_id).unwrap();
        manager.grants.forget(node.serial);
        manager.node_list[DeviceType::Target].retain(|device| device.node_id != node_id);
    }

    fn state(manager: &PipewireManager) -> KnownDeviceState {
        manager.known_status()[0].state
    }

    #[test]
    fn only_the_device_itself_waits_and_every_other_one_is_named_as_such() {
        let mut manager = manager();
        let own = phones(40, Some("80:C3:BA:00:00:01"));
        plug(&mut manager, own.clone());
        manager.known_used(DeviceType::Target, 40);
        assert!(manager.known_status().is_empty(), "nobody allowed it");
        manager.grants.give(Grant::Playback, &own).unwrap();
        manager.known_used(DeviceType::Target, 40);
        let status = &manager.known_status()[0];
        assert_eq!(status.state, KnownDeviceState::InUse);
        assert!(status.at_start && status.recognisable && !status.by_itself);

        unplug(&mut manager, 40);
        assert_eq!(state(&manager), KnownDeviceState::Missing);
        plug(&mut manager, phones(41, Some("80:C3:BA:00:00:01")));
        let status = &manager.known_status()[0];
        assert_eq!(status.state, KnownDeviceState::Waiting);
        assert_eq!(
            status.listing,
            Some(manager.node_list[DeviceType::Target][0].id)
        );
        // A second one of its name: neither.
        plug(&mut manager, phones(42, Some("80:C3:BA:00:00:02")));
        assert_eq!(state(&manager), KnownDeviceState::Ambiguous);
        assert_eq!(manager.known_status()[0].listing, None);
        unplug(&mut manager, 41);
        assert_eq!(state(&manager), KnownDeviceState::Different);
        unplug(&mut manager, 42);
        plug(&mut manager, phones(43, None));
        assert_eq!(state(&manager), KnownDeviceState::Unsure);

        // Where the computer cannot be told, it is never certain.
        unplug(&mut manager, 43);
        plug(&mut manager, phones(44, Some("80:C3:BA:00:00:01")));
        manager.profile.known_devices.machine = None;
        assert_eq!(state(&manager), KnownDeviceState::Unsure);
        assert!(!manager.known_status()[0].at_start);
    }

    #[test]
    fn every_start_can_be_allowed_only_for_a_device_that_is_allowed_and_can_be_recognised() {
        let target = DeviceType::Target;
        let mut manager = manager();
        assert!(manager.known_set_at_start(target, NAME, true).is_err());
        let own = phones(40, Some("80:C3:BA:00:00:01"));
        plug(&mut manager, own.clone());
        manager.grants.give(Grant::Playback, &own).unwrap();
        manager.known_used(target, 40);
        manager.known_set_at_start(target, NAME, false).unwrap();
        manager.known_set_at_start(target, NAME, true).unwrap();
        assert!(manager.known_forget(target, NAME, None).is_err(), "in use");

        // After a start: not before it is allowed again.
        manager.grants = Default::default();
        assert_eq!(state(&manager), KnownDeviceState::Waiting);
        assert!(manager.known_set_at_start(target, NAME, true).is_err());
        manager.known_set_at_start(target, NAME, false).unwrap();
        manager.known_forget(target, NAME, None).unwrap();
        assert!(manager.known_status().is_empty());

        let mut nameless = phones(45, None);
        nameless.hardware = DeviceHardware::default();
        unplug(&mut manager, 40);
        plug(&mut manager, nameless.clone());
        manager.grants.give(Grant::Playback, &nameless).unwrap();
        manager.known_used(target, 45);
        assert!(!manager.known_status()[0].at_start);
        assert!(manager.known_set_at_start(target, NAME, true).is_err());
    }
}
