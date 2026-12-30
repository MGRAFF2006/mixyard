use crate::handler::pipewire::components::application::ApplicationManagement;
use crate::handler::pipewire::components::filters::FilterManagement;
use crate::handler::pipewire::components::links::LinkManagement;
use crate::handler::pipewire::components::load_profile::LoadProfile;
use crate::handler::pipewire::components::matrix::MatrixManagement;
use crate::handler::pipewire::components::physical::PhysicalDevices;
use crate::handler::pipewire::components::profile::ProfileManagement;
use crate::handler::pipewire::components::volume::VolumeManager;
use crate::handler::pipewire::manager::PipewireManager;
use crate::{APP_ID, APP_NAME};
use anyhow::{Result, anyhow, bail};
use enum_map::EnumMap;
use log::warn;
use pipeweaver_pipewire::oneshot;
use pipeweaver_pipewire::{LinkType, MediaClass, NodeProperties, PipewireMessage};
use pipeweaver_profile::{
    DeviceDescription, MAX_MIX_NAME_LENGTH, MAX_MIXES, MAX_SOURCES, PhysicalSourceDevice,
    PhysicalTargetDevice, VirtualSourceDevice, VirtualTargetDevice,
};
use pipeweaver_shared::{Colour, DeviceType, NodeType, OrderGroup};
use ulid::Ulid;

type GroupList = EnumMap<OrderGroup, Vec<Ulid>>;

/// This crate contains everything needed to create a Pipewire node
#[allow(unused)]
pub(crate) trait NodeManagement {
    fn get_node_type(&self, id: Ulid) -> Option<NodeType>;

    /// Mixyard: every channel's id and name.
    fn channel_names(&self) -> impl Iterator<Item = (Ulid, &str)>;
    async fn node_new(&mut self, node_type: NodeType, name: String) -> Result<Ulid>;

    async fn node_create(
        &mut self,
        node_type: NodeType,
        description: &DeviceDescription,
    ) -> Result<()>;
    async fn node_rename(&mut self, id: Ulid, name: String) -> Result<()>;
    async fn node_remove(&mut self, id: Ulid) -> Result<()>;

    async fn node_set_group(&mut self, id: Ulid, group: OrderGroup) -> Result<()>;
    async fn node_set_position(&mut self, id: Ulid, position: u8) -> Result<()>;
    async fn node_get_description(&self, id: Ulid) -> Result<DeviceDescription>;

    async fn node_set_colour(&mut self, id: Ulid, colour: Colour) -> Result<()>;
    fn get_target_node_count(&self) -> usize;
}

impl NodeManagement for PipewireManager {
    fn get_node_type(&self, id: Ulid) -> Option<NodeType> {
        let sources = &self.profile.devices.sources;
        if sources
            .physical_devices
            .iter()
            .any(|d| d.description.id == id)
        {
            return Some(NodeType::PhysicalSource);
        }
        if sources
            .virtual_devices
            .iter()
            .any(|d| d.description.id == id)
        {
            return Some(NodeType::VirtualSource);
        }

        let targets = &self.profile.devices.targets;
        if targets
            .physical_devices
            .iter()
            .any(|d| d.description.id == id)
        {
            return Some(NodeType::PhysicalTarget);
        }
        if targets
            .virtual_devices
            .iter()
            .any(|d| d.description.id == id)
        {
            return Some(NodeType::VirtualTarget);
        }
        None
    }

    fn channel_names(&self) -> impl Iterator<Item = (Ulid, &str)> {
        let (sources, targets) = (&self.profile.devices.sources, &self.profile.devices.targets);
        (sources.physical_devices.iter().map(|d| &d.description))
            .chain(sources.virtual_devices.iter().map(|d| &d.description))
            .chain(targets.physical_devices.iter().map(|d| &d.description))
            .chain(targets.virtual_devices.iter().map(|d| &d.description))
            .map(|description| (description.id, &*description.name))
    }

