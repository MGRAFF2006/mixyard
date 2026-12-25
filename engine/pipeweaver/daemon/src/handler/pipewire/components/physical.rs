use crate::handler::pipewire::components::links::LinkManagement;
use crate::handler::pipewire::components::mute::MuteManager;
use crate::handler::pipewire::components::node::NodeManagement;
use crate::handler::pipewire::components::profile::ProfileManagement;
use crate::handler::pipewire::components::session::SessionGrants;
use crate::handler::pipewire::manager::PipewireManager;
use crate::handler::primary_worker::WorkerMessage;
use anyhow::{Result, anyhow, bail};
use log::{debug, warn};
use pipeweaver_ipc::commands::PhysicalDevice;
use pipeweaver_pipewire::{DeviceNode, MediaClass, PipewireMessage};
use pipeweaver_profile::PhysicalDeviceDescriptor;
use pipeweaver_shared::{DeviceType, MuteState, NodeType};
use tokio::sync::mpsc::Sender;
use ulid::Ulid;

/// Mixyard: an attachment names the node the user attached. Upstream also re-attaches any node
/// with the same description when the name does not match, so a second device of the same model
/// (two identical USB microphones) would be linked under the first one's attachment. Attachments
/// last one daemon session, and a device that comes back keeps its node name, so only the name
/// matches.
const MATCH_BY_DESCRIPTION: bool = false;

/// Mixyard: an attachment matches a node only when both have a node name and the names are
/// equal. Two nodes without a name are not the same device.
fn same_node_name(attached: &Option<String>, node: &Option<String>) -> bool {
    matches!((attached, node), (Some(a), Some(n)) if a == n)
}

/// Mixyard: whether a strip still lists the device `removed` named, under another description.
fn still_listed(attached: &[PhysicalDeviceDescriptor], removed: &PhysicalDeviceDescriptor) -> bool {
    (attached.iter()).any(|device| same_node_name(&device.name, &removed.name))
}

// TODO: This file *REALLY* needs some work :D
pub(crate) trait PhysicalDevices {
    async fn connect_for_node(&mut self, id: Ulid) -> Result<()>;

    async fn source_device_added(
        &mut self,
        node: PhysicalDevice,
        sender: Sender<WorkerMessage>,
    ) -> Result<()>;
    async fn target_device_added(
        &mut self,
        node: PhysicalDevice,
        sender: Sender<WorkerMessage>,
    ) -> Result<()>;

    async fn source_device_removed(&mut self, node_id: u32) -> Result<()>;
    async fn target_device_removed(&mut self, node_id: u32) -> Result<()>;

    async fn source_device_disconnect(&mut self, node_id: u32) -> Result<()>;
    async fn target_device_disconnect(&mut self, node_id: u32) -> Result<()>;

    async fn add_device_to_node(&mut self, id: Ulid, node_id: u32) -> Result<()>;
    async fn remove_device_from_node(&mut self, id: Ulid, vec_index: usize) -> Result<()>;

    async fn set_device_volume(&mut self, node_id: Ulid, volume: u8) -> Result<()>;
    async fn set_device_mute(&mut self, node_id: Ulid, muted: bool) -> Result<()>;

    fn locate_node(&self, descriptor: PhysicalDeviceDescriptor) -> Option<&DeviceNode>;

    /// Mixyard: every device present with this node name. An attachment stands for the only one:
    /// a name two devices share does not say which is meant (see [`Self::name_is_shared`]).
    fn devices_named(&self, name: &Option<String>, direction: DeviceType) -> Vec<u32>;
    /// Mixyard: whether two or more present devices have this node name. None of them is then
    /// attached, consented to or armed; one that already was keeps its links.
    fn name_is_shared(&self, name: &Option<String>, direction: DeviceType) -> bool;
    /// Mixyard: records that a physical output strip has this device. A strip that syncs mute
    /// and volume sends them to the devices recorded here, so every way a device joins a strip
    /// (attach, hotplug, rename) goes through this.
    fn output_track(&mut self, strip: Ulid, node_id: u32);
}

