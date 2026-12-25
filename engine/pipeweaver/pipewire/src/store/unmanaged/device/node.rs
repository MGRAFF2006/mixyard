use crate::registry::device_node::RegistryDeviceNode;
use crate::registry::port::RegistryPort;
use crate::store::Store;
use crate::{DeviceRoute, Direction, MediaClass, PipewireReceiver};
use anyhow::bail;
use log::{debug, warn};
use std::time::{Duration, Instant};

/// Mixyard: how long an unmute Mixyard sent waits for its report before a
/// muted report counts as the device's state again.
const PENDING_UNMUTE: Duration = Duration::from_secs(2);

impl Store {
    pub fn unmanaged_device_node_add(&mut self, id: u32, node: RegistryDeviceNode) {
        debug!("Checking: {:?}", node);
        if self.is_managed_node(id) {
            return;
        }

        if let Some(name) = node.name.clone() {
            if self.default_sink.device_added(id, &name) {
                self.send_default_sink();
            }
            if self.default_source.device_added(id, &name) {
                self.send_default_source();
            }
        }

        self.unmanaged_device_nodes.insert(id, node);
    }

    pub fn unmanaged_device_node_get(&mut self, id: u32) -> Option<&mut RegistryDeviceNode> {
        self.unmanaged_device_nodes.get_mut(&id)
    }

    pub fn unmanaged_device_node_remove(&mut self, id: u32) {
        // Need to flag upstream if the node has gone away
        if self.unmanaged_device_nodes.contains_key(&id) {
            let _ = self.callback_tx.send(PipewireReceiver::DeviceRemoved(id));
        }

        self.unmanaged_device_nodes.remove(&id);
        // Mixyard (#193): a device that went away no longer holds the engine's start up.
        self.initial_device_settled(id);
        // Mixyard: PipeWire reuses ids; a new node must not inherit this one's unmute.
        self.pending_unmutes.remove(&id);
        for client in self.unmanaged_devices.values_mut() {
            client.nodes.retain(|n| n != &id);
        }

        // Check to make sure these aren't defaults
        if self.default_sink.device_removed(id) {
            self.send_default_sink();
        }
        if self.default_source.device_removed(id) {
            self.send_default_source();
        }
    }

    pub fn add_pending_device_sync(&mut self, seq: i32, id: u32) {
        // Mixyard: with its serial, as PipeWire reuses ids.
        if let Some(node) = self.unmanaged_device_nodes.get(&id) {
            self.pending_device_syncs
                .insert(seq, (id, node.object_serial));
        }
    }

    pub fn unmanaged_node_port_count_update(&mut self, id: u32, in_count: u32, out_count: u32) {
        let node = match self.unmanaged_device_nodes.get_mut(&id) {
            Some(node) => node,
            None => return,
        };

        let current_in = node.port_count[Direction::In];
        let current_out = node.port_count[Direction::Out];
        if current_in == Some(in_count) && current_out == Some(out_count) {
            // Nothing has changed, nothing to do.
            return;
        }
        debug!(
            "Node {} port count updated (In: {:?} -> {}, Out: {:?} -> {})",
            id, current_in, in_count, current_out, out_count
        );

        node.port_count[Direction::In] = Some(in_count);
        node.port_count[Direction::Out] = Some(out_count);

        self.unmanaged_node_reconcile(id);
    }

    pub fn unmanaged_node_port_removed(&mut self, node_id: u32, dir: Direction, port: u32) {
        if let Some(node) = self.unmanaged_device_nodes.get_mut(&node_id) {
            node.ports[dir].remove(&port);
        }

        self.unmanaged_node_reconcile(node_id);
    }

    pub fn unmanaged_node_port_add(&mut self, node_id: u32, dir: Direction, port: RegistryPort) {
        if let Some(node) = self.unmanaged_device_nodes.get_mut(&node_id) {
            node.add_port(dir, port);
        }

        self.unmanaged_node_reconcile(node_id);
    }

