//! Mixyard: microphone consent and output arming.
//!
//! An attachment (a real device on a physical source or target strip) only says where a device
//! belongs. Audio moves through it only while the device holds a grant from the current engine
//! session:
//!
//! - **Consent** lets Mixyard capture from a real input (a source or duplex node).
//! - **Arming** lets Mixyard play into a real output (a sink or duplex node).
//!
//! A grant names the device by its node name and its PipeWire `object.serial`. PipeWire never
//! reuses a serial while it runs, so a device that goes away and comes back, or another node
//! that takes over its id, holds no grant. Grants live in the [`PipewireManager`], which every
//! engine start creates anew: a daemon restart, an audio reset, a buffer-size change, a crash
//! or a PipeWire restart forgets them all. They are never written to the profile. What the profile
//! holds is which devices the user allowed: with those, `known.rs` gives a new grant without a
//! question to a device that is for certain the same one, if the user wants it at every start (as
//! for outputs from the first arming on, for microphones only when switched on), and to any other
//! only when the user says so.
//!
//! Every link to or from a real device is created by [`SessionGrants::capture_link`] and
//! [`SessionGrants::playback_link`], and refused once more where links are made
//! (`links.rs`), so link recovery cannot bring one back without a grant either.
//!
//! A revoke or a disarm also cuts the device off in the PipeWire thread as soon as the daemon
//! gets it ([`device_cut_ahead`]), so a command that waits for PipeWire does not hold it up.

use crate::handler::pipewire::components::filters::FilterManagement;
use crate::handler::pipewire::components::level::{By, OutputLevel};
use crate::handler::pipewire::components::links::LinkManagement;
use crate::handler::pipewire::components::mute::MuteManager;
use crate::handler::pipewire::components::node::NodeManagement;
use crate::handler::pipewire::components::physical::PhysicalDevices;
use crate::handler::pipewire::manager::PipewireManager;
use anyhow::{Result, anyhow, bail};
use log::{debug, info, warn};
use pipeweaver_ipc::commands::{APICommand, AttachmentState};
use pipeweaver_pipewire::{
    CutDevice, CutSide, DeviceCut, DeviceCutter, DeviceNode, LinkType, MediaClass,
};
use pipeweaver_profile::PhysicalDeviceDescriptor;
use pipeweaver_shared::{DeviceType, NodeType};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;
use ulid::Ulid;

/// How long a new capture bridge may take to start before the grant is withdrawn, so a stuck
/// filter cannot hold the daemon's command queue (and a revoke waiting in it).
const BRIDGE_READY_TIMEOUT: Duration = Duration::from_secs(5);

/// What a grant allows.
#[derive(Debug, Copy, Clone, Eq, PartialEq, Hash)]
pub(crate) enum Grant {
    /// Capture from a real input (microphone consent).
    Capture,
    /// Play into a real output (arming).
    Playback,
}

/// One appearance of a device: its node name and the serial PipeWire gave this node.
#[derive(Debug, Clone, Eq, PartialEq, Hash)]
struct DeviceIdentity {
    name: String,
    serial: u32,
}

impl DeviceIdentity {
    fn of(node: &DeviceNode) -> Option<Self> {
        Some(Self {
            name: node.name.clone()?,
            serial: node.serial,
        })
    }
}

/// The grants of one engine session.
#[derive(Debug, Default)]
pub(crate) struct Grants {
    capture: HashSet<DeviceIdentity>,
    playback: HashSet<DeviceIdentity>,
    /// The serials of the devices that hold their grant because they came back (`known.rs`), not
    /// from a click.
    by_itself: HashSet<(Grant, u32)>,
}

impl Grants {
    fn set(&mut self, grant: Grant) -> &mut HashSet<DeviceIdentity> {
        match grant {
            Grant::Capture => &mut self.capture,
            Grant::Playback => &mut self.playback,
        }
    }

