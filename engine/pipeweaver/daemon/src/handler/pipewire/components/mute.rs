//! Mute buttons and target mutes.
//!
//! Each source has two mute buttons. An active button silences the source in
//! the mixes its list names, or in every mix when the list is empty; the
//! matrix ramps those sends to exact zero. Nothing here creates or removes
//! links. Targets mute through their own volume filter or node, as before.

use crate::handler::pipewire::components::filters::FilterManagement;
use crate::handler::pipewire::components::matrix::MatrixManagement;
use crate::handler::pipewire::components::node::NodeManagement;
use crate::handler::pipewire::components::profile::ProfileManagement;
use crate::handler::pipewire::manager::PipewireManager;
use anyhow::{Result, anyhow, bail};
use log::{debug, info, warn};
use pipeweaver_pipewire::PipewireMessage;
use pipeweaver_profile::MuteStates;
use pipeweaver_shared::{MuteState, MuteTarget, NodeType};
use std::collections::HashMap;
use ulid::Ulid;

pub(crate) trait MuteManager {
    /// Add `mix` to (or, with `covered` false, remove it from) the mixes a
    /// mute button silences.
    async fn set_mute_button_mix(
        &mut self,
        id: Ulid,
        button: MuteTarget,
        mix: Ulid,
        covered: bool,
    ) -> Result<()>;
    /// Make a mute button silence every mix again.
    async fn clear_mute_button_mixes(&mut self, id: Ulid, button: MuteTarget) -> Result<()>;

    /// Press or release a mute button.
    async fn set_source_mute_state(
        &mut self,
        id: Ulid,
        button: MuteTarget,
        state: MuteState,
    ) -> Result<()>;
    async fn set_target_mute_state(&mut self, id: Ulid, state: MuteState) -> Result<()>;

    async fn get_target_mute_state(&self, target: Ulid) -> Result<MuteState>;

    /// Every device that feeds a physical source set to sync with its
    /// devices, and whether it is effectively muted right now (every source it
    /// feeds, synced or not, is silent in every mix).
    fn synced_device_mutes(&self) -> HashMap<u32, bool>;
    /// Mute or unmute the devices whose effective mute changed since `before`
    /// ([`Self::synced_device_mutes`]). Only a change touches the hardware, so
    /// an explicit device mute stays until the device's state changes, and a
    /// device no synced source uses any more keeps the mute it has (Mixyard
    /// cannot tell whether it or the user muted it; muted is the safe side).
    async fn sync_device_mutes(&mut self, before: &HashMap<u32, bool>) -> Result<()>;
    /// One device's entry of [`Self::synced_device_mutes`]: `None` while no
    /// synced source uses it.
    fn synced_device_mute(&self, node: u32) -> Option<bool>;
    /// After a device joined or left a physical source, given its
    /// [`Self::synced_device_mute`] from before: like
    /// [`Self::sync_device_mutes`] for that one device. It changes only when
    /// its effective mute changed or it newly joined a synced source (a newly
    /// attached microphone must not stay live behind a silent source), so a
    /// mute set from the desktop survives attaching it to another strip.
    fn reconcile_device_mute(&self, node: u32, before: Option<bool>);
}

impl MuteManager for PipewireManager {
    async fn set_mute_button_mix(
        &mut self,
        id: Ulid,
        button: MuteTarget,
        mix: Ulid,
        covered: bool,
    ) -> Result<()> {
        self.get_source_mute_states(id)?;
        self.profile
            .set_mute_button_mix(id, button, mix, covered)
            .map_err(|e| anyhow!(e))
    }

    async fn clear_mute_button_mixes(&mut self, id: Ulid, button: MuteTarget) -> Result<()> {
        self.get_source_mute_states_mut(id)?.mute_targets[button].clear();
        Ok(())
    }

    async fn set_source_mute_state(
        &mut self,
        id: Ulid,
        button: MuteTarget,
        state: MuteState,
    ) -> Result<()> {
        let states = self.get_source_mute_states_mut(id)?;
        match state {
            MuteState::Muted => {
                states.mute_state.insert(button);
            }
            MuteState::Unmuted => {
                states.mute_state.remove(&button);
            }
        }
        debug!("Source {id} mute button {button:?} now {state:?}");
        Ok(())
    }

    async fn set_target_mute_state(&mut self, id: Ulid, state: MuteState) -> Result<()> {
        let node_type = self.get_node_type(id).ok_or(anyhow!("Unknown Node"))?;
        if !matches!(
            node_type,
            NodeType::PhysicalTarget | NodeType::VirtualTarget
        ) {
            bail!("Provided Target is a Source Node");
        }

        // Attempt to Grab the 'Unmuted' Volume for this Target
        let err = anyhow!("Unable to Locate Target");
        let profile_volume = if node_type == NodeType::PhysicalTarget {
            self.get_physical_target(id).ok_or(err)?.volume
        } else {
            self.get_virtual_target(id).ok_or(err)?.volume
        };

        // Get the Current Mute state in a mutable form (we can safely unwrap here, missing nodes
        // would have failed above)
        let current_state = if node_type == NodeType::PhysicalTarget {
            let device = self.get_physical_target_mut(id).unwrap();
            &mut device.mute_state
        } else {
            let device = self.get_virtual_target_mut(id).unwrap();
            &mut device.mute_state
        };

        if current_state == &state {
            info!("No Change Made, new state is same as current state");
            return Ok(());
        }

        // Update the profile mute state
        *current_state = state;

        if node_type == NodeType::PhysicalTarget {
            let err = anyhow!("Unable to Locate Target");
            let node = self.get_physical_target(id).ok_or(err)?;

            if node.sync_with_devices {
                let state = match state {
                    MuteState::Unmuted => false,
                    MuteState::Muted => true,
                };

                let devices = self.physical_target.get(&id);
                if let Some(devices) = devices {
                    for device in devices {
                        let message = PipewireMessage::SetDeviceMute(*device, state);
                        self.pipewire().send_message(message)?;
                    }
                }
            } else {
                // Attempt to apply the 'Muted' / 'Unmuted' volume to the filter
                match state {
                    MuteState::Unmuted => self.filter_volume_set(id, profile_volume).await?,
                    MuteState::Muted => self.filter_volume_set(id, 0).await?,
                }
            }
        } else {
            // Apply mute state to Pipewire
            let message = PipewireMessage::SetNodeMute(
                id,
                match state {
                    MuteState::Unmuted => false,
                    MuteState::Muted => true,
                },
            );
            let _ = self.pipewire().send_message(message);
        }

        Ok(())
    }