    async fn node_new(&mut self, node_type: NodeType, name: String) -> Result<Ulid> {
        // Ok, before we do anything, make sure this node name is unique
        self.check_name_free(&name, None)?;

        if !Self::is_valid_name(&name) {
            bail!(
                "Node name {} is invalid, must be 1-20 characters and only contain letters, numbers, spaces, dashes and underscores",
                name
            );
        }

        // Mixyard: refuse before changing anything when the matrix is full.
        match node_type {
            NodeType::PhysicalSource | NodeType::VirtualSource => {
                let sources = &self.profile.devices.sources;
                if sources.physical_devices.len() + sources.virtual_devices.len() >= MAX_SOURCES {
                    bail!("At most {MAX_SOURCES} sources; remove one first");
                }
            }
            NodeType::PhysicalTarget | NodeType::VirtualTarget => {
                if self.profile.mixes.len() >= MAX_MIXES {
                    bail!("All {MAX_MIXES} mixes are in use; delete a mix before adding an output");
                }
            }
        }

        // This is relatively simple, firstly generate the ID, and build the description
        let id = Ulid::generate();
        let description = DeviceDescription {
            id,
            name: name.clone(),
            colour: self.get_colour(name.clone()),
        };

        // Store this in the profile, and setup default blank routing table
        let mut new_mix = None;
        match node_type {
            NodeType::PhysicalSource => {
                self.profile
                    .devices
                    .sources
                    .physical_devices
                    .push(PhysicalSourceDevice {
                        description: description.clone(),
                        ..Default::default()
                    });
                self.profile.devices.sources.device_order[OrderGroup::default()].push(id);
            }
            NodeType::VirtualSource => {
                self.profile
                    .devices
                    .sources
                    .virtual_devices
                    .push(VirtualSourceDevice {
                        description: description.clone(),
                        ..Default::default()
                    });
                self.profile.devices.sources.device_order[OrderGroup::default()].push(id);
            }
            NodeType::PhysicalTarget => {
                let mix = self.mix_for_new_target(&name).await?;
                new_mix = Some(mix);
                self.profile
                    .devices
                    .targets
                    .physical_devices
                    .push(PhysicalTargetDevice {
                        description: description.clone(),
                        mix,
                        ..Default::default()
                    });
                self.profile.devices.targets.device_order[OrderGroup::default()].push(id);
            }
            NodeType::VirtualTarget => {
                let mix = self.mix_for_new_target(&name).await?;
                new_mix = Some(mix);
                self.profile
                    .devices
                    .targets
                    .virtual_devices
                    .push(VirtualTargetDevice {
                        description: description.clone(),
                        mix,
                        ..Default::default()
                    });
                self.profile.devices.targets.device_order[OrderGroup::default()].push(id);
            }
        }

        // Create the Nodes and Filters associated with this, and load the initial volumes.
        // Mixyard: on failure, undo what was added so the profile never keeps a half-made node.
        let created = match self.node_create(node_type, &description).await {
            Ok(()) => self.load_initial_volume(id).await,
            Err(e) => Err(e),
        };
        if let Err(e) = created {
            warn!("[Node] Creating {name} failed, removing it again: {e}");
            if let Err(e) = self.node_remove(id).await {
                warn!("[Node] Unable to remove the failed node {name}: {e}");
            }
            if let Some(mix) = new_mix
                && self.profile.delete_mix(mix).is_ok()
            {
                let _ = self.matrix_sync_mixes().await;
            }
            return Err(e);
        }

        Ok(id)
    }

    async fn node_create(&mut self, node_type: NodeType, desc: &DeviceDescription) -> Result<()> {
        // Create the Node or Filter depending on the device
        match node_type {
            NodeType::PhysicalSource => self.node_create_physical_source(desc).await?,
            NodeType::VirtualSource => self.node_create_virtual_source(desc).await?,
            NodeType::PhysicalTarget => self.node_create_physical_target(desc).await?,
            NodeType::VirtualTarget => self.node_create_virtual_target(desc).await?,
        }

        Ok(())
    }