    pub(crate) fn allows(&self, grant: Grant, node: &DeviceNode) -> bool {
        let set = match grant {
            Grant::Capture => &self.capture,
            Grant::Playback => &self.playback,
        };
        DeviceIdentity::of(node).is_some_and(|identity| set.contains(&identity))
    }

    /// Grants `grant` to this appearance of the device. Refused for a node without a name and
    /// for a node of the wrong direction.
    pub(crate) fn give(&mut self, grant: Grant, node: &DeviceNode) -> Result<()> {
        let fits = match grant {
            Grant::Capture => matches!(node.node_class, MediaClass::Source | MediaClass::Duplex),
            Grant::Playback => matches!(node.node_class, MediaClass::Sink | MediaClass::Duplex),
        };
        if !fits {
            bail!(match grant {
                Grant::Capture => "This device is not an input",
                Grant::Playback => "This device is not an output",
            });
        }
        let identity = DeviceIdentity::of(node)
            .ok_or_else(|| anyhow!("This PipeWire node has no node.name"))?;
        self.set(grant).insert(identity);
        Ok(())
    }

    /// Withdraws `grant` from this node.
    pub(crate) fn take(&mut self, grant: Grant, node: &DeviceNode) {
        self.set(grant)
            .retain(|identity| identity.serial != node.serial);
        self.by_itself.remove(&(grant, node.serial));
    }

    /// The device with this serial got its grant without a click.
    pub(crate) fn came_back(&mut self, grant: Grant, serial: u32) {
        self.by_itself.insert((grant, serial));
    }

    pub(crate) fn is_back_by_itself(&self, grant: Grant, node: &DeviceNode) -> bool {
        self.allows(grant, node) && self.by_itself.contains(&(grant, node.serial))
    }

    /// The node with this serial is gone: none of its grants can apply again.
    pub(crate) fn forget(&mut self, serial: u32) {
        self.capture.retain(|identity| identity.serial != serial);
        self.playback.retain(|identity| identity.serial != serial);
        self.by_itself.retain(|(_, by_itself)| *by_itself != serial);
    }
}

/// Cuts devices off in the engine running now. There is one engine per daemon.
static CUTTER: Mutex<Option<DeviceCutter>> = Mutex::new(None);

pub(crate) fn device_cuts_through(cutter: Option<DeviceCutter>) {
    *CUTTER.lock().unwrap_or_else(PoisonError::into_inner) = cutter;
}

/// If `command` revokes consent or disarms, takes the device's audio away at once, before the
/// command waits its turn. Hold the cut until the command was handled: until then the grant is
/// still there, and a command before it may link the device.
pub(crate) fn device_cut_ahead(command: &APICommand) -> Option<DeviceCut> {
    let (device, side) = match command {
        APICommand::SetMicConsent(node, _, false) => (CutDevice::Node(*node), CutSide::Capture),
        APICommand::SetOutputArmed(node, _, false) => (CutDevice::Node(*node), CutSide::Playback),
        APICommand::WithdrawDevice(direction, name) => {
            let side = match direction {
                DeviceType::Source => CutSide::Capture,
                DeviceType::Target => CutSide::Playback,
            };
            (CutDevice::Named(name.clone()), side)
        }
        _ => return None,
    };
    let cutter = CUTTER.lock().unwrap_or_else(PoisonError::into_inner);
    cutter.as_ref().map(|cutter| cutter.cut(device, side))
}

fn lists(attached: &[PhysicalDeviceDescriptor], name: &Option<String>) -> bool {
    name.is_some() && attached.iter().any(|device| &device.name == name)
}

pub(crate) trait SessionGrants {
    fn capture_allowed(&self, node_id: u32) -> bool;
    fn playback_allowed(&self, node_id: u32) -> bool;

