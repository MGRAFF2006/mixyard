use crate::handler::pipewire::components::audio_filters::internal::bridge::{
    BRIDGE_BUFFER_SIZE, BridgeCaptureFilter, BridgeCycle, BridgePlaybackFilter,
};
use crate::handler::pipewire::components::audio_filters::internal::meter::MeterFilter;
use crate::handler::pipewire::components::audio_filters::internal::pass_through::PassThroughFilter;
use crate::handler::pipewire::components::audio_filters::internal::volume::VolumeFilter;
use crate::handler::pipewire::components::audio_filters::pwv::bleep::filter_bleep;
use crate::handler::pipewire::components::audio_filters::pwv::gain::filter_gain;
use crate::handler::pipewire::components::audio_filters::pwv::rnnoise::filter_rnnoise;
use crate::handler::pipewire::components::links::LinkManagement;
use crate::handler::pipewire::components::matrix::MatrixManagement;
use crate::handler::pipewire::components::node::NodeManagement;
use crate::handler::pipewire::manager::PipewireManager;
use crate::{APP_ID, APP_NAME, APP_NAME_ID};
use anyhow::{Result, anyhow, bail};
use log::{debug, warn};
use pipeweaver_pipewire::oneshot;
use pipeweaver_pipewire::{FilterProperties, LinkType, MediaClass, PipewireMessage};
use pipeweaver_profile::{Filter, FilterType, PWVFilters};
use pipeweaver_shared::{FilterConfig, FilterState, FilterValue, FilterValueSet, NodeType};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use ulid::Ulid;

static FILTER_COUNTER: AtomicUsize = AtomicUsize::new(0);
fn next_filter_id() -> usize {
    FILTER_COUNTER.fetch_add(1, Ordering::Relaxed)
}

#[allow(unused)]
pub(crate) trait FilterManagement {
    async fn filter_pass_create(&self, name: String) -> Result<Ulid>;
    async fn filter_pass_create_id(&self, name: String, id: Ulid) -> Result<()>;

    async fn filter_volume_create(&self, name: String) -> Result<Ulid>;
    async fn filter_volume_create_id(&self, name: String, id: Ulid) -> Result<()>;

    async fn filter_meter_create(&self, node: Ulid, name: String) -> Result<Ulid>;
    async fn filter_meter_create_id(&self, node: Ulid, name: String, id: Ulid) -> Result<()>;

    async fn filter_bridge_create(&self, name: String) -> Result<(Ulid, Ulid)>;
    async fn filter_bridge_create_id(&self, name: String, id: (Ulid, Ulid)) -> Result<()>;

    async fn filter_volume_set(&self, id: Ulid, volume: u8) -> Result<()>;

    async fn filter_remove(&self, id: Ulid) -> Result<()>;
    async fn filter_debug_create(&self, props: FilterProperties) -> Result<()>;

    async fn source_link_to_filters(&self, id: Ulid, is_node: bool) -> Result<()>;
    async fn channel_load_filters(&mut self, id: Ulid) -> Result<()>;

    async fn filter_custom_create(&mut self, target: Ulid, filter: Filter) -> Result<()>;
    async fn filter_custom_remove(&mut self, id: Ulid) -> Result<()>;
    async fn filter_custom_move(&mut self, id: Ulid, new_index: usize) -> Result<()>;

    async fn filter_custom_get_running(&self, device: Ulid) -> Vec<Ulid>;
    async fn filter_custom_tree_teardown(&mut self, id: Ulid) -> Result<()>;
    async fn filter_custom_get_last(&self, id: Ulid) -> Option<Ulid>;

    async fn filter_set_value(&mut self, filter: Ulid, id: u32, value: FilterValue) -> Result<()>;
    async fn filter_set_values(&mut self, filter: Ulid, values: Vec<FilterValueSet>) -> Result<()>;
}

impl FilterManagement for PipewireManager {
    async fn filter_pass_create(&self, name: String) -> Result<Ulid> {
        let id = Ulid::generate();
        self.filter_pass_create_id(name, id).await?;

        Ok(id)
    }
    async fn filter_pass_create_id(&self, name: String, id: Ulid) -> Result<()> {
        let props = self.filter_pass_get_props(name, id);
        self.filter_pw_create(props).await
    }

    async fn filter_volume_create(&self, name: String) -> Result<Ulid> {
        let id = Ulid::generate();
        self.filter_volume_create_id(name, id).await?;

        Ok(id)
    }
    async fn filter_volume_create_id(&self, name: String, id: Ulid) -> Result<()> {
        let props = self.filter_volume_get_props(name, id);
        self.filter_pw_create(props).await
    }

    async fn filter_meter_create(&self, node: Ulid, name: String) -> Result<Ulid> {
        let id = Ulid::generate();
        self.filter_meter_create_id(node, name, id).await?;

        Ok(id)
    }

    async fn filter_meter_create_id(&self, node: Ulid, name: String, id: Ulid) -> Result<()> {
        let props = self.filter_meter_get_props(node, name, id);
        self.filter_pw_create(props).await
    }

    async fn filter_bridge_create(&self, name: String) -> Result<(Ulid, Ulid)> {
        let id = (Ulid::generate(), Ulid::generate());
        self.filter_bridge_create_id(name, id).await?;

        Ok(id)
    }

    async fn filter_bridge_create_id(&self, name: String, id: (Ulid, Ulid)) -> Result<()> {
        let props = self.filter_bridge_get_props(name, id);
        self.filter_pw_create(props.0).await?;
        self.filter_pw_create(props.1).await?;

        Ok(())
    }

    async fn filter_volume_set(&self, id: Ulid, volume: u8) -> Result<()> {
        if !(0..=100).contains(&volume) {
            bail!("Volume must be between 0 and 100");
        }

        // Establish the custom channel
        let (tx, rx) = oneshot::channel();

        // Define the Value
        let value = FilterValue::UInt8(volume);

        // Send the Message
        let message = PipewireMessage::SetFilterValue(id, 0, value, tx);
        let _ = self.pipewire().send_message(message);

        // Wait for a response (we don't need to handle the value here)
        rx.recv()??;

        Ok(())
    }