    async fn node_rename(&mut self, id: Ulid, name: String) -> Result<()> {
        // If we're renaming a node, we need to teardown the original node, then rebuild it with
        // the new name. I've checked for an easy way to do this directly in PipeWire, but
        // ultimately couldn't find one.
        //
        // What we need to do here, is teardown the original, update the profile descriptor, then
        // create a new one with the same settings.

        // First thing we need to do, is to find this node
        let err = anyhow!("Unable to find Node");
        let node_type = self.get_node_type(id).ok_or(err)?;

        // Verify that the new node name isn't in use
        self.check_name_free(&name, Some(id))?;

        if !Self::is_valid_name(&name) {
            bail!(
                "New name {} is invalid, must be 1-20 characters and only contain letters, numbers, spaces, dashes and underscores",
                name
            );
        }

        // Now we remove it, and all associated filters, while leaving it in the profile
        match node_type {
            NodeType::PhysicalSource => self.node_remove_physical_source(id, false).await?,
            NodeType::VirtualSource => self.node_remove_virtual_source(id, false).await?,
            NodeType::PhysicalTarget => self.node_remove_physical_target(id, false).await?,
            NodeType::VirtualTarget => self.node_remove_virtual_target(id, false).await?,
        }

        // Update the name in the profile
        let description = self.get_device_description(id)?;
        description.name = name;

        // Create a local version of this description
        let local_desc = description.clone();

        // First, re-load the filter tree before creating the new node.
        self.channel_load_filters(id).await?;

        // Create the nodes
        self.node_create(node_type, &local_desc).await?;

        // Load volumes, and sync with pipewire
        self.load_initial_volume(id).await?;
        self.sync_pipewire_volume(id).await;

        // node_create wired the node back into the matrix.
        self.refresh_applications(id)?;
        // Mixyard: a virtual target's real outputs come back too (upstream left them unlinked).
        if matches!(
            node_type,
            NodeType::PhysicalSource | NodeType::PhysicalTarget | NodeType::VirtualTarget
        ) {
            self.connect_for_node(id).await?;
        }

        Ok(())
    }

    async fn node_remove(&mut self, id: Ulid) -> Result<()> {
        // This is complicated, it depends purely on the node type and what we're trying to do here.

        if let Some(node_type) = self.get_node_type(id) {
            // Mixyard: a source's links go one channel at a time, so it fades out first (#172).
            self.matrix_fade_out_source(id).await;
            let removed = match node_type {
                NodeType::PhysicalSource => self.node_remove_physical_source(id, true).await,
                NodeType::VirtualSource => self.node_remove_virtual_source(id, true).await,
                NodeType::PhysicalTarget => self.node_remove_physical_target(id, true).await,
                NodeType::VirtualTarget => self.node_remove_virtual_target(id, true).await,
            };
            // If it could not be removed, its sends sound again with the sync after the command.
            self.matrix.faded_out = None;
            removed?;
            // Applications sent there go back to the default device.
            self.forget_application_routes(id)?;
            self.own_levels.remove(&id);
            self.level_attempts.remove(&id);
        }
        Ok(())
    }

    async fn node_set_group(&mut self, id: Ulid, group: OrderGroup) -> Result<()> {
        let device_order = self.get_device_order_group(id)?;

        // Remove this node from it's existing group
        Self::find_order_group_by_id(id, device_order)?.retain(|d| d != &id);

        // Set it to the front of the new group
        device_order[group].insert(0, id);

        Ok(())
    }

    async fn node_set_position(&mut self, id: Ulid, position: u8) -> Result<()> {
        let device_order = self.get_device_order_group(id)?;
        let order = Self::find_order_group_by_id(id, device_order)?;

        // Remove it from the existing list
        let position = position as usize;
        order.retain(|d| d != &id);
        if position >= order.len() {
            order.push(id);
        } else {
            order.insert(position, id);
        }
        Ok(())
    }

    async fn node_get_description(&self, id: Ulid) -> Result<DeviceDescription> {
        let err = anyhow!("Cannot Find Node");
        if let Some(node_type) = self.get_node_type(id) {
            return match node_type {
                NodeType::PhysicalSource => {
                    Ok(self.get_physical_source(id).ok_or(err)?.description.clone())
                }
                NodeType::PhysicalTarget => {
                    Ok(self.get_physical_target(id).ok_or(err)?.description.clone())
                }
                NodeType::VirtualSource => {
                    Ok(self.get_virtual_source(id).ok_or(err)?.description.clone())
                }
                NodeType::VirtualTarget => {
                    Ok(self.get_virtual_target(id).ok_or(err)?.description.clone())
                }
            };
        }
        bail!("Cannot Find Node");
    }