    /// Brings a real input into a physical source strip through its bridge, if the input has
    /// consent; does nothing otherwise. A link that fails withdraws the consent (unlinking the
    /// input everywhere), so a device is never reported active without its links.
    async fn capture_link(&mut self, node_id: u32, strip: Ulid) -> Result<()>;
    /// Takes a real input out of a physical source strip, and removes its bridge once no strip
    /// uses it.
    async fn capture_unlink(&mut self, node_id: u32, strip: Ulid) -> Result<()>;
    /// Links a physical or virtual target strip to a real output, if the output is armed; does
    /// nothing otherwise. A link that fails disarms the output, as for [`Self::capture_link`], and
    /// so does a device whose mute and volume cannot be brought to the strip's (`level.rs`); both are
    /// an error here.
    async fn playback_link(&mut self, strip: Ulid, node_id: u32, by: By) -> Result<()>;
    /// Unlinks a target strip from a real output.
    async fn playback_unlink(&mut self, strip: Ulid, node_id: u32) -> Result<()>;

    /// Whether `listing` is the id under which the daemon lists this device now. Every listing gets
    /// a new one, so it also tells apart what PipeWire does not: after its restart node ids and
    /// serials start over, and two identical devices can swap names (#167, #189).
    fn is_listing(&self, node_id: u32, listing: Ulid) -> bool;

    /// Grants microphone consent. That needs the listing the caller saw, so a device that changed
    /// since is not granted by mistake (see [`Self::is_listing`]).
    async fn mic_consent(&mut self, node_id: u32, listing: Ulid) -> Result<()>;
    /// Arms a real output, like [`Self::mic_consent`].
    async fn output_arm(&mut self, node_id: u32, listing: Ulid, by: By) -> Result<()>;
    /// Revokes consent or disarms, whichever device this is: it only ever takes audio away.
    async fn grant_take(&mut self, node_id: u32, grant: Grant) -> Result<()>;

    /// Whether a dropped link to or from a real device should come back: only while the
    /// device still holds its grant and the user has not detached it.
    fn device_link_wanted(&self, source: &LinkType, target: &LinkType) -> bool;
    /// A dropped link to or from a real device could not be made again: withdraw that
    /// device's grant, as a failed [`Self::capture_link`] or [`Self::playback_link`] does.
    async fn device_link_failed(&mut self, source: &LinkType, target: &LinkType);
    /// Why each attachment of each strip is or is not linked, in attachment order.
    fn attachment_states(&self) -> HashMap<Ulid, Vec<AttachmentState>>;
}

impl SessionGrants for PipewireManager {
    fn is_listing(&self, node_id: u32, listing: Ulid) -> bool {
        (self.node_list.values().flatten())
            .any(|device| device.node_id == node_id && device.id == listing)
    }

    fn capture_allowed(&self, node_id: u32) -> bool {
        (self.device_nodes.get(&node_id))
            .is_some_and(|node| self.grants.allows(Grant::Capture, node))
    }

    fn playback_allowed(&self, node_id: u32) -> bool {
        (self.device_nodes.get(&node_id))
            .is_some_and(|node| self.grants.allows(Grant::Playback, node))
    }

    async fn capture_link(&mut self, node_id: u32, strip: Ulid) -> Result<()> {
        if !self.capture_allowed(node_id) {
            debug!(
                "Input {} has no consent, not linking it to {}",
                node_id, strip
            );
            return Ok(());
        }
        if let Err(e) = self.capture_link_granted(node_id, strip).await {
            warn!("Linking input {node_id} to {strip} failed, withdrawing its consent: {e}");
            self.grant_withdraw(node_id, Grant::Capture).await;
        }
        Ok(())
    }

    async fn capture_unlink(&mut self, node_id: u32, strip: Ulid) -> Result<()> {
        let mut result = Ok(());
        if let Some(&(_, get)) = self.bridged_filters.get(&node_id) {
            result = self.link_remove_filter_to_filter(get, strip).await;
        }
        let before = self.synced_device_mute(node_id);
        if let Some(users) = self.physical_source.get_mut(&strip) {
            users.retain(|user| *user != node_id);
        }
        self.reconcile_device_mute(node_id, before);
        if self.physical_source.get(&strip).is_none_or(Vec::is_empty) {
            // Nor does its effects' delay go on repeating what the microphone heard.
            self.effects_flush(strip);
        }

        let used = self
            .physical_source
            .values()
            .flatten()
            .any(|&user| user == node_id);
        if !used && let Some((put, get)) = self.bridged_filters.remove(&node_id) {
            let put = self.filter_remove(put).await;
            let get = self.filter_remove(get).await;
            result = result.and(put).and(get);
        }
        result
    }