impl PhysicalDevices for PipewireManager {
    async fn connect_for_node(&mut self, id: Ulid) -> Result<()> {
        let err = anyhow!("Cannot Locate Node");
        let node_type = self.get_node_type(id).ok_or(err)?;
        if !matches!(
            node_type,
            NodeType::PhysicalTarget | NodeType::PhysicalSource | NodeType::VirtualTarget
        ) {
            bail!("Provided Target is not a Physical Node");
        }

        let err = anyhow!("Cannot Find Target Node by ID: {}", id);
        let devices = match node_type {
            NodeType::PhysicalSource => {
                let node = self
                    .profile
                    .devices
                    .sources
                    .physical_devices
                    .iter()
                    .find(|node| node.description.id == id)
                    .ok_or(err)?;
                node.attached_devices.clone()
            }
            NodeType::PhysicalTarget => {
                let node = self
                    .profile
                    .devices
                    .targets
                    .physical_devices
                    .iter()
                    .find(|node| node.description.id == id)
                    .ok_or(err)?;
                node.attached_devices.clone()
            }
            NodeType::VirtualTarget => {
                let node = self
                    .profile
                    .devices
                    .targets
                    .virtual_devices
                    .iter()
                    .find(|node| node.description.id == id)
                    .ok_or(err)?;
                node.attached_devices.clone()
            }
            _ => {
                bail!("Incorrect Node Type");
            }
        };

        // While during 'device added' we attempt to fix the profile, we're not going to do that
        // here, as we're iterating over known configuration, so we'll avoid the 'best guess'
        // description checks, the node Names should be valid.
        // Mixyard: only devices with consent (inputs) or armed (outputs) are linked; see
        // session.rs.
        let device_type = match node_type {
            NodeType::PhysicalSource => DeviceType::Source,
            _ => DeviceType::Target,
        };
        let matched: Vec<u32> = (self.node_list[device_type].iter())
            .filter(|device| device.is_usable)
            .filter(|device| {
                (devices.iter()).any(|paired| same_node_name(&paired.name, &device.name))
            })
            .filter(|device| {
                !self.name_is_shared(&device.name, device_type)
                    || match device_type {
                        DeviceType::Source => self.capture_allowed(device.node_id),
                        DeviceType::Target => self.playback_allowed(device.node_id),
                    }
            })
            .map(|device| device.node_id)
            .collect();
        for node_id in matched {
            match node_type {
                NodeType::PhysicalSource => self.capture_link(node_id, id).await?,
                NodeType::PhysicalTarget => {
                    // A renamed strip starts without any (upstream left it so).
                    self.output_track(id, node_id);
                    self.playback_link(id, node_id).await?;
                }
                _ => self.playback_link(id, node_id).await?,
            }
        }

        Ok(())
    }

    async fn source_device_added(
        &mut self,
        node: PhysicalDevice,
        sender: Sender<WorkerMessage>,
    ) -> Result<()> {
        // Mixyard: a device that joins several strips is judged for mute sync
        // once it has joined them all.
        self.begin_device_mute_batch();
        let result = self.source_device_attach(node, sender).await;
        self.end_device_mute_batch();
        result
    }