    async fn filter_remove(&self, id: Ulid) -> Result<()> {
        self.filter_pw_remove(id).await
    }

    async fn filter_debug_create(&self, props: FilterProperties) -> Result<()> {
        self.filter_pw_create(props).await
    }

    async fn source_link_to_filters(&self, id: Ulid, is_node: bool) -> Result<()> {
        let source = if is_node {
            LinkType::Node(id)
        } else {
            LinkType::Filter(id)
        };
        let filter_ids: Vec<Ulid> = self
            .get_device_filters(id)?
            .iter()
            .map(|filter| filter.id)
            .collect();

        for filter_id in filter_ids {
            let Some(filter_config) = self.filter_config.get(&filter_id) else {
                warn!("Filter not found in config");
                continue;
            };

            if filter_config.state == FilterState::Running {
                // Mixyard: checked, like the rest of the chain.
                return self
                    .link_create_type_to_type_checked(source, LinkType::Filter(filter_id))
                    .await;
            }
        }

        // If we get here, we didn't find any running filters, so we'll just link to the passthrough
        let pass_id = self
            .source_filter_end
            .get(&id)
            .expect("No pass-through filter found for source");

        self.link_create_type_to_type_checked(source, LinkType::Filter(*pass_id))
            .await
    }

    async fn channel_load_filters(&mut self, id: Ulid) -> Result<()> {
        if self.get_device_filters(id)?.is_empty() {
            return Ok(());
        }

        // Create a passthrough filter which we'll use as either the start / end point for the
        // filter tree.
        let pass = self.filter_pass_create(String::from("FilterTree")).await?;
        let node_type = self
            .get_node_type(id)
            .ok_or_else(|| anyhow!("Node not Found"))?;
        match node_type {
            NodeType::PhysicalSource | NodeType::VirtualSource => {
                // Flag the pass-through filter as the end of the tree
                self.source_filter_end.insert(id, pass);
            }
            NodeType::PhysicalTarget | NodeType::VirtualTarget => {
                self.target_filter_start.insert(id, pass);
            }
        }

        let mut previous_filter_id = None;
        let mut first_filter_id = None;

        let device_filters = self.get_device_filters(id)?.clone();
        for (index, filter) in device_filters.into_iter().enumerate() {
            let filter_id = filter.id;

            let defaults = match &filter.filter {
                FilterType::LV2(lv2_filter) => lv2_filter.values.clone(),
                FilterType::PWV(pwv_filter) => pwv_filter.values.clone(),
            };

            self.filter_create_custom(id, filter, index, defaults)
                .await?;

            // Make sure this filter was created and is running
            if let Some(filter_config) = self.filter_config.get(&filter_id)
                && filter_config.state == FilterState::Running
            {
                if let Some(prev_filter_id) = previous_filter_id {
                    // Mixyard: checked, like the chain's end below.
                    self.link_create_type_to_type_checked(
                        LinkType::Filter(prev_filter_id),
                        LinkType::Filter(filter_id),
                    )
                    .await?;
                }
                previous_filter_id = Some(filter_id);

                if first_filter_id.is_none() {
                    first_filter_id = Some(filter_id);
                }
            }
        }

        // Link the last filter to the pass-through filter
        match (previous_filter_id, first_filter_id, node_type) {
            // Mixyard: checked, so a chain PipeWire refuses fails to load
            // (and the load reports it) instead of playing silence.
            (Some(last), _, NodeType::VirtualSource | NodeType::PhysicalSource) => {
                self.link_create_type_to_type_checked(
                    LinkType::Filter(last),
                    LinkType::Filter(pass),
                )
                .await?;
            }
            (_, Some(first), NodeType::VirtualTarget | NodeType::PhysicalTarget) => {
                self.link_create_type_to_type_checked(
                    LinkType::Filter(pass),
                    LinkType::Filter(first),
                )
                .await?;
            }
            _ => {
                warn!("No Filters entered a Running State");
            }
        }
        Ok(())
    }

