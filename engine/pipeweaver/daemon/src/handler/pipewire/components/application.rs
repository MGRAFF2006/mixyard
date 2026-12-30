use crate::handler::pipewire::components::node::{NodeManagement, pipewire_name};
use crate::handler::pipewire::manager::PipewireManager;
use anyhow::{Result, bail};
use log::debug;
use pipeweaver_pipewire::PipewireMessage::{
    ClearApplicationTarget, SetApplicationMute, SetApplicationTarget, SetApplicationVolume,
};
use pipeweaver_pipewire::{ApplicationNode, ApplicationStream, MediaClass, NodeTarget};
use pipeweaver_shared::{AppDefinition, DeviceType, NodeType};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use ulid::Ulid;

type Target = Option<Option<NodeTarget>>;

/// Mixyard: a program's stream, running or not.
#[derive(Debug)]
pub(crate) struct Stream {
    definition: AppDefinition,
    since: Instant,
}

/// How long after a stream's start another target is WirePlumber's, which sends it where its like
/// went last, and not one chosen by hand.
const SETTLING: Duration = Duration::from_secs(1);

/// Mixyard: moving one stream for now is off: nothing would show it. A route ([`ApplicationManagement::set_application_target`])
/// is the user's choice for the application, is shown, and can be taken back.
const TRANSIENT_ROUTING_DISABLED: &str =
    "Mixyard moves applications, not single streams: choose a channel for the application";
pub(crate) trait ApplicationManagement {
    async fn set_application_target(&mut self, def: AppDefinition, target: Ulid) -> Result<()>;
    async fn clear_application_target(&mut self, def: AppDefinition) -> Result<()>;
    async fn set_application_transient_target(&mut self, id: u32, target: Ulid) -> Result<()>;
    async fn clear_application_transient_target(&mut self, id: u32) -> Result<()>;
    async fn set_application_volume(&mut self, id: u32, volume: u8) -> Result<()>;
    async fn set_application_mute(&mut self, id: u32, mute: bool) -> Result<()>;

    /// Send the applications routed to `target` there again: its node is new.
    fn refresh_applications(&mut self, target: Ulid) -> Result<()>;
    /// `target` is gone: forget its routes and let their applications go.
    fn forget_application_routes(&mut self, target: Ulid) -> Result<()>;

    fn stream_added(&mut self, stream: ApplicationStream) -> Result<()>;
    fn stream_removed(&mut self, id: u32);
    /// WirePlumber was started, perhaps again: it knows of no route.
    fn session_started(&mut self) -> Result<()>;
    fn application_appeared(&mut self, node: ApplicationNode) -> Result<()>;
    fn application_target_changed(&mut self, id: u32, target: Target) -> Result<()>;
    fn application_volume_changed(&mut self, id: u32, volume: u8) -> Result<()>;
    fn application_title_changed(&mut self, id: u32, title: String) -> Result<()>;
    fn application_mute_changed(&mut self, id: u32, muted: bool) -> Result<()>;
    fn application_removed(&mut self, id: u32) -> Result<()>;
}