    async fn target_device_added(
        &mut self,
        node: PhysicalDevice,
        sender: Sender<WorkerMessage>,
    ) -> Result<()> {
        if self.name_is_shared(&node.name, DeviceType::Target) {
            warn!(
                "Not attaching {}: another output is named {:?} too",
                node.node_id, node.name
            );
            return Ok(());
        }
        let mut changed = false;
        // Same as source node above, so read the comments there :)
        let devices = self.profile.devices.targets.physical_devices.clone();
        'start: for (dev_i, device) in devices.iter().enumerate() {
            if let Some(node_name) = &node.name {
                for (name_i, dev) in device.attached_devices.iter().enumerate() {
                    if let Some(name) = &dev.name
                        && name == node_name
                    {
                        debug!("Attaching Node {} to {}", node_name, device.description.id);

                        if device.sync_with_devices {
                            // Sync the volume and mute state of this device
                            let volume = device.volume;
                            let muted = match device.mute_state {
                                MuteState::Muted => true,
                                MuteState::Unmuted => false,
                            };

                            let message = PipewireMessage::SetDeviceVolume(node.node_id, volume);
                            let _ = self.pipewire().send_message(message);

                            let message = PipewireMessage::SetDeviceMute(node.node_id, muted);
                            let _ = self.pipewire().send_message(message);
                        }

                        // Got a hit, attach to our filter, and bring it into the tree.
                        // Mixyard: only while the output is armed (session.rs).
                        self.playback_link(device.description.id, node.node_id)
                            .await?;

                        self.output_track(device.description.id, node.node_id);

                        let mut descriptor = dev.clone();
                        descriptor.description = node.description.clone();

                        let mut device = device.clone();
                        device.attached_devices[name_i] = descriptor;
                        self.profile.devices.targets.physical_devices[dev_i] = device;

                        // Let the Primary Worker know we've changed the config
                        changed = true;

                        // Mixyard: every strip that lists this device gets it back (upstream stopped
                        // at the first), so a device shared by two strips survives an engine reset.
                        continue 'start;
                    }
                }
            }

            if let Some(node_desc) = node.description.as_ref().filter(|_| MATCH_BY_DESCRIPTION) {
                for (desc_i, dev) in device.attached_devices.iter().enumerate() {
                    if let Some(desc) = &dev.description
                        && desc == node_desc
                    {
                        // Firstly, attach the Node
                        debug!(
                            "Attaching Node {} to {}",
                            device.description.id, node.node_id
                        );

                        if device.sync_with_devices {
                            // Sync the volume and mute state of this device
                            let volume = device.volume;
                            let muted = match device.mute_state {
                                MuteState::Muted => true,
                                MuteState::Unmuted => false,
                            };

                            let message = PipewireMessage::SetDeviceVolume(node.node_id, volume);
                            let _ = self.pipewire().send_message(message);

                            let message = PipewireMessage::SetDeviceMute(node.node_id, muted);
                            let _ = self.pipewire().send_message(message);
                        }

                        self.playback_link(device.description.id, node.node_id)
                            .await?;

                        self.output_track(device.description.id, node.node_id);

                        debug!("Updating Profile Node to Name: {:?}", node.name);
                        let mut descriptor = dev.clone();
                        descriptor.name = node.name.clone();

                        let mut device = device.clone();
                        device.attached_devices[desc_i] = descriptor;
                        self.profile.devices.targets.physical_devices[dev_i] = device;

                        // Let the Primary Worker know we've changed the config
                        changed = true;

                        break 'start;
                    }
                }
            }
        }

        let devices = self.profile.devices.targets.virtual_devices.clone();
        'start: for (dev_i, device) in devices.iter().enumerate() {
            if let Some(node_name) = &node.name {
                for (name_i, dev) in device.attached_devices.iter().enumerate() {
                    if let Some(name) = &dev.name
                        && name == node_name
                    {
                        debug!(
                            "Attaching Node {} to {}",
                            node.node_id, device.description.id
                        );

                        // Got a hit, attach to our filter, and bring it into the tree.
                        // Mixyard: only while the output is armed (session.rs).
                        self.playback_link(device.description.id, node.node_id)
                            .await?;

                        let mut descriptor = dev.clone();
                        descriptor.description = node.description.clone();

                        let mut device = device.clone();
                        device.attached_devices[name_i] = descriptor;
                        self.profile.devices.targets.virtual_devices[dev_i] = device;

                        // Let the Primary Worker know we've changed the config
                        changed = true;

                        // Mixyard: every strip that lists this device gets it back (upstream stopped
                        // at the first), so a device shared by two strips survives an engine reset.
                        continue 'start;
                    }
                }
            }

