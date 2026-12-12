use crate::handler::pipewire::components::audio_filters::lv2::base::PortInfo;
use crate::handler::pipewire::components::audio_filters::lv2::base::{
    ControlConvert, LV2PluginBase,
};
use crate::{APP_ID, APP_NAME, APP_NAME_ID};
use anyhow::{Result, bail};
use log::{debug, warn};
use pipeweaver_pipewire::{
    AtomicF32, FilterHandler, FilterProcessor, FilterProperties, MediaClass, ParamSeq,
};
use pipeweaver_shared::{FilterProperty, FilterState, FilterValue};
use std::collections::HashMap;
use std::sync::Arc;
use ulid::Ulid;

/// A generic LV2 filter that can handle any LV2 plugin by dynamically discovering its control ports.
///
/// Mixyard: this is the control side. The plugin instance lives in the
/// process callback ([`GenericLV2Processor`]); control values travel through
/// one atomic per port, copied into the plugin before a run when the control
/// side changed them, as one set (inputs), and out of it after each run
/// (outputs).
pub struct GenericLV2Filter {
    // The plugin's control ports, indexed by port index (copied from the plugin).
    control_ports: Vec<Option<PortInfo>>,
    symbol_to_port: HashMap<String, u32>,
    shared: Arc<Lv2Shared>,

    // The Name of the Filter
    plugin_name: String,

    // Maps property_id -> port_index for quick lookups in the PluginBase
    property_to_port: Vec<u32>,
}

/// The control values, by port index. The control side writes the inputs
/// inside a [`ParamSeq`] write; the process callback writes the outputs.
struct Lv2Shared {
    seq: ParamSeq,
    values: Box<[AtomicF32]>,
}

/// The process callback's side: the plugin instance.
pub struct GenericLV2Processor {
    plugin: LV2PluginBase,
    shared: Arc<Lv2Shared>,
    /// The input set last read (see [`ParamSeq::read_newer`]).
    seen: u32,
    /// Control input and output port indexes.
    control_inputs: Vec<u32>,
    control_outputs: Vec<u32>,
    /// The control inputs being read, by position in `control_inputs`: given
    /// to the plugin only once the whole set has been read.
    input_scratch: Vec<f32>,
}

impl FilterProcessor for GenericLV2Processor {
    fn process_samples(&mut self, inputs: &[&[f32]], outputs: &mut [&mut [f32]]) {
        let shared = &self.shared;
        let (ports, scratch) = (&self.control_inputs, &mut self.input_scratch);
        let read = shared.seq.read_newer(&mut self.seen, || {
            for (value, &port) in scratch.iter_mut().zip(ports) {
                *value = shared.values[port as usize].load();
            }
        });
        if read.is_some() {
            for (&value, &port) in self.input_scratch.iter().zip(&self.control_inputs) {
                self.plugin.write_control(port, value);
            }
        }
        self.plugin.process(inputs, outputs);
        for &port in &self.control_outputs {
            if let Some(value) = self.plugin.get_control_by_index(port) {
                self.shared.values[port as usize].store(value);
            }
        }
    }
}

impl FilterHandler for GenericLV2Filter {
    fn get_properties(&self) -> Vec<FilterProperty> {
        let mut props = Vec::with_capacity(self.property_to_port.len());

        // Iterate through all control ports in order of property ID
        for id in 0..self.property_to_port.len() {
            props.push(self.get_property(id as u32));
        }

        props
    }

    fn get_property(&self, id: u32) -> FilterProperty {
        // Use the ID to look up the corresponding control port index
        let port_index = self.property_to_port[id as usize];
        let port = self.control_ports[port_index as usize]
            .as_ref()
            .expect("Property maps to non-control port");

        let current_value = self.shared.values[port_index as usize].load();

        // Determine the appropriate FilterValue variant based on port metadata
        let value = if port.is_toggled {
            FilterValue::Bool(current_value > 0.5)
        } else if port.is_integer || port.is_enum.is_some() {
            FilterValue::Int32(current_value as i32)
        } else {
            FilterValue::Float32(current_value)
        };

        FilterProperty {
            id,
            name: port.name.clone(),
            symbol: port.symbol.clone(),
            value,
            min: port.min,
            max: port.max,
            is_input: port.is_input,
            enum_def: port.is_enum.clone(),
        }
    }

    fn set_property(&mut self, id: u32, value: FilterValue) -> Result<String> {
        // Again, ID to find the control port index
        if id as usize >= self.property_to_port.len() {
            bail!("Attempted to set property with invalid id: {}", id);
        }

        let port_index = self.property_to_port[id as usize];

        // Get port info (no duplication - reading from plugin's control_ports)
        let port = match &self.control_ports[port_index as usize] {
            Some(p) => p,
            None => {
                bail!(
                    "Property {} maps to non-control port index {}",
                    id,
                    port_index
                );
            }
        };

        // Extract metadata so we can type-check the internal value
        let is_integer = port.is_integer;
        let is_toggled = port.is_toggled;
        let is_enum = port.is_enum.is_some();
        let (min, max) = (port.min, port.max);

        // Clone the Symbol for return, and errors
        let symbol = port.symbol.clone();

        // Run the value check
        let value = match value {
            FilterValue::Bool(v) => {
                if is_toggled {
                    v.to_f32()
                } else {
                    bail!("Attempted to set non-toggled port {} with bool", symbol);
                }
            }
            FilterValue::Int32(v) => {
                if is_integer || is_enum {
                    v.to_f32()
                } else {
                    bail!("Attempted to set non-integer port {} with int32", symbol);
                }
            }
            FilterValue::Float32(v) => {
                if !is_integer && !is_toggled {
                    v
                } else {
                    bail!(
                        "Attempted to set integer/toggle port {} with float32",
                        symbol
                    );
                }
            }
            _ => {
                bail!("Unsupported FilterValue variant for port {}", symbol);
            }
        };
        // Integers are rounded and every value clamped, as upstream did when it wrote the plugin
        // directly.
        let value = if is_integer { value.round() } else { value };
        let _write = self.shared.seq.write();
        self.shared.values[port_index as usize].store(value.max(min).min(max));
        Ok(symbol.clone())
    }

