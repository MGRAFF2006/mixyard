use crate::registry::client_node::RegistryClientNode;
use crate::registry::device_node::RegistryDeviceNode;
use crate::registry::port::RegistryPort;
use crate::store::{ManagedNode, Store, TargetKey};
use crate::{ApplicationStream, Direction, NodeTarget, PipewireReceiver};
use anyhow::{Result, bail};
use log::{debug, error};
use pipewire::keys::NODE_NAME;
use pipewire::node::NodeState;
use std::mem::discriminant;

impl Store {
    pub fn unmanaged_client_node_add(&mut self, id: u32, node: RegistryClientNode) {
        self.unmanaged_client_nodes.insert(id, node);
        self.unmanaged_client_node_announce(id);
    }

    pub fn unmanaged_client_node_get(&mut self, id: u32) -> Option<&mut RegistryClientNode> {
        self.unmanaged_client_nodes.get_mut(&id)
    }

    pub fn unmanaged_client_node_port_add(&mut self, id: u32, dir: Direction, port: RegistryPort) {
        if let Some(node) = self.unmanaged_client_node_get(id) {
            node.add_port(dir, port);
            self.unmanaged_client_node_check(id);
        }
    }

    // These are incoming from the User
    pub fn set_application_volume(&mut self, id: u32, volume: u8) -> Result<()> {
        let Some(node) = self.unmanaged_client_node_get(id) else {
            bail!("Failed to find node");
        };

        node.set_volume(volume);
        Ok(())
    }
    pub fn set_application_muted(&mut self, id: u32, muted: bool) -> Result<()> {
        let Some(node) = self.unmanaged_client_node_get(id) else {
            bail!("Failed to find node");
        };

        node.set_mute(muted);
        Ok(())
    }

    // Received a Volume change from Pipewire
    pub fn unmanaged_client_node_recv_volume(&mut self, id: u32, volume: u8) {
        if let Some(node) = self.unmanaged_client_node_get(id)
            && node.volume != volume
        {
            node.volume = volume;

            let msg = PipewireReceiver::ApplicationVolumeChanged(id, volume);
            let _ = self.callback_tx.send(msg);
        }
    }

    // Received a Mute state from Pipewire
    pub fn unmanaged_client_node_recv_mute(&mut self, id: u32, muted: bool) {
        if let Some(node) = self.unmanaged_client_node_get(id) {
            if node.is_muted != muted {
                node.is_muted = muted;

                let msg = PipewireReceiver::ApplicationMuteChanged(id, muted);
                let _ = self.callback_tx.send(msg);
            }
        } else {
            error!("Failed to locate Application Node");
        }
    }

    pub fn unmanaged_client_node_set_media(&mut self, id: u32, media: String) {
        if let Some(node) = self.unmanaged_client_node_get(id) {
            if node.media_title.is_none() && media == "AudioStream" {
                // TODO: A better job of this :p
                // Do nothing, already setup?
            } else if node.media_title.is_some() && media == "AudioStream" {
                node.media_title = None;
            } else if node.media_title != Some(media.clone()) {
                node.media_title = Some(media.clone());
                let _ = self
                    .callback_tx
                    .send(PipewireReceiver::ApplicationTitleChanged(id, media));
            }
        }
    }

    pub fn unmanaged_client_node_set_target(
        &mut self,
        id: u32,
        key: TargetKey,
        value: Option<&str>,
    ) {
        let Some(client) = self.unmanaged_client_node_get(id) else {
            debug!("Route for {} is not Managed", id);
            return;
        };
        let value = value.map(str::to_string);
        let memory_key = client.memory_key.clone();
        // Another program's choice, which WirePlumber remembers. Mixyard's own changes are names
        // and removals, or repeat what is known here.
        let number = value.clone().filter(|value| value.parse::<i64>().is_ok());
        match key {
            TargetKey::Object => client.target_object = value,
            TargetKey::Node => client.target_node = value,
        }
        if let Some(number) = number {
            let device = match key {
                TargetKey::Object => self.find_target(Some(&number), None),
                TargetKey::Node => self.find_target(None, Some(&number)),
            };
            match device.and_then(|device| self.target_name(device)) {
                Some(name) => self.remembered_targets.insert(memory_key, name),
                None => self.remembered_targets.remove(&memory_key),
            };
        }
        self.unmanaged_client_node_target_update(id);
    }

