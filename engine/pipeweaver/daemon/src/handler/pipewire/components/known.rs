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

use crate::handler::pipewire::components::level::By;
use crate::handler::pipewire::components::matrix::MatrixManagement;
use crate::handler::pipewire::components::node::NodeManagement;
use crate::handler::pipewire::components::physical::PhysicalDevices;
use crate::handler::pipewire::components::session::{Grant, SessionGrants};
use crate::handler::pipewire::manager::PipewireManager;
use crate::handler::primary_worker::WorkerMessage;
use anyhow::{Result, anyhow, bail};
use log::{info, warn};
use pipeweaver_ipc::commands::{KnownDeviceState, KnownDeviceStatus, ResumedDevice};
use pipeweaver_pipewire::DeviceNode;
use pipeweaver_profile::{HardwareIdentity, KnownDevice, Likeness};
use pipeweaver_shared::{DeviceType, NodeType};
use ulid::Ulid;

/// How often a device comes back by itself while PipeWire keeps it: one that changes its ports each
/// time Mixyard uses it would otherwise go on for ever.
const MAX_RETURNS: u32 = 3;

/// A device that was to come back by itself.
#[derive(Debug, Default)]
pub(crate) struct Return {
    /// Its listing at the last try. Each appearance is tried once.
    listing: Option<Ulid>,
    tries: u32,
    /// What went wrong with it.
    problem: Option<String>,
}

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
    async fn known_resume(
        &mut self,
        devices: Vec<(DeviceType, String, Ulid)>,
    ) -> Vec<ResumedDevice>;
    /// Switched on only for the device in use under this listing.
    fn known_set_at_start(
        &mut self,
        direction: DeviceType,
        name: &str,
        listing: Option<Ulid>,
        on: bool,
    ) -> Result<()>;
    /// The user revokes or disarms every device of this name, and it is forgotten, whether it is
    /// connected or not. Without the listing: whichever of the name was meant, none is used after it.
    async fn known_withdraw(&mut self, direction: DeviceType, name: &str) -> Result<()>;
    /// The same by the listing the user saw. If the node id names another device by now, that one is
    /// silenced (it may be meant), and it is an error.
    async fn known_withdraw_listed(
        &mut self,
        direction: DeviceType,
        node_id: u32,
        listing: Ulid,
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
            let (node_id, key) = (node.node_id, (known.direction, node.serial));
            let listing = self.listing_of(known.direction, node_id);
            let last = self.returned_devices.entry(key).or_default();
            if last.listing == listing {
                continue;
            }
            last.listing = listing;
            if last.tries == MAX_RETURNS {
                warn!(
                    "{:?} changed too often, so it waits for the user",
                    known.name
                );
                last.problem = Some("it keeps changing its connection, so Mixyard asks".into());
                continue;
            }
            last.tries += 1;
            info!("{:?} comes back by itself", known.name);
            // As before a user's click (`handle_command`).
            let back = match self.matrix_wait_fade().await {
                Ok(()) => self.known_use(&known, node_id, By::Itself).await,
                Err(e) => Err(e),
            };
            let problem = match back {
                Ok(problem) => {
                    self.grants.came_back(grant(known.direction), key.1);
                    // Its strip's mute may have changed with it.
                    let _ = self.worker_sender.send(WorkerMessage::ProfileChanged).await;
                    problem
                }
                Err(e) => Some(e.to_string()),
            };
            if let Some(problem) = &problem {
                warn!(
                    "{:?} came back by itself with a problem: {problem}",
                    known.name
                );
            }
            if let Some(last) = self.returned_devices.get_mut(&key) {
                last.problem = problem;
            }
        }
    }

    async fn known_resume(
        &mut self,
        devices: Vec<(DeviceType, String, Ulid)>,
    ) -> Vec<ResumedDevice> {
        let mut results = vec![];
        for (direction, name, listing) in devices {
            let (used, problem) = match self.known_resume_one(direction, &name, listing).await {
                Ok(problem) => (true, problem),
                Err(e) => (false, Some(e.to_string())),
            };
            results.push(ResumedDevice {
                direction,
                name,
                used,
                problem,
            });
        }
        results
    }

    fn known_set_at_start(
        &mut self,
        direction: DeviceType,
        name: &str,
        listing: Option<Ulid>,
        on: bool,
    ) -> Result<()> {
        let known = self.known_allowed(direction, name)?;
        if on {
            let (KnownDeviceState::InUse, Some(node)) = self.known_state(&known) else {
                bail!(
                    "Allow the device first: only one that is in use can be allowed at every start"
                );
            };
            if listing.is_none() || self.listing_of(direction, node.node_id) != listing {
                bail!("This device changed since it was listed; check it again");
            }
            if let Some(why) = self.profile.known_devices.why_unsure(&known) {
                bail!("Mixyard asks at every start for this device: {why}");
            }
        }
        for known in &mut self.profile.known_devices.list {
            if known.is(direction, name) {
                known.at_start = on;
            }
        }
        Ok(())
    }

    async fn known_withdraw(&mut self, direction: DeviceType, name: &str) -> Result<()> {
        // First, so that it holds also if taking the device away reports an error.
        self.profile.device_refused(direction, name);
        let mut result = Ok(());
        for node_id in self.devices_named(&Some(name.into()), direction) {
            result = result.and(self.grant_take(node_id, grant(direction)).await);
        }
        result
    }

    async fn known_withdraw_listed(
        &mut self,
        direction: DeviceType,
        node_id: u32,
        listing: Ulid,
    ) -> Result<()> {
        let name = (self.device_nodes.get(&node_id)).and_then(|node| node.name.clone());
        if self.listing_of(direction, node_id) == Some(listing)
            && let Some(name) = name
        {
            return self.known_withdraw(direction, &name).await;
        }
        if self.device_nodes.contains_key(&node_id) {
            self.grant_take(node_id, grant(direction)).await?;
        }
        bail!(
            "This device changed since it was listed, so Mixyard cannot tell which one you meant: \
             check it, and take it back by its name"
        );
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
                let listing = node.and_then(|node| self.listing_of(known.direction, node.node_id));
                let unsure = self.profile.known_devices.why_unsure(known);
                let last = node
                    .and_then(|node| self.returned_devices.get(&(known.direction, node.serial)));
                KnownDeviceStatus {
                    direction: known.direction,
                    name: known.name.clone(),
                    description: node
                        .and_then(|node| node.description.clone())
                        .or_else(|| known.description.clone()),
                    strips: known.strips.clone(),
                    state,
                    listing,
                    at_start: known.at_start && unsure.is_none(),
                    unrecognisable: unsure.map(Into::into),
                    built_in: known.is_built_in(),
                    problem: last.and_then(|last| last.problem.clone()),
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
    /// The id under which the daemon lists this device now.
    fn listing_of(&self, direction: DeviceType, node_id: u32) -> Option<Ulid>;
    /// What keeps it from coming back, and the device of its name, if there is just one.
    fn known_state(&self, known: &KnownDevice) -> (KnownDeviceState, Option<&DeviceNode>);
    async fn known_resume_one(
        &mut self,
        direction: DeviceType,
        name: &str,
        listing: Ulid,
    ) -> Result<Option<String>>;
    /// Attaches the device where it was, then allows it. Says which strips it could not be attached to.
    async fn known_use(
        &mut self,
        known: &KnownDevice,
        node_id: u32,
        by: By,
    ) -> Result<Option<String>>;
}

impl KnownManagementLocal for PipewireManager {
    fn known_allowed(&self, direction: DeviceType, name: &str) -> Result<KnownDevice> {
        (self.profile.known_devices.get(direction, name))
            .filter(|known| known.allowed)
            .cloned()
            .ok_or_else(|| anyhow!("Mixyard does not know this device: attach and allow it first"))
    }

    fn listing_of(&self, direction: DeviceType, node_id: u32) -> Option<Ulid> {
        (self.node_list[direction].iter())
            .find(|device| device.node_id == node_id)
            .map(|device| device.id)
    }

    fn known_state(&self, known: &KnownDevice) -> (KnownDeviceState, Option<&DeviceNode>) {
        let ids = self.devices_named(&Some(known.name.clone()), known.direction);
        let nodes: Vec<_> = ids
            .iter()
            .filter_map(|id| self.device_nodes.get(id))
            .collect();
        let identity = |node: &DeviceNode| HardwareIdentity::of(&node.hardware);
        // A grant alone is none for this device: another one of its name may hold it, and without a
        // strip that lists the device nothing uses it.
        let attached = (known.strips.iter())
            .any(|strip| (self.profile).strip_lists(*strip, known.direction, &known.name));
        let used = nodes.iter().find(|node| {
            attached
                && self.grants.allows(grant(known.direction), node)
                && identity(node) == known.identity
        });
        if let Some(node) = used {
            return (KnownDeviceState::InUse, Some(node));
        }
        let node = match nodes[..] {
            [] => return (KnownDeviceState::Missing, None),
            [node] => node,
            _ => return (KnownDeviceState::Ambiguous, None),
        };
        let likeness = known.likeness(identity(node).as_ref());
        let certain = self.profile.known_devices.machine.is_some();
        let state = match likeness {
            _ if !node.is_usable => KnownDeviceState::Unusable,
            Likeness::Same if certain => KnownDeviceState::Waiting,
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
    ) -> Result<Option<String>> {
        let known = self.known_allowed(direction, name)?;
        let node_id = match self.known_state(&known) {
            (KnownDeviceState::InUse, _) => return Ok(None),
            (KnownDeviceState::Missing, _) => bail!("It is not connected"),
            (KnownDeviceState::Unusable, _) => bail!("PipeWire cannot use it"),
            (_, None) => bail!("More than one device has this name"),
            (_, Some(node)) => node.node_id,
        };
        if !self.is_listing(node_id, listing) {
            bail!("This device changed since it was listed; check it again");
        }
        let problem = self.known_use(&known, node_id, By::User).await?;
        self.known_used(direction, node_id);
        // It still belongs to a strip it could not be attached to now.
        for now in &mut self.profile.known_devices.list {
            if now.is(direction, name) {
                let missing = known.strips.iter().filter(|id| !now.strips.contains(id));
                let missing: Vec<Ulid> = missing.copied().collect();
                now.strips.extend(missing);
            }
        }
        if let Some(node) = self.device_nodes.get(&node_id) {
            let settled = Return {
                listing: Some(listing),
                ..Return::default()
            };
            self.returned_devices
                .insert((direction, node.serial), settled);
        }
        Ok(problem)
    }

    async fn known_use(
        &mut self,
        known: &KnownDevice,
        node_id: u32,
        by: By,
    ) -> Result<Option<String>> {
        let (direction, name) = (known.direction, known.name.as_str());
        let mut problems = vec![];
        let mut attached = false;
        for &strip in &known.strips {
            let lists = |manager: &Self| manager.profile.strip_lists(strip, direction, name);
            if !lists(self)
                && let Err(e) = self.add_device_to_node(strip, node_id, by).await
            {
                let channel = (self.channel_names())
                    .find(|(id, _)| *id == strip)
                    .map_or_else(|| strip.to_string(), |(_, name)| name.to_string());
                problems.push(format!("not attached to {channel}: {e}"));
            }
            attached |= lists(self);
        }
        let problem = (!problems.is_empty()).then(|| problems.join("; "));
        if !attached {
            bail!(problem.unwrap_or_else(|| "it belongs to no channel".into()));
        }
        let listing =
            (self.listing_of(direction, node_id)).ok_or_else(|| anyhow!("The device has gone"))?;
        match direction {
            DeviceType::Source => self.mic_consent(node_id, listing).await?,
            DeviceType::Target => self.output_arm(node_id, listing, by).await?,
        }
        Ok(problem)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handler::pipewire::components::testing::{Controls, Engine, bluetooth, device, usb};
    use crate::handler::pipewire::ipc::IPCHandler;
    use DeviceType::{Source, Target};
    use pipeweaver_ipc::commands::APICommand;
    use pipeweaver_pipewire::MediaClass;
    use pipeweaver_shared::DeviceHardware;

    const NAME: &str = "bluez_output.phones";
    const MIC: &str = "alsa_input.usb-mic";
    const OWN: &str = "80:C3:BA:00:00:01";

    fn phones(node_id: u32, hardware: DeviceHardware) -> DeviceNode {
        device(node_id, NAME, MediaClass::Sink, hardware)
    }

    /// An engine with an output that the headphones belong to.
    fn engine() -> Engine {
        let mut engine = Engine::new();
        engine.strip(Target, Some(NAME));
        engine
    }

    /// One with a microphone that is in use, at that port and with that serial number.
    async fn with_mic(serial: Option<&str>) -> (Engine, Ulid, Ulid) {
        let mut engine = Engine::new();
        let strip = engine.strip(Source, None);
        let listing = plug_mic(&mut engine, 50, "4", serial);
        let attach = APICommand::AttachPhysicalNode(strip, 50);
        engine.manager.handle_command(attach).await.unwrap();
        let grant = APICommand::SetMicConsent(50, listing, true);
        engine.manager.handle_command(grant).await.unwrap();
        (engine, strip, listing)
    }

    fn plug_mic(engine: &mut Engine, node_id: u32, port: &str, serial: Option<&str>) -> Ulid {
        let mic = device(node_id, MIC, MediaClass::Source, usb(port, serial));
        engine.plug(mic, Controls::default())
    }

    /// The next engine: no grants and no attachments.
    fn restart(engine: &mut Engine) {
        engine.manager.grants = Default::default();
        engine.manager.returned_devices.clear();
        engine.manager.profile.forget_session_choices();
        engine.manager.physical_source.clear();
        engine.manager.bridged_filters.clear();
    }

    fn status(engine: &Engine) -> KnownDeviceStatus {
        engine.manager.known_status()[0].clone()
    }

    fn state(engine: &Engine) -> KnownDeviceState {
        status(engine).state
    }

    #[test]
    fn only_the_device_itself_waits_and_every_other_one_is_named_as_such() {
        let mut engine = engine();
        let own = phones(40, bluetooth(OWN));
        engine.plug(own.clone(), Controls::default());
        engine.manager.known_used(Target, 40);
        assert!(
            engine.manager.known_status().is_empty(),
            "nobody allowed it"
        );
        engine.manager.grants.give(Grant::Playback, &own).unwrap();
        engine.manager.known_used(Target, 40);
        let now = status(&engine);
        assert_eq!(now.state, KnownDeviceState::InUse);
        assert!(now.at_start && now.unrecognisable.is_none() && !now.by_itself);

        engine.unplug(40);
        assert_eq!(state(&engine), KnownDeviceState::Missing);
        let listing = engine.plug(phones(41, bluetooth(OWN)), Controls::default());
        let now = status(&engine);
        assert_eq!(now.state, KnownDeviceState::Waiting);
        assert_eq!(now.listing, Some(listing));
        // A second one of its name: neither.
        engine.plug(
            phones(42, bluetooth("80:C3:BA:00:00:02")),
            Controls::default(),
        );
        assert_eq!(state(&engine), KnownDeviceState::Ambiguous);
        assert_eq!(status(&engine).listing, None);
        engine.unplug(41);
        assert_eq!(state(&engine), KnownDeviceState::Different);
        engine.unplug(42);
        engine.plug(phones(43, DeviceHardware::default()), Controls::default());
        assert_eq!(state(&engine), KnownDeviceState::Unsure);

        // Where the computer cannot be told, it is never certain.
        engine.unplug(43);
        engine.plug(phones(44, bluetooth(OWN)), Controls::default());
        engine.manager.profile.known_devices.machine = None;
        assert_eq!(state(&engine), KnownDeviceState::Unsure);
        assert!(!status(&engine).at_start);
    }

    #[tokio::test]
    async fn every_start_can_be_allowed_only_for_a_device_in_use_that_can_be_recognised() {
        let (mut engine, _, listing) = with_mic(Some("A1")).await;
        let set = |engine: &mut Engine, listing, on| {
            (engine.manager).known_set_at_start(Source, MIC, listing, on)
        };
        assert!(set(&mut engine, None, true).is_err());
        assert!(set(&mut engine, Some(Ulid::generate()), true).is_err());
        assert!(!status(&engine).at_start);
        set(&mut engine, Some(listing), true).unwrap();
        assert!(status(&engine).at_start);
        restart(&mut engine);
        assert_eq!(state(&engine), KnownDeviceState::Waiting);
        assert!(set(&mut engine, Some(listing), true).is_err());
        // Taken back, it needs none of that.
        set(&mut engine, None, false).unwrap();
        assert!(!status(&engine).at_start);

        let (mut engine, _, listing) = with_mic(None).await;
        assert!(status(&engine).unrecognisable.is_some());
        let error = set(&mut engine, Some(listing), true).unwrap_err();
        assert!(error.to_string().contains("no serial number"), "{error}");
        restart(&mut engine);
        assert_eq!(state(&engine), KnownDeviceState::Unsure);
        engine.manager.known_come_back().await;
        assert!(!engine.manager.capture_allowed(50));
    }

    #[tokio::test]
    async fn a_bare_grant_for_another_microphone_of_its_name_is_not_the_remembered_one() {
        let (mut engine, _, _) = with_mic(Some("A1")).await;
        restart(&mut engine);
        engine.unplug(50);
        let other = plug_mic(&mut engine, 51, "4", Some("B2"));
        let grant = APICommand::SetMicConsent(51, other, true);
        engine.manager.handle_command(grant).await.unwrap();
        assert!(engine.manager.capture_allowed(51));
        assert_eq!(state(&engine), KnownDeviceState::Different);
        let on = APICommand::SetAllowedAtStart(Source, MIC.into(), Some(other), true);
        assert!(engine.manager.handle_command(on).await.is_err());
        let known = &engine.manager.profile.known_devices;
        assert!(!known.get(Source, MIC).unwrap().at_start);
    }

    #[tokio::test]
    async fn a_device_granted_without_a_strip_is_still_offered_and_can_be_resumed() {
        let (mut engine, strip, listing) = with_mic(Some("A1")).await;
        restart(&mut engine);
        let grant = APICommand::SetMicConsent(50, listing, true);
        engine.manager.handle_command(grant).await.unwrap();
        assert_eq!(state(&engine), KnownDeviceState::Waiting);
        let results = (engine.manager).known_resume(vec![(Source, MIC.into(), listing)]);
        let results = results.await;
        assert!(results[0].used && results[0].problem.is_none());
        assert_eq!(state(&engine), KnownDeviceState::InUse);
        assert_eq!(engine.manager.physical_source[&strip], [50]);
    }

    #[tokio::test]
    async fn a_withdrawal_reaches_the_device_meant_whatever_became_of_it() {
        let withdraw = || APICommand::WithdrawDevice(Source, MIC.into());
        // It has gone.
        let (mut engine, _, _) = with_mic(Some("A1")).await;
        engine.unplug(50);
        engine.manager.handle_command(withdraw()).await.unwrap();
        assert!(engine.manager.known_status().is_empty());

        // It came back under another id, and another device has the old one.
        let (mut engine, _, old) = with_mic(Some("A1")).await;
        engine.unplug(50);
        let other = device(
            50,
            "alsa_input.other",
            MediaClass::Source,
            usb("5", Some("C3")),
        );
        let others = engine.plug(other, Controls::default());
        let grant = APICommand::SetMicConsent(50, others, true);
        engine.manager.handle_command(grant).await.unwrap();
        let again = plug_mic(&mut engine, 51, "4", Some("A1"));
        let grant = APICommand::SetMicConsent(51, again, true);
        engine.manager.handle_command(grant).await.unwrap();
        engine.manager.handle_command(withdraw()).await.unwrap();
        assert!(!engine.manager.capture_allowed(51));
        assert!(engine.manager.capture_allowed(50), "nobody meant that one");
        assert!(engine.manager.known_status().is_empty());

        // By its id and listing alone it cannot be told any more: silence, and an error.
        let revoke = APICommand::SetMicConsent(50, old, false);
        let error = engine.manager.handle_command(revoke).await.unwrap_err();
        assert!(error.to_string().contains("cannot tell"), "{error}");
        assert!(!engine.manager.capture_allowed(50));
    }

    #[tokio::test]
    async fn a_detached_device_is_the_one_named_and_not_the_one_at_its_old_place() {
        let mut engine = Engine::new();
        let strip = engine.strip(Target, Some(NAME));
        let own = phones(40, bluetooth(OWN));
        engine.plug(own.clone(), Controls::default());
        engine.manager.grants.give(Grant::Playback, &own).unwrap();
        engine.manager.known_used(Target, 40);
        let detach = |name: &str| APICommand::DetachDevice(strip, name.into());
        let other = detach("other");
        engine.manager.handle_command(other).await.unwrap();
        assert_eq!(state(&engine), KnownDeviceState::InUse);
        engine.manager.handle_command(detach(NAME)).await.unwrap();
        assert!(engine.manager.known_status().is_empty());
        assert!(engine.manager.profile.attached_names(strip).is_empty());
    }

    #[tokio::test]
    async fn what_can_come_back_does_and_the_rest_is_named() {
        let mut engine = Engine::new();
        let strips = [Ulid::generate(), engine.strip(Target, None)];
        let own = engine.plug(phones(40, bluetooth(OWN)), Controls::default());
        let second = device(
            41,
            "second",
            MediaClass::Sink,
            bluetooth("80:C3:BA:00:00:02"),
        );
        let refuses = Controls {
            refuses_links: true,
            ..Controls::default()
        };
        let second = engine.plug(second, refuses);
        for (name, node_id) in [(NAME, 40), ("second", 41)] {
            let hardware = &engine.manager.device_nodes[&node_id].hardware;
            let known = KnownDevice {
                direction: Target,
                name: name.into(),
                description: None,
                identity: HardwareIdentity::of(hardware),
                strips: strips.to_vec(),
                allowed: true,
                at_start: false,
            };
            engine.manager.profile.known_devices.list.push(known);
        }
        let wanted = vec![
            (Target, "second".into(), second),
            (Target, NAME.into(), own),
        ];
        let results = engine.manager.known_resume(wanted).await;
        assert!(!results[0].used && results[0].problem.is_some());
        assert!(results[1].used);
        let problem = results[1].problem.as_deref().unwrap();
        assert!(problem.contains("not attached to"), "{problem}");
        assert!(engine.manager.playback_allowed(40) && !engine.manager.playback_allowed(41));
        let known = &engine.manager.profile.known_devices;
        let known = known.get(Target, NAME).unwrap();
        assert!(strips.iter().all(|strip| known.strips.contains(strip)));
    }

    #[tokio::test]
    async fn a_device_that_keeps_changing_its_ports_is_not_taken_for_ever() {
        let mut engine = engine();
        let own = phones(40, bluetooth(OWN));
        engine.plug(own.clone(), Controls::default());
        engine.manager.grants.give(Grant::Playback, &own).unwrap();
        engine.manager.known_used(Target, 40);
        let mut links = 0;
        for _ in 0..10 {
            // The same node, listed anew.
            engine.unplug(40);
            engine.plug(own.clone(), Controls::default());
            engine.did();
            engine.manager.known_come_back().await;
            engine.manager.known_come_back().await;
            links += engine.did().iter().filter(|did| *did == "link 40").count();
        }
        assert_eq!(links, MAX_RETURNS as usize);
        assert_eq!(state(&engine), KnownDeviceState::Waiting);
        assert!(status(&engine).problem.is_some());
    }
}
