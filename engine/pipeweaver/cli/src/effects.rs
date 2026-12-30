//! `mixyard effects`: the live effects of a source or output. They belong to the engine's own
//! profile, not to the Mixyard profile that `apply` brings it to, so `apply` leaves them alone.

use crate::daemon::Engine;
use crate::engine::{not_reachable, rejected, text, transport};
use crate::offline::{CliError, write_json};
use mixyard::dsp::rack::{Kind, PARAMS, PRESETS, Preset, param_id, preset};
use pipeweaver_ipc::commands::{APICommand, DaemonStatus};
use pipeweaver_profile::{Filter, FilterType, PWVFilter, PWVFilters};
use pipeweaver_shared::{FilterConfig, FilterState, FilterValue, FilterValueSet};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::ffi::OsString;
use std::io::Write;
use std::time::Duration;
use ulid::Ulid;

/// How long `levels` listens unless told otherwise, and at most.
const LISTEN_SECONDS: f32 = 3.0;
const LISTEN_AT_MOST: f32 = 60.0;

/// A source or output of the engine and its effects.
struct Strip<'a> {
    id: Ulid,
    name: &'a str,
    microphone: bool,
    filters: &'a [Filter],
}

fn strips(status: &DaemonStatus) -> Vec<Strip<'_>> {
    let devices = &status.audio.profile.devices;
    macro_rules! each {
        ($devices:expr, $microphone:expr) => {
            $devices.iter().map(|device| Strip {
                id: device.description.id,
                name: &device.description.name,
                microphone: $microphone,
                filters: &device.filters,
            })
        };
    }
    each!(devices.sources.physical_devices, true)
        .chain(each!(devices.sources.virtual_devices, false))
        .chain(each!(devices.targets.physical_devices, false))
        .chain(each!(devices.targets.virtual_devices, false))
        .collect()
}

fn find<'a>(status: &'a DaemonStatus, name: &str) -> Result<Strip<'a>, CliError> {
    let mut found: Vec<_> = (strips(status).into_iter())
        .filter(|strip| strip.name == name)
        .collect();
    match (found.pop(), found.is_empty()) {
        (Some(strip), true) => Ok(strip),
        (Some(_), false) => Err(CliError::new(
            "ambiguous-channel",
            format!("Several sources or outputs are called {name:?}; rename one"),
            3,
        )),
        (None, _) => {
            let names: Vec<_> = strips(status).iter().map(|s| s.name).collect();
            Err(CliError::new(
                "no-such-channel",
                format!(
                    "The engine has no source or output {name:?}; it has: {}",
                    names.join(", ")
                ),
                3,
            ))
        }
    }
}

impl Strip<'_> {
    fn effects(&self) -> Option<Ulid> {
        (self.filters.iter())
            .find(|filter| {
                matches!(&filter.filter, FilterType::PWV(f) if matches!(f.plugin_type, PWVFilters::Effects))
            })
            .map(|filter| filter.id)
    }

    fn config<'a>(&self, status: &'a DaemonStatus) -> Option<(Ulid, &'a FilterConfig)> {
        let id = self.effects()?;
        Some((id, status.audio.filter_config.get(&id)?))
    }

    /// The effects, for a command that changes or measures them.
    fn needed(&self) -> Result<Ulid, CliError> {
        self.effects().ok_or_else(|| {
            CliError::new(
                "no-effects",
                format!(
                    "{:?} has no effects yet. Add them with `mixyard effects preset {} PRESET` or \
                     `mixyard effects on {}`",
                    self.name, self.name, self.name
                ),
                3,
            )
        })
    }
}

/// A value as JSON, with the digits a person would type.
fn plain(value: &FilterValue) -> Value {
    match value {
        FilterValue::Bool(on) => json!(on),
        FilterValue::Float32(value) => json!((f64::from(*value) * 1e4).round() / 1e4),
        other => json!(format!("{other:?}")),
    }
}

fn describe(strip: &Strip, status: &DaemonStatus) -> Value {
    let Some((_, config)) = strip.config(status) else {
        return json!({"channel": strip.name, "microphone": strip.microphone, "effects": null});
    };
    let values: Map<String, Value> = (config.parameters.iter())
        .map(|param| (param.symbol.clone(), plain(&param.value)))
        .collect();
    json!({
        "channel": strip.name,
        "microphone": strip.microphone,
        "running": config.state == FilterState::Running,
        "effects": values,
    })
}

/// By id, or by the name the UI shows.
fn find_preset(wanted: &str) -> Option<&'static Preset> {
    preset(wanted)
        .or_else(|| (PRESETS.iter()).find(|preset| preset.name.eq_ignore_ascii_case(wanted)))
}