    async fn node_set_colour(&mut self, id: Ulid, colour: Colour) -> Result<()> {
        if let Some(node_type) = self.get_node_type(id) {
            let err = anyhow!("Cannot Find Node");
            match node_type {
                NodeType::PhysicalSource => {
                    self.get_physical_source_mut(id)
                        .ok_or(err)?
                        .description
                        .colour = colour
                }
                NodeType::PhysicalTarget => {
                    self.get_physical_target_mut(id)
                        .ok_or(err)?
                        .description
                        .colour = colour
                }
                NodeType::VirtualSource => {
                    self.get_virtual_source_mut(id)
                        .ok_or(err)?
                        .description
                        .colour = colour
                }
                NodeType::VirtualTarget => {
                    self.get_virtual_target_mut(id)
                        .ok_or(err)?
                        .description
                        .colour = colour
                }
            }
        }
        Ok(())
    }

    fn get_target_node_count(&self) -> usize {
        let devices = &self.profile.devices.targets;
        devices.physical_devices.len() + devices.virtual_devices.len()
    }
}

/// The node name PipeWire knows a channel by.
pub(crate) fn pipewire_name(name: &str) -> String {
    format!("{APP_NAME} {name}")
        .to_lowercase()
        .replace(' ', "_")
}

trait NodeManagementLocal {
    /// Mixyard: that no other channel has this name, also not for PipeWire, which takes "Call Mix"
    /// and "call_mix" for the same: a route to one could lead to the other.
    fn check_name_free(&self, name: &str, own: Option<Ulid>) -> Result<()>;
    /// Used to Create a node inside Pipewire
    async fn node_create_physical_source(&mut self, desc: &DeviceDescription) -> Result<()>;
    async fn node_create_virtual_source(&mut self, desc: &DeviceDescription) -> Result<()>;
    async fn node_create_physical_target(&mut self, desc: &DeviceDescription) -> Result<()>;
    async fn node_create_virtual_target(&mut self, desc: &DeviceDescription) -> Result<()>;
    async fn mix_for_new_target(&mut self, name: &str) -> Result<Ulid>;
    async fn node_pw_create(&mut self, props: NodeProperties) -> Result<()>;

    async fn node_remove_physical_source(&mut self, id: Ulid, profile_remove: bool) -> Result<()>;
    async fn node_remove_virtual_source(&mut self, id: Ulid, profile_remove: bool) -> Result<()>;
    async fn node_remove_physical_target(&mut self, id: Ulid, profile_remove: bool) -> Result<()>;
    async fn node_remove_virtual_target(&mut self, id: Ulid, profile_remove: bool) -> Result<()>;
    async fn node_pw_remove(&mut self, id: Ulid) -> Result<()>;

    /// Used to set up the parameters needed for a Pipewire Node
    fn create_node_props(&self, class: MediaClass, desc: &DeviceDescription) -> NodeProperties;

    fn get_device_order_group(&mut self, id: Ulid) -> Result<&mut GroupList>;
    fn find_order_group_by_id(id: Ulid, map: &mut GroupList) -> Result<&mut Vec<Ulid>>;
    fn get_colour(&self, name: String) -> Colour;
}

impl NodeManagementLocal for PipewireManager {
    fn check_name_free(&self, name: &str, own: Option<Ulid>) -> Result<()> {
        let wanted = pipewire_name(name);
        let other = (self.channel_names())
            .find(|(id, other)| Some(*id) != own && pipewire_name(other) == wanted);
        match other {
            Some((_, other)) if other == name => bail!("Node with name {name} already exists"),
            Some((_, other)) => bail!("The name {name} is too close to that of {other}"),
            None if self.get_node_id_by_name(name).is_some() => {
                bail!("Node with name {name} already exists")
            }
            None => Ok(()),
        }
    }

    async fn node_create_physical_source(&mut self, desc: &DeviceDescription) -> Result<()> {
        // A 'Physical' source is an audio source that starts with a 'Pass Through' Filter which
        // maps to the Description's ID
        self.filter_pass_create_id(desc.name.clone(), desc.id)
            .await?;

        // Create and attach a meter
        let filter_name = format!("{}-meter", desc.name);
        let meter = self.filter_meter_create(desc.id, filter_name).await?;
        self.meter_map.insert(desc.id, meter);

        let source = self
            .source_filter_end
            .get(&desc.id)
            .copied()
            .unwrap_or(desc.id);

        if self.meter_enabled {
            self.link_create_filter_to_filter(source, meter).await?;
        }

        if source != desc.id {
            // We need to attach this to our filter tree
            self.source_link_to_filters(desc.id, false).await?;
        }

        // Add this for mapping physical devices
        self.physical_source.insert(desc.id, vec![]);

        // The end of the chain feeds this source's matrix input
        self.matrix_attach_source(desc.id).await?;

        // And we're done :)
        Ok(())
    }