    async fn filter_custom_create(&mut self, target: Ulid, filter: Filter) -> Result<()> {
        let id = next_filter_id();
        let defaults = HashMap::new();

        // Find the last running filter in this tree
        let last_running = self.filter_custom_get_last(target).await;

        // Create the new filter
        self.filter_create_custom(target, filter.clone(), id, defaults)
            .await?;

        let is_running = self
            .filter_config
            .get(&filter.id)
            .map(|cfg| cfg.state == FilterState::Running)
            .ok_or_else(|| anyhow!("Filter {id} not found in config after creation"))?;

        if !is_running {
            self.add_filter_to_profile(target, filter)?;
            return Ok(());
        }

        //let (device_id, node_type) = self.get_device_id_by_filter(target)?;
        let device_id = target;
        let node_type = self
            .get_node_type(target)
            .ok_or_else(|| anyhow!("Node not Found"))?;

        // Ensure the pass-through exists, creating it if needed
        let pass_id = match self
            .source_filter_end
            .get(&device_id)
            .copied()
            .or_else(|| self.target_filter_start.get(&device_id).copied())
        {
            Some(existing) => existing,
            None => {
                let pass_id = self.filter_pass_create(String::from("FilterTree")).await?;
                match node_type {
                    NodeType::PhysicalSource | NodeType::VirtualSource => {
                        self.source_filter_end.insert(device_id, pass_id);

                        // We need to attach the pass-through to the volume / meter ports..
                        let meter = self.meter_map[&target];

                        if self.meter_enabled
                            && let Err(e) = self.link_create_filter_to_filter(pass_id, meter).await
                        {
                            // Mixyard: nothing was rewired yet; drop what was created.
                            self.source_filter_end.remove(&device_id);
                            let _ = self.filter_remove(pass_id).await;
                            self.filter_config.remove(&filter.id);
                            let _ = self.filter_remove(filter.id).await;
                            return Err(e);
                        }

                        // The matrix input now comes from the pass-through
                        if let Err(e) = self.matrix_rewire_source(device_id).await {
                            // Mixyard: put the old path back, so the source still
                            // plays and a retry starts from scratch.
                            self.source_filter_end.remove(&device_id);
                            if self.meter_enabled {
                                let _ = self.link_remove_filter_to_filter(pass_id, meter).await;
                            }
                            if let Err(restore) = self.matrix_attach_source(device_id).await {
                                warn!(
                                    "Could not restore the matrix input of {device_id}: {restore}"
                                );
                            }
                            let _ = self.filter_remove(pass_id).await;
                            // The new effect never joined the chain or the profile.
                            self.filter_config.remove(&filter.id);
                            let _ = self.filter_remove(filter.id).await;
                            return Err(e);
                        }

                        // Now we need to drop the original meter link
                        if self.meter_enabled {
                            if node_type == NodeType::VirtualSource {
                                self.link_remove_node_to_filter(device_id, meter).await?;
                            } else {
                                self.link_remove_filter_to_filter(device_id, meter).await?;
                            }
                        }
                    }
                    NodeType::PhysicalTarget | NodeType::VirtualTarget => {
                        // The mix now feeds the pass-through instead of the target
                        if let Err(e) = self.matrix_detach_target(target).await {
                            // Mixyard: the target keeps its mix (a failed detach
                            // leaves it linked); drop what was created.
                            let _ = self.filter_remove(pass_id).await;
                            self.filter_config.remove(&filter.id);
                            let _ = self.filter_remove(filter.id).await;
                            return Err(e);
                        }
                        self.target_filter_start.insert(device_id, pass_id);
                        if let Err(e) = self.matrix_attach_target(target).await {
                            // Mixyard: put the old path back, so the target still
                            // plays and a retry starts from scratch.
                            self.target_filter_start.remove(&device_id);
                            if let Err(restore) = self.matrix_attach_target(target).await {
                                warn!("Could not restore the mix of {target}: {restore}");
                            }
                            let _ = self.filter_remove(pass_id).await;
                            // The new effect never joined the chain or the profile.
                            self.filter_config.remove(&filter.id);
                            let _ = self.filter_remove(filter.id).await;
                            return Err(e);
                        }
                    }
                }

                pass_id
            }
        };

        // The edge the new filter replaces, and the two edges that insert it.
        let device = match node_type {
            NodeType::VirtualSource | NodeType::VirtualTarget => LinkType::Node(device_id),
            NodeType::PhysicalSource | NodeType::PhysicalTarget => LinkType::Filter(device_id),
        };
        let last = last_running.map(LinkType::Filter);
        let pass = LinkType::Filter(pass_id);
        let effect = LinkType::Filter(filter.id);
        let (old, into, out) = match node_type {
            NodeType::PhysicalSource | NodeType::VirtualSource => {
                // device (or the last effect) -> pass
                let from = last.unwrap_or(device);
                (
                    (from.clone(), pass.clone()),
                    (from, effect.clone()),
                    (effect, pass),
                )
            }
            NodeType::PhysicalTarget | NodeType::VirtualTarget => {
                // pass (or the last effect) -> device
                let from = last.unwrap_or(pass);
                (
                    (from.clone(), device.clone()),
                    (from, effect.clone()),
                    (effect, device),
                )
            }
        };

        // Detach whatever is currently linked to the pass-through
        self.link_remove_type_to_type(old.0.clone(), old.1.clone())
            .await?;

        // Insert the new filter. Mixyard: checked, and a refused edge puts the
        // old one back (for a new chain that wires the pass-through straight
        // through, bypassing the effect) and drops the effect.
        let mut inserted = self
            .link_create_type_to_type_checked(into.0.clone(), into.1.clone())
            .await;
        if inserted.is_ok() {
            inserted = self
                .link_create_type_to_type_checked(out.0.clone(), out.1.clone())
                .await;
        }
        if let Err(e) = inserted {
            let _ = self.link_remove_type_to_type(into.0, into.1).await;
            let _ = self.link_remove_type_to_type(out.0, out.1).await;
            if let Err(restore) = self
                .link_create_type_to_type_checked(old.0.clone(), old.1.clone())
                .await
            {
                warn!(
                    "Could not restore the link {:?} to {:?}: {restore}",
                    old.0, old.1
                );
            }
            self.filter_config.remove(&filter.id);
            let _ = self.filter_remove(filter.id).await;
            return Err(e);
        }

        self.add_filter_to_profile(target, filter)?;
        Ok(())
    }