            if let Some(node_desc) = node.description.as_ref().filter(|_| MATCH_BY_DESCRIPTION) {
                for (desc_i, dev) in device.attached_devices.iter().enumerate() {
                    if let Some(desc) = &dev.description
                        && desc == node_desc
                    {
                        // Firstly, attach the Node
                        debug!(
                            "Attaching Node {} to {}",
                            device.description.id, node.node_id
                        );
                        self.playback_link(device.description.id, node.node_id)
                            .await?;

                        debug!("Updating Profile Node to Name: {:?}", node.name);
                        let mut descriptor = dev.clone();
                        descriptor.name = node.name.clone();

                        let mut device = device.clone();
                        device.attached_devices[desc_i] = descriptor;
                        self.profile.devices.targets.virtual_devices[dev_i] = device;

                        // Let the Primary Worker know we've changed the config
                        changed = true;

                        break 'start;
                    }
                }
            }
        }

        // Mixyard: one notice per device event, however many strips took the device back,
        // so a replay never queues more messages than upstream did.
        if changed {
            let _ = sender.send(WorkerMessage::ProfileChanged).await;
        }
        Ok(())
    }

    async fn source_device_removed(&mut self, node_id: u32) -> Result<()> {
        self.node_list[DeviceType::Source].retain(|node| node.node_id != node_id);
        for devs in self.physical_source.values_mut() {
            devs.retain(|id| *id != node_id);
        }

        Ok(())
    }

    async fn target_device_removed(&mut self, node_id: u32) -> Result<()> {
        self.node_list[DeviceType::Target].retain(|node| node.node_id != node_id);
        for devs in self.physical_target.values_mut() {
            devs.retain(|id| *id != node_id);
        }

        Ok(())
    }

    /// Disconnect a source device from all connected filters without removing it from tracking
    async fn source_device_disconnect(&mut self, node_id: u32) -> Result<()> {
        // Search through all physical source devices in the profile to find connections
        let devices = self.profile.devices.sources.physical_devices.clone();
        for device in devices {
            // Check each attached device to see if it matches this node_id
            for attached in &device.attached_devices {
                // Try to locate this attached device in our device_nodes
                if let Some(pw_node) = self.locate_node(attached.clone())
                    && pw_node.node_id == node_id
                {
                    // Found it! Remove the link from this unmanaged node to the filter
                    debug!(
                        "Disconnecting Source Node {} from Filter {}",
                        node_id, device.description.id
                    );
                    let _ = self
                        .link_remove_unmanaged_to_filter(node_id, device.description.id)
                        .await;
                }
            }
        }
        Ok(())
    }

    /// Disconnect a target device from all connected filters without removing it from tracking
    async fn target_device_disconnect(&mut self, node_id: u32) -> Result<()> {
        // Search through physical target devices
        let physical_devices = self.profile.devices.targets.physical_devices.clone();
        for device in physical_devices {
            for attached in &device.attached_devices {
                if let Some(pw_node) = self.locate_node(attached.clone())
                    && pw_node.node_id == node_id
                {
                    debug!(
                        "Disconnecting Target Node {} from Filter {}",
                        node_id, device.description.id
                    );
                    let _ = self
                        .link_remove_filter_to_unmanaged(device.description.id, node_id)
                        .await;
                }
            }
        }

        // Search through virtual target devices
        let virtual_devices = self.profile.devices.targets.virtual_devices.clone();
        for device in virtual_devices {
            for attached in &device.attached_devices {
                if let Some(pw_node) = self.locate_node(attached.clone())
                    && pw_node.node_id == node_id
                {
                    debug!(
                        "Disconnecting Target Node {} from Virtual Node {}",
                        node_id, device.description.id
                    );
                    let _ = self
                        .link_remove_node_to_unmanaged(device.description.id, node_id)
                        .await;
                }
            }
        }
        Ok(())
    }

    async fn add_device_to_node(&mut self, id: Ulid, node_id: u32) -> Result<()> {
        let node_type = self.get_node_type(id).ok_or(anyhow!("Unknown Node"))?;
        let error = anyhow!("Unable to Locate Node: {}", id);
        let pw_error = anyhow!("Unable to locate Pipewire Node: {}", node_id);

        // Find the Pipewire Node
        let node = self.device_nodes.get(&node_id).ok_or(pw_error)?.clone();
        if !node.is_usable {
            bail!("Pipewire Node is not usable");
        }
        // Mixyard: an attachment is found again only by node name (MATCH_BY_DESCRIPTION), so a
        // node without one could never be reconnected or detached; refuse it.
        if node.name.is_none() {
            bail!("This PipeWire node has no node.name, so it cannot be attached");
        }
        // Mixyard: for the same reason, a name two devices share does not say which one is meant.
        let direction = match node_type {
            NodeType::PhysicalSource => DeviceType::Source,
            _ => DeviceType::Target,
        };
        if !self.devices_named(&node.name, direction).contains(&node_id) {
            bail!(match direction {
                DeviceType::Source => "This device is not an input",
                DeviceType::Target => "This device is not an output",
            });
        }
        if self.name_is_shared(&node.name, direction) {
            bail!(
                "More than one device is named {:?}, so it cannot be attached",
                node.name.as_deref().unwrap_or_default()
            );
        }

        match node_type {
            NodeType::PhysicalSource => {
                let device = self.get_physical_source_mut(id).ok_or(error)?;

                let new_node = PhysicalDeviceDescriptor {
                    name: node.name.clone(),
                    description: node.description.clone(),
                };
                if device.attached_devices.contains(&new_node) {
                    bail!("Device is already attached to this node");
                }

                device.attached_devices.push(new_node);
                // Mixyard: the attachment is recorded; audio flows only with consent.
                self.capture_link(node_id, id).await?;
            }
            NodeType::PhysicalTarget => {
                let new_node = PhysicalDeviceDescriptor {
                    name: node.name.clone(),
                    description: node.description.clone(),
                };

                // We need to do sync checks, a device can't be attached to two
                let err = anyhow!("Unable to Locate Node: {}", id);
                let sync = self.get_physical_target(id).ok_or(err)?.sync_with_devices;
                if sync {
                    for device in &self.profile.devices.targets.physical_devices {
                        if device.sync_with_devices && device.attached_devices.contains(&new_node) {
                            bail!("Device is already attached to another sync device");
                        }
                    }
                }

                let device = self.get_physical_target_mut(id).ok_or(error)?;
                if device.attached_devices.contains(&new_node) {
                    bail!("Device is already attached to this node");
                }

                device.attached_devices.push(new_node);
                if sync {
                    // Adjust the volume if needed first..
                    let volume = device.volume;
                    let muted = match device.mute_state {
                        MuteState::Muted => true,
                        MuteState::Unmuted => false,
                    };

                    let message = PipewireMessage::SetDeviceVolume(node.node_id, volume);
                    let _ = self.pipewire().send_message(message);

                    let message = PipewireMessage::SetDeviceMute(node.node_id, muted);
                    let _ = self.pipewire().send_message(message);
                }

                // Mixyard: the attachment is recorded; audio flows only while armed.
                self.output_track(id, node_id);
                self.playback_link(id, node_id).await?;
            }
            NodeType::VirtualTarget => {
                let device = self.get_virtual_target_mut(id).ok_or(error)?;

                let new_node = PhysicalDeviceDescriptor {
                    name: node.name.clone(),
                    description: node.description.clone(),
                };

                if device.attached_devices.contains(&new_node) {
                    bail!("Device is already attached to this node");
                }

                device.attached_devices.push(new_node);
                self.playback_link(id, node_id).await?;
            }
            _ => bail!("Node is not a Physical Node"),
        }

        Ok(())
    }

    async fn remove_device_from_node(&mut self, id: Ulid, vec_index: usize) -> Result<()> {
        let node_type = self.get_node_type(id).ok_or(anyhow!("Unknown Node"))?;
        let error = anyhow!("Unable to Locate Node: {}", id);

        match node_type {
            NodeType::PhysicalSource => {
                let device = self.get_physical_source_mut(id).ok_or(error)?;
                if vec_index >= device.attached_devices.len() {
                    bail!("Invalid Device Index");
                }

                let descriptor = device.attached_devices.remove(vec_index);
                if still_listed(&device.attached_devices, &descriptor) {
                    return Ok(());
                }
                for node_id in self.devices_named(&descriptor.name, DeviceType::Source) {
                    // Unlinks it from this strip, and drops the bridge once no strip uses it.
                    self.capture_unlink(node_id, id).await?;
                }
            }
            NodeType::PhysicalTarget => {
                let device = self.get_physical_target_mut(id).ok_or(error)?;
                if vec_index >= device.attached_devices.len() {
                    bail!("Invalid Device Index");
                }

                let descriptor = device.attached_devices.remove(vec_index);
                if still_listed(&device.attached_devices, &descriptor) {
                    return Ok(());
                }
                for node_id in self.devices_named(&descriptor.name, DeviceType::Target) {
                    // Mixyard: stop tracking the device for this strip too, so a strip
                    // that syncs volume and mute with its devices no longer controls one
                    // it has let go (upstream kept it in the list).
                    if let Some(devices) = self.physical_target.get_mut(&id) {
                        devices.retain(|device| *device != node_id);
                    }
                    self.playback_unlink(id, node_id).await?;
                }
            }
            NodeType::VirtualTarget => {
                let device = self.get_virtual_target_mut(id).ok_or(error)?;
                if vec_index >= device.attached_devices.len() {
                    bail!("Invalid Device Index");
                }

                let descriptor = device.attached_devices.remove(vec_index);
                if still_listed(&device.attached_devices, &descriptor) {
                    return Ok(());
                }
                for node_id in self.devices_named(&descriptor.name, DeviceType::Target) {
                    self.playback_unlink(id, node_id).await?;
                }
            }
            _ => bail!("Node is not a Physical Node"),
        }

        Ok(())
    }

    async fn set_device_volume(&mut self, id: Ulid, volume: u8) -> Result<()> {
        let node = self
            .node_list
            .values()
            .flat_map(|devices| devices.iter())
            .find(|device| device.id == id)
            .map(|device| device.node_id);

        if let Some(node_id) = node {
            let message = PipewireMessage::SetDeviceVolume(node_id, volume);
            self.pipewire().send_message(message)
        } else {
            bail!("Unable to locate Pipewire Node for Device: {}", id);
        }
    }

    async fn set_device_mute(&mut self, id: Ulid, muted: bool) -> Result<()> {
        let node = self
            .node_list
            .values()
            .flat_map(|devices| devices.iter())
            .find(|device| device.id == id)
            .map(|device| device.node_id);

        if let Some(node_id) = node {
            let message = PipewireMessage::SetDeviceMute(node_id, muted);
            self.pipewire().send_message(message)
        } else {
            bail!("Unable to locate Pipewire Node for Device: {}", id);
        }
    }

    fn locate_node(&self, descriptor: PhysicalDeviceDescriptor) -> Option<&DeviceNode> {
        if let Some(name) = descriptor.name {
            let node = self
                .device_nodes
                .values()
                .find(|node| node.name.as_ref() == Some(&name));
            if let Some(node) = node {
                return Some(node);
            }
        }

        // Mixyard: never resolve an attachment to another device with the same description.
        if let Some(desc) = descriptor.description.filter(|_| MATCH_BY_DESCRIPTION) {
            return self
                .device_nodes
                .values()
                .find(|node| node.description.as_ref() == Some(&desc));
        }

        None
    }

    fn devices_named(&self, name: &Option<String>, direction: DeviceType) -> Vec<u32> {
        (self.device_nodes.values())
            .filter(|node| {
                node.node_class == MediaClass::Duplex
                    || (node.node_class == MediaClass::Source) == (direction == DeviceType::Source)
            })
            .filter(|node| same_node_name(name, &node.name))
            .map(|node| node.node_id)
            .collect()
    }

    fn name_is_shared(&self, name: &Option<String>, direction: DeviceType) -> bool {
        self.devices_named(name, direction).len() > 1
    }

    fn output_track(&mut self, strip: Ulid, node_id: u32) {
        let devices = self.physical_target.entry(strip).or_default();
        if !devices.contains(&node_id) {
            devices.push(node_id);
        }
    }
}