    async fn node_create_virtual_source(&mut self, desc: &DeviceDescription) -> Result<()> {
        // A 'Virtual' source is a pipewire node that's selectable by the user.
        let properties = self.create_node_props(MediaClass::Sink, desc);
        self.node_pw_create(properties).await?;

        // Mixyard: a desktop mute comes back before the source reaches the matrix.
        if self
            .get_virtual_source(desc.id)
            .is_some_and(|device| device.muted)
        {
            let message = PipewireMessage::SetNodeMute(desc.id, true);
            self.pipewire().send_message(message)?;
        }

        // Create a Meter
        let filter_name = format!("{}-meter", desc.name);
        let meter = self.filter_meter_create(desc.id, filter_name).await?;
        self.meter_map.insert(desc.id, meter);

        if let Some(id) = self.source_filter_end.get(&desc.id).copied() {
            // If we have a filter end point, we're joining on filters and not on nodes
            if self.meter_enabled {
                self.link_create_filter_to_filter(id, meter).await?;
            }

            // Ok, we need to attach ourselves to the main filter tree
            self.source_link_to_filters(desc.id, true).await?;
        } else if self.meter_enabled {
            self.link_create_node_to_filter(desc.id, meter).await?;
        }

        // The end of the chain feeds this source's matrix input
        self.matrix_attach_source(desc.id).await?;

        // And we're done :)
        Ok(())
    }

    async fn node_create_physical_target(&mut self, desc: &DeviceDescription) -> Result<()> {
        // A 'Physical' Target is just a volume filter by itself with the ID of the device
        // (Mixyard: see target_filter_volume for one that syncs with its devices).
        self.filter_volume_create_id(desc.name.clone(), desc.id)
            .await?;

        self.physical_target.insert(desc.id, vec![]);

        let filter_name = format!("{}-meter", desc.name);
        let meter = self.filter_meter_create(desc.id, filter_name).await?;
        if self.meter_enabled {
            self.link_create_filter_to_filter(desc.id, meter).await?;
        }
        self.meter_map.insert(desc.id, meter);

        // Ok, before we finish off, we need to find the last active filter (if applicable) and
        // connect it up to us.
        if let Some(last) = self.filter_custom_get_last(desc.id).await {
            // Mixyard: checked, so a refused chain end fails the target.
            self.link_create_type_to_type_checked(
                LinkType::Filter(last),
                LinkType::Filter(desc.id),
            )
            .await?;
        }

        // Its saved volume and mute first, then this target's mix feeds the
        // start of its chain: a muted target must not play for a moment.
        self.load_initial_volume(desc.id).await?;
        self.matrix_attach_target(desc.id).await?;

        Ok(())
    }

    async fn node_create_virtual_target(&mut self, desc: &DeviceDescription) -> Result<()> {
        // Virtual Targets (Such as Stream Mix) have a volume node and a target node
        let properties = self.create_node_props(MediaClass::Source, desc);
        self.node_pw_create(properties).await?;

        // Create a meter and attach it to the volume
        let filter_name = format!("{}-meter", desc.name);
        let meter = self.filter_meter_create(desc.id, filter_name).await?;
        if self.meter_enabled {
            self.link_create_node_to_filter(desc.id, meter).await?;
        }
        self.meter_map.insert(desc.id, meter);

        if let Some(last) = self.filter_custom_get_last(desc.id).await {
            // Mixyard: checked, so a refused chain end fails the target.
            self.link_create_type_to_type_checked(LinkType::Filter(last), LinkType::Node(desc.id))
                .await?;
        }

        // Its saved volume and mute first, then this target's mix feeds the
        // start of its chain: a muted target must not play for a moment.
        self.load_initial_volume(desc.id).await?;
        self.matrix_attach_target(desc.id).await?;

        Ok(())
    }