impl ApplicationManagement for PipewireManager {
    async fn set_application_target(&mut self, def: AppDefinition, target: Ulid) -> Result<()> {
        let wanted = match def.device_type {
            DeviceType::Source => NodeType::VirtualSource,
            DeviceType::Target => NodeType::VirtualTarget,
        };
        match self.get_node_type(target) {
            Some(node_type) if node_type == wanted => {}
            Some(_) => bail!(
                "An application plays into a virtual source and records from a virtual target"
            ),
            None => bail!("Target not found: {target}"),
        }
        // Two such channels can only come from an older profile.
        let name = |id| (self.channel_names()).find_map(|(i, n)| (i == id).then_some(n));
        if let Some(own) = name(target)
            && let Some((_, other)) = (self.channel_names())
                .find(|(id, other)| *id != target && pipewire_name(other) == pipewire_name(own))
        {
            bail!("PipeWire cannot tell {own} from {other}: rename one of them first");
        }

        // Ok, first, does this binary exist in the profile?
        let map = &mut self.profile.application_routes[def.device_type];

        // Update or Insert the definition into the map
        let process_name = def.process.clone();
        let app_name = def.name.clone();

        if let Some(app) = map.get_mut(&process_name) {
            app.insert(app_name, target);
        } else {
            map.insert(process_name, HashMap::from([(app_name, target)]));
        }

        // Next, we need to find all nodes which match this definition
        let matching_nodes = self.find_matching_nodes(&def);

        // Send all the nodes across to the new target, also one moved elsewhere by hand before:
        // this is the user's latest word.
        for node in matching_nodes {
            self.application_target_ignore.remove(&node);
            let message = SetApplicationTarget(node, target);
            self.pipewire().send_message(message)?;
        }

        Ok(())
    }

    async fn clear_application_target(&mut self, def: AppDefinition) -> Result<()> {
        let map = &mut self.profile.application_routes[def.device_type];
        if let Some(app) = map.get_mut(&def.process) {
            app.remove(&def.name);

            // If there are no apps left, remove the process
            if app.is_empty() {
                map.remove(&def.process);
            }
        }

        for node in self.find_matching_nodes(&def) {
            self.application_target_ignore.remove(&node);
            let message = ClearApplicationTarget(node);
            self.pipewire().send_message(message)?;
        }

        Ok(())
    }

    async fn set_application_transient_target(&mut self, _id: u32, _target: Ulid) -> Result<()> {
        bail!(TRANSIENT_ROUTING_DISABLED);
    }

    async fn clear_application_transient_target(&mut self, _id: u32) -> Result<()> {
        bail!(TRANSIENT_ROUTING_DISABLED);
    }

    async fn set_application_volume(&mut self, id: u32, volume: u8) -> Result<()> {
        if !self.application_nodes.contains_key(&id) {
            bail!("Invalid Application Specified");
        }
        if !(0..=100).contains(&volume) {
            bail!("Volume out of range");
        }
        let message = SetApplicationVolume(id, volume);
        self.pipewire().send_message(message)?;
        Ok(())
    }

    async fn set_application_mute(&mut self, id: u32, mute: bool) -> Result<()> {
        if !self.application_nodes.contains_key(&id) {
            bail!("Invalid Application Specified");
        }
        let message = SetApplicationMute(id, mute);
        self.pipewire().send_message(message)?;
        Ok(())
    }

    fn refresh_applications(&mut self, target: Ulid) -> Result<()> {
        for &id in self.streams.keys() {
            let wanted = match self.application_target_ignore.get(&id) {
                // Moved by hand, perhaps to this very target
                Some(moved) => *moved == Some(NodeTarget::Node(target)),
                None => self.get_application_assignment(id) == Some(target),
            };
            if wanted {
                let message = SetApplicationTarget(id, target);
                self.pipewire().send_message(message)?;
            }
        }
        Ok(())
    }

    fn forget_application_routes(&mut self, target: Ulid) -> Result<()> {
        let routed: Vec<u32> = (self.streams.keys().copied())
            .filter(|id| self.get_application_assignment(*id) == Some(target))
            .collect();
        for processes in self.profile.application_routes.values_mut() {
            for routes in processes.values_mut() {
                routes.retain(|_, to| *to != target);
            }
            processes.retain(|_, routes| !routes.is_empty());
        }
        for id in routed {
            // One moved elsewhere by hand stays there.
            if self.application_target_ignore.remove(&id).is_none() {
                self.pipewire().send_message(ClearApplicationTarget(id))?;
            }
        }
        Ok(())
    }

