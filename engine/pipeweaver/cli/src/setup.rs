//! `mixyard setup`: a first setup in a terminal. It asks for a microphone and headphones, applies
//! the starter profile of the install guide with them, and asks before it uses either.
//!
//! It only asks: every change goes through the same functions as `mixyard apply`, `consent`, `arm`
//! and `set`. Nothing it writes is new to `preview.sh uninstall`.

use crate::daemon::Engine;
use crate::engine;
use crate::offline::CliError;
use mixyard::Config;
use pipeweaver_ipc::commands::PhysicalDevice;
use pipeweaver_shared::DeviceType::{self, Source, Target};
use serde_json::json;
use std::io::{BufRead, Write};

/// The music's level in the headphones to begin with, and the steps it changes by.
const START_DB: i32 = -30;
const STEP_DB: i32 = 5;

/// The starter profile (`examples/starter.json`), with the headphones quiet; without a microphone
/// only the music.
fn starter(microphone: Option<&str>, headphones: &str) -> Config {
    let mut config = json!({
        "schemaVersion": 2, "revision": 1,
        "sources": [
            {"id": "music", "selector": {"kind": "app", "applicationId": "starter:music"}},
        ],
        "mixes": [
            {"id": "stream", "name": "Stream", "channels": 2},
            {"id": "monitor", "name": "Monitor", "channels": 2},
        ],
        "sends": [
            {"source": "music", "mix": "stream", "gain": 0.25},
            {"source": "music", "mix": "monitor", "gain": 10f64.powf(f64::from(START_DB) / 20.0)},
        ],
        "outputs": [
            {"id": "stream-mic", "mix": "stream", "gain": 1,
             "target": {"kind": "virtual-input", "endpointId": "starter:stream"}},
            {"id": "headphones", "mix": "monitor", "gain": 1,
             "target": {"kind": "device", "deviceUid": headphones}},
        ],
    });
    if let Some(name) = microphone {
        let part = |list: &str, value| (list.to_string(), value);
        for (list, value) in [
            part(
                "sources",
                json!({"id": "mic", "selector": {"kind": "mic", "deviceUid": name}}),
            ),
            part(
                "sends",
                json!({"source": "mic", "mix": "stream", "gain": 0.5}),
            ),
        ] {
            let list = config[list].as_array_mut().expect("a list above");
            list.insert(0, value);
        }
    }
    serde_json::from_value(config).expect("the starter profile is a config")
}

/// The devices to choose from: (`node.name`, what to show). A name two devices share stands for
/// neither of them, so Mixyard does not attach such a device.
fn choices(devices: &[PhysicalDevice]) -> Vec<(String, String)> {
    let same = |name: &String| (devices.iter().filter(|d| d.name.as_ref() == Some(name))).count();
    devices
        .iter()
        .filter(|device| device.is_usable)
        .filter_map(|device| {
            let name = device.name.as_ref()?;
            let shown = device.description.as_ref().unwrap_or(name);
            (same(name) == 1).then(|| (name.clone(), shown.clone()))
        })
        .collect()
}

struct Dialog<'a, R, W> {
    input: &'a mut R,
    output: &'a mut W,
}

impl<R: BufRead, W: Write> Dialog<'_, R, W> {
    fn say(&mut self, text: &str) -> Result<(), CliError> {
        writeln!(self.output, "{text}").map_err(CliError::io)
    }

    /// The answer without spaces around it. The end of the input ends the setup.
    fn ask(&mut self, question: &str) -> Result<String, CliError> {
        write!(self.output, "{question} ")
            .and_then(|()| self.output.flush())
            .map_err(CliError::io)?;
        let mut answer = String::new();
        if self.input.read_line(&mut answer).map_err(CliError::io)? == 0 {
            return Err(cancelled("the input ended"));
        }
        Ok(answer.trim().to_string())
    }

    /// Only a clear yes is one.
    fn yes(&mut self, question: &str) -> Result<bool, CliError> {
        let answer = self.ask(&format!("{question} [y/N]"))?;
        Ok(["y", "yes"].contains(&answer.to_lowercase().as_str()))
    }

    /// The `node.name` of the device chosen by its number; none for 0, if `optional`.
    fn choose(
        &mut self,
        title: &str,
        devices: &[(String, String)],
        optional: bool,
    ) -> Result<Option<String>, CliError> {
        self.say(&format!("\n{title}"))?;
        if optional {
            self.say("  0  none")?;
        }
        for (number, (name, shown)) in devices.iter().enumerate() {
            self.say(&format!("  {}  {shown}\n       {name}", number + 1))?;
        }
        loop {
            match self.ask("Number:")?.parse::<usize>() {
                Ok(0) if optional => return Ok(None),
                Ok(number) if (1..=devices.len()).contains(&number) => {
                    return Ok(Some(devices[number - 1].0.clone()));
                }
                _ => self.say("Please type one of the numbers above.")?,
            }
        }
    }
}

fn cancelled(why: &str) -> CliError {
    CliError::new("setup-cancelled", format!("Setup ended: {why}."), 3)
}

/// Allow the microphone or arm the output `name`, or take that back.
fn permit(side: DeviceType, name: &str, on: bool) -> Result<(), CliError> {
    engine::device_command(side, name, on, "setup", &mut std::io::sink())
}

