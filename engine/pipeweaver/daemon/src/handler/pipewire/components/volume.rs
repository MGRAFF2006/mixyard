use crate::handler::pipewire::components::filters::FilterManagement;
use crate::handler::pipewire::components::links::LinkManagement;
use crate::handler::pipewire::components::mute::MuteManager;
use crate::handler::pipewire::components::node::NodeManagement;
use crate::handler::pipewire::components::profile::ProfileManagement;
use crate::handler::pipewire::manager::PipewireManager;
use anyhow::{Result, anyhow, bail};
use log::debug;
use pipeweaver_pipewire::{PipewireMessage, oneshot};
use pipeweaver_profile::PhysicalTargetDevice;
use pipeweaver_shared::{FilterValue, MuteState, NodeType};
use std::time::{Duration, Instant};
use ulid::Ulid;

pub(crate) trait VolumeManager {
    async fn volumes_load(&self) -> Result<()>;
    async fn load_initial_volume(&self, id: Ulid) -> Result<()>;

    async fn sync_pipewire_volume(&mut self, id: Ulid);
    async fn sync_pipewire_mute(&mut self, id: Ulid);

    async fn sync_all_pipewire_volumes(&mut self);
    async fn sync_all_pipewire_mutes(&mut self);

    async fn sync_node_volume(&mut self, id: Ulid, volume: u8) -> Result<()>;
    async fn sync_node_mute(&mut self, id: Ulid, muted: bool) -> Result<()>;

    async fn device_sync_volume(&mut self, id: u32, volume: u8) -> Result<()>;
    async fn device_sync_mute(&mut self, id: u32, muted: bool) -> Result<()>;

    /// Input trim of a virtual source: its PipeWire node volume.
    async fn set_source_volume(&mut self, id: Ulid, volume: u8, api: bool) -> Result<()>;

    async fn set_target_volume(&mut self, id: Ulid, volume: u8, from_api: bool) -> Result<()>;
    fn set_target_keep_level(&mut self, id: Ulid, keep: bool) -> Result<()>;

    async fn set_metering(&mut self, enabled: bool) -> Result<()>;
    fn get_node_volume(&self, id: Ulid) -> Result<u8>;
}

impl VolumeManager for PipewireManager {
    async fn volumes_load(&self) -> Result<()> {
        // Need to go through the various node types, and call a volume set
        for device in &self.profile.devices.sources.physical_devices {
            self.load_initial_volume(device.description.id).await?;
        }
        for device in &self.profile.devices.sources.virtual_devices {
            self.load_initial_volume(device.description.id).await?;
        }
        for device in &self.profile.devices.targets.virtual_devices {
            self.load_initial_volume(device.description.id).await?;
        }
        for device in &self.profile.devices.targets.physical_devices {
            self.load_initial_volume(device.description.id).await?;
        }
        Ok(())
    }

    async fn load_initial_volume(&self, id: Ulid) -> Result<()> {
        let error = anyhow!("Unable to Locate Node");
        let node_type = self.get_node_type(id).ok_or(error)?;

        let error = anyhow!("Unable to Locate Target Node");
        match node_type {
            NodeType::PhysicalSource => {}
            NodeType::VirtualSource => {
                let volume = self.get_node_volume(id)?;
                debug!("Setting Initial Trim for {} to {}", id, volume);
                let message = PipewireMessage::SetNodeVolume(id, volume);
                self.pipewire().send_message(message)?;
            }
            NodeType::PhysicalTarget => {
                let device = self.get_physical_target(id).ok_or(error)?;
                debug!("Setting Initial Volume for {} to {}", id, device.volume);
                self.volume_target_load_with_mute(id, device.volume).await?
            }
            NodeType::VirtualTarget => {
                let device = self.get_virtual_target(id).ok_or(error)?;
                debug!("Setting Initial Volume for {} to {}", id, device.volume);
                self.volume_target_load_with_mute(id, device.volume).await?
            }
        }
        Ok(())
    }

    async fn sync_pipewire_volume(&mut self, id: Ulid) {
        if let Ok(volume) = self.get_node_volume(id) {
            let message = PipewireMessage::SetNodeVolume(id, volume);
            let _ = self.pipewire().send_message(message);
        }
    }