    async fn playback_link(&mut self, strip: Ulid, node_id: u32, by: By) -> Result<()> {
        if !self.playback_allowed(node_id) {
            debug!(
                "Output {} is not armed, not linking {} to it",
                node_id, strip
            );
            return Ok(());
        }
        let linked = self.playback_link_armed(strip, node_id, by).await;
        if let Err(e) = &linked {
            warn!("Linking {strip} to output {node_id} failed, disarming it: {e}");
            self.grant_withdraw(node_id, Grant::Playback).await;
        }
        linked
    }

    async fn playback_unlink(&mut self, strip: Ulid, node_id: u32) -> Result<()> {
        // A volume sync still waiting for this device's echo would swallow its next change.
        self.pending_volume_syncs.remove(&node_id);
        match self.get_node_type(strip) {
            Some(NodeType::PhysicalTarget) => {
                self.link_remove_filter_to_unmanaged(strip, node_id).await
            }
            Some(NodeType::VirtualTarget) => {
                self.link_remove_node_to_unmanaged(strip, node_id).await
            }
            _ => bail!("{} is not a target strip", strip),
        }
    }

    async fn grant_take(&mut self, node_id: u32, grant: Grant) -> Result<()> {
        let node = (self.device_nodes.get(&node_id).cloned())
            .ok_or_else(|| anyhow!("Unknown device {}", node_id))?;
        self.grants.take(grant, &node);
        let mut result = Ok(());
        if grant == Grant::Playback {
            info!("Output disarmed: {:?}", node.name);
            self.output_release(node_id);
            // Every strip, not only those listing the device: nothing may keep playing into it.
            let targets = &self.profile.devices.targets;
            let strips: Vec<Ulid> = (targets.physical_devices.iter())
                .map(|strip| strip.description.id)
                .chain((targets.virtual_devices.iter()).map(|strip| strip.description.id))
                .collect();
            for strip in strips {
                result = result.and(self.playback_unlink(strip, node_id).await);
            }
            return result;
        }

        info!("Consent revoked for {:?}", node.name);
        let strips: Vec<Ulid> = (self.physical_source.iter())
            .filter(|(_, users)| users.contains(&node_id))
            .map(|(strip, _)| *strip)
            .collect();
        // The device's mute is judged once it has left every strip.
        self.begin_device_mute_batch();
        for strip in strips {
            result = result.and(self.capture_unlink(node_id, strip).await);
        }
        self.end_device_mute_batch();
        // A bridge no strip uses any more (a link that failed half-way).
        if let Some((put, get)) = self.bridged_filters.remove(&node_id) {
            result = result.and(self.filter_remove(put).await);
            result = result.and(self.filter_remove(get).await);
        }
        result
    }

    async fn mic_consent(&mut self, node_id: u32, listing: Ulid) -> Result<()> {
        let node = (self.device_nodes.get(&node_id).cloned())
            .ok_or_else(|| anyhow!("Unknown device {}", node_id))?;
        if !self.is_listing(node_id, listing) {
            bail!("This device changed since it was listed; check it again before granting");
        }
        if self.name_is_shared(&node.name, DeviceType::Source) {
            bail!(
                "More than one input is named {:?}, so consent could reach the wrong one",
                node.name.as_deref().unwrap_or_default()
            );
        }
        self.grants.give(Grant::Capture, &node)?;
        info!("Consent granted for {:?}", node.name);
        if !node.is_usable {
            return Ok(());
        }
        let strips: Vec<Ulid> = (self.profile.devices.sources.physical_devices.iter())
            .filter(|strip| lists(&strip.attached_devices, &node.name))
            .map(|strip| strip.description.id)
            // Not those it feeds already, which would lose it for a moment.
            .filter(|id| {
                let users = self.physical_source.get(id);
                !users.is_some_and(|users| users.contains(&node_id))
            })
            .collect();
        // The device's mute is judged once it has joined every strip.
        self.begin_device_mute_batch();
        let mut result = Ok(());
        for strip in strips {
            result = result.and(self.capture_link(node_id, strip).await);
        }
        self.end_device_mute_batch();
        // A link that failed withdrew the consent again (see capture_link).
        if result.is_ok() && !self.capture_allowed(node_id) {
            bail!(
                "Linking {:?} failed, so its consent was withdrawn",
                node.name.as_deref().unwrap_or_default()
            );
        }
        result
    }