    /// A new target plays a new, empty mix named after it, so it is silent
    /// until sends are added. Never another target's mix: that would play
    /// audio meant for somewhere else.
    async fn mix_for_new_target(&mut self, name: &str) -> Result<Ulid> {
        let mut base: String = name.chars().take(MAX_MIX_NAME_LENGTH).collect();
        if base.parse::<Ulid>().is_ok() {
            base = "Mix".into(); // A mix name must not read as an id.
        }
        let mut candidate = base.clone();
        let mut n = 2;
        while self.profile.mixes.iter().any(|m| m.name == candidate) {
            let suffix = format!(" {n}");
            let keep = MAX_MIX_NAME_LENGTH - suffix.len();
            candidate = format!("{}{suffix}", base.chars().take(keep).collect::<String>());
            n += 1;
        }
        let mix = self
            .profile
            .create_mix(&candidate)
            .map_err(|e| anyhow!(e))?;
        if let Err(e) = self.matrix_sync_mixes().await {
            if let Err(undo) = self.profile.delete_mix(mix) {
                warn!("Could not undo mix {mix}: {undo}");
            }
            return Err(e);
        }
        Ok(mix)
    }

    async fn node_pw_create(&mut self, mut props: NodeProperties) -> Result<()> {
        let (send, recv) = oneshot::channel();
        props.ready_sender = Some(send);

        let message = PipewireMessage::CreateDeviceNode(props);
        self.pipewire().send_message(message)?;
        recv.await?;

        Ok(())
    }

    async fn node_remove_physical_source(&mut self, id: Ulid, profile_remove: bool) -> Result<()> {
        // So this ID represents the filter attached to one or more physical nodes, so
        // we need to first make sure nothing is connected, and if it is, remove it.
        // Mixyard: an attached device feeds this node through a capture bridge (see
        // physical.rs); unlink the bridge, and remove it once no node uses the device any more,
        // so deleting the last node that uses a microphone releases the microphone.
        if let Some(devices) = self.physical_source.get(&id).cloned() {
            for device in devices {
                if let Some(&(input, output)) = self.bridged_filters.get(&device) {
                    self.link_remove_filter_to_filter(output, id).await?;
                    if let Some(users) = self.physical_source.get_mut(&id) {
                        users.retain(|&d| d != device);
                    }
                    if !self
                        .physical_source
                        .values()
                        .flatten()
                        .any(|&d| d == device)
                    {
                        self.bridged_filters.remove(&device);
                        self.filter_remove(input).await?;
                        self.filter_remove(output).await?;
                    }
                } else {
                    self.link_remove_unmanaged_to_filter(device, id).await?;
                }
            }
        }

        // Unplug the source from the matrix first
        self.matrix_detach_source(id, profile_remove).await?;

        // Get the filter chain sauce if needed
        let src = self.source_filter_end.get(&id).copied().unwrap_or(id);

        // Detach and destroy the Meter
        if let Some(&meter) = self.meter_map.get(&id) {
            if self.meter_enabled {
                self.link_remove_filter_to_filter(src, meter).await?;
            }
            self.filter_remove(meter).await?;
            self.meter_map.remove(&id);
        }

        // Check whether we have to detach a filter tree
        if src != id {
            // Get the first running filter, of if there isn't one, the passthrough
            let running = self.filter_custom_get_running(src).await;
            let first = running.first().copied().unwrap_or(src);

            // Detach it.
            self.link_remove_filter_to_filter(id, first).await?;
        }

        // After this point, the entire filter tree is isolated, so remove it
        self.filter_custom_tree_teardown(id).await?;

        // Remove the Base pass through filter from the tree
        self.filter_remove(id).await?;

        // Remove our knowledge of this node inside the General Struct
        self.physical_source.remove(&id);

        if profile_remove {
            // Its sends go with it
            self.profile.forget_source(id);

            let device_order = self.get_device_order_group(id)?;
            Self::find_order_group_by_id(id, device_order)?.retain(|d| d != &id);

            // And finally, remove the Node from the profile tree
            self.profile
                .devices
                .sources
                .physical_devices
                .retain(|device| device.description.id != id);
        }

        Ok(())
    }