    async fn filter_custom_remove(&mut self, id: Ulid) -> Result<()> {
        // Firstly, check whether this filter is Running, if it's not, there's nothing to really
        // do here outside clean-up.
        if let Some(filter) = self.filter_config.get(&id)
            && filter.state != FilterState::Running
        {
            // Clear everything
            self.filter_config.remove(&id);
            self.remove_filter_from_profile(id)?;

            return Ok(());
        }

        // Get the device, and the previous and next running filters
        let (device_id, node_type) = self.get_device_id_by_filter(id)?;
        let (prev, next) = self.find_running_neighbours(device_id, id).await?;

        let err = anyhow!("Filter not found in config");
        let Some(_filter) = self.filter_config.remove(&id) else {
            // We need to make sure this is cleared from the profile, otherwise we'll get a stuck
            // state where the filter is still in the profile but the filter is not running.
            self.remove_filter_from_profile(id)?;
            bail!(err);
        };

        // Remove it from the profile now we have everything we need
        self.remove_filter_from_profile(id)?;

        // For sources, find the pass-through filter at the end of the chain
        // (only relevant when the removed filter has no next running neighbour)
        let pass_filter = matches!(
            node_type,
            NodeType::PhysicalSource | NodeType::VirtualSource
        )
        .then(|| {
            self.source_filter_end
                .get(&device_id)
                .copied()
                .filter(|&pass_id| pass_id != id)
        })
        .flatten()
        .or_else(|| {
            self.target_filter_start
                .get(&device_id)
                .copied()
                .filter(|&pass_id| pass_id != id)
        });

        let Some(pass) = pass_filter else {
            bail!("Failed to find pass-through filter");
        };

        // Remove the incoming link
        match (prev, node_type) {
            (Some(prev_id), _) => self.link_remove_filter_to_filter(prev_id, id).await?,
            (None, NodeType::PhysicalSource) => {
                self.link_remove_filter_to_filter(device_id, id).await?
            }
            (None, NodeType::VirtualSource) => {
                self.link_remove_node_to_filter(device_id, id).await?
            }
            (None, NodeType::PhysicalTarget | NodeType::VirtualTarget) => {
                self.link_remove_filter_to_filter(pass, id).await?
            }
        }

        // Remove the outgoing link
        match next {
            Some(next_id) => self.link_remove_filter_to_filter(id, next_id).await?,
            None => self.link_remove_filter_to_filter(id, pass).await?,
        }

        // Bridge across the outgoing filter
        match (prev, next) {
            // We have a previous and next filter, so link between the two
            (Some(prev_id), Some(next_id)) => {
                self.link_create_filter_to_filter(prev_id, next_id).await?;
            }

            // We don't have a next filter, so link to the pass-through
            (Some(prev_id), None) => match node_type {
                NodeType::PhysicalSource | NodeType::VirtualSource => {
                    self.link_create_filter_to_filter(prev_id, pass).await?;
                }
                NodeType::PhysicalTarget => {
                    self.link_create_filter_to_filter(prev_id, device_id)
                        .await?;
                }
                NodeType::VirtualTarget => {
                    self.link_create_filter_to_node(prev_id, device_id).await?;
                }
            },

            // We don't have a previous filter, so link from source node
            (None, Some(next_id)) => match node_type {
                NodeType::PhysicalSource => {
                    self.link_create_filter_to_filter(device_id, next_id)
                        .await?
                }
                NodeType::VirtualSource => {
                    self.link_create_node_to_filter(device_id, next_id).await?
                }

                NodeType::PhysicalTarget | NodeType::VirtualTarget => {
                    self.link_create_filter_to_filter(pass, next_id).await?;
                }
            },

            // We don't have a previous or next filter, so link source to the pass-through
            (None, None) => match node_type {
                NodeType::PhysicalSource => {
                    self.link_create_filter_to_filter(device_id, pass).await?
                }
                NodeType::VirtualSource => self.link_create_node_to_filter(device_id, pass).await?,

                NodeType::PhysicalTarget => {
                    self.link_create_filter_to_filter(pass, device_id).await?;
                }
                NodeType::VirtualTarget => {
                    self.link_create_filter_to_node(pass, device_id).await?;
                }
            },
        }

        // Remove the filter from pipewire
        self.filter_pw_remove(id).await?;

        // And we should be done :)
        Ok(())
    }

    async fn filter_custom_move(&mut self, id: Ulid, new_index: usize) -> Result<()> {
        // Only bother if the filter is running
        let is_running = self
            .filter_config
            .get(&id)
            .map(|cfg| cfg.state == FilterState::Running)
            .ok_or_else(|| anyhow!("Filter {id} not found in config"))?;

        let (device_id, node_type) = self.get_device_id_by_filter(id)?;

        // Grab neighbours before the move
        let (old_prev, old_next) = self.find_running_neighbours(device_id, id).await?;

        // Reorder the vec
        {
            let device_filters = self.get_device_filters_mut(device_id)?;
            let old_index = device_filters
                .iter()
                .position(|f| f.id == id)
                .ok_or_else(|| anyhow!("Move: Filter {id} not found in device chain"))?;

            let filter = device_filters.remove(old_index);
            let clamped = new_index.min(device_filters.len());
            device_filters.insert(clamped, filter);
        }

        if !is_running {
            return Ok(());
        }

        // Grab neighbours after the move
        let (new_prev, new_next) = self.find_running_neighbours(device_id, id).await?;

        // If nothing changed in terms of running neighbours, no relink needed
        if old_prev == new_prev && old_next == new_next {
            return Ok(());
        }

        let pass_filter = matches!(
            node_type,
            NodeType::PhysicalSource | NodeType::VirtualSource
        )
        .then(|| self.source_filter_end.get(&device_id).copied())
        .flatten()
        .or_else(|| self.target_filter_start.get(&device_id).copied());

        let Some(pass_filter) = pass_filter else {
            bail!("Failed to find pass-through filter");
        };

        // Remove incoming link to filter
        match (old_prev, node_type) {
            (Some(prev_id), _) => self.link_remove_filter_to_filter(prev_id, id).await?,
            (None, NodeType::PhysicalSource) => {
                self.link_remove_filter_to_filter(device_id, id).await?
            }
            (None, NodeType::VirtualSource) => {
                self.link_remove_node_to_filter(device_id, id).await?
            }
            (None, NodeType::PhysicalTarget | NodeType::VirtualTarget) => {
                self.link_remove_filter_to_filter(pass_filter, id).await?
            }
        }

        // Remove outgoing link from filter
        match old_next {
            Some(next_id) => self.link_remove_filter_to_filter(id, next_id).await?,
            None => match node_type {
                NodeType::PhysicalSource | NodeType::VirtualSource => {
                    self.link_remove_filter_to_filter(id, pass_filter).await?
                }
                NodeType::PhysicalTarget => {
                    self.link_remove_filter_to_filter(id, device_id).await?
                }
                NodeType::VirtualTarget => self.link_remove_filter_to_node(id, device_id).await?,
            },
        }

        // Bridge the old gap
        match (old_prev, old_next) {
            (Some(prev_id), Some(next_id)) => {
                self.link_create_filter_to_filter(prev_id, next_id).await?;
            }
            (Some(prev_id), None) => match node_type {
                NodeType::PhysicalSource | NodeType::VirtualSource => {
                    self.link_create_filter_to_filter(prev_id, pass_filter)
                        .await?;
                }
                NodeType::PhysicalTarget => {
                    self.link_create_filter_to_filter(prev_id, device_id)
                        .await?;
                }
                NodeType::VirtualTarget => {
                    self.link_create_filter_to_node(prev_id, device_id).await?;
                }
            },
            (None, Some(next_id)) => match node_type {
                NodeType::PhysicalSource => {
                    self.link_create_filter_to_filter(device_id, next_id)
                        .await?
                }
                NodeType::VirtualSource => {
                    self.link_create_node_to_filter(device_id, next_id).await?
                }
                NodeType::PhysicalTarget | NodeType::VirtualTarget => {
                    self.link_create_filter_to_filter(pass_filter, next_id)
                        .await?
                }
            },
            (None, None) => match node_type {
                NodeType::PhysicalSource => {
                    self.link_create_filter_to_filter(device_id, pass_filter)
                        .await?
                }
                NodeType::VirtualSource => {
                    self.link_create_node_to_filter(device_id, pass_filter)
                        .await?
                }
                NodeType::PhysicalTarget | NodeType::VirtualTarget => {
                    self.link_create_filter_to_node(pass_filter, device_id)
                        .await?
                }
            },
        }

        // Remove whatever link currently bridges the new gap
        match (new_prev, new_next) {
            (Some(prev_id), Some(next_id)) => {
                self.link_remove_filter_to_filter(prev_id, next_id).await?;
            }
            (Some(prev_id), None) => match node_type {
                NodeType::PhysicalSource | NodeType::VirtualSource => {
                    self.link_remove_filter_to_filter(prev_id, pass_filter)
                        .await?;
                }
                NodeType::PhysicalTarget => {
                    self.link_remove_filter_to_filter(prev_id, device_id)
                        .await?;
                }
                NodeType::VirtualTarget => {
                    self.link_remove_filter_to_node(prev_id, device_id).await?;
                }
            },
            (None, Some(next_id)) => match node_type {
                NodeType::PhysicalSource => {
                    self.link_remove_filter_to_filter(device_id, next_id)
                        .await?
                }
                NodeType::VirtualSource => {
                    self.link_remove_node_to_filter(device_id, next_id).await?
                }
                NodeType::PhysicalTarget | NodeType::VirtualTarget => {
                    self.link_remove_filter_to_filter(pass_filter, next_id)
                        .await?
                }
            },
            (None, None) => match node_type {
                NodeType::PhysicalSource => {
                    self.link_remove_filter_to_filter(device_id, pass_filter)
                        .await?
                }
                NodeType::VirtualSource => {
                    self.link_remove_node_to_filter(device_id, pass_filter)
                        .await?
                }
                NodeType::PhysicalTarget => {
                    self.link_remove_filter_to_filter(pass_filter, device_id)
                        .await?
                }
                NodeType::VirtualTarget => {
                    self.link_remove_filter_to_node(pass_filter, device_id)
                        .await?
                }
            },
        }

        // Create incoming link in new position
        match (new_prev, node_type) {
            (Some(prev_id), _) => self.link_create_filter_to_filter(prev_id, id).await?,
            (None, NodeType::PhysicalSource) => {
                self.link_create_filter_to_filter(device_id, id).await?
            }
            (None, NodeType::VirtualSource) => {
                self.link_create_node_to_filter(device_id, id).await?
            }
            (None, NodeType::PhysicalTarget | NodeType::VirtualTarget) => {
                self.link_create_filter_to_filter(pass_filter, id).await?
            }
        }

        // Create outgoing link in new position
        match new_next {
            Some(next_id) => self.link_create_filter_to_filter(id, next_id).await?,
            None => match node_type {
                NodeType::PhysicalSource | NodeType::VirtualSource => {
                    self.link_create_filter_to_filter(id, pass_filter).await?
                }
                NodeType::PhysicalTarget => {
                    self.link_create_filter_to_filter(id, device_id).await?
                }
                NodeType::VirtualTarget => self.link_create_filter_to_node(id, device_id).await?,
            },
        }

        Ok(())
    }