    async fn output_arm(&mut self, node_id: u32, listing: Ulid, by: By) -> Result<()> {
        let node = (self.device_nodes.get(&node_id).cloned())
            .ok_or_else(|| anyhow!("Unknown device {}", node_id))?;
        let targets = &self.profile.devices.targets;
        let strips: Vec<Ulid> = (targets.physical_devices.iter())
            .map(|strip| (strip.description.id, &strip.attached_devices))
            .chain(
                (targets.virtual_devices.iter())
                    .map(|strip| (strip.description.id, &strip.attached_devices)),
            )
            .filter(|(_, attached)| lists(attached, &node.name))
            .map(|(strip, _)| strip)
            .collect();

        if !self.is_listing(node_id, listing) {
            bail!("This device changed since it was listed; check it again before arming");
        }
        if self.name_is_shared(&node.name, DeviceType::Target) {
            bail!(
                "More than one output is named {:?}, so the wrong one could play",
                node.name.as_deref().unwrap_or_default()
            );
        }
        if self.playback_allowed(node_id) {
            // It plays already (a link that fails takes the arming back).
            return Ok(());
        }
        self.grants.give(Grant::Playback, &node)?;
        info!("Output armed: {:?}", node.name);
        if !node.is_usable {
            return Ok(());
        }
        for strip in strips {
            // One that fails disarmed the output again (see playback_link).
            let Err(e) = self.playback_link(strip, node_id, by).await else {
                continue;
            };
            // The likely reason: PipeWire allows one link between two ports, and another
            // program's is left alone.
            let foreign = (self.foreign_links.links.iter()).any(|link| link.to_node == node_id);
            bail!(
                "Playing on {:?} failed, so it was disarmed again: {e}{}",
                node.name.as_deref().unwrap_or_default(),
                if foreign {
                    ". Another program also links to it: if that link comes from the same Mixyard \
                     output, remove it (in a patchbay, for example), then arm it again"
                } else {
                    ""
                }
            );
        }
        Ok(())
    }

    fn device_link_wanted(&self, source: &LinkType, target: &LinkType) -> bool {
        match (source, target) {
            // A real input into its capture bridge.
            (LinkType::UnmanagedNode(node, _), LinkType::Filter(put)) => {
                self.capture_allowed(*node)
                    && (self.bridged_filters.get(node)).is_some_and(|(own, _)| own == put)
            }
            (LinkType::UnmanagedNode(node, _), _) => self.capture_allowed(*node),
            // A real output fed by a target strip.
            (LinkType::Filter(strip) | LinkType::Node(strip), LinkType::UnmanagedNode(node, _)) => {
                let name = self
                    .device_nodes
                    .get(node)
                    .and_then(|node| node.name.clone());
                let targets = &self.profile.devices.targets;
                let attached = (targets.physical_devices.iter())
                    .filter(|device| device.description.id == *strip)
                    .map(|device| &device.attached_devices)
                    .chain(
                        (targets.virtual_devices.iter())
                            .filter(|device| device.description.id == *strip)
                            .map(|device| &device.attached_devices),
                    )
                    .any(|attached| lists(attached, &name));
                self.playback_allowed(*node) && attached
            }
            (_, LinkType::UnmanagedNode(node, _)) => self.playback_allowed(*node),
            // A capture bridge into a physical source strip.
            (LinkType::Filter(get), LinkType::Filter(strip)) => {
                let bridged = (self.bridged_filters.iter()).find(|(_, (_, own))| own == get);
                match bridged {
                    Some((node, _)) => {
                        self.capture_allowed(*node)
                            && (self.physical_source.get(strip))
                                .is_some_and(|users| users.contains(node))
                    }
                    None => true,
                }
            }
            _ => true,
        }
    }