    async fn sync_pipewire_mute(&mut self, id: Ulid) {
        if let Ok(muted) = self.get_target_mute_state(id).await {
            let message = PipewireMessage::SetNodeMute(id, muted == MuteState::Muted);
            let _ = self.pipewire().send_message(message);
        }
    }

    async fn sync_all_pipewire_volumes(&mut self) {
        let source_ids: Vec<Ulid> = self
            .profile
            .devices
            .sources
            .virtual_devices
            .iter()
            .map(|dev| dev.description.id)
            .collect();

        for id in source_ids {
            self.sync_pipewire_volume(id).await;
        }

        let device_ids: Vec<Ulid> = self
            .profile
            .devices
            .targets
            .virtual_devices
            .iter()
            .map(|dev| dev.description.id)
            .collect();

        for dev in device_ids {
            self.sync_pipewire_volume(dev).await;
        }
    }

    async fn sync_all_pipewire_mutes(&mut self) {
        let device_ids: Vec<Ulid> = self
            .profile
            .devices
            .targets
            .virtual_devices
            .iter()
            .map(|dev| dev.description.id)
            .collect();

        for dev in device_ids {
            self.sync_pipewire_mute(dev).await;
        }
    }

    async fn sync_node_volume(&mut self, id: Ulid, volume: u8) -> Result<()> {
        let volume = volume.clamp(0, 100);

        let node_type = self.get_node_type(id).ok_or(anyhow!("Node Not Found"))?;
        match node_type {
            NodeType::VirtualSource => {
                debug!("Sync Trim from Pipewire: {} - {}", id, volume);
                self.set_source_volume(id, volume, false).await?;
            }
            NodeType::PhysicalSource => {}
            NodeType::VirtualTarget if self.keeps_level(id, volume) => {
                // Mixyard: not ours, or an echo of an older level of ours: the level goes back.
                let own = (self.level_set.get(&id)).is_some_and(|set| set.elapsed() < LEVEL_ECHO);
                if !own {
                    debug!("[{id}] Another program set the level to {volume}; it goes back");
                    *self.level_attempts.entry(id).or_default() += 1;
                }
                self.sync_pipewire_volume(id).await;
            }
            NodeType::PhysicalTarget | NodeType::VirtualTarget => {
                debug!("Sync Volume from Pipewire: {} - {}", id, volume);
                self.set_target_volume(id, volume, false).await?;
            }
        }

        Ok(())
    }

    async fn sync_node_mute(&mut self, id: Ulid, muted: bool) -> Result<()> {
        let node_type = self.get_node_type(id).ok_or(anyhow!("Node Not Found"))?;

        match node_type {
            NodeType::VirtualTarget => {
                let err = anyhow!("Node not Found");
                let dev = self.get_virtual_target_mut(id).ok_or(err)?;

                dev.mute_state = match muted {
                    true => MuteState::Muted,
                    false => MuteState::Unmuted,
                };
            }
            // Mixyard: a virtual source's own PipeWire mute is part of its input
            // trim, independent of the mute buttons; it is saved, so a new node
            // (an engine reset) starts muted too.
            NodeType::VirtualSource => {
                let err = anyhow!("Node not Found");
                self.get_virtual_source_mut(id).ok_or(err)?.muted = muted;
            }
            NodeType::PhysicalSource | NodeType::PhysicalTarget => {}
        }

        Ok(())
    }

    async fn device_sync_volume(&mut self, id: u32, volume: u8) -> Result<()> {
        if let Some(expected) = self.pending_volume_syncs.get(&id) {
            // Wait until we receive the expected volume, then remove it from the map
            if *expected == volume {
                self.pending_volume_syncs.remove(&id);
                return Ok(());
            }
            return Ok(());
        }

        // Find nodes this is attached to
        let attached: Vec<Ulid> = self
            .physical_target
            .iter()
            .filter(|(_, values)| values.contains(&id))
            .map(|(ulid, _)| *ulid)
            .collect();

        for node_id in attached {
            if let Some(node) = self.get_physical_target_mut(node_id)
                && node.sync_with_devices
                && volume != node.volume
            {
                node.volume = volume;

                if let Some(devices) = self.physical_target.get(&node_id) {
                    for device in devices.clone() {
                        if device == id {
                            continue;
                        }

                        self.pending_volume_syncs.insert(device, volume);

                        let message = PipewireMessage::SetDeviceVolume(device, volume);
                        self.pipewire().send_message(message)?;
                    }
                }
            }
        }
        Ok(())
    }