    fn unmanaged_node_reconcile(&mut self, id: u32) {
        let Some(node) = self.unmanaged_device_nodes.get(&id) else {
            return;
        };

        if node.ports_desynced() {
            if node.sent_upstream {
                let _ = self.callback_tx.send(PipewireReceiver::DeviceRemoved(id));

                if let Some(node) = self.unmanaged_device_nodes.get_mut(&id) {
                    node.sent_upstream = false;
                }
                // Mixyard (#193): until it is reported again, it holds the start up too.
                self.initial_device_unsettled(id);
            }

            return;
        }

        // If we're synced, try progressing state
        self.unmanaged_node_port_check(id);
    }

    pub fn unmanaged_node_set_clock_ready(&mut self, id: u32) -> bool {
        if let Some(node) = self.unmanaged_device_nodes.get_mut(&id)
            && !node.clock_ready
        {
            node.clock_ready = true;
            debug!("Node {} clock is now ready", id);
            self.unmanaged_node_port_check(id);
            return true;
        }
        false
    }

    pub fn unmanaged_node_port_check(&mut self, id: u32) {
        // Check if a node is ready to be sent upstream or needs an update.
        // Called when:
        // - A port is added
        // - A port is removed
        // - Port count info is updated (via unmanaged_node_port_count_update)

        let node = if let Some(node) = self.unmanaged_device_nodes.get(&id) {
            node
        } else {
            return;
        };

        if !node.clock_ready {
            return;
        }

        if !node.is_synced {
            return;
        }

        if node.ports_desynced() {
            debug!(
                "Node {} ports incomplete (In: {} of {:?}, Out: {} of {:?}), waiting...",
                id,
                node.ports[Direction::In].len(),
                node.port_count[Direction::In],
                node.ports[Direction::Out].len(),
                node.port_count[Direction::Out]
            );
            return;
        }

        // Ports are complete - either send initial or update
        if node.sent_upstream {
            // Already sent, check if usability changed
            let new_usability = node.usable_media_class().is_some();
            debug!(
                "Node {} port configuration complete, updating usability: {}",
                id, new_usability
            );
            let _ = self
                .callback_tx
                .send(PipewireReceiver::DeviceUsable(id, new_usability));
        } else {
            // Not sent yet, send it now
            debug!("Port Count Matches for Node: {}, Sending Device..", id);
            self.unmanaged_node_send(id);
        }
    }

    pub fn unmanaged_node_send(&mut self, id: u32) {
        // Check if the node exists and hasn't been sent yet
        let node = if let Some(node) = self.unmanaged_device_nodes.get(&id) {
            if node.sent_upstream {
                return;
            }
            node
        } else {
            return;
        };

        // We need a media class, otherwise we can't use this node
        let Some(media_class_str) = &node.media_class else {
            return;
        };

        // Map the media class to our internal enum
        let media_class = match media_class_str.as_str() {
            s if s.starts_with("Audio/Sink") => Some(MediaClass::Sink),
            s if s.starts_with("Audio/Source") => Some(MediaClass::Source),
            s if s.starts_with("Audio/Duplex") => Some(MediaClass::Duplex),
            _ => {
                warn!("Unrecognized Media Class: {}", media_class_str);
                None
            }
        };

        let Some(media_class) = media_class else {
            return;
        };

        let is_usable = node.usable_media_class().is_some();
        let device_node = node.to_device_node(id, media_class, is_usable);

        // Mark as sent BEFORE sending to prevent race conditions
        if let Some(node) = self.unmanaged_device_nodes.get_mut(&id) {
            node.sent_upstream = true;
        }

        let _ = self
            .callback_tx
            .send(PipewireReceiver::DeviceAdded(device_node));
        self.initial_device_settled(id);
    }

    pub fn unmanaged_node_set_volume(&mut self, id: u32, volume: u8) -> anyhow::Result<()> {
        let Some(node) = self.unmanaged_device_nodes.get(&id) else {
            bail!("Node not found")
        };

        let Some(parent) = node
            .parent_id
            .and_then(|pid| self.unmanaged_devices.get(&pid))
        else {
            // No parent, set directly on the node
            return node.set_volume(volume);
        };

        let port = node.profile_port();
        if let Some(port) = port
            && let Some(route) = parent.active_routes.get(&port)
        {
            let linear_vol = (volume as f32 / 100.0).powi(3);
            return parent.set_volume(port, route.index, route.n_channels, linear_vol);
        }
        node.set_volume(volume)?;
        if let Some(waiting) = self.awaiting_route(id) {
            waiting.0 = Some(volume);
        }
        Ok(())
    }