    async fn filter_custom_get_running(&self, device: Ulid) -> Vec<Ulid> {
        let running: Vec<Ulid> = self
            .filter_config
            .iter()
            .filter_map(|(&fid, cfg)| (cfg.state == FilterState::Running).then_some(fid))
            .collect();

        let Ok(device_filters) = self.get_device_filters(device) else {
            debug!("Failed to get device filters for {device}");
            return vec![];
        };

        device_filters
            .iter()
            .filter(|f| running.contains(&f.id))
            .map(|f| f.id)
            .collect()
    }

    async fn filter_custom_tree_teardown(&mut self, id: Ulid) -> Result<()> {
        // This should be called *AFTER* the filter tree has been disconnected from in / out
        // nodes, so all we need to do is remove the links between the filters and remove them.

        let filters = self.filter_custom_get_running(id).await;
        let Some(node_type) = self.get_node_type(id) else {
            bail!("Failed to find node type");
        };

        // Only do stuff if we actually have running filters. We can't use filters.is_empty because
        // there may also be a pass-through in play.
        match node_type {
            NodeType::PhysicalSource | NodeType::VirtualSource => {
                if !self.source_filter_end.contains_key(&id) {
                    return Ok(());
                }
            }
            NodeType::PhysicalTarget | NodeType::VirtualTarget => {
                if !self.target_filter_start.contains_key(&id) {
                    return Ok(());
                }
            }
        }

        // Firstly, drop all the links between the filters
        for pair in filters.windows(2) {
            let &[a, b] = pair else { unreachable!() };
            self.link_remove_filter_to_filter(a, b).await?;
        }

        // Detach the pass-through adjacent filter
        if !filters.is_empty() {
            match node_type {
                NodeType::PhysicalSource | NodeType::VirtualSource => {
                    // We need to detach the last filter from the pass-through
                    let Some(pass) = self.source_filter_end.get(&id) else {
                        unreachable!()
                    };
                    let Some(first) = filters.first() else {
                        unreachable!()
                    };

                    self.link_remove_filter_to_filter(*pass, *first).await?;
                }
                NodeType::PhysicalTarget | NodeType::VirtualTarget => {
                    let Some(pass) = self.target_filter_start.get(&id) else {
                        unreachable!()
                    };
                    let Some(last) = filters.last() else {
                        unreachable!()
                    };

                    self.link_remove_filter_to_filter(*last, *pass).await?;
                }
            }
        }

        // When we get here, we're completely detached, so start dropping the filters.
        for filter in filters {
            self.filter_pw_remove(filter).await?;
        }

        // Remove the pass through
        match node_type {
            NodeType::PhysicalSource | NodeType::VirtualSource => {
                let Some(pass) = self.source_filter_end.get(&id) else {
                    unreachable!()
                };
                self.filter_pw_remove(*pass).await?;
                self.source_filter_end.remove(&id);
            }
            NodeType::PhysicalTarget | NodeType::VirtualTarget => {
                let Some(pass) = self.target_filter_start.get(&id) else {
                    unreachable!()
                };
                self.filter_pw_remove(*pass).await?;
                self.target_filter_start.remove(&id);
            }
        }

        Ok(())
    }

