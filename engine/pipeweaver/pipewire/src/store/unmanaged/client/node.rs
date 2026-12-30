use crate::registry::client_node::RegistryClientNode;
use crate::registry::device_node::RegistryDeviceNode;
use crate::registry::port::RegistryPort;
use crate::store::{ManagedNode, NOTHING_REMEMBERED, Store, TargetKey};
use crate::{ApplicationStream, Direction, NodeTarget, PipewireReceiver};
use anyhow::{Result, bail};
use log::{debug, error};
use pipewire::keys::NODE_NAME;
use pipewire::node::NodeState;
use std::mem::discriminant;
use std::time::Duration;

/// How the names of Mixyard's own nodes begin.
const OWN_NAMES: &str = "mixyard_";

/// How long the metadata that is there already may take to be reported.
const FIRST_REPORT: Duration = Duration::from_secs(1);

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
        let change = (key, value.clone());
        let own = client.own_changes.iter().position(|own| *own == change);
        if let Some(at) = own {
            client.own_changes.drain(..=at);
        }
        let before = match key {
            TargetKey::Object => std::mem::replace(&mut client.target_object, value.clone()),
            TargetKey::Node => std::mem::replace(&mut client.target_node, value.clone()),
            TargetKey::Memory => std::mem::replace(&mut client.target_memory, value.clone()),
        };
        let noted = client.target_memory.is_some();
        if key == TargetKey::Memory {
            if own.is_none() {
                self.remember_noted(id);
            }
            return;
        }
        // A target from before Mixyard started may be older than what its note says.
        let old = noted && (self.session_since).is_some_and(|since| since.elapsed() < FIRST_REPORT);
        // What Mixyard changes keeps what WirePlumber remembers (`unmanaged_client_node_send`),
        // also a name from before Mixyard was started again. Another name it does not remember.
        let is_name = |value: &String| value.parse::<i64>().is_err();
        let is_ours = |value: &String| value.starts_with(OWN_NAMES);
        if own.is_none() && !old && value != before && !value.as_ref().is_some_and(is_ours) {
            let number = value.filter(|value| !is_name(value));
            self.remember_target(id, key, number.as_deref());
        }
        self.unmanaged_client_node_target_update(id);
    }

    /// Follow what WirePlumber remembers when another program sets a stream's target.
    fn remember_target(&mut self, id: u32, key: TargetKey, value: Option<&str>) {
        let device = match key {
            TargetKey::Object => value.and_then(|value| self.find_target(Some(value), None)),
            TargetKey::Node => self.find_target(None, value),
            TargetKey::Memory => None,
        };
        let name = device.and_then(|device| self.target_name(device));
        self.remember_name(id, name);
    }

    /// Take over what the note on a stream says, from before Mixyard was started again.
    fn remember_noted(&mut self, id: u32) {
        let note = (self.unmanaged_client_nodes.get(&id)).and_then(|n| n.target_memory.clone());
        if let Some(note) = note {
            self.remember_name(id, Some(note).filter(|name| name != NOTHING_REMEMBERED));
        }
    }

    fn remember_name(&mut self, id: u32, name: Option<String>) {
        let Some(keys) = (self.unmanaged_client_nodes.get(&id)).and_then(|n| n.memory_keys.clone())
        else {
            return;
        };
        for (targets, key) in self.remembered_targets.iter_mut().zip(keys) {
            match &name {
                Some(name) => targets.insert(key, name.clone()),
                None => targets.remove(&key),
            };
        }
        self.note_remembered_target(id);
    }

    /// Keep the notes on this stream and its like up to date: a Mixyard that starts reads them, as
    /// the targets they carry may be older.
    fn note_remembered_target(&mut self, id: u32) {
        let rule = usize::from(self.remembers_by_application);
        let key = |node: &RegistryClientNode| node.memory_keys.as_ref().map(|k| k[rule].clone());
        let changed = self.unmanaged_client_nodes.get(&id).and_then(key);
        let note = self.remembered_name(id).cloned();
        let note = note.unwrap_or_else(|| NOTHING_REMEMBERED.to_string());
        let noted: Vec<u32> = (self.unmanaged_client_nodes.iter())
            .filter(|(_, node)| node.target_memory.is_some() && key(node) == changed)
            .map(|(id, _)| *id)
            .collect();
        for id in noted {
            self.unmanaged_client_node_change(id, TargetKey::Memory, Some(note.clone()));
        }
    }

    /// Mixyard: all of a stream's properties are known. Its target may have been before.
    pub fn unmanaged_client_node_set_props(&mut self, id: u32, keys: [String; 2], dont_move: bool) {
        let Some(client) = self.unmanaged_client_node_get(id) else {
            return;
        };
        client.dont_move = dont_move;
        if client.memory_keys.replace(keys.clone()) == Some(keys) {
            return;
        }
        let number = |value: &Option<String>| value.clone().filter(|v| v.parse::<u32>().is_ok());
        if client.target_memory.is_some() {
            self.remember_noted(id);
        } else if let Some(object) = number(&client.target_object) {
            self.remember_target(id, TargetKey::Object, Some(&object));
        } else if let Some(node) = number(&client.target_node) {
            self.remember_target(id, TargetKey::Node, Some(&node));
        }
        if self.unmanaged_client_nodes[&id].media_target.is_some() {
            self.unmanaged_client_node_target_update(id);
        }
        self.unmanaged_client_node_check(id);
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
        let result = match client.dont_move {
            // WirePlumber does not follow the metadata for it.
            true => None,
            false => self.find_target(
                client.target_object.as_deref(),
                client.target_node.as_deref(),
            ),
        };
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
    ///
    /// A stream whose program forbids that stays where it is.
    pub fn unmanaged_client_node_send(&mut self, id: u32, name: Option<String>) {
        if (self.unmanaged_client_nodes.get(&id)).is_none_or(|node| node.dont_move) {
            return;
        }
        let remembered = self.remembered_target(id).map(|node| node.to_string());
        let note = self.remembered_name(id).cloned();
        let note = note.unwrap_or_else(|| NOTHING_REMEMBERED.to_string());
        self.unmanaged_client_node_change(id, TargetKey::Memory, Some(note));
        self.unmanaged_client_node_change(id, TargetKey::Object, name);
        // Removed first, as PipeWire does not report a value that stays the same.
        self.unmanaged_client_node_change(id, TargetKey::Node, None);
        if remembered.is_some() {
            self.unmanaged_client_node_change(id, TargetKey::Node, remembered);
        }
    }

    fn unmanaged_client_node_change(&mut self, id: u32, key: TargetKey, value: Option<String>) {
        if self.session_proxy.is_none() {
            return; // `SessionStarted` brings all routes again.
        }
        let Some(client) = self.unmanaged_client_node_get(id) else {
            return;
        };
        let sent = (client.own_changes.iter().rev()).find(|(own, _)| *own == key);
        let last = match (sent, key) {
            (Some((_, value)), _) => value,
            (None, TargetKey::Object) => &client.target_object,
            (None, TargetKey::Node) => &client.target_node,
            (None, TargetKey::Memory) => &client.target_memory,
        };
        if *last == value {
            return;
        }
        client.own_changes.push((key, value.clone()));
        let kind = match key {
            TargetKey::Object | TargetKey::Memory => "Spa:String",
            TargetKey::Node => "Spa:Id",
        };
        let kind = value.is_some().then(|| kind.to_string());
        self.unmanaged_node_set_meta(id, key.name().to_string(), kind, value);
    }

    fn remembered_name(&self, id: u32) -> Option<&String> {
        let keys = (self.unmanaged_client_nodes.get(&id)?.memory_keys.as_ref())?;
        let rule = usize::from(self.remembers_by_application);
        self.remembered_targets[rule].get(&keys[rule])
    }

    /// The id of the device WirePlumber remembers for a stream and its like, if it is there.
    fn remembered_target(&self, id: u32) -> Option<u32> {
        let name = self.remembered_name(id)?;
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
            && node.memory_keys.is_some()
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
        // Also for one that is usable: it may have run before its properties were known.
        self.unmanaged_client_node_announce(id);
        if self.usable_client_nodes.contains(&id) {
            // We already know this is usable, so don't trigger again
            return;
        }

        // Mixyard: not before its properties say whether it lets itself be moved.
        if let Some(node) = self.unmanaged_client_nodes.get(&id)
            && node.memory_keys.is_some()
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