    async fn device_link_failed(&mut self, source: &LinkType, target: &LinkType) {
        let device = match (source, target) {
            (LinkType::UnmanagedNode(node, _), _) => Some((*node, Grant::Capture)),
            (_, LinkType::UnmanagedNode(node, _)) => Some((*node, Grant::Playback)),
            (LinkType::Filter(get), LinkType::Filter(_)) => (self.bridged_filters.iter())
                .find(|(_, (_, own))| own == get)
                .map(|(node, _)| (*node, Grant::Capture)),
            _ => None,
        };
        if let Some((node, grant)) = device {
            warn!("A link of device {node} could not be made again, withdrawing its grant");
            self.grant_withdraw(node, grant).await;
        }
    }

    fn attachment_states(&self) -> HashMap<Ulid, Vec<AttachmentState>> {
        let state = |descriptor: &PhysicalDeviceDescriptor, capture: bool| {
            let (grant, direction) = if capture {
                (Grant::Capture, DeviceType::Source)
            } else {
                (Grant::Playback, DeviceType::Target)
            };
            let ids = self.devices_named(&descriptor.name, direction);
            let nodes = || ids.iter().filter_map(|id| self.device_nodes.get(id));
            let node = (nodes().find(|node| self.grants.allows(grant, node))).or(nodes().next());
            match node {
                None => AttachmentState::Missing,
                Some(node) if !node.is_usable => AttachmentState::Unusable,
                Some(node) if ids.len() > 1 && !self.grants.allows(grant, node) => {
                    AttachmentState::Unusable
                }
                Some(node) if capture && !self.grants.allows(Grant::Capture, node) => {
                    AttachmentState::NeedsConsent
                }
                Some(node) if !capture && !self.grants.allows(Grant::Playback, node) => {
                    AttachmentState::Disarmed
                }
                Some(_) => AttachmentState::Active,
            }
        };
        let devices = &self.profile.devices;
        let mut states = HashMap::new();
        for strip in &devices.sources.physical_devices {
            let list = strip
                .attached_devices
                .iter()
                .map(|d| state(d, true))
                .collect();
            states.insert(strip.description.id, list);
        }
        for strip in &devices.targets.physical_devices {
            let list = strip
                .attached_devices
                .iter()
                .map(|d| state(d, false))
                .collect();
            states.insert(strip.description.id, list);
        }
        for strip in &devices.targets.virtual_devices {
            let list = strip
                .attached_devices
                .iter()
                .map(|d| state(d, false))
                .collect();
            states.insert(strip.description.id, list);
        }
        states
    }
}

trait SessionGrantsLocal {
    /// [`SessionGrants::capture_link`] for an input that has consent.
    async fn capture_link_granted(&mut self, node_id: u32, strip: Ulid) -> Result<()>;
    /// [`SessionGrants::playback_link`] for an output that is armed.
    async fn playback_link_armed(&mut self, strip: Ulid, node_id: u32, by: By) -> Result<()>;
    /// Removes a real input's capture bridge once no strip uses it.
    async fn capture_bridge_drop_unused(&mut self, node_id: u32);
    /// Revokes or disarms a device whose link failed.
    async fn grant_withdraw(&mut self, node_id: u32, grant: Grant);
}