    async fn filter_custom_get_last(&self, id: Ulid) -> Option<Ulid> {
        let node_type = self.get_node_type(id)?;
        let filters = self.filter_custom_get_running(id).await;

        if (node_type == NodeType::PhysicalTarget || node_type == NodeType::VirtualTarget)
            && filters.is_empty()
        {
            return self.target_filter_start.get(&id).cloned();
        }

        filters.last().copied()
    }

    async fn filter_set_value(&mut self, filter: Ulid, id: u32, value: FilterValue) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        let message = PipewireMessage::SetFilterValue(filter, id, value.clone(), tx);
        self.pipewire().send_message(message)?;
        rx.recv()??;

        // Update the filter configuration cache
        if let Some(filter_conf) = self.filter_config.get_mut(&filter)
            && let Some(param) = filter_conf.parameters.iter_mut().find(|p| p.id == id)
        {
            // Store the symbol for updating the profile
            let symbol = param.symbol.clone();
            param.value = value.clone();

            // Update the profile's filter entry
            let dev = self.get_device_by_filter_mut(filter)?;

            // Find this filter in the list and update based on filter type
            if let Some(found_filter) = dev.iter_mut().find(|f| f.id == filter) {
                // Update the filter's parameters based on its type
                match &mut found_filter.filter {
                    FilterType::LV2(lv2_filter) => {
                        lv2_filter.values.insert(symbol, value);
                    }
                    FilterType::PWV(pwv_filter) => {
                        pwv_filter.values.insert(symbol, value);
                    }
                }
            }
        }

        Ok(())
    }

    async fn filter_set_values(&mut self, filter: Ulid, values: Vec<FilterValueSet>) -> Result<()> {
        debug!("Setting filter values: {filter} {values:?}");
        let forward = values.iter().map(|f| (f.id, f.value.clone())).collect();

        debug!("Sending to Pipewire");
        let message = PipewireMessage::SetFilterValues(filter, forward);
        self.pipewire().send_message(message)?;

        // Ok, we'll update the filter config first
        let mut filter_updates = Vec::with_capacity(values.len());
        if let Some(filter_conf) = self.filter_config.get_mut(&filter) {
            for value in &values {
                if let Some(param) = filter_conf.parameters.iter_mut().find(|p| p.id == value.id) {
                    let symbol = param.symbol.clone();
                    param.value = value.value.clone();

                    filter_updates.push((symbol, value.value.clone()));
                }
            }
        }

        // Then we'll update the device config
        let dev = self.get_device_by_filter_mut(filter)?;
        if let Some(found_filter) = dev.iter_mut().find(|f| f.id == filter) {
            match &mut found_filter.filter {
                FilterType::LV2(lv2_filter) => {
                    for (symbol, value) in filter_updates {
                        lv2_filter.values.insert(symbol, value);
                    }
                }
                FilterType::PWV(pwv_filter) => {
                    for (symbol, value) in filter_updates {
                        pwv_filter.values.insert(symbol, value);
                    }
                }
            }
        }

        Ok(())
    }
}

trait FilterManagementLocal {
    async fn filter_pw_create(&self, props: FilterProperties) -> Result<()>;
    async fn filter_pw_remove(&self, id: Ulid) -> Result<()>;

    fn filter_pass_get_props(&self, name: String, id: Ulid) -> FilterProperties;
    fn filter_volume_get_props(&self, name: String, id: Ulid) -> FilterProperties;
    fn filter_meter_get_props(&self, node: Ulid, name: String, id: Ulid) -> FilterProperties;
    fn filter_bridge_get_props(
        &self,
        name: String,
        id: (Ulid, Ulid),
    ) -> (FilterProperties, FilterProperties);

    fn add_filter_to_profile(&mut self, target: Ulid, filter: Filter) -> Result<()>;
    fn remove_filter_from_profile(&mut self, filter: Ulid) -> Result<()>;

    fn get_device_filters(&self, target: Ulid) -> Result<&Vec<Filter>>;
    fn get_device_filters_mut(&mut self, target: Ulid) -> Result<&mut Vec<Filter>>;
    fn get_device_by_filter_mut(&mut self, filter: Ulid) -> Result<&mut Vec<Filter>>;
    fn get_device_id_by_filter(&self, filter: Ulid) -> Result<(Ulid, NodeType)>;
    async fn find_running_neighbours(
        &mut self,
        dev: Ulid,
        id: Ulid,
    ) -> Result<(Option<Ulid>, Option<Ulid>)>;

    async fn filter_create_custom(
        &mut self,
        target: Ulid,
        filter: Filter,
        index: usize,
        defaults: HashMap<String, FilterValue>,
    ) -> Result<()>;
}

impl FilterManagementLocal for PipewireManager {
    async fn filter_pw_create(&self, mut props: FilterProperties) -> Result<()> {
        let (send, recv) = oneshot::channel();

        props.ready_sender = Some(send);
        self.pipewire()
            .send_message(PipewireMessage::CreateFilterNode(props))?;
        recv.await?;

        Ok(())
    }

    async fn filter_pw_remove(&self, id: Ulid) -> Result<()> {
        let message = PipewireMessage::RemoveFilterNode(id);
        self.pipewire().send_message(message)
    }

    fn filter_pass_get_props(&self, name: String, id: Ulid) -> FilterProperties {
        let description = name.to_lowercase().replace(" ", "-");
        let (control, processor) = PassThroughFilter::new();

        FilterProperties {
            filter_id: id,
            filter_name: "Pass-Through".into(),
            filter_nick: name.to_string(),
            filter_description: format!("{}/{}", APP_NAME_ID, description),

            class: MediaClass::Duplex,
            app_id: APP_ID.to_string(),
            app_name: APP_NAME.to_string(),
            linger: false,
            callback: Box::new(control),
            processor: Box::new(processor),

            ready_sender: None,
        }
    }