    /// Mixyard: a device node without an active route (none reported yet, or a profile that has
    /// none, such as "Pro Audio") takes volume and mute itself, as WirePlumber sets them. A route
    /// that comes later brings its own, so it gets what is noted here.
    fn awaiting_route(&mut self, id: u32) -> Option<&mut (Option<u8>, Option<bool>)> {
        let node = self.unmanaged_device_nodes.get(&id)?;
        let parent = self.unmanaged_devices.get_mut(&node.parent_id?)?;
        Some(
            parent
                .awaiting_route
                .entry(node.profile_port()?)
                .or_default(),
        )
    }

    pub fn unmanaged_node_set_mute(&mut self, id: u32, muted: bool) -> anyhow::Result<()> {
        if self.send_node_mute(id, muted)? {
            return Ok(());
        }
        if let Some(node) = self.unmanaged_device_nodes.get(&id) {
            node.set_mute(muted)?;
        }
        if let Some(waiting) = self.awaiting_route(id) {
            waiting.1 = Some(muted);
        }
        Ok(())
    }

    /// Mixyard: set a device node's mute; whether anything was sent (a node
    /// with a device but no active route for it gets nothing).
    fn send_node_mute(&mut self, id: u32, muted: bool) -> anyhow::Result<bool> {
        let Some(node) = self.unmanaged_device_nodes.get(&id) else {
            bail!("Node not found")
        };

        let Some(parent) = node
            .parent_id
            .and_then(|pid| self.unmanaged_devices.get(&pid))
        else {
            // No parent, set directly on the node
            // (PipeWire reports no route mute for it, so nothing is pending.)
            node.set_mute(muted)?;
            self.pending_unmutes.remove(&id);
            return Ok(true);
        };

        let Some(node_profile_port) = node.profile_port() else {
            return Ok(false);
        };

        let mut sent = false;
        for (route_dev, route) in &parent.active_routes {
            if route_dev == &node_profile_port {
                parent.set_mute(*route_dev, route.index, muted)?;
                sent = true;
            }
        }
        if sent && !muted {
            self.pending_unmutes.insert(id, Instant::now());
        } else if sent {
            self.pending_unmutes.remove(&id);
        }
        Ok(sent)
    }

    /// Mixyard: the route a device node plays through now. A node without a
    /// PipeWire device (a software microphone) has none: PipeWire reports no
    /// route mute for it, so a mute set from the desktop is invisible here
    /// and Mixyard could not tell its own mute from the desktop's.
    fn active_device_route(&self, id: u32) -> anyhow::Result<(DeviceRoute, Option<bool>)> {
        let Some(node) = self.unmanaged_device_nodes.get(&id) else {
            bail!("Node not found")
        };
        let Some(parent) = node
            .parent_id
            .and_then(|pid| self.unmanaged_devices.get(&pid))
        else {
            bail!(
                "device node {id} has no PipeWire device, so its desktop mute is unknown; not muting it"
            );
        };
        let Some(device) = node.profile_port() else {
            bail!("device node {id} has no route");
        };
        let Some(active) = parent.active_routes.get(&device) else {
            bail!("device node {id} has no active route");
        };
        let route = DeviceRoute {
            device,
            index: active.index,
        };
        Ok((route, route_mute(route, parent.route_mutes.get(&device))))
    }