    async fn device_sync_mute(&mut self, id: u32, muted: bool) -> Result<()> {
        // Find nodes this is attached to
        let attached: Vec<Ulid> = self
            .physical_target
            .iter()
            .filter(|(_, values)| values.contains(&id))
            .map(|(ulid, _)| *ulid)
            .collect();

        let mute_state = match muted {
            true => MuteState::Muted,
            false => MuteState::Unmuted,
        };

        for node_id in attached {
            if let Some(node) = self.get_physical_target_mut(node_id)
                && node.sync_with_devices
                && mute_state != node.mute_state
            {
                node.mute_state = mute_state;
                let volume = target_filter_volume(node);
                self.filter_volume_set(node_id, volume).await?;

                if let Some(devices) = self.physical_target.get(&node_id) {
                    for device in devices.clone() {
                        if device == id {
                            continue;
                        }

                        let message = PipewireMessage::SetDeviceMute(device, muted);
                        self.pipewire().send_message(message)?;
                    }
                }
            }
        }
        Ok(())
    }

    async fn set_source_volume(&mut self, id: Ulid, volume: u8, api: bool) -> Result<()> {
        if !(0..=100).contains(&volume) {
            bail!("Volume Must be between 0 and 100");
        }
        if self.get_node_type(id) != Some(NodeType::VirtualSource) {
            bail!("Only virtual sources have an input trim; set send levels instead");
        }
        self.get_virtual_source_mut(id)
            .ok_or(anyhow!("Node not Found"))?
            .volume = volume;
        if api {
            let message = PipewireMessage::SetNodeVolume(id, volume);
            self.pipewire().send_message(message)?;
        }
        Ok(())
    }

    async fn set_target_volume(&mut self, id: Ulid, volume: u8, api: bool) -> Result<()> {
        if !(0..=100).contains(&volume) {
            bail!("Volume Must be between 0 and 100");
        }
        let node_type = self.get_node_type(id).ok_or(anyhow!("Unknown Node"))?;
        if node_type == NodeType::VirtualTarget {
            // We should always change this, regardless of mute state
            if api {
                self.level_set.insert(id, Instant::now());
                let message = PipewireMessage::SetNodeVolume(id, volume);
                self.pipewire().send_message(message)?;
            }
        } else {
            // We need the node details for this, to check for sync
            let node = self
                .get_physical_target(id)
                .ok_or(anyhow!("Unknown Node"))?;

            // If we're syncing, we need to send this to pipewire
            if node.sync_with_devices {
                // We need to find all the nodes attached here
                let devices = self.physical_target.get(&id);
                if let Some(devices) = devices {
                    for device in devices {
                        self.pending_volume_syncs.insert(*device, volume);

                        let message = PipewireMessage::SetDeviceVolume(*device, volume);
                        self.pipewire().send_message(message)?;
                    }
                }
            } else {
                if self.get_target_mute_state(id).await? == MuteState::Unmuted {
                    self.filter_volume_set(id, volume).await?;
                }
            }
        }

        // We can safely unwrap here, errors will be thrown by get_target_mute_state if it's wrong
        if node_type == NodeType::PhysicalTarget {
            self.get_physical_target_mut(id).unwrap().volume = volume;
        } else {
            self.get_virtual_target_mut(id).unwrap().volume = volume;
        }

        Ok(())
    }

    fn set_target_keep_level(&mut self, id: Ulid, keep: bool) -> Result<()> {
        let target = self
            .get_virtual_target_mut(id)
            .ok_or_else(|| anyhow!("Only an output that programs record from keeps its level"))?;
        target.keep_level = keep;
        self.level_attempts.remove(&id);
        Ok(())
    }