pub fn run(input: &mut impl BufRead, output: &mut impl Write) -> Result<(), CliError> {
    let status = Engine::connect()
        .map_err(engine::not_reachable)?
        .status()
        .map_err(engine::transport)?;
    let microphones = choices(&status.audio.devices[Source]);
    let headphones = choices(&status.audio.devices[Target]);
    let mut ui = Dialog { input, output };
    ui.say(
        "This sets up two mixes: one for a call or a recording (your voice and music), and one \
         for your\nheadphones (music only). Nothing is used before you say yes. Ctrl-C ends it at \
         any time.",
    )?;
    if headphones.is_empty() {
        return Err(cancelled(
            "Mixyard sees no headphones or speakers it can use. Connect them and try again",
        ));
    }
    let microphone = if microphones.is_empty() {
        ui.say("\nMixyard sees no microphone it can use, so this goes on without one.")?;
        None
    } else {
        ui.choose("Your microphone:", &microphones, true)?
    };
    let title = "Where you want to listen (headphones, so that a microphone does not hear them):";
    let headphones = (ui.choose(title, &headphones, false)?).expect("a device was chosen");

    ui.say(
        "\nThis replaces Mixyard's present mixes, inputs and outputs. If there are any the new \
         setup does\nnot have, they are saved to a file first.",
    )?;
    if !ui.yes("Set it up?")? {
        return Err(cancelled("nothing was changed"));
    }
    // A device may still be allowed from before: here it is used only after the questions below.
    let microphone = microphone.as_deref();
    if let Some(name) = microphone {
        permit(Source, name, false)?;
    }
    permit(Target, &headphones, false)?;
    let mut report = Vec::new();
    let config = starter(microphone, &headphones);
    engine::apply_config(None, Some(config), false, true, &mut report)?;
    let report: serde_json::Value = serde_json::from_slice(&report).unwrap_or_default();
    if let Some(path) = report["replacedLayoutSavedAs"].as_str() {
        ui.say(&format!("The setup before is saved in {path}."))?;
    }

    if let Some(name) = microphone {
        let question = "\nMay Mixyard use the microphone? Whatever records \"Mixyard stream-mic\" \
                        then hears it.";
        if ui.yes(question)? {
            permit(Source, name, true)?;
        } else {
            ui.say(&format!("Not used. Later: mixyard consent grant {name}"))?;
        }
    }
    if ui.yes("\nMay Mixyard play through the headphones? It starts very quietly.")? {
        permit(Target, &headphones, true)?;
        ui.say(
            "\nIn your sound settings, send a music player to \"Mixyard music\" and play \
             something.",
        )?;
        let mut db = START_DB;
        loop {
            let answer = ui.ask(&format!(
                "Music at {db} dB: + louder, - quieter, Enter done:"
            ))?;
            db = match answer.as_str() {
                "" => break,
                "+" => (db + STEP_DB).min(0),
                "-" => (db - STEP_DB).max(-60),
                _ => continue,
            };
            let level = ["music", "monitor", &db.to_string()].map(Into::into);
            engine::set(&level, &mut std::io::sink())?;
        }
    } else {
        ui.say(&format!("Not used. Later: mixyard arm {headphones}"))?;
    }

    ui.say(
        "\nDone. In a call or recording app, choose \"Mixyard stream-mic\" as the microphone.\n\
         Levels, mutes and more: http://127.0.0.1:6498\n\n\
         After a restart Mixyard asks again before it uses your devices:\n  \
         mixyard apply --reviewed",
    )?;
    if let Some(name) = microphone {
        ui.say(&format!("  mixyard consent grant {name}"))?;
    }
    ui.say(&format!(
        "  mixyard arm {headphones}\nStop at once: mixyard stop"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_profile_is_the_starter_example_with_quiet_headphones() {
        let example = include_str!("../../../../examples/starter.json")
            .replace("REPLACE-WITH-YOUR-MICROPHONE", "the.mic")
            .replace("REPLACE-WITH-YOUR-HEADPHONES", "the.phones");
        let mut example: Config = serde_json::from_str(&example).unwrap();
        let monitor = (example.sends.iter_mut()).find(|s| s.mix == "monitor");
        monitor.unwrap().gain = 10f64.powf(-1.5) as _;
        let as_json = |config: &Config| serde_json::to_value(config).unwrap();
        let made = starter(Some("the.mic"), "the.phones");
        assert_eq!(as_json(&made), as_json(&example));

        let music_only = starter(None, "the.phones");
        assert!(!as_json(&music_only).to_string().contains(r#""mic""#));
        assert_eq!((music_only.sources.len(), music_only.sends.len()), (1, 2));
    }

    #[test]
    fn a_device_that_cannot_be_attached_is_not_offered() {
        let device = |name: &str, is_usable| PhysicalDevice {
            name: Some(name.into()),
            description: Some(format!("The {name}")),
            is_usable,
            ..PhysicalDevice::default()
        };
        let devices = [
            device("one", true),
            device("twin", true),
            device("twin", true),
            device("broken", false),
        ];
        assert_eq!(choices(&devices), [("one".into(), "The one".into())]);
    }

    #[test]
    fn only_a_clear_yes_is_one_and_a_wrong_number_is_asked_again() {
        let mut output = Vec::new();
        let mut input: &[u8] = b"\nn\nj\nyes please\n Y \nyes\n7\nx\n\n2\n0\n";
        let mut ui = Dialog {
            input: &mut input,
            output: &mut output,
        };
        let answers: Vec<bool> = (0..6).map(|_| ui.yes("?").unwrap()).collect();
        assert_eq!(answers, [false, false, false, false, true, true]);
        let devices = [("a".to_string(), "A".to_string()), ("b".into(), "B".into())];
        assert_eq!(ui.choose("", &devices, false).unwrap().unwrap(), "b");
        assert_eq!(ui.choose("", &devices, true).unwrap(), None);
        assert_eq!(ui.yes("?").unwrap_err().code, "setup-cancelled");
    }
}