    fn filter_volume_get_props(&self, name: String, id: Ulid) -> FilterProperties {
        let description = name.to_lowercase().replace(" ", "-");
        let (control, processor) = VolumeFilter::new(0);

        FilterProperties {
            filter_id: id,
            filter_name: "Volume".into(),
            filter_nick: name.to_string(),
            filter_description: format!("{}/{}", APP_NAME_ID, description),

            class: MediaClass::Duplex,
            app_id: APP_ID.to_string(),
            app_name: APP_NAME.to_string(),
            linger: false,
            callback: Box::new(control),
            processor: Box::new(processor),

            ready_sender: None,
        }
    }

    fn filter_meter_get_props(&self, node: Ulid, name: String, id: Ulid) -> FilterProperties {
        let description = name.to_lowercase().replace(" ", "-");
        let (control, processor) =
            MeterFilter::new(node, self.meter_callback.clone(), self.meter_enabled);

        FilterProperties {
            filter_id: id,
            filter_name: "Meter".into(),
            filter_nick: name.to_string(),
            filter_description: format!("{}/{}", APP_NAME_ID, description),

            class: MediaClass::Source,
            app_id: APP_ID.to_string(),
            app_name: APP_NAME.to_string(),
            linger: false,
            callback: Box::new(control),
            processor: Box::new(processor),

            ready_sender: None,
        }
    }

    fn filter_bridge_get_props(
        &self,
        name: String,
        id: (Ulid, Ulid),
    ) -> (FilterProperties, FilterProperties) {
        let description = name.to_lowercase().replace(" ", "-");

        let channel_count = 2;
        let mut producers = Vec::with_capacity(channel_count);
        let mut consumers = Vec::with_capacity(channel_count);
        for _ in 0..channel_count {
            let (p, c) = rt_ring::new(BRIDGE_BUFFER_SIZE);
            producers.push(p);
            consumers.push(c);
        }

        let cycle = BridgeCycle::default();
        let (capture_control, capture_handler) = BridgeCaptureFilter::new(producers, cycle.clone());
        let (playback_control, playback_handler) = BridgePlaybackFilter::new(consumers, cycle);

        let input = FilterProperties {
            filter_id: id.0,
            filter_name: format!("bridge-put.{description}"),
            filter_nick: name.to_string(),
            filter_description: format!("{}/{}/in", APP_NAME_ID, description),

            class: MediaClass::Source,
            app_id: APP_ID.to_string(),
            app_name: APP_NAME.to_string(),
            linger: false,
            callback: Box::new(capture_control),
            processor: Box::new(capture_handler),

            ready_sender: None,
        };

        let output = FilterProperties {
            filter_id: id.1,
            filter_name: format!("bridge-get.{description}"),
            filter_nick: name.to_string(),
            filter_description: format!("{}/{}/out", APP_NAME_ID, description),

            class: MediaClass::Sink,
            app_id: APP_ID.to_string(),
            app_name: APP_NAME.to_string(),
            linger: false,
            callback: Box::new(playback_control),
            processor: Box::new(playback_handler),

            ready_sender: None,
        };

        (input, output)
    }

    fn add_filter_to_profile(&mut self, target: Ulid, filter: Filter) -> Result<()> {
        let filters = self.get_device_filters_mut(target)?;
        filters.push(filter);
        Ok(())
    }
    fn remove_filter_from_profile(&mut self, filter: Ulid) -> Result<()> {
        // Find the device that contains this filter
        let device_filters = self.get_device_by_filter_mut(filter)?;

        // Remove the filter from the device's filter list
        device_filters.retain(|f| f.id != filter);

        Ok(())
    }

    fn get_device_filters(&self, target: Ulid) -> Result<&Vec<Filter>> {
        let node_type = self
            .get_node_type(target)
            .ok_or_else(|| anyhow!("Target not Found"))?;

        macro_rules! find_device_filters {
            ($devices:expr) => {
                $devices
                    .iter()
                    .find(|device| device.description.id == target)
                    .map(|device| &device.filters)
                    .ok_or_else(|| anyhow!("Target not Found"))
            };
        }

        match node_type {
            NodeType::PhysicalSource => {
                find_device_filters!(self.profile.devices.sources.physical_devices)
            }
            NodeType::PhysicalTarget => {
                find_device_filters!(self.profile.devices.targets.physical_devices)
            }
            NodeType::VirtualSource => {
                find_device_filters!(self.profile.devices.sources.virtual_devices)
            }
            NodeType::VirtualTarget => {
                find_device_filters!(self.profile.devices.targets.virtual_devices)
            }
        }
    }

    fn get_device_filters_mut(&mut self, target: Ulid) -> Result<&mut Vec<Filter>> {
        let node_type = self
            .get_node_type(target)
            .ok_or_else(|| anyhow!("Target not Found"))?;

        macro_rules! find_device_filters {
            ($devices:expr) => {
                $devices
                    .iter_mut()
                    .find(|device| device.description.id == target)
                    .map(|device| &mut device.filters)
                    .ok_or_else(|| anyhow!("Target not Found"))
            };
        }

        match node_type {
            NodeType::PhysicalSource => {
                find_device_filters!(self.profile.devices.sources.physical_devices)
            }
            NodeType::PhysicalTarget => {
                find_device_filters!(self.profile.devices.targets.physical_devices)
            }
            NodeType::VirtualSource => {
                find_device_filters!(self.profile.devices.sources.virtual_devices)
            }
            NodeType::VirtualTarget => {
                find_device_filters!(self.profile.devices.targets.virtual_devices)
            }
        }
    }

    fn get_device_by_filter_mut(&mut self, filter: Ulid) -> Result<&mut Vec<Filter>> {
        // Define a matcher function
        let filter_matches = |f: &Filter| f.id == filter;

        // This macro is a new way to reduce duplication, might extend it elsewhere later.
        macro_rules! search_devices {
            ($devices:expr) => {
                if let Some(device) = $devices
                    .iter_mut()
                    .find(|d| d.filters.iter().any(&filter_matches))
                {
                    return Ok(&mut device.filters);
                }
            };
        }

        // Search the devices :)
        search_devices!(self.profile.devices.sources.physical_devices);
        search_devices!(self.profile.devices.targets.physical_devices);
        search_devices!(self.profile.devices.sources.virtual_devices);
        search_devices!(self.profile.devices.targets.virtual_devices);

        Err(anyhow!(
            "[get_device_by_filter_mut] Filter not found in any device"
        ))
    }