    async fn get_target_mute_state(&self, target: Ulid) -> Result<MuteState> {
        let node_type = self.get_node_type(target).ok_or(anyhow!("Unknown Node"))?;
        if !matches!(
            node_type,
            NodeType::PhysicalTarget | NodeType::VirtualTarget
        ) {
            bail!("Provided Source is a Target Node");
        }

        let err = anyhow!("Unable to Find Target");
        let state = if node_type == NodeType::PhysicalTarget {
            &self.get_physical_target(target).ok_or(err)?.mute_state
        } else {
            &self.get_virtual_target(target).ok_or(err)?.mute_state
        };

        Ok(*state)
    }

    fn synced_device_mutes(&self) -> HashMap<u32, bool> {
        let mut devices = HashMap::new();
        for (source, nodes) in &self.physical_source {
            let synced = self
                .get_physical_source(*source)
                .is_some_and(|device| device.sync_with_devices);
            if !synced {
                continue;
            }
            for &node in nodes {
                devices
                    .entry(node)
                    .or_insert_with(|| self.is_device_effectively_muted(node));
            }
        }
        devices
    }

    async fn sync_device_mutes(&mut self, before: &HashMap<u32, bool>) -> Result<()> {
        let after = self.synced_device_mutes();
        let mut mute = vec![];
        for (&node, &muted) in &after {
            if before.get(&node) == Some(&muted) {
                continue;
            }
            debug!("Device {node} effectively muted: {muted}");
            if muted {
                mute.push(node);
            } else {
                let _ = self
                    .pipewire()
                    .send_message(PipewireMessage::SetDeviceMute(node, false));
            }
        }
        if !mute.is_empty() {
            // Let the matrix finish its fade first; muting the hardware at
            // once would cut the signal mid-fade. If the callback does not
            // confirm it, mute anyway: the device is silent in every mix.
            if let Err(e) = self.matrix_wait_fade().await {
                warn!("Muting devices without a confirmed matrix fade: {e}");
            }
            for node in mute {
                let _ = self
                    .pipewire()
                    .send_message(PipewireMessage::SetDeviceMute(node, true));
            }
        }
        Ok(())
    }

    fn synced_device_mute(&self, node: u32) -> Option<bool> {
        let synced = self
            .physical_source
            .iter()
            .filter(|(_, devices)| devices.contains(&node))
            .any(|(source, _)| {
                self.get_physical_source(*source)
                    .is_some_and(|device| device.sync_with_devices)
            });
        synced.then(|| self.is_device_effectively_muted(node))
    }

    fn reconcile_device_mute(&self, node: u32, before: Option<bool>) {
        if let Some(muted) = self.synced_device_mute(node)
            && before != Some(muted)
        {
            debug!("Device {node} effectively muted: {muted}");
            let _ = self
                .pipewire()
                .send_message(PipewireMessage::SetDeviceMute(node, muted));
        }
    }
}

trait MuteManagerLocal {
    fn get_source_mute_states(&self, source: Ulid) -> Result<&MuteStates>;
    fn get_source_mute_states_mut(&mut self, source: Ulid) -> Result<&mut MuteStates>;
    fn is_device_effectively_muted(&self, node_id: u32) -> bool;
}

impl MuteManagerLocal for PipewireManager {
    fn get_source_mute_states(&self, source: Ulid) -> Result<&MuteStates> {
        let node_type = self.get_node_type(source).ok_or(anyhow!("Unknown Node"))?;
        let err = anyhow!("Unable to Find Source");
        match node_type {
            NodeType::PhysicalSource => {
                Ok(&self.get_physical_source(source).ok_or(err)?.mute_states)
            }
            NodeType::VirtualSource => Ok(&self.get_virtual_source(source).ok_or(err)?.mute_states),
            _ => bail!("Provided Source is a Target Node"),
        }
    }

    fn get_source_mute_states_mut(&mut self, source: Ulid) -> Result<&mut MuteStates> {
        let node_type = self.get_node_type(source).ok_or(anyhow!("Unknown Node"))?;
        let err = anyhow!("Unable to Find Source");
        match node_type {
            NodeType::PhysicalSource => {
                Ok(&mut self.get_physical_source_mut(source).ok_or(err)?.mute_states)
            }
            NodeType::VirtualSource => {
                Ok(&mut self.get_virtual_source_mut(source).ok_or(err)?.mute_states)
            }
            _ => bail!("Provided Source is a Target Node"),
        }
    }

    /// A device is effectively muted when every physical source it feeds is
    /// silent in every mix; a device feeding none is muted too.
    fn is_device_effectively_muted(&self, node_id: u32) -> bool {
        self.physical_source
            .iter()
            .filter(|(_, devices)| devices.contains(&node_id))
            .all(|(source, _)| self.profile.is_source_silent(*source))
    }
}
