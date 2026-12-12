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
use pipeweaver_pipewire::{DeviceRoute, PipewireMessage, oneshot};
use pipeweaver_profile::MuteStates;
use pipeweaver_shared::{MuteState, MuteTarget, NodeType};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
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
    /// Mute or release the devices whose effective mute changed since
    /// `before` ([`Self::synced_device_mutes`]); see [`device_mute_action`].
    /// Mixyard mutes a device only while the desktop has it unmuted, and
    /// unmutes only a device it muted itself, so a mute set from the desktop
    /// survives. A device no synced source uses any more keeps the mute it
    /// has (muted is the safe side).
    async fn sync_device_mutes(&mut self, before: &HashMap<u32, bool>) -> Result<()>;
    /// One device's entry of [`Self::synced_device_mutes`]: `None` while no
    /// synced source uses it.
    fn synced_device_mute(&self, node: u32) -> Option<bool>;
    /// After a device joined or left a physical source, given its
    /// [`Self::synced_device_mute`] from before: like
    /// [`Self::sync_device_mutes`] for that one device (a newly attached
    /// microphone must not stay live behind a silent source).
    fn reconcile_device_mute(&mut self, node: u32, before: Option<bool>);
    /// Hold [`Self::reconcile_device_mute`] calls until
    /// [`Self::end_device_mute_batch`], which reconciles each device once,
    /// from its state before the batch: while a profile loads or a device
    /// joins several strips, a device must not be judged half-attached (a
    /// silent strip replayed first would mute it for an audible strip
    /// replayed next to unmute again).
    fn begin_device_mute_batch(&mut self);
    fn end_device_mute_batch(&mut self);
    /// The desktop changed a device's mute: an unmute ends Mixyard's
    /// ownership of the mute, so Mixyard never unmutes it later.
    fn device_mute_observed(&mut self, node: u32, muted: bool);
}

/// What a synced device's hardware mute needs.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DeviceMuteAction {
    Nothing,
    /// Mute it; Mixyard now owns that mute.
    Mute,
    /// Unmute it; Mixyard no longer owns a mute.
    Release,
}

/// Node id → (node name, the route Mixyard muted).
type OwnedMap = HashMap<u32, (Option<String>, DeviceRoute)>;

/// Mixyard: the device mutes Mixyard set in this daemon session, by node id
/// and node name, with the route each was set on. They outlive an engine
/// reset, so a reset neither costs Mixyard a mute it set nor hands it one it
/// did not (a device muted from the desktop stays the desktop's, whatever it
/// is attached to). A mute is released only on its route: a node that
/// switched to another input keeps that input's mute.
#[derive(Clone, Default)]
pub(crate) struct OwnedDeviceMutes(Arc<Mutex<OwnedMap>>);

impl OwnedDeviceMutes {
    fn map(&self) -> std::sync::MutexGuard<'_, OwnedMap> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn insert(&self, node: u32, name: Option<String>, route: DeviceRoute) {
        self.map().insert(node, (name, route));
    }

    /// The route Mixyard muted, if it owned the mute.
    pub(crate) fn remove(&self, node: u32) -> Option<DeviceRoute> {
        self.map().remove(&node).map(|(_, route)| route)
    }

    /// Owned only if recorded for this node under the same name: PipeWire may
    /// give another device the id after a restart.
    pub(crate) fn contains(&self, node: u32, name: Option<&str>) -> bool {
        self.map()
            .get(&node)
            .is_some_and(|(owned, _)| owned.as_deref() == name)
    }
}

/// `before` is the device's effective mute before the change (`None` when it
/// newly joined a synced source), `muted` the one after; `observed` is the
/// device's mute as PipeWire reports it and `owned` whether Mixyard muted it.
pub(crate) fn device_mute_action(
    before: Option<bool>,
    muted: bool,
    observed: bool,
    owned: bool,
) -> DeviceMuteAction {
    if before == Some(muted) {
        DeviceMuteAction::Nothing
    } else if muted && !observed {
        DeviceMuteAction::Mute
    } else if !muted && owned {
        DeviceMuteAction::Release
    } else {
        // Muted already (by the desktop, or by Mixyard before), or unmuting a
        // device whose mute Mixyard does not own.
        DeviceMuteAction::Nothing
    }
}

