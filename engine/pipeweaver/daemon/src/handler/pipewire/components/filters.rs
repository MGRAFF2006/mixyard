use crate::handler::pipewire::components::audio_filters::internal::bridge::{
    BRIDGE_BUFFER_SIZE, BridgeCaptureFilter, BridgeCycle, BridgePlaybackFilter,
};
use crate::handler::pipewire::components::audio_filters::internal::meter::MeterFilter;
use crate::handler::pipewire::components::audio_filters::internal::pass_through::PassThroughFilter;
use crate::handler::pipewire::components::audio_filters::internal::volume::VolumeFilter;
use crate::handler::pipewire::components::audio_filters::pwv::bleep::filter_bleep;
use crate::handler::pipewire::components::audio_filters::pwv::effects::{
    self, EFFECTS, EffectHandle, filter_effects, publish,
};
use crate::handler::pipewire::components::audio_filters::pwv::gain::filter_gain;
use crate::handler::pipewire::components::audio_filters::pwv::rnnoise::filter_rnnoise;
use crate::handler::pipewire::components::links::LinkManagement;
use crate::handler::pipewire::components::matrix::MatrixManagement;
use crate::handler::pipewire::components::node::NodeManagement;
use crate::handler::pipewire::manager::PipewireManager;
use crate::{APP_ID, APP_NAME, APP_NAME_ID};
use anyhow::{Result, anyhow, bail};
use log::{debug, warn};
use mixyard::dsp::rack;
use pipeweaver_pipewire::oneshot;
use pipeweaver_pipewire::{FilterProperties, LinkType, MediaClass, PipewireMessage};
use pipeweaver_profile::{Filter, FilterType, PWVFilter, PWVFilters};
use pipeweaver_shared::{
    EffectLevels, FilterConfig, FilterState, FilterValue, FilterValueSet, NodeType,
};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;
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

    /// Gives the strip's effects these settings, and the strip effects if it has none.
    async fn effects_preset(&mut self, target: Ulid, preset: &str) -> Result<()>;
    /// The largest levels in the strip's effects over the last `millis`.
    fn effects_levels(&self, target: Ulid, millis: u32) -> Result<EffectLevels>;
    /// The strip's effects forget the sound they hold.
    fn effects_flush(&self, strip: Ulid);
    /// Whether a link that was dropped is still part of a strip's chain. True for every link that
    /// has nothing to do with one.
    fn chain_link_wanted(&self, source: &LinkType, target: &LinkType) -> bool;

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

    async fn filter_custom_create(&mut self, target: Ulid, mut filter: Filter) -> Result<()> {
        if let FilterType::PWV(new) = &mut filter.filter
            && matches!(new.plugin_type, PWVFilters::Effects)
        {
            // The profile gets what will run, not what was asked for.
            new.values = effects::to_profile(&effects::from_profile(&new.values));
        }
        let id = next_filter_id();
        // Mixyard: the values it comes with, as when it is loaded from the profile.
        let defaults = match &filter.filter {
            FilterType::LV2(lv2_filter) => lv2_filter.values.clone(),
            FilterType::PWV(pwv_filter) => pwv_filter.values.clone(),
        };
        if self.effects_of(target)?.is_some() && is_effects(&filter) {
            bail!("This channel already has effects");
        }
        if self.filter_config.contains_key(&filter.id) {
            bail!("A filter with this id exists");
        }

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

        // Mixyard: a source leaves its mixes with a fade and comes back with one (the matrix
        // state after the command), so inserting the filter does not cut into the sound.
        self.matrix_fade_out_source(target).await;
        let inserted = self.filter_insert(target, filter).await;
        if self.matrix.faded_out.is_some() {
            self.matrix_settle().await;
        }
        self.matrix.faded_out = None;
        inserted
    }

    async fn filter_custom_remove(&mut self, id: Ulid) -> Result<()> {
        let running = (self.filter_config.get(&id))
            .is_some_and(|filter| filter.state == FilterState::Running);
        if !running {
            // Nothing in the graph, only the entries.
            self.remove_filter_from_profile(id)?;
            self.filter_config.remove(&id);
            return Ok(());
        }

        let (device, _) = self.get_device_id_by_filter(id)?;
        let before = self.chain_links(device)?;
        let filters = self.get_device_filters_mut(device)?;
        let kept = filters.clone();
        filters.retain(|filter| filter.id != id);
        let after = self.chain_links(device)?;
        if let Err(e) = self.with_source_faded(device, before, after).await {
            *self.get_device_filters_mut(device)? = kept;
            return Err(e);
        }
        self.filter_config.remove(&id);
        self.filter_pw_remove(id).await
    }

    async fn filter_custom_move(&mut self, id: Ulid, new_index: usize) -> Result<()> {
        if !self.filter_config.contains_key(&id) {
            bail!("Filter {id} not found in config");
        }
        let (device, _) = self.get_device_id_by_filter(id)?;
        let before = self.chain_links(device)?;
        let filters = self.get_device_filters_mut(device)?;
        let kept = filters.clone();
        let old_index = filters
            .iter()
            .position(|filter| filter.id == id)
            .ok_or_else(|| anyhow!("Move: Filter {id} not found in device chain"))?;
        let filter = filters.remove(old_index);
        filters.insert(new_index.min(filters.len()), filter);

        let after = self.chain_links(device)?;
        if let Err(e) = self.with_source_faded(device, before, after).await {
            *self.get_device_filters_mut(device)? = kept;
            return Err(e);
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
        // Mixyard: their entries go with them, or the status would grow with every channel.
        for filter in self.get_device_filters(id)?.clone() {
            self.filter_config.remove(&filter.id);
        }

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

    async fn effects_preset(&mut self, target: Ulid, preset: &str) -> Result<()> {
        let Some(preset) = rack::preset(preset) else {
            bail!("There is no preset called {preset}");
        };
        let Some(id) = self.effects_of(target)? else {
            let values = effects::to_profile(&preset.apply(&Default::default()));
            let plugin_type = PWVFilters::Effects;
            let filter = Filter {
                id: Ulid::generate(),
                filter: FilterType::PWV(PWVFilter {
                    plugin_type,
                    values,
                }),
            };
            return self.filter_custom_create(target, filter).await;
        };
        let config = (self.filter_config.get(&id))
            .filter(|config| config.state == FilterState::Running)
            .ok_or_else(|| anyhow!("The effects of this channel do not run"))?;
        let current = effects::from_parameters(&config.parameters);
        let values = effects::to_values(&preset.apply(&current));
        self.filter_set_values(id, values).await
    }

    fn effects_levels(&self, target: Ulid, millis: u32) -> Result<EffectLevels> {
        (self.effects_of(target)?)
            .and_then(|id| self.effect_handles.get(&id)?.upgrade())
            .map(|meters| meters.highest(Duration::from_millis(millis.into())))
            .ok_or_else(|| anyhow!("This channel has no effects"))
    }

    fn effects_flush(&self, strip: Ulid) {
        if let Ok(Some(id)) = self.effects_of(strip)
            && let Some(handle) = self.effect_handles.get(&id).and_then(Weak::upgrade)
        {
            handle.flush();
        }
    }

    fn chain_link_wanted(&self, source: &LinkType, target: &LinkType) -> bool {
        let strips = self
            .source_filter_end
            .keys()
            .chain(self.target_filter_start.keys());
        for &strip in strips {
            let Ok(links) = self.chain_links(strip) else {
                continue;
            };
            let part = |end: &LinkType| links.iter().any(|(from, to)| from == end || to == end);
            if part(source) && part(target) {
                return links
                    .iter()
                    .any(|(from, to)| from == source && to == target);
            }
        }
        true
    }

    async fn filter_set_value(&mut self, filter: Ulid, id: u32, value: FilterValue) -> Result<()> {
        if id == rack::id::GATE_THRESHOLD as u32 && self.is_effects_id(filter) {
            // Two values: see `filter_set_values`.
            return self
                .filter_set_values(filter, vec![FilterValueSet { id, value }])
                .await;
        }
        let value = self.filter_checked(filter, id, value)?;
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

    async fn filter_set_values(
        &mut self,
        filter: Ulid,
        mut values: Vec<FilterValueSet>,
    ) -> Result<()> {
        for set in &mut values {
            set.value = self.filter_checked(filter, set.id, set.value.clone())?;
        }
        // A threshold someone sets is their own, which presets keep. (A preset says itself whose
        // its threshold is.)
        let has = |id: usize| values.iter().any(|set| set.id == id as u32);
        if self.is_effects_id(filter) && has(rack::id::GATE_THRESHOLD) && !has(rack::id::GATE_OWN) {
            values.push(FilterValueSet {
                id: rack::id::GATE_OWN as u32,
                value: FilterValue::Bool(true),
            });
        }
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

/// How long PipeWire gets to start a filter.
const FILTER_READY_TIMEOUT: Duration = Duration::from_secs(5);

/// A link of a strip's filter chain: from, to.
type ChainLink = (LinkType, LinkType);

fn is_effects(filter: &Filter) -> bool {
    matches!(&filter.filter, FilterType::PWV(filter) if matches!(filter.plugin_type, PWVFilters::Effects))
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
    /// Puts a filter that runs at the end of the target's chain and into the profile, or removes
    /// it again.
    async fn filter_insert(&mut self, target: Ulid, filter: Filter) -> Result<()>;
    /// The value as an effects rack takes it, or why it does not. Other filters check their own.
    fn filter_checked(&self, filter: Ulid, id: u32, value: FilterValue) -> Result<FilterValue>;
    fn is_effects_id(&self, filter: Ulid) -> bool;
    /// The strip's effects rack, if it has one.
    fn effects_of(&self, target: Ulid) -> Result<Option<Ulid>>;
    /// The links of a strip's chain of running filters, from the device to the pass-through (a
    /// source) or from the pass-through to the device (a target). None without a pass-through:
    /// nothing in the chain runs.
    fn chain_links(&self, device: Ulid) -> Result<Vec<ChainLink>>;
    /// Makes the links in `after` and drops those only in `before`, or puts `before` back. If that
    /// fails too, the strip is cut off from the matrix, which the status shows, and the next change
    /// of its chain makes every link anew.
    async fn chain_relink(
        &mut self,
        strip: Ulid,
        before: Vec<ChainLink>,
        after: Vec<ChainLink>,
    ) -> Result<()>;
    /// `chain_relink`; a source fades out of its mixes before and back in with the matrix state
    /// that follows every command.
    async fn with_source_faded(
        &mut self,
        device: Ulid,
        before: Vec<ChainLink>,
        after: Vec<ChainLink>,
    ) -> Result<()>;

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

        let id = props.filter_id;
        props.ready_sender = Some(send);
        self.pipewire()
            .send_message(PipewireMessage::CreateFilterNode(props))?;
        // Mixyard: PipeWire says only when a filter runs, not when it never will.
        match tokio::time::timeout(FILTER_READY_TIMEOUT, recv).await {
            Ok(ready) => Ok(ready?),
            Err(_) => {
                let _ = self.filter_pw_remove(id).await;
                bail!("PipeWire did not start a filter within {FILTER_READY_TIMEOUT:?}");
            }
        }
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

    async fn filter_insert(&mut self, target: Ulid, filter: Filter) -> Result<()> {
        let device_id = target;
        let node_type = self
            .get_node_type(target)
            .ok_or_else(|| anyhow!("Node not Found"))?;

        // Ensure the pass-through exists, creating it if needed
        if !self.source_filter_end.contains_key(&device_id)
            && !self.target_filter_start.contains_key(&device_id)
        {
            let pass_id = match self.filter_pass_create(String::from("FilterTree")).await {
                Ok(pass_id) => pass_id,
                Err(e) => {
                    self.filter_config.remove(&filter.id);
                    let _ = self.filter_remove(filter.id).await;
                    return Err(e);
                }
            };
            match node_type {
                NodeType::PhysicalSource | NodeType::VirtualSource => {
                    self.source_filter_end.insert(device_id, pass_id);

                    // We need to attach the pass-through to the volume / meter ports..
                    let meter = self.meter_map[&target];

                    if self.meter_enabled
                        && let Err(e) = self
                            .link_create_type_to_type_checked(
                                LinkType::Filter(pass_id),
                                LinkType::Filter(meter),
                            )
                            .await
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
                            warn!("Could not restore the matrix input of {device_id}: {restore}");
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
        }

        let before = self.chain_links(device_id)?;
        let filter_id = filter.id;
        self.add_filter_to_profile(target, filter)?;
        let relinked = match self.chain_links(device_id) {
            Ok(after) => self.chain_relink(device_id, before, after).await,
            Err(e) => Err(e),
        };
        if let Err(e) = relinked {
            // Mixyard: the chain is as it was (for a new one: straight through
            // the pass-through); the refused effect goes.
            self.remove_filter_from_profile(filter_id)?;
            self.filter_config.remove(&filter_id);
            let _ = self.filter_remove(filter_id).await;
            return Err(e);
        }
        Ok(())
    }

    fn filter_checked(&self, filter: Ulid, id: u32, value: FilterValue) -> Result<FilterValue> {
        if self.is_effects_id(filter) {
            effects::check(id, &value)
        } else {
            Ok(value)
        }
    }

    fn is_effects_id(&self, filter: Ulid) -> bool {
        (self.filter_config.get(&filter)).is_some_and(|config| config.identifier == EFFECTS)
    }

    fn effects_of(&self, target: Ulid) -> Result<Option<Ulid>> {
        Ok((self.get_device_filters(target)?.iter())
            .find(|filter| is_effects(filter))
            .map(|filter| filter.id))
    }

    fn chain_links(&self, device: Ulid) -> Result<Vec<ChainLink>> {
        let node_type = (self.get_node_type(device)).ok_or_else(|| anyhow!("Node not Found"))?;
        let (pass, end) = match node_type {
            NodeType::PhysicalSource | NodeType::VirtualSource => {
                (self.source_filter_end.get(&device), true)
            }
            NodeType::PhysicalTarget | NodeType::VirtualTarget => {
                (self.target_filter_start.get(&device), false)
            }
        };
        let Some(&pass) = pass else {
            return Ok(vec![]);
        };
        let node = match node_type {
            NodeType::VirtualSource | NodeType::VirtualTarget => LinkType::Node(device),
            NodeType::PhysicalSource | NodeType::PhysicalTarget => LinkType::Filter(device),
        };
        let mut chain: Vec<LinkType> = self
            .get_device_filters(device)?
            .iter()
            .filter(|filter| {
                (self.filter_config.get(&filter.id))
                    .is_some_and(|config| config.state == FilterState::Running)
            })
            .map(|filter| LinkType::Filter(filter.id))
            .collect();
        let pass = LinkType::Filter(pass);
        let (first, last) = if end { (node, pass) } else { (pass, node) };
        chain.insert(0, first);
        chain.push(last);
        Ok(chain
            .windows(2)
            .map(|pair| (pair[0].clone(), pair[1].clone()))
            .collect())
    }

    async fn chain_relink(
        &mut self,
        strip: Ulid,
        before: Vec<ChainLink>,
        after: Vec<ChainLink>,
    ) -> Result<()> {
        let broken = self.broken_chains.contains(&strip);
        let gone: Vec<_> = (before.iter())
            .filter(|link| broken || !after.contains(link))
            .collect();
        let new: Vec<_> = (after.iter())
            .filter(|link| broken || !before.contains(link))
            .collect();
        for (from, to) in &gone {
            self.link_remove_type_to_type(from.clone(), to.clone())
                .await?;
        }
        for (made, (from, to)) in new.iter().enumerate() {
            let Err(e) = self
                .link_create_type_to_type_checked(from.clone(), to.clone())
                .await
            else {
                continue;
            };
            for (from, to) in &new[..=made] {
                let _ = self
                    .link_remove_type_to_type(from.clone(), to.clone())
                    .await;
            }
            for (from, to) in &gone {
                if let Err(restore) = self
                    .link_create_type_to_type_checked(from.clone(), to.clone())
                    .await
                {
                    warn!("Could not restore the link {from:?} to {to:?}: {restore}");
                    self.broken_chains.insert(strip);
                }
            }
            if self.broken_chains.contains(&strip) {
                let _ = self.matrix_detach_source(strip, false).await;
                let _ = self.matrix_detach_target(strip).await;
                return Err(e.context("the channel is not connected; change its effects again"));
            }
            return Err(e);
        }
        if broken {
            let attached = if self.source_filter_end.contains_key(&strip) {
                self.matrix_attach_source(strip).await
            } else {
                self.matrix_attach_target(strip).await
            };
            if let Err(e) = attached {
                // Still marked: the next change starts from no link at all.
                for (from, to) in &after {
                    let _ = self
                        .link_remove_type_to_type(from.clone(), to.clone())
                        .await;
                }
                return Err(e);
            }
            self.broken_chains.remove(&strip);
        }
        Ok(())
    }

    async fn with_source_faded(
        &mut self,
        device: Ulid,
        before: Vec<ChainLink>,
        after: Vec<ChainLink>,
    ) -> Result<()> {
        if before == after {
            return Ok(());
        }
        self.matrix_fade_out_source(device).await;
        let result = self.chain_relink(device, before, after).await;
        if self.matrix.faded_out.is_some() {
            self.matrix_settle().await;
        }
        self.matrix.faded_out = None;
        result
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
                    PWVFilters::Effects => EFFECTS.to_string(),
                };

                let name = format!("{}-{}-{}", node_desc.name, plugin_name, index);
                let rate = self.clock_rate.unwrap_or(48000);
                let create_filter = match pwv_filter.plugin_type {
                    PWVFilters::Gain => filter_gain(id, name, defaults),
                    PWVFilters::Bleep => filter_bleep(id, name, defaults, rate),
                    PWVFilters::RNNoise => filter_rnnoise(id, name, defaults, rate, 2),
                    PWVFilters::Effects => {
                        let meters = Arc::<EffectHandle>::default();
                        self.effect_handles
                            .retain(|_, meters| meters.strong_count() > 0);
                        self.effect_handles.insert(id, Arc::downgrade(&meters));
                        tokio::spawn(publish(
                            Arc::downgrade(&meters),
                            id,
                            self.meter_broadcast.clone(),
                        ));
                        filter_effects(id, name, defaults, rate, meters)
                    }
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