    fn set_properties(&mut self, values: Vec<(u32, FilterValue)>) -> Result<()> {
        // One set for the process callback (see ParamSeq).
        let shared = self.shared.clone();
        let _write = shared.seq.write();
        for (id, value) in values {
            self.set_property(id, value)?;
        }
        Ok(())
    }
}

impl GenericLV2Filter {
    /// Helper: Convert symbol to property_id using the plugin's symbol_to_port mapping
    fn symbol_to_property_id(&self, symbol: &str) -> Option<u32> {
        let port_index = self.symbol_to_port.get(symbol)?;

        self.property_to_port
            .iter()
            .position(|&idx| idx == *port_index)
            .map(|pos| pos as u32)
    }

    // Creates a general filter, defaults can be an empty HashMap if we don't want to override values
    pub fn new(
        plugin_uri: &str,
        rate: u32,
        defaults: HashMap<String, FilterValue>,
    ) -> Result<(Self, GenericLV2Processor), FilterState> {
        let plugin = LV2PluginBase::new(plugin_uri, rate)?;
        let plugin_name = plugin.plugin_name.clone();

        let mut property_to_port = Vec::new();

        // Collect control ports and sort by port index for consistent property ID assignment
        let mut control_port_indices: Vec<u32> = plugin
            .control_ports
            .iter()
            .enumerate()
            .filter_map(|(idx, opt)| opt.as_ref().map(|_| idx as u32))
            .collect();
        control_port_indices.sort();

        // Build the property_id -> port_index mapping
        for port_idx in control_port_indices {
            property_to_port.push(port_idx);
        }

        // Each control port starts at the plugin's current value, else its declared default.
        let values: Box<[AtomicF32]> = plugin
            .control_ports
            .iter()
            .enumerate()
            .map(|(port, info)| {
                let value = plugin
                    .get_control_by_index(port as u32)
                    .or(info.as_ref().map(|info| info.default))
                    .unwrap_or(0.0);
                AtomicF32::new(value)
            })
            .collect();
        let control_inputs: Vec<u32> = plugin
            .control_ports
            .iter()
            .flatten()
            .filter(|port| port.is_input)
            .map(|port| port.index)
            .collect();
        let control_outputs = plugin
            .control_ports
            .iter()
            .flatten()
            .filter(|port| !port.is_input)
            .map(|port| port.index)
            .collect();

        let shared = Arc::new(Lv2Shared {
            seq: ParamSeq::default(),
            values,
        });
        let mut filter = Self {
            control_ports: plugin.control_ports.clone(),
            symbol_to_port: plugin.symbol_to_port.clone(),
            shared: shared.clone(),
            plugin_name,
            property_to_port,
        };
        let processor = GenericLV2Processor {
            plugin,
            shared,
            seen: 0,
            input_scratch: vec![0.0; control_inputs.len()],
            control_inputs,
            control_outputs,
        };

        // Apply defaults if provided, this performs a symbol -> property_id -> port_index lookup,
        // it's a little excessive, but is only done on initialization, and allows us to just call
        // .set_property which handles shit like type checking.
        for (symbol, value) in defaults {
            if let Some(id) = filter.symbol_to_property_id(&symbol) {
                let _ = filter.set_property(id, value);
            } else {
                warn!("Default provided for unknown port symbol: '{}'", symbol);
            }
        }

        Ok((filter, processor))
    }
}

/// Helper function to create FilterProperties for a generic LV2 plugin
pub fn filter_lv2(
    plugin_uri: impl Into<String>,
    name: String,
    id: Ulid,
    defaults: HashMap<String, FilterValue>,
    rate: u32,
) -> Result<(String, FilterProperties), FilterState> {
    let plugin_uri = plugin_uri.into();
    let description = name.to_lowercase().replace(" ", "-");

    // Use the last segment of the URI as a unique filter identifier for PipeWire
    let filter_name = plugin_uri
        .split('/')
        .next_back()
        .unwrap_or("generic_lv2")
        .to_string();

    debug!("Filter Name: {}", filter_name);

    let (callback, processor) = GenericLV2Filter::new(&plugin_uri, rate, defaults)?;
    let name = callback.plugin_name.clone();

    let props = FilterProperties {
        filter_id: id,
        filter_name,
        filter_nick: name.to_string(),
        filter_description: format!("{}/{}", APP_NAME_ID, description),

        class: MediaClass::Duplex,
        app_id: APP_ID.to_string(),
        app_name: APP_NAME.to_string(),
        linger: false,

        callback: Box::new(callback),
        processor: Box::new(processor),
        ready_sender: None,
    };

    Ok((name, props))
}