    async fn node_remove_virtual_source(&mut self, id: Ulid, profile_remove: bool) -> Result<()> {
        // Virtual Sources are a little easier, still a bit of a repeat from the above
        // in places, but we don't have to deal with Unmanaged sources, and our node
        // connects directly to the Mix A / B volume filters

        // Unplug the source from the matrix first
        self.matrix_detach_source(id, profile_remove).await?;

        let src = self.source_filter_end.get(&id).copied().unwrap_or(id);

        // Detach and destroy the Meter
        if let Some(&meter) = self.meter_map.get(&id) {
            if self.meter_enabled {
                self.link_remove_node_to_filter(src, meter).await?;
            }
            self.filter_remove(meter).await?;
            self.meter_map.remove(&id);
        }

        // Check whether we have to detach a passthrough node
        if src != id {
            let running = self.filter_custom_get_running(src).await;
            let first = running.first().copied().unwrap_or(src);

            self.link_remove_node_to_filter(id, first).await?;
        }

        // After this point, the entire filter tree is isolated
        self.filter_custom_tree_teardown(id).await?;

        // Remove the Node from the Pipewire tree
        self.node_pw_remove(id).await?;

        if profile_remove {
            // Its sends go with it
            self.profile.forget_source(id);

            // Remove it from the order tree
            let device_order = self.get_device_order_group(id)?;
            Self::find_order_group_by_id(id, device_order)?.retain(|d| d != &id);

            // And finally, remove the Node from the profile tree
            self.profile
                .devices
                .sources
                .virtual_devices
                .retain(|device| device.description.id != id);
        }
        Ok(())
    }

    async fn node_remove_physical_target(&mut self, id: Ulid, profile_remove: bool) -> Result<()> {
        // These are kinda similar to PhysicalSources, except we're looking in the other
        // direction (Filter -> Device)
        // So this ID represents the filter attached to one or more physical nodes, so
        // we need to first make sure nothing is connected, and if it is, remove it.
        if let Some(devices) = self.physical_target.get(&id) {
            // Detach from the Volume Filter to the Physical Node
            for device in devices.clone() {
                // Mixyard: a volume sync still waiting for this device's echo would swallow its
                // next change.
                self.pending_volume_syncs.remove(&device);
                self.link_remove_filter_to_unmanaged(id, device).await?;
            }
        }

        let src = self.target_filter_start.get(&id).copied().unwrap_or(id);

        // Detach and destroy the Meter
        if let Some(&meter) = self.meter_map.get(&id) {
            if self.meter_enabled {
                self.link_remove_filter_to_filter(id, meter).await?;
            }
            self.filter_remove(meter).await?;
            self.meter_map.remove(&id);
        }

        // Unplug our mix
        self.matrix_detach_target(id).await?;

        // Finally, disconnect the last filter (if applicable) from the end
        if src != id {
            let running = self.filter_custom_get_running(src).await;
            let last = running.last().copied().unwrap_or(src);

            self.link_remove_filter_to_filter(last, id).await?;
        }

        // Remove the entire filter tree
        self.filter_custom_tree_teardown(id).await?;

        // Now we can destroy our 'Volume' filter
        self.filter_remove(id).await?;

        // Remove knowledge of our node
        self.physical_target.remove(&id);

        if profile_remove {
            // Remove from the Order tree
            let device_order = self.get_device_order_group(id)?;
            Self::find_order_group_by_id(id, device_order)?.retain(|d| d != &id);

            // And finally, remove the Node from the profile tree
            self.profile
                .devices
                .targets
                .physical_devices
                .retain(|device| device.description.id != id);
        }

        Ok(())
    }