    fn get_device_id_by_filter(&self, filter: Ulid) -> Result<(Ulid, NodeType)> {
        let filter_matches = |f: &Filter| f.id == filter;

        macro_rules! search_devices {
            ($devices:expr, $node_type:expr) => {
                if let Some(device) = $devices
                    .iter()
                    .find(|d| d.filters.iter().any(&filter_matches))
                {
                    return Ok((device.description.id, $node_type));
                }
            };
        }

        search_devices!(
            self.profile.devices.sources.physical_devices,
            NodeType::PhysicalSource
        );
        search_devices!(
            self.profile.devices.targets.physical_devices,
            NodeType::PhysicalTarget
        );
        search_devices!(
            self.profile.devices.sources.virtual_devices,
            NodeType::VirtualSource
        );
        search_devices!(
            self.profile.devices.targets.virtual_devices,
            NodeType::VirtualTarget
        );

        Err(anyhow!(
            "[get_device_id_by_filter] Filter not found in any device"
        ))
    }

    async fn find_running_neighbours(
        &mut self,
        dev: Ulid,
        id: Ulid,
    ) -> Result<(Option<Ulid>, Option<Ulid>)> {
        let active_filters = self.filter_custom_get_running(dev).await;
        debug!("Active filters: {:?}", active_filters);

        let idx = active_filters
            .iter()
            .position(|f| f == &id)
            .ok_or_else(|| anyhow!("Neighbours: Filter {:?} not found in device chain", id))?;

        let prev = active_filters[..idx].last().copied();
        let next = active_filters[idx + 1..].first().copied();

        Ok((prev, next))
    }

    // We allow unused variables here, because if the LV2 feature isn't enabled, they won't be used,
    #[allow(unused_variables)]
    async fn filter_create_custom(
        &mut self,
        target: Ulid,
        filter: Filter,
        index: usize,
        defaults: HashMap<String, FilterValue>,
    ) -> Result<()> {
        // Get the number of existing filters
        //let filter_count = self.get_filter_count(target)? + 1;

        match filter.filter {
            FilterType::LV2(lv2_filter) => {
                // This ID should be generated automatically if a ulid isn't directly provided
                let id = filter.id;
                let uri = lv2_filter.plugin_uri;

                // We need to pull the last segment of the URI for the name
                let plugin_name = uri
                    .rsplit("/")
                    .next()
                    .ok_or_else(|| anyhow!("Failed to get filter name from URI"))?;

                #[cfg(feature = "lv2")]
                {
                    use log::warn;
                        use crate::handler::pipewire::components::audio_filters::lv2::filters::generic::filter_lv2;
                    let node_desc = self.node_get_description(target).await?;

                    let name = format!("{}-{}-{}", node_desc.name, plugin_name, index);
                    let rate = self.clock_rate.unwrap_or(48000);
                    let create_filter =
                        filter_lv2(uri.clone(), name.clone(), id, defaults.clone(), rate);

                    // Ok, even if a filter fails to create, we still want to keep track of it in both
                    // the profile and filter config, this is so we can report to the user what is
                    // wrong, and correctly load next time if they correct it.
                    let (name, parameters, state) = match create_filter {
                        Ok((name, props)) => {
                            // Create the filter in PipeWire
                            self.filter_pw_create(props).await?;

                            // Grab the filter parameters
                            let (tx, rx) = oneshot::channel();
                            let message = PipewireMessage::GetFilterParameters(id, tx);
                            self.pipewire().send_message(message)?;

                            (name, rx.recv()??, FilterState::Running)
                        }
                        Err(e) => {
                            warn!("Failed to create LV2 filter '{}': {}", uri, e);
                            (plugin_name.to_string(), Vec::new(), e)
                        }
                    };

                    let config = FilterConfig {
                        name,
                        identifier: uri,
                        state,
                        parameters,
                    };
                    self.filter_config.insert(id, config);
                }
                #[cfg(not(feature = "lv2"))]
                {
                    let config = FilterConfig {
                        name: plugin_name.to_string(),
                        identifier: uri,
                        state: FilterState::FeatureMissing("lv2".to_string()),
                        parameters: Vec::new(),
                    };
                    self.filter_config.insert(id, config);
                }
            }
            FilterType::PWV(pwv_filter) => {
                let id = filter.id;
                let node_desc = self.node_get_description(target).await?;

                let plugin_name = match pwv_filter.plugin_type {
                    PWVFilters::Gain => "Gain".to_string(),
                    PWVFilters::Bleep => "Bleep".to_string(),
                    PWVFilters::RNNoise => "RNNoise".to_string(),
                };

                let name = format!("{}-{}-{}", node_desc.name, plugin_name, index);
                let rate = self.clock_rate.unwrap_or(48000);
                let create_filter = match pwv_filter.plugin_type {
                    PWVFilters::Gain => filter_gain(id, name, defaults),
                    PWVFilters::Bleep => filter_bleep(id, name, defaults, rate),
                    PWVFilters::RNNoise => filter_rnnoise(id, name, defaults, rate, 2),
                };

                let (name, parameters, state) = match create_filter {
                    Ok((name, props)) => {
                        // Create the filter in PipeWire
                        self.filter_pw_create(props).await?;

                        // Grab the filter parameters
                        let (tx, rx) = oneshot::channel();
                        let message = PipewireMessage::GetFilterParameters(id, tx);
                        self.pipewire().send_message(message)?;

                        (name, rx.recv()??, FilterState::Running)
                    }
                    Err(e) => {
                        warn!("Failed to create Mixyard filter '{}': {}", plugin_name, e);
                        (plugin_name.to_string(), Vec::new(), e)
                    }
                };

                let config = FilterConfig {
                    name,
                    identifier: plugin_name,
                    state,
                    parameters,
                };
                self.filter_config.insert(id, config);
            }
        }
        Ok(())
    }
}