/// `VALUE` for a parameter: a number in its range, or on/off for a switch.
fn parse(symbol: &str, value: &str) -> Result<FilterValueSet, CliError> {
    let invalid = |message: String| CliError::new("invalid-value", message, 3);
    let id = param_id(symbol).ok_or_else(|| {
        let known: Vec<_> = PARAMS.iter().map(|param| param.symbol).collect();
        invalid(format!(
            "There is no parameter {symbol:?}; there are: {}",
            known.join(", ")
        ))
    })?;
    let param = &PARAMS[id];
    let value = if param.kind == Kind::Switch {
        FilterValue::Bool(match value {
            "on" | "true" | "1" => true,
            "off" | "false" | "0" => false,
            _ => return Err(invalid(format!("{symbol} is on or off, not {value:?}"))),
        })
    } else {
        let thousands = value
            .split_once(',')
            .is_some_and(|(_, rest)| rest.len() == 3);
        if thousands && matches!(param.kind, Kind::Hertz | Kind::Millisecond) {
            return Err(invalid(format!(
                "{value:?} can mean two numbers; write it without a comma"
            )));
        }
        match value.replace(',', ".").parse::<f32>() {
            Ok(number) if (param.min..=param.max).contains(&number) => FilterValue::Float32(number),
            _ => {
                return Err(invalid(format!(
                    "{symbol} goes from {} to {} {}, not {value:?}",
                    param.min,
                    param.max,
                    param.kind.unit()
                )));
            }
        }
    };
    Ok(FilterValueSet {
        id: id as u32,
        value,
    })
}

fn presets() -> Value {
    PRESETS
        .iter()
        .map(|preset| {
            json!({"id": preset.id, "name": preset.name, "description": preset.description,
                "microphone": preset.microphone})
        })
        .collect()
}

fn parameters() -> Value {
    PARAMS
        .iter()
        .map(|param| {
            if param.kind == Kind::Switch {
                json!({"symbol": param.symbol, "name": param.name, "values": ["on", "off"],
                    "default": param.default >= 0.5})
            } else {
                json!({"symbol": param.symbol, "name": param.name, "unit": param.kind.unit(),
                    "min": param.min, "max": param.max, "default": param.default})
            }
        })
        .collect()
}

const USAGE: &str = "\
Usage:
  mixyard effects                                every source and output with its effects
  mixyard effects presets                        ready-made settings, and every parameter with its range
  mixyard effects preset CHANNEL PRESET          use a preset; adds effects if there are none
  mixyard effects set CHANNEL PARAMETER VALUE [PARAMETER VALUE ...]
  mixyard effects levels CHANNEL [SECONDS]       listen (3 s, at most 60) and tell the levels
  mixyard effects show|on|off|remove CHANNEL

CHANNEL is the name of a source or output. Changes are heard at once.

For a microphone:
  mixyard effects preset mic clear-voice
  mixyard effects levels mic 5                   speak; the input should reach about -10 dB
  mixyard effects set mic input_gain 6
  mixyard effects levels mic 5                   stay silent; set the gate a few dB above `gate`
  mixyard effects set mic gate_threshold -45";

/// What is wrong, then how it goes.
fn wrong(what: &str) -> CliError {
    CliError::new("usage", format!("{what}\n{USAGE}"), 2)
}