    fn stream_added(&mut self, stream: ApplicationStream) -> Result<()> {
        let id = stream.node_id;
        let definition = AppDefinition {
            device_type: get_application_type(stream.node_class),
            process: stream.process_name,
            name: stream.name,
        };
        let since = Instant::now();
        self.streams.insert(id, Stream { definition, since });
        if let Some(target) = self.get_application_assignment(id) {
            debug!("Sending new stream {id} to {target}");
            self.pipewire()
                .send_message(SetApplicationTarget(id, target))?;
        }
        Ok(())
    }

    fn stream_removed(&mut self, id: u32) {
        // PipeWire gives the id to another stream later.
        self.streams.remove(&id);
        self.application_target_ignore.remove(&id);
    }

    fn session_started(&mut self) -> Result<()> {
        self.application_target_ignore.clear();
        let ids: Vec<u32> = self.streams.keys().copied().collect();
        for id in ids {
            if let Some(stream) = self.streams.get_mut(&id) {
                stream.since = Instant::now();
            }
            if let Some(target) = self.get_application_assignment(id) {
                self.pipewire()
                    .send_message(SetApplicationTarget(id, target))?;
            }
        }
        Ok(())
    }

    fn application_appeared(&mut self, node: ApplicationNode) -> Result<()> {
        debug!("Node Appeared: {:?}", node);
        self.application_nodes.insert(node.node_id, node);
        Ok(())
    }

    fn application_target_changed(&mut self, id: u32, target: Target) -> Result<()> {
        if let Some(node) = self.application_nodes.get_mut(&id) {
            node.media_target = target;
        }
        if let (Some(desired), Some(target)) = (self.get_application_assignment(id), target) {
            let new = (self.streams.get(&id)).is_some_and(|s| s.since.elapsed() < SETTLING);
            if target == Some(NodeTarget::Node(desired)) {
                self.application_target_ignore.remove(&id);
            } else if new {
                debug!("New stream {id} was sent to {target:?}: again to {desired}");
                self.pipewire()
                    .send_message(SetApplicationTarget(id, desired))?;
            } else {
                // Moved by hand, or a report from before Mixyard's own move, whose report follows.
                debug!("Stream {id} goes to {target:?}, not {desired}: left there");
                self.application_target_ignore.insert(id, target);
            }
        }
        Ok(())
    }

    fn application_volume_changed(&mut self, id: u32, volume: u8) -> Result<()> {
        if let Some(dev) = self.application_nodes.get_mut(&id) {
            dev.volume = volume;
        }
        Ok(())
    }

    fn application_title_changed(&mut self, id: u32, title: String) -> Result<()> {
        if let Some(dev) = self.application_nodes.get_mut(&id) {
            dev.title = Some(title);
        }
        Ok(())
    }
    fn application_mute_changed(&mut self, id: u32, muted: bool) -> Result<()> {
        if let Some(dev) = self.application_nodes.get_mut(&id) {
            dev.muted = muted;
        }
        Ok(())
    }

    fn application_removed(&mut self, id: u32) -> Result<()> {
        let _ = self.application_nodes.remove(&id);
        Ok(())
    }
}

trait ApplicationManagementLocal {
    fn get_application_assignment(&self, id: u32) -> Option<Ulid>;
    fn find_matching_nodes(&self, def: &AppDefinition) -> Vec<u32>;
}

impl ApplicationManagementLocal for PipewireManager {
    fn get_application_assignment(&self, id: u32) -> Option<Ulid> {
        let AppDefinition {
            device_type,
            process,
            name,
        } = &self.streams.get(&id)?.definition;
        self.profile.application_routes[*device_type]
            .get(process)?
            .get(name)
            .copied()
    }

    fn find_matching_nodes(&self, def: &AppDefinition) -> Vec<u32> {
        (self.streams.iter())
            .filter(|(_, stream)| stream.definition == *def)
            .map(|(id, _)| *id)
            .collect()
    }
}

pub fn get_application_type(class: MediaClass) -> DeviceType {
    match class {
        MediaClass::Sink => DeviceType::Target,
        _ => DeviceType::Source,
    }
}