    /// Mixyard: mute the device node unless PipeWire last reported its
    /// current route muted (a report this thread has already handled, so
    /// newer than anything the daemon has seen). A muted report while an
    /// unmute Mixyard sent is not reported yet does not count: the device is
    /// Mixyard's to mute again. A route whose mute PipeWire has not reported
    /// is not muted. The route the mute was sent to, if it was sent.
    pub fn unmanaged_node_mute_if_unmuted(
        &mut self,
        id: u32,
    ) -> anyhow::Result<Option<DeviceRoute>> {
        let (route, muted) = self.active_device_route(id)?;
        let Some(muted) = muted else {
            bail!("PipeWire has not reported the mute of device node {id}'s route; not muting it");
        };
        if muted_outside(muted, self.pending_unmutes.get(&id).map(Instant::elapsed)) {
            return Ok(None);
        }
        if !self.send_node_mute(id, true)? {
            bail!("device node {id} has no active route to mute");
        }
        Ok(Some(route))
    }

    /// Mixyard: unmute a device node Mixyard muted on `route`, unless it has
    /// switched routes since: the new route's mute is not Mixyard's.
    pub fn unmanaged_node_release_mute(
        &mut self,
        id: u32,
        route: DeviceRoute,
    ) -> anyhow::Result<()> {
        let (active, _) = self.active_device_route(id)?;
        if active != route {
            bail!(
                "device node {id} switched routes since Mixyard muted it; leaving its mute alone"
            );
        }
        if !self.send_node_mute(id, false)? {
            bail!("device node {id} has no active route to unmute");
        }
        Ok(())
    }

    pub fn unmanaged_node_set_meta(
        &mut self,
        id: u32,
        key: String,
        type_: Option<String>,
        value: Option<String>,
    ) {
        if let Some(session) = &self.session_proxy {
            session
                .metadata
                .set_property(id, &key, type_.as_deref(), value.as_deref())
        }
    }
}

/// Mixyard: PipeWire's last mute report for `route`, if the report (a route
/// index and its mute, per route device) is for that route and not for
/// another input on the same route device.
fn route_mute(route: DeviceRoute, reported: Option<&(u32, bool)>) -> Option<bool> {
    reported
        .filter(|(index, _)| *index == route.index)
        .map(|&(_, muted)| muted)
}

/// Mixyard: whether a device's last muted report is its own state rather than
/// one that predates an unmute Mixyard sent `unmute_age` ago.
fn muted_outside(muted: bool, unmute_age: Option<Duration>) -> bool {
    muted && unmute_age.is_none_or(|age| age >= PENDING_UNMUTE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::device::RegistryDevice;
    use crate::store::initial::tests::node;

    #[test]
    fn a_mute_or_volume_no_one_takes_is_an_error() {
        let mut store = Store::new(std::sync::mpsc::channel().0);
        // Neither has a PipeWire proxy here; the second belongs to a card that lists no route.
        store.unmanaged_device_nodes.insert(40, node(true));
        let card = pipewire::properties::properties! { "object.serial" => "9" };
        store
            .unmanaged_devices
            .insert(9, RegistryDevice::from(card.dict()));
        let mut on_card = node(true);
        on_card.parent_id = Some(9);
        on_card.object_path = Some("alsa:acp:card:1:playback".into());
        store.unmanaged_device_nodes.insert(41, on_card);
        for id in [40, 41] {
            assert!(store.unmanaged_node_set_mute(id, true).is_err());
            assert!(store.unmanaged_node_set_volume(id, 40).is_err());
        }
        assert!(store.unmanaged_devices[&9].awaiting_route.is_empty());
    }

    #[test]
    fn a_muted_report_before_mixyards_unmute_is_not_the_desktops() {
        assert!(!muted_outside(false, None));
        assert!(muted_outside(true, None));
        assert!(!muted_outside(true, Some(Duration::from_millis(10))));
        assert!(muted_outside(true, Some(PENDING_UNMUTE)));
        assert!(!muted_outside(false, Some(Duration::from_millis(10))));
    }

    #[test]
    fn a_mute_report_counts_only_for_its_route() {
        let route = DeviceRoute {
            device: 1,
            index: 4,
        };
        assert_eq!(route_mute(route, None), None);
        assert_eq!(route_mute(route, Some(&(4, true))), Some(true));
        assert_eq!(route_mute(route, Some(&(4, false))), Some(false));
        // A headset route on the same route device: its mute is not this one's.
        assert_eq!(route_mute(route, Some(&(5, false))), None);
    }
}