/// How long a device mute Mixyard sent stands in for PipeWire's report of it.
/// PipeWire reports a change within milliseconds, but may fold two quick
/// changes into one report, or report none when the value did not change.
const DEVICE_MUTE_ECHO: Duration = Duration::from_secs(2);

/// What a device mute report from PipeWire is, given the mute Mixyard sent
/// last and still waits to see reported (`sent`).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum DeviceMuteReport {
    /// The mute Mixyard sent last.
    Echo,
    /// An earlier mute Mixyard sent: the last one is still on its way.
    Earlier,
    /// Nothing Mixyard is waiting for: a change from outside.
    Outside,
}

pub(crate) fn device_mute_report(sent: Option<bool>, reported: bool) -> DeviceMuteReport {
    match sent {
        Some(sent) if sent == reported => DeviceMuteReport::Echo,
        Some(_) => DeviceMuteReport::Earlier,
        None => DeviceMuteReport::Outside,
    }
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
            match self.device_mute_action(node, before.get(&node).copied(), muted) {
                DeviceMuteAction::Nothing => {}
                DeviceMuteAction::Mute => mute.push(node),
                DeviceMuteAction::Release => self.release_device_mute(node),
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
                self.mute_device_if_unmuted(node);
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

    fn reconcile_device_mute(&mut self, node: u32, before: Option<bool>) {
        if let Some(batch) = self.device_mute_batch.as_mut() {
            batch.entry(node).or_insert(before);
            return;
        }
        let Some(muted) = self.synced_device_mute(node) else {
            return;
        };
        match self.device_mute_action(node, before, muted) {
            DeviceMuteAction::Nothing => {}
            // The desktop may have muted it since this manager last saw a
            // report: only a mute actually sent becomes Mixyard's.
            DeviceMuteAction::Mute => self.mute_device_if_unmuted(node),
            DeviceMuteAction::Release => self.release_device_mute(node),
        }
    }

    fn begin_device_mute_batch(&mut self) {
        // Batches nest (an attach inside a profile load): the outermost one reconciles.
        self.device_mute_batch_depth += 1;
        self.device_mute_batch.get_or_insert_with(HashMap::new);
    }

    fn end_device_mute_batch(&mut self) {
        debug_assert!(
            self.device_mute_batch_depth > 0,
            "unbalanced device mute batch"
        );
        self.device_mute_batch_depth = self.device_mute_batch_depth.saturating_sub(1);
        if self.device_mute_batch_depth > 0 {
            return;
        }
        let Some(batch) = self.device_mute_batch.take() else {
            return;
        };
        for (node, before) in batch {
            self.reconcile_device_mute(node, before);
        }
    }

    fn device_mute_observed(&mut self, node: u32, muted: bool) {
        match device_mute_report(self.sent_device_mute(node), muted) {
            DeviceMuteReport::Echo => {
                self.sent_device_mutes.remove(&node);
                return;
            }
            // An unmute Mixyard sent before its last mute must not cost that
            // mute its ownership.
            DeviceMuteReport::Earlier => return,
            DeviceMuteReport::Outside => {
                self.sent_device_mutes.remove(&node);
            }
        }
        if !muted && self.owned_device_mutes.remove(node).is_some() {
            debug!("Device {node} unmuted outside Mixyard; its mute is no longer Mixyard's");
        }
    }
}

trait MuteManagerLocal {
    fn device_mute_action(&self, node: u32, before: Option<bool>, muted: bool) -> DeviceMuteAction;
    fn release_device_mute(&mut self, node: u32);
    fn observed_device_mute(&self, node: u32) -> bool;
    fn sent_device_mute(&self, node: u32) -> Option<bool>;
    fn device_name(&self, node: u32) -> Option<String>;
    fn mute_device_if_unmuted(&mut self, node: u32);
    fn get_source_mute_states(&self, source: Ulid) -> Result<&MuteStates>;
    fn get_source_mute_states_mut(&mut self, source: Ulid) -> Result<&mut MuteStates>;
    fn is_device_effectively_muted(&self, node_id: u32) -> bool;
}

impl MuteManagerLocal for PipewireManager {
    fn device_mute_action(&self, node: u32, before: Option<bool>, muted: bool) -> DeviceMuteAction {
        let observed = self.observed_device_mute(node);
        let name = self.device_name(node);
        let owned = self.owned_device_mutes.contains(node, name.as_deref());
        device_mute_action(before, muted, observed, owned)
    }

    /// The device's mute: the one Mixyard sent last while PipeWire has not
    /// reported it yet, otherwise the one PipeWire last reported. The node
    /// list is current before a new device is attached; the device map is
    /// filled after it.
    fn observed_device_mute(&self, node: u32) -> bool {
        if let Some(sent) = self.sent_device_mute(node) {
            return sent;
        }
        self.device_nodes
            .get(&node)
            .map(|device| device.muted)
            .or_else(|| {
                self.node_list
                    .values()
                    .flatten()
                    .find(|device| device.node_id == node)
                    .map(|device| device.muted)
            })
            .unwrap_or(false)
    }

    /// The device's PipeWire node name, from the same places as its mute.
    fn device_name(&self, node: u32) -> Option<String> {
        if let Some(device) = self.device_nodes.get(&node) {
            return device.name.clone();
        }
        self.node_list
            .values()
            .flatten()
            .find(|device| device.node_id == node)
            .and_then(|device| device.name.clone())
    }

    fn sent_device_mute(&self, node: u32) -> Option<bool> {
        self.sent_device_mutes
            .get(&node)
            .filter(|(_, at)| at.elapsed() < DEVICE_MUTE_ECHO)
            .map(|(muted, _)| *muted)
    }

    /// Mute a device (once its fade has played, or when an attach or detach
    /// leaves it silent). The desktop may have muted it while this manager
    /// could not see the report: PipeWire's thread, which has, mutes it only
    /// if it is still unmuted (or its muted report predates an unmute Mixyard
    /// sent), and only a mute it sent becomes Mixyard's.
    fn mute_device_if_unmuted(&mut self, node: u32) {
        let (tx, rx) = oneshot::channel();
        let sent = self
            .pipewire()
            .send_message(PipewireMessage::MuteDeviceIfUnmuted(node, tx))
            .and_then(|()| rx.recv().map_err(|e| anyhow!("no answer: {e}"))?);
        match sent {
            Ok(Some(route)) => {
                debug!("Device {node} effectively muted: true");
                self.owned_device_mutes
                    .insert(node, self.device_name(node), route);
                self.sent_device_mutes.insert(node, (true, Instant::now()));
            }
            Ok(None) => debug!("Device {node} was already muted outside Mixyard"),
            Err(e) => warn!("Could not mute device {node}: {e}"),
        }
    }

    fn release_device_mute(&mut self, node: u32) {
        let Some(route) = self.owned_device_mutes.remove(node) else {
            return;
        };
        match self
            .pipewire()
            .send_message(PipewireMessage::ReleaseDeviceMute(node, route))
        {
            Ok(()) => {
                debug!("Device {node} effectively muted: false");
                self.sent_device_mutes.insert(node, (false, Instant::now()));
            }
            // Its mute is no longer Mixyard's either way.
            Err(e) => debug!("Device {node} left muted: {e}"),
        }
    }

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

#[cfg(test)]
mod tests {
    use super::{
        DeviceMuteAction::*, DeviceMuteReport, OwnedDeviceMutes, device_mute_action,
        device_mute_report,
    };
    use pipeweaver_pipewire::DeviceRoute;

    #[test]
    fn a_desktop_mute_survives_attach_and_reset() {
        // First attach (or the first attach after an engine reset) of a
        // desktop-muted device to an audible source: left muted.
        assert_eq!(device_mute_action(None, false, true, false), Nothing);
        // A second attach to another audible strip: nothing changes.
        assert_eq!(device_mute_action(Some(false), false, true, false), Nothing);
        // Its source is muted and unmuted again: the desktop mute stays.
        assert_eq!(device_mute_action(Some(false), true, true, false), Nothing);
        assert_eq!(device_mute_action(Some(true), false, true, false), Nothing);
    }

    #[test]
    fn a_muted_device_joining_a_silent_source_keeps_its_owner() {
        // A desktop-muted device attached to a silent source: not Mixyard's...
        assert_eq!(device_mute_action(None, true, true, false), Nothing);
        // ...so attaching it to an audible strip too leaves it muted.
        assert_eq!(device_mute_action(Some(true), false, true, false), Nothing);
        // A mute Mixyard set before an engine reset is still its own, and is
        // released once the source is audible.
        assert_eq!(device_mute_action(None, true, true, true), Nothing);
        assert_eq!(device_mute_action(Some(true), false, true, true), Release);
    }

    #[test]
    fn owned_device_mutes_need_the_same_device() {
        let owned = OwnedDeviceMutes::default();
        let route = DeviceRoute {
            device: 1,
            index: 4,
        };
        owned.insert(41, Some("mic".into()), route);
        let after_reset = owned.clone();
        assert!(after_reset.contains(41, Some("mic")));
        // Another device given the id (PipeWire restarted): not Mixyard's.
        assert!(!after_reset.contains(41, Some("headset")));
        assert!(!after_reset.contains(42, Some("mic")));
        // Released on the route it was set on.
        assert_eq!(after_reset.remove(41), Some(route));
        assert!(!owned.contains(41, Some("mic")));
        assert_eq!(owned.remove(41), None);
    }

    #[test]
    fn mixyard_releases_only_its_own_mute() {
        // A live device joins a silent source: Mixyard mutes and owns it.
        assert_eq!(device_mute_action(None, true, false, false), Mute);
        assert_eq!(device_mute_action(Some(false), true, false, false), Mute);
        // The source becomes audible: Mixyard releases its own mute.
        assert_eq!(device_mute_action(Some(true), false, true, true), Release);
        // A live device joins an audible source: nothing to release.
        assert_eq!(device_mute_action(None, false, false, false), Nothing);
        // Unchanged effective state never touches the hardware.
        assert_eq!(device_mute_action(Some(true), true, false, true), Nothing);
    }

    #[test]
    fn a_quick_unmute_and_mute_leaves_the_device_muted_and_owned() {
        // Mixyard owns a device's mute and releases it: it sends an unmute,
        // which PipeWire has not reported yet (the device still reads muted).
        assert_eq!(device_mute_action(Some(true), false, true, true), Release);
        let mut sent = Some(false);
        // The source falls silent again before the report: the sent unmute
        // stands in for it, so Mixyard mutes the device again (the stale
        // report would have said "muted already" and done nothing).
        let reported = true;
        let observed = sent.unwrap_or(reported);
        assert_eq!(device_mute_action(Some(false), true, observed, false), Mute);
        sent = Some(true);
        // The unmute is reported first: not a desktop unmute, so the new mute
        // stays Mixyard's.
        assert_eq!(device_mute_report(sent, false), DeviceMuteReport::Earlier);
        // Then the mute itself; afterwards reports are the desktop's.
        assert_eq!(device_mute_report(sent, true), DeviceMuteReport::Echo);
        assert_eq!(device_mute_report(None, false), DeviceMuteReport::Outside);
    }
}