trait PhysicalDevicesLocal {
    /// [`PhysicalDevices::source_device_added`] without the mute batch.
    async fn source_device_attach(
        &mut self,
        node: PhysicalDevice,
        sender: Sender<WorkerMessage>,
    ) -> Result<()>;
}

impl PhysicalDevicesLocal for PipewireManager {
    async fn source_device_attach(
        &mut self,
        node: PhysicalDevice,
        sender: Sender<WorkerMessage>,
    ) -> Result<()> {
        if self.name_is_shared(&node.name, DeviceType::Source) {
            warn!(
                "Not attaching {}: another input is named {:?} too",
                node.node_id, node.name
            );
            return Ok(());
        }
        let mut changed = false;
        // We need to check through our profile to see if we can find this device
        let devices = self.profile.devices.sources.physical_devices.clone();
        'start: for (dev_i, device) in devices.iter().enumerate() {
            // Clarification needed first, we go over the 'attached device' list twice, the
            // first time to match the absolute ALSA defined name, and the second time to
            // attempt to match the description (Human Readable Name). The main reason we do
            // this is so if you have two devices with the same description, we don't want to
            // incorrectly match, or consider the work done, the ALSA match should hopefully catch
            // them all.

            if let Some(node_name) = &node.name {
                for (name_i, dev) in device.attached_devices.iter().enumerate() {
                    if let Some(name) = &dev.name
                        && name == node_name
                    {
                        debug!("Attaching Node {} to {}", node_name, device.description.id);

                        // Mixyard: linked only with consent (session.rs).
                        self.capture_link(node.node_id, device.description.id)
                            .await?;

                        // We'll force upgrade the description regardless, just to ensure the
                        // node is accurately represented
                        let mut descriptor = dev.clone();
                        descriptor.description = node.description.clone();

                        let mut device = device.clone();
                        device.attached_devices[name_i] = descriptor;
                        self.profile.devices.sources.physical_devices[dev_i] = device;

                        // Let the Primary Worker know we've changed the config
                        changed = true;

                        // Mixyard: every strip that lists this device gets it back (upstream stopped
                        // at the first), so a device shared by two strips survives an engine reset.
                        continue 'start;
                    }
                }
            }

            if let Some(node_desc) = node.description.as_ref().filter(|_| MATCH_BY_DESCRIPTION) {
                for (desc_i, dev) in device.attached_devices.iter().enumerate() {
                    if let Some(desc) = &dev.description
                        && desc == node_desc
                    {
                        // Firstly, attach the Node
                        debug!("Attaching Node {} to {}", node_desc, device.description.id);
                        if !self.capture_allowed(node.node_id) {
                            continue 'start;
                        }
                        self.link_create_unmanaged_to_filter(node.node_id, device.description.id)
                            .await?;

                        if let Some(devices) = self.physical_source.get_mut(&device.description.id)
                            && !devices.contains(&node.node_id)
                        {
                            devices.push(node.node_id);
                        }

                        debug!("Updating Profile Node to Name: {:?}", node.name);

                        // This is kinda ugly, but due to likely a changed node name, we need to
                        // update the profile to ensure this now matches the new location for
                        // future checks. Again, we *WANT* to defer to the name where possible.
                        let mut descriptor = dev.clone();
                        descriptor.name = node.name.clone();

                        let mut device = device.clone();
                        device.attached_devices[desc_i] = descriptor;
                        self.profile.devices.sources.physical_devices[dev_i] = device;
                        changed = true;

                        break 'start;
                    }
                }
            }
        }

        // Mixyard: one notice per device event, however many strips took the device back,
        // so a replay never queues more messages than upstream did.
        if changed {
            let _ = sender.send(WorkerMessage::ProfileChanged).await;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::same_node_name;

    #[test]
    fn nameless_nodes_never_match() {
        let name = Some(String::from("alsa_output.usb-1"));
        assert!(same_node_name(&name, &name.clone()));
        assert!(!same_node_name(
            &name,
            &Some(String::from("alsa_output.usb-2"))
        ));
        assert!(!same_node_name(&None, &None));
        assert!(!same_node_name(&None, &name));
        assert!(!same_node_name(&name, &None));
    }
}