    async fn set_metering(&mut self, enabled: bool) -> Result<()> {
        if enabled == self.meter_enabled {
            // Nothing to do, changing to existing state.
            return Ok(());
        }

        for (&node, &meter) in &self.meter_map {
            let (tx, rx) = oneshot::channel();
            let message = PipewireMessage::SetFilterValue(meter, 0, FilterValue::Bool(enabled), tx);
            self.pipewire().send_message(message)?;
            rx.recv()??;

            let node_type = match self.get_node_type(node) {
                Some(node_type) => node_type,
                None => {
                    debug!("Failed to get Node Type for {}", node);
                    bail!("Unable to obtain node type");
                }
            };

            match node_type {
                NodeType::PhysicalSource => {
                    let target_filter = self.source_filter_end.get(&node).cloned().unwrap_or(node);
                    if enabled {
                        self.link_create_filter_to_filter(target_filter, meter)
                            .await?;
                    } else {
                        self.link_remove_filter_to_filter(target_filter, meter)
                            .await?;
                    }
                }
                NodeType::PhysicalTarget => {
                    if enabled {
                        self.link_create_filter_to_filter(node, meter).await?;
                    } else {
                        self.link_remove_filter_to_filter(node, meter).await?;
                    }
                }
                NodeType::VirtualSource => {
                    if let Some(filter) = self.source_filter_end.get(&node) {
                        if enabled {
                            self.link_create_filter_to_filter(*filter, meter).await?;
                        } else {
                            self.link_remove_filter_to_filter(*filter, meter).await?;
                        }
                    } else {
                        if enabled {
                            self.link_create_node_to_filter(node, meter).await?;
                        } else {
                            self.link_remove_node_to_filter(node, meter).await?;
                        }
                    }
                }
                NodeType::VirtualTarget => {
                    // Virtual Targets need to be attached / detached against the volume
                    if enabled {
                        self.link_create_node_to_filter(node, meter).await?;
                    } else {
                        self.link_remove_node_to_filter(node, meter).await?;
                    }
                }
            }
        }
        self.meter_enabled = enabled;
        Ok(())
    }

    fn get_node_volume(&self, id: Ulid) -> Result<u8> {
        let err = anyhow!("Node not Found: {}", id);
        let node_type = self.get_node_type(id).ok_or(err)?;

        let err = anyhow!("Unable to Locate Node");
        match node_type {
            NodeType::PhysicalSource => Ok(100),
            NodeType::VirtualSource => Ok(self.get_virtual_source(id).ok_or(err)?.volume),
            NodeType::PhysicalTarget => Ok(self.get_physical_target(id).ok_or(err)?.volume),
            NodeType::VirtualTarget => Ok(self.get_virtual_target(id).ok_or(err)?.volume),
        }
    }
}

/// Mixyard: the volume of a physical output strip's own filter. A strip that syncs with its devices
/// leaves the volume to them. Its mute is theirs too, but the strip is silent as well, so a device
/// that does not take the mute (or not yet) plays nothing.
pub(crate) fn target_filter_volume(target: &PhysicalTargetDevice) -> u8 {
    match target.mute_state {
        MuteState::Muted => 0,
        MuteState::Unmuted if target.sync_with_devices => 100,
        MuteState::Unmuted => target.volume,
    }
}

/// How long the echoes of a level Mixyard set may take.
const LEVEL_ECHO: Duration = Duration::from_millis(500);

trait VolumeManagerLocal {
    /// The target keeps its own level, and `volume` is another.
    fn keeps_level(&self, id: Ulid, volume: u8) -> bool;
    async fn volume_target_load_with_mute(&self, id: Ulid, volume: u8) -> Result<()>;
}

impl VolumeManagerLocal for PipewireManager {
    fn keeps_level(&self, id: Ulid, volume: u8) -> bool {
        (self.get_virtual_target(id))
            .is_some_and(|target| target.keep_level && target.volume != volume)
    }

    async fn volume_target_load_with_mute(&self, id: Ulid, volume: u8) -> Result<()> {
        let err = anyhow!("Unable to Locate Node");
        let node_type = self.get_node_type(id).ok_or(err)?;
        if !matches!(
            node_type,
            NodeType::PhysicalTarget | NodeType::VirtualTarget
        ) {
            bail!("Provided Source is a Source Node");
        }

        if node_type == NodeType::PhysicalTarget {
            let err = anyhow!("Unable to Locate Node");
            let node = self.get_physical_target(id).ok_or(err)?;
            self.filter_volume_set(id, target_filter_volume(node))
                .await?;
        } else {
            // Virtual Targets use pipewire, for the mute too
            let message = PipewireMessage::SetNodeVolume(id, volume);
            self.pipewire().send_message(message)?;
            let muted = self.get_target_mute_state(id).await? == MuteState::Muted;
            let message = PipewireMessage::SetNodeMute(id, muted);
            self.pipewire().send_message(message)?;
        }

        Ok(())
    }
}