    fn target_name(&self, target: NodeTarget) -> Option<String> {
        match target {
            NodeTarget::Node(id) => {
                let node = self.managed_nodes.get(&id)?;
                node.props.get(*NODE_NAME).map(str::to_string)
            }
            NodeTarget::UnmanagedNode(id) => self.unmanaged_device_nodes.get(&id)?.name.clone(),
        }
    }

    /// Mixyard: look again where the streams' metadata points: a node came. A daemon that starts
    /// reads the metadata before its own nodes are there.
    pub fn unmanaged_client_nodes_target_update(&mut self) {
        let with_target = |node: &RegistryClientNode| node.media_target.is_some();
        let ids: Vec<u32> = (self.unmanaged_client_nodes.iter())
            .filter(|(_, node)| with_target(node))
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.unmanaged_client_node_target_update(id);
        }
    }

    fn unmanaged_client_node_target_update(&mut self, id: u32) {
        let Some(client) = self.unmanaged_client_nodes.get(&id) else {
            return;
        };
        let result = self.find_target(
            client.target_object.as_deref(),
            client.target_node.as_deref(),
        );
        if let Some(client) = self.unmanaged_client_node_get(id) {
            if client.media_target == Some(result) {
                return;
            }
            client.media_target = Some(result);

            if client.announced {
                let _ = self
                    .callback_tx
                    .send(PipewireReceiver::ApplicationTargetChanged(id, result));
            }
            self.unmanaged_client_node_check(id);
        }
    }

    /// Mixyard: send a stream to the node called `name`, or where the desktop would.
    ///
    /// WirePlumber remembers the target of each change for all streams of the same role, and
    /// nothing for a name. So the device it remembered is written again, as `target.node`:
    /// WirePlumber remembers it, but follows `target.object` while that is there. (One that is
    /// unplugged at the moment cannot be written, and is forgotten.)
    pub fn unmanaged_client_node_send(&mut self, id: u32, name: Option<String>) {
        let desktop = self.remembered_target(id);
        let kind = name.is_some().then(|| "Spa:String".to_string());
        self.unmanaged_node_set_meta(id, "target.object".into(), kind, name);
        // Removed first, as PipeWire does not report a value that stays the same.
        self.unmanaged_node_set_meta(id, "target.node".into(), None, None);
        if let Some(node) = desktop {
            let kind = Some("Spa:Id".to_string());
            self.unmanaged_node_set_meta(id, "target.node".into(), kind, Some(node.to_string()));
        }
    }

    /// The id of the device WirePlumber remembers for a stream and its like, if it is there.
    fn remembered_target(&self, id: u32) -> Option<u32> {
        let client = self.unmanaged_client_nodes.get(&id)?;
        let name = self.remembered_targets.get(&client.memory_key)?;
        match self.find_target(Some(name), None)? {
            NodeTarget::Node(id) => self.managed_nodes.get(&id)?.pw_id,
            NodeTarget::UnmanagedNode(id) => Some(id),
        }
    }

    /// Mixyard: the node a stream's metadata names, found the way WirePlumber finds it.
    fn find_target(&self, object: Option<&str>, node: Option<&str>) -> Option<NodeTarget> {
        let managed = |found: &dyn Fn(&ManagedNode) -> bool| {
            (self.managed_nodes.values().find(|node| found(node)))
                .map(|node| NodeTarget::Node(node.id))
        };
        let device = |found: &dyn Fn(u32, &RegistryDeviceNode) -> bool| {
            (self
                .unmanaged_device_nodes
                .iter()
                .find(|(id, node)| found(**id, node)))
            .map(|(id, _)| NodeTarget::UnmanagedNode(*id))
        };
        let Some(object) = object else {
            let id = node?.parse::<u32>().ok()?;
            return managed(&|node| node.pw_id == Some(id))
                .or_else(|| device(&|node, _| node == id));
        };
        match object.parse::<u32>() {
            Ok(serial) => managed(&|node| node.object_serial == Some(serial))
                .or_else(|| device(&|_, node| node.object_serial == serial)),
            Err(_) => managed(&|node| node.props.get(*NODE_NAME) == Some(object))
                .or_else(|| device(&|_, node| node.name.as_deref() == Some(object))),
        }
    }

    /// Mixyard: tell the daemon about a stream as soon as its program is known, before it runs, so
    /// a chosen route is in place about when WirePlumber first links it.
    fn unmanaged_client_node_announce(&mut self, id: u32) {
        if let Some(node) = self.unmanaged_client_nodes.get_mut(&id)
            && !node.announced
            && let Some(class) = node.stream_class
            && let Some(parent) = self.unmanaged_clients.get(&node.parent_id)
            && let Some(process) = &parent.application_binary
        {
            node.announced = true;
            let stream = ApplicationStream {
                node_id: id,
                node_class: class,
                process_name: process.clone(),
                name: node.application_name.clone(),
            };
            let _ = self.callback_tx.send(PipewireReceiver::StreamAdded(stream));
        }
    }

    pub fn unmanaged_client_node_set_state(&mut self, id: u32, state: NodeState) {
        let is_running = discriminant(&state) == discriminant(&NodeState::Running);

        if let Some(node) = self.unmanaged_client_node_get(id) {
            match node.is_running {
                None => {
                    node.is_running = Some(is_running);
                    self.unmanaged_client_node_check(id);
                }
                Some(node_state) => {
                    if node_state == is_running {
                        return;
                    }

                    node.is_running = Some(is_running);
                    if !is_running {
                        // We've gone from Running -> Not Running, flag the client as removed
                        self.unmanaged_client_clear_usable(id);
                    } else {
                        // We've moved into a Running state, so perform a check.
                        self.unmanaged_client_node_check(id);
                    }
                }
            }
        }
    }

    pub fn unmanaged_client_node_remove(&mut self, id: u32) {
        // Need to flag upstream if the node has gone away
        if self.usable_client_nodes.contains(&id) {
            let msg = PipewireReceiver::ApplicationRemoved(id);
            let _ = self.callback_tx.send(msg);
            self.usable_client_nodes.retain(|v| v != &id);
        }

        if (self.unmanaged_client_nodes.remove(&id)).is_some_and(|node| node.announced) {
            let _ = self.callback_tx.send(PipewireReceiver::StreamRemoved(id));
        }
        for client in self.unmanaged_clients.values_mut() {
            client.nodes.retain(|n| n != &id);
        }
    }

    pub fn unmanaged_client_clear_usable(&mut self, id: u32) {
        let message = PipewireReceiver::ApplicationRemoved(id);
        let _ = self.callback_tx.send(message);

        // Remove the usable node, we can re-establish it later
        self.usable_client_nodes.retain(|v| v != &id);
    }

    pub fn unmanaged_client_node_check(&mut self, id: u32) {
        if self.usable_client_nodes.contains(&id) {
            // We already know this is usable, so don't trigger again
            return;
        }
        self.unmanaged_client_node_announce(id);

        if let Some(node) = self.unmanaged_client_nodes.get(&id)
            && let Some(parent) = self.unmanaged_clients.get(&node.parent_id)
            && let Some(media_type) = node.is_usable(parent)
        {
            self.usable_client_nodes.push(id);
            let node = node.to_node(id, media_type, parent);

            let message = PipewireReceiver::ApplicationAdded(node);
            let _ = self.callback_tx.send(message);
        }
    }
}