    async fn node_remove_virtual_target(&mut self, id: Ulid, profile_remove: bool) -> Result<()> {
        // Again, similar to physical targets, but we need to check the target map to
        // find our volume filter then un-route and remove it

        let src = self.target_filter_start.get(&id).copied().unwrap_or(id);

        // Detach and destroy the Meter
        if let Some(&meter) = self.meter_map.get(&id) {
            if self.meter_enabled {
                self.link_remove_node_to_filter(id, meter).await?;
            }
            self.filter_remove(meter).await?;
            self.meter_map.remove(&id);
        }

        // We need to detach any monitored nodes
        let error = anyhow!("Unable to Locate Node: {}", id);
        let device = self.get_virtual_target_mut(id).ok_or(error)?;
        for device in device.attached_devices.clone() {
            for node_id in self.devices_named(&device.name, DeviceType::Target) {
                self.link_remove_node_to_unmanaged(id, node_id).await?;
            }
        }

        // Unplug our mix
        self.matrix_detach_target(id).await?;

        if src != id {
            let running = self.filter_custom_get_running(src).await;
            let last = running.last().copied().unwrap_or(src);

            self.link_remove_filter_to_node(last, id).await?;
        }

        // Remove the entire filter tree
        self.filter_custom_tree_teardown(id).await?;

        // Now we can drop the node
        self.node_pw_remove(id).await?;

        if profile_remove {
            let device_order = self.get_device_order_group(id)?;
            Self::find_order_group_by_id(id, device_order)?.retain(|d| d != &id);

            // Finally remove this node from the profile
            self.profile
                .devices
                .targets
                .virtual_devices
                .retain(|device| device.description.id != id);
        }
        Ok(())
    }

    async fn node_pw_remove(&mut self, id: Ulid) -> Result<()> {
        let message = PipewireMessage::RemoveDeviceNode(id);
        self.pipewire().send_message(message)?;
        Ok(())
    }

    fn create_node_props(&self, class: MediaClass, desc: &DeviceDescription) -> NodeProperties {
        let volume = self.get_node_volume(desc.id).unwrap_or(100);

        // PipeWire applies node volumes itself: a virtual source's volume is
        // its input trim, before the matrix.
        let managed_volume = false;

        let identifier = pipewire_name(&desc.name);

        let buffer = self.profile.audio_node_quantum.map(|buffer| buffer.into());

        NodeProperties {
            node_id: desc.id,
            node_name: identifier.clone(),
            node_nick: identifier,
            node_description: format!("{} {}", APP_NAME, desc.name),
            initial_volume: volume,
            app_id: APP_ID.to_string(),
            app_name: APP_NAME.to_lowercase(),
            linger: false,
            class,
            managed_volume,
            buffer,
            rate: self.clock_rate.unwrap_or(48000),
            ready_sender: None,
        }
    }

    fn get_device_order_group(&mut self, id: Ulid) -> Result<&mut GroupList> {
        if let Some(node_type) = self.get_node_type(id) {
            let device_order = match node_type {
                NodeType::PhysicalSource | NodeType::VirtualSource => {
                    &mut self.profile.devices.sources.device_order
                }
                NodeType::PhysicalTarget | NodeType::VirtualTarget => {
                    &mut self.profile.devices.targets.device_order
                }
            };
            return Ok(device_order);
        }
        bail!("Node Id {} not found", id)
    }

    fn find_order_group_by_id(id: Ulid, map: &mut GroupList) -> Result<&mut Vec<Ulid>> {
        for (_, vec) in map.iter_mut() {
            if vec.contains(&id) {
                return Ok(vec);
            }
        }
        bail!("Id Not Found in Vec List");
    }

    fn get_colour(&self, name: String) -> Colour {
        // This is probably unhelpful in most use cases, but here are some default
        // colours for what people would have as potential default devices.
        match name.as_str() {
            "Microphone" => Colour {
                red: 47,
                green: 24,
                blue: 71,
            },
            "PC Line In" => Colour {
                red: 98,
                green: 17,
                blue: 99,
            },
            "System" => Colour {
                red: 153,
                green: 98,
                blue: 30,
            },
            "Browser" => Colour {
                red: 211,
                green: 139,
                blue: 93,
            },
            "Game" => Colour {
                red: 243,
                green: 255,
                blue: 182,
            },
            "Music" => Colour {
                red: 115,
                green: 158,
                blue: 130,
            },
            "Chat" => Colour {
                red: 44,
                green: 85,
                blue: 48,
            },
            "Headphones" => Colour {
                red: 0,
                green: 255,
                blue: 255,
            },
            "Stream Mix" => Colour {
                red: 19,
                green: 64,
                blue: 116,
            },
            "VOD" => Colour {
                red: 19,
                green: 49,
                blue: 92,
            },
            "Chat Mic" => Colour {
                red: 11,
                green: 37,
                blue: 69,
            },
            _ => Colour {
                red: 0,
                green: 255,
                blue: 255,
            },
        }
    }
}
