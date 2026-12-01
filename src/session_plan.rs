//! TEMPORARY stub of mixyard-w3-plan-builder's module (design D5). Dropped on rebase.
use crate::{Config, Selector, Target};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub struct Graph {
    pub rate_hz: u32,
    pub max_frames: usize,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub node_serial: u64,
    pub node_name: String,
}

pub fn build(
    config: &Config,
    graph: &Graph,
    generation: u64,
    captures: &BTreeMap<String, Link>,
    playbacks: &BTreeMap<String, Link>,
) -> Result<Value, String> {
    let sinks: Vec<_> = config
        .sources
        .iter()
        .filter(|s| !matches!(s.selector, Selector::Mic { .. }))
        .map(|s| json!({"key": format!("source:{}", s.id), "description": format!("Mixyard: {}", s.id)}))
        .collect();
    let mics: Vec<_> = config
        .outputs
        .iter()
        .filter(|o| matches!(o.target, Target::VirtualInput { .. }))
        .map(|o| json!({"key": format!("output:{}", o.id), "description": format!("Mixyard Mic: {}", o.mix)}))
        .collect();
    let link = |prefix: &str, map: &BTreeMap<String, Link>| -> Vec<Value> {
        map.iter()
            .map(|(id, l)| json!({"key": format!("{prefix}:{id}"), "nodeSerial": l.node_serial, "nodeName": l.node_name}))
            .collect()
    };
    Ok(json!({"virtualSinks": sinks, "virtualMics": mics,
        "captures": link("source", captures), "playbacks": link("output", playbacks),
        "host": {"generation": generation, "rate": graph.rate_hz, "maxFrames": graph.max_frames}}))
}

#[derive(Debug, Default, Serialize, PartialEq)]
pub struct Control {
    pub sends: Vec<Value>,
    pub outputs: Vec<Value>,
    pub mixes: Vec<Value>,
}

pub fn control_delta(previous: &Config, next: &Config) -> Option<Control> {
    let shape = |c: &Config| {
        let mut c = c.clone();
        c.revision = 0;
        c.sends.iter_mut().for_each(|s| {
            s.gain = 0.0;
            s.mute = false
        });
        c.outputs.iter_mut().for_each(|o| {
            o.gain = 0.0;
            o.mute = false
        });
        c.mixes.iter_mut().for_each(|m| m.master = Default::default());
        serde_json::to_value(c).unwrap()
    };
    if shape(previous) != shape(next) {
        return None;
    }
    let mut control = Control::default();
    for (a, b) in previous.sends.iter().zip(&next.sends) {
        if a.gain != b.gain || a.mute != b.mute {
            control.sends.push(json!({"source": b.source, "mix": b.mix, "gain": b.gain, "mute": b.mute}));
        }
    }
    for (a, b) in previous.outputs.iter().zip(&next.outputs) {
        if a.gain != b.gain || a.mute != b.mute {
            control.outputs.push(json!({"output": b.id, "gain": b.gain, "mute": b.mute}));
        }
    }
    for (a, b) in previous.mixes.iter().zip(&next.mixes) {
        if a.master != b.master {
            control.mixes.push(json!({"mix": b.id, "gain": b.master.gain, "mute": b.master.mute}));
        }
    }
    Some(control)
}