pub fn run(args: &[OsString], output: &mut impl Write) -> Result<(), CliError> {
    let args = args.iter().map(text).collect::<Result<Vec<_>, _>>()?;
    if let ["help" | "--help" | "-h", ..] | [_, "--help" | "-h", ..] = args.as_slice() {
        return writeln!(output, "{USAGE}").map_err(CliError::io);
    }
    // Everything that can be wrong without an engine comes first.
    let mut changes = vec![];
    let mut seconds = LISTEN_SECONDS;
    match args.as_slice() {
        [] | ["show" | "on" | "off" | "remove" | "levels", _] => {}
        ["presets"] => {
            return write_json(
                output,
                &json!({"schemaVersion": 1, "mode": "effect-presets",
                "presets": presets(), "parameters": parameters()}),
            );
        }
        ["preset", _, name] => {
            if find_preset(name).is_none() {
                let known: Vec<_> = PRESETS.iter().map(|preset| preset.id).collect();
                return Err(CliError::new(
                    "no-such-preset",
                    format!(
                        "There is no preset {name:?}; there are: {}",
                        known.join(", ")
                    ),
                    3,
                ));
            }
        }
        ["set", _, pairs @ ..] if !pairs.is_empty() && pairs.len() % 2 == 0 => {
            for pair in pairs.chunks(2) {
                changes.push(parse(pair[0], pair[1])?);
            }
        }
        ["levels", _, duration] => {
            seconds = (duration.replace(',', ".").parse().ok())
                .filter(|seconds| (0.1..=LISTEN_AT_MOST).contains(seconds))
                .ok_or_else(|| {
                    wrong(&format!(
                        "`levels` listens for 0.1 to 60 seconds, not {duration:?}."
                    ))
                })?;
        }
        ["set", ..] => {
            return Err(wrong(
                "`set` takes a channel and pairs of parameter and value.",
            ));
        }
        ["preset", ..] => return Err(wrong("`preset` takes a channel and a preset.")),
        ["show" | "on" | "off" | "remove" | "levels", ..] => {
            return Err(wrong(&format!("`{}` takes a channel.", args[0])));
        }
        [other, ..] => return Err(wrong(&format!("There is no `effects {other}`."))),
    }

    let mut engine = Engine::connect().map_err(not_reachable)?;
    let status = engine.status().map_err(transport)?;
    let [action, name, ..] = args.as_slice() else {
        let channels: Vec<_> = strips(&status)
            .iter()
            .map(|s| describe(s, &status))
            .collect();
        return write_json(
            output,
            &json!({"schemaVersion": 1, "mode": "effects", "channels": channels}),
        );
    };
    let strip = find(&status, name)?;
    let command = match *action {
        "show" => None,
        "levels" => {
            strip.needed()?;
            let ask = APICommand::GetEffectLevels(strip.id);
            // What was held before now does not count.
            engine
                .effect_levels(ask.clone())
                .map_err(transport)?
                .map_err(rejected)?;
            std::thread::sleep(Duration::from_secs_f32(seconds));
            let levels = engine
                .effect_levels(ask)
                .map_err(transport)?
                .map_err(rejected)?;
            let round = |value: f32| (f64::from(value) * 10.0).round() / 10.0;
            return write_json(
                output,
                &json!({"schemaVersion": 1, "mode": "effect-levels",
                "channel": name, "seconds": seconds,
                "highestDbfs": {"input": round(levels.input), "gate": round(levels.gate),
                    "compressor": round(levels.compressor), "output": round(levels.output)},
                "mostReductionDb": {"gate": round(levels.gate_reduction),
                    "compressor": round(levels.compressor_reduction),
                    "limiter": round(levels.limiter_reduction)}}),
            );
        }
        "preset" => Some(APICommand::SetEffectPreset(
            strip.id,
            find_preset(args[2])
                .map_or(args[2], |preset| preset.id)
                .into(),
        )),
        "set" => Some(APICommand::SetFilterValues(strip.needed()?, changes)),
        "remove" => strip.effects().map(APICommand::RemoveFilter),
        "on" if strip.effects().is_none() => Some(APICommand::AddFilterToNode(
            strip.id,
            Filter {
                id: Ulid::generate(),
                filter: FilterType::PWV(PWVFilter {
                    plugin_type: PWVFilters::Effects,
                    values: HashMap::new(),
                }),
            },
        )),
        switch => Some(APICommand::SetFilterValue(
            strip.needed()?,
            mixyard::dsp::rack::id::ENABLED as u32,
            FilterValue::Bool(switch == "on"),
        )),
    };
    let status = match command {
        Some(command) => {
            engine.run(command).map_err(transport)?.map_err(rejected)?;
            engine.status().map_err(transport)?
        }
        None => status,
    };
    let mut report = describe(&find(&status, name)?, &status);
    report["schemaVersion"] = json!(1);
    report["mode"] = json!("effects");
    write_json(output, &report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wrong_value_names_what_is_allowed_before_any_engine_is_asked() {
        let run = |args: &[&str]| {
            let args: Vec<OsString> = args.iter().map(OsString::from).collect();
            super::run(&args, &mut Vec::new()).unwrap_err()
        };
        let error = run(&["set", "mic", "comp_ratio", "99"]);
        assert_eq!(error.code, "invalid-value");
        assert!(error.message.contains("1 to 20"), "{}", error.message);
        assert!(
            run(&["set", "mic", "loudness", "3"])
                .message
                .contains("input_gain")
        );
        assert!(
            run(&["set", "mic", "gate_on", "maybe"])
                .message
                .contains("on or off")
        );
        assert!(
            run(&["preset", "mic", "karaoke"])
                .message
                .contains("clear-voice")
        );
        for wrong in [
            &["set", "mic"][..],
            &["set", "mic", "gate_on"],
            &["levels", "mic", "0"],
            &["dance"],
        ] {
            assert_eq!(run(wrong).code, "usage", "{wrong:?}");
        }
    }

    #[test]
    fn every_parameter_takes_its_own_ends() {
        for param in PARAMS.iter().filter(|param| param.kind != Kind::Switch) {
            for end in [param.min, param.max] {
                let set = parse(param.symbol, &end.to_string()).unwrap();
                assert!(matches!(set.value, FilterValue::Float32(value) if value == end));
            }
        }
    }
}