impl SessionGrantsLocal for PipewireManager {
    async fn capture_link_granted(&mut self, node_id: u32, strip: Ulid) -> Result<()> {
        let bridge = match self.bridged_filters.get(&node_id) {
            Some(&(_, get)) => get,
            None => {
                let name = (self.device_nodes.get(&node_id))
                    .and_then(|node| node.name.clone())
                    .unwrap_or_else(|| String::from("Unknown"));
                let (put, get) = (Ulid::generate(), Ulid::generate());
                // Recorded first, so a bridge that fails or never starts is removed below.
                self.bridged_filters.insert(node_id, (put, get));
                let created = self.filter_bridge_create_id(name, (put, get));
                let created = match tokio::time::timeout(BRIDGE_READY_TIMEOUT, created).await {
                    Ok(created) => created,
                    Err(_) => Err(anyhow!("its capture bridge did not start")),
                };
                if let Err(e) = created {
                    self.capture_bridge_drop_unused(node_id).await;
                    return Err(e);
                }
                let linked = self
                    .link_create_type_to_type_checked(
                        LinkType::UnmanagedNode(node_id, None),
                        LinkType::Filter(put),
                    )
                    .await;
                if let Err(e) = linked {
                    // A bridge the microphone never reached must not be reused by a later grant.
                    self.capture_bridge_drop_unused(node_id).await;
                    return Err(e);
                }
                get
            }
        };
        let linked = self
            .link_create_type_to_type_checked(LinkType::Filter(bridge), LinkType::Filter(strip))
            .await;
        if let Err(e) = linked {
            self.capture_bridge_drop_unused(node_id).await;
            return Err(e);
        }

        // Record the use, so that removing this device from another strip does not destroy
        // the bridge this one still uses.
        let before = self.synced_device_mute(node_id);
        let users = self.physical_source.entry(strip).or_default();
        if !users.contains(&node_id) {
            users.push(node_id);
        }
        self.reconcile_device_mute(node_id, before);
        Ok(())
    }

    async fn playback_link_armed(&mut self, strip: Ulid, node_id: u32, by: By) -> Result<()> {
        let source = match self.get_node_type(strip) {
            Some(NodeType::PhysicalTarget) => LinkType::Filter(strip),
            Some(NodeType::VirtualTarget) => LinkType::Node(strip),
            _ => bail!("{} is not a target strip", strip),
        };
        if let LinkType::Filter(_) = source {
            // What the strip's effects hold is from before anyone could hear it, perhaps from a send
            // that has gone since. (A strip that plays already, or that programs record from, goes on.)
            let plays = (self.physical_target.get(&strip)).is_some_and(|list| !list.is_empty());
            self.output_take(strip, node_id, by).await?;
            if !plays {
                self.effects_flush(strip);
            }
        }
        self.link_create_type_to_type_checked(source, LinkType::UnmanagedNode(node_id, None))
            .await
    }

    async fn grant_withdraw(&mut self, node_id: u32, grant: Grant) {
        if !self.device_nodes.contains_key(&node_id) {
            return;
        }
        if let Err(e) = Box::pin(self.grant_take(node_id, grant)).await {
            warn!("Withdrawing the grant of device {node_id} left an error: {e}");
        }
    }

    async fn capture_bridge_drop_unused(&mut self, node_id: u32) {
        let used = (self.physical_source.values().flatten()).any(|&user| user == node_id);
        if !used && let Some((put, get)) = self.bridged_filters.remove(&node_id) {
            let _ = self.filter_remove(put).await;
            let _ = self.filter_remove(get).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use enum_map::EnumMap;

    fn node(class: MediaClass, name: Option<&str>, serial: u32) -> DeviceNode {
        DeviceNode {
            node_id: 40,
            serial,
            node_class: class,
            is_usable: true,
            name: name.map(String::from),
            nickname: None,
            description: Some(String::from("USB Microphone")),
            hardware: Default::default(),
            volume: 100,
            muted: false,
            ports: EnumMap::default(),
        }
    }

    #[test]
    fn nothing_is_granted_at_start() {
        let grants = Grants::default();
        let mic = node(MediaClass::Source, Some("alsa_input.usb-mic"), 7);
        assert!(!grants.allows(Grant::Capture, &mic));
        assert!(!grants.allows(Grant::Playback, &mic));
    }

    #[test]
    fn consent_and_arming_are_separate() {
        let mut grants = Grants::default();
        let headset = node(MediaClass::Duplex, Some("alsa_card.usb-headset"), 7);
        grants.give(Grant::Capture, &headset).unwrap();
        assert!(grants.allows(Grant::Capture, &headset));
        assert!(!grants.allows(Grant::Playback, &headset));
        grants.give(Grant::Playback, &headset).unwrap();
        grants.take(Grant::Capture, &headset);
        assert!(!grants.allows(Grant::Capture, &headset));
        assert!(grants.allows(Grant::Playback, &headset));
    }

    #[test]
    fn a_new_appearance_of_the_device_is_not_granted() {
        let mut grants = Grants::default();
        let mic = node(MediaClass::Source, Some("alsa_input.usb-mic"), 7);
        grants.give(Grant::Capture, &mic).unwrap();
        // Same name and description, new serial: the device came back.
        let again = node(MediaClass::Source, Some("alsa_input.usb-mic"), 9);
        assert!(!grants.allows(Grant::Capture, &again));
        // Another node took over the serial's name slot: the name must match too.
        let other = node(MediaClass::Source, Some("alsa_input.usb-other"), 7);
        assert!(!grants.allows(Grant::Capture, &other));
    }

    #[test]
    fn a_device_without_a_name_cannot_be_granted() {
        let mut grants = Grants::default();
        let anonymous = node(MediaClass::Source, None, 7);
        assert!(grants.give(Grant::Capture, &anonymous).is_err());
        assert!(!grants.allows(Grant::Capture, &anonymous));
    }

    #[test]
    fn a_grant_without_a_click_is_told_from_one_with() {
        let mut grants = Grants::default();
        let mic = node(MediaClass::Source, Some("alsa_input.usb-mic"), 7);
        grants.give(Grant::Capture, &mic).unwrap();
        assert!(!grants.is_back_by_itself(Grant::Capture, &mic));
        grants.came_back(Grant::Capture, 7);
        assert!(grants.is_back_by_itself(Grant::Capture, &mic));
        // Revoked and allowed by hand.
        grants.take(Grant::Capture, &mic);
        assert!(!grants.is_back_by_itself(Grant::Capture, &mic));
        grants.give(Grant::Capture, &mic).unwrap();
        assert!(!grants.is_back_by_itself(Grant::Capture, &mic));
    }

    #[test]
    fn a_grant_must_fit_the_direction() {
        let mut grants = Grants::default();
        let speakers = node(MediaClass::Sink, Some("alsa_output.speakers"), 3);
        let mic = node(MediaClass::Source, Some("alsa_input.usb-mic"), 4);
        assert!(grants.give(Grant::Capture, &speakers).is_err());
        assert!(grants.give(Grant::Playback, &mic).is_err());
        assert!(!grants.allows(Grant::Capture, &speakers));
        assert!(!grants.allows(Grant::Playback, &mic));
    }

    #[test]
    fn a_removed_device_loses_its_grants() {
        let mut grants = Grants::default();
        let headset = node(MediaClass::Duplex, Some("alsa_card.usb-headset"), 7);
        grants.give(Grant::Capture, &headset).unwrap();
        grants.give(Grant::Playback, &headset).unwrap();
        grants.forget(7);
        assert!(!grants.allows(Grant::Capture, &headset));
        assert!(!grants.allows(Grant::Playback, &headset));
    }

    #[test]
    fn listing_needs_a_name() {
        let attached = vec![PhysicalDeviceDescriptor {
            name: None,
            description: Some(String::from("USB Microphone")),
        }];
        assert!(!lists(&attached, &None));
        let attached = vec![PhysicalDeviceDescriptor {
            name: Some(String::from("alsa_input.usb-mic")),
            description: None,
        }];
        assert!(lists(&attached, &Some(String::from("alsa_input.usb-mic"))));
        assert!(!lists(&attached, &Some(String::from("alsa_input.other"))));
    }
}
