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

/// The devices to choose from. A name two devices share stands for neither of them, so Mixyard
/// does not attach such a device.
fn choices(devices: &[PhysicalDevice]) -> Vec<&PhysicalDevice> {
    let same = |name: &String| (devices.iter().filter(|d| d.name.as_ref() == Some(name))).count();
    (devices.iter())
        .filter(|d| d.is_usable && d.name.as_ref().is_some_and(|name| same(name) == 1))
        .collect()
}

fn node_name(device: &PhysicalDevice) -> &str {
    device.name.as_deref().unwrap_or_default()
}

/// A device names itself: nothing in its name may act on the terminal.
fn printable(text: &str) -> String {
    text.replace(|c: char| c.is_control(), "?")
}

/// `name` as one word of a shell command.
fn quoted(name: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "._:-".contains(c);
    if name.chars().all(plain) && !name.starts_with('-') {
        return name.into();
    }
    format!("-- '{}'", printable(name).replace('\'', "'\\''"))
}

struct Dialog<'a, R, W> {
    input: &'a mut R,
    output: &'a mut W,
}

impl<R: BufRead, W: Write> Dialog<'_, R, W> {
    fn say(&mut self, text: &str) -> Result<(), CliError> {
        writeln!(self.output, "{text}").map_err(CliError::io)
    }

    /// The answer without spaces around it; nothing once the input has ended.
    fn ask(&mut self, question: &str) -> Result<Option<String>, CliError> {
        write!(self.output, "{question} ")
            .and_then(|()| self.output.flush())
            .map_err(CliError::io)?;
        let mut answer = Vec::new();
        let read = self.input.read_until(b'\n', &mut answer);
        if read.map_err(CliError::io)? == 0 {
            self.say("")?;
            return Ok(None);
        }
        Ok(Some(String::from_utf8_lossy(&answer).trim().to_string()))
    }

    /// Only a clear yes is one.
    fn yes(&mut self, question: &str) -> Result<bool, CliError> {
        let answer = self.ask(&format!("{question} [y/N]"))?;
        let answer = answer.unwrap_or_default().to_lowercase();
        Ok(["y", "yes"].contains(&answer.as_str()))
    }

    /// The device chosen by its number; none for 0, if `optional`.
    fn choose<'d>(
        &mut self,
        title: &str,
        devices: &[&'d PhysicalDevice],
        optional: bool,
    ) -> Result<Option<&'d PhysicalDevice>, CliError> {
        self.say(&format!("\n{title}"))?;
        if optional {
            self.say("  0  none")?;
        }
        for (number, device) in devices.iter().enumerate() {
            let name = printable(node_name(device));
            let shown = (device.description.as_deref()).map_or(name.clone(), printable);
            self.say(&format!("  {}  {shown}\n       {name}", number + 1))?;
        }
        loop {
            let Some(answer) = self.ask("Number:")? else {
                return Err(cancelled("no device was chosen, and nothing was changed"));
            };
            match answer.parse::<usize>() {
                Ok(0) if optional => return Ok(None),
                Ok(number) if (1..=devices.len()).contains(&number) => {
                    return Ok(Some(devices[number - 1]));
                }
                _ => self.say("Please type one of the numbers above.")?,
            }
        }
    }
}

fn cancelled(why: &str) -> CliError {
    CliError::new("setup-cancelled", format!("Setup ended: {why}."), 3)
}

/// `mixyard apply --reviewed` with `config`, from an empty engine: a strip that stayed would keep
/// its effects, its own gain and its hold on the device's system volume, and the start would not be
/// quiet.
fn apply(config: &Config) -> Result<serde_json::Value, CliError> {
    let mut report = Vec::new();
    engine::apply_config(None, Some(config.clone()), false, true, true, &mut report)?;
    serde_json::from_slice(&report).map_err(CliError::io)
}

/// Allow or arm `device` after a yes. `in_use` collects, for the message of a later error, what is in
/// use and how to take it back: `undo` for this one.
fn permit(
    config: &Config,
    side: DeviceType,
    device: &PhysicalDevice,
    in_use: &mut String,
    undo: String,
) -> Result<(), CliError> {
    match engine::permit_in(config, side, device) {
        Ok(()) => *in_use += &undo,
        // Refused for certain. After any other error it may have happened all the same.
        Err(e) if e.code == "engine-rejected" => return Err(e.and(in_use)),
        Err(e) => return Err(e.and(in_use).and(&undo)),
    }
    Ok(())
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
         for your\nheadphones (music only). Neither device is used before you say yes to it.",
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
        "\nThis replaces Mixyard's present mixes, inputs, outputs and effects. They are saved to \
         a file first.\nPause whatever plays into Mixyard now: without its input it would go on, at full \
         level, on\nyour default output.",
    )?;
    if !ui.yes("Set it up?")? {
        return Err(cancelled("nothing was changed"));
    }
    // A device may still be allowed from before: here it is used only after the questions below.
    let phones = node_name(headphones);
    engine::device_command(Target, phones, false, "setup", &mut std::io::sink())?;
    if let Some(device) = microphone {
        engine::device_command(
            Source,
            node_name(device),
            false,
            "setup",
            &mut std::io::sink(),
        )?;
    }
    let config = starter(microphone.map(node_name), phones);
    // `mixyard apply` would not do: a strip that is still there keeps its effects.
    let report = apply(&config).map_err(|e| {
        let directory = engine::default_replaced_directory();
        e.and(&format!(
            "\nRun `mixyard setup` again, not `mixyard apply`. If the setup before is gone, it is the \
             newest file in {directory}."
        ))
    })?;
    if let Some(path) = report["replacedLayoutSavedAs"].as_str() {
        ui.say(&format!("The setup before is saved in {path}."))?;
    }
    if report["matchesDesired"] != true {
        return Err(cancelled(
            "Mixyard could not set all of it up, and no device was allowed. `mixyard status` \
             shows what is missing",
        ));
    }

    // What an error leaves in use, for its message.
    let mut in_use = String::new();
    if let Some(device) = microphone {
        let question = "\nMay Mixyard use the microphone? Whatever records \"Mixyard stream-mic\" \
                        then hears it.";
        if ui.yes(question)? {
            let undo = format!(
                "\nThe microphone may still be allowed. To take it back: mixyard consent revoke {}",
                quoted(node_name(device))
            );
            permit(&config, Source, device, &mut in_use, undo)?;
        } else {
            let name = quoted(node_name(device));
            ui.say(&format!("Not used. Later: mixyard consent grant {name}"))?;
        }
    }
    let phones = quoted(phones);
    if ui.yes("\nMay Mixyard play through the headphones? It starts very quietly.")? {
        let undo =
            format!("\nThe headphones may still play. To stop them: mixyard disarm {phones}");
        permit(&config, Target, headphones, &mut in_use, undo)?;
        ui.say(
            "\nIn your sound settings, send a music player to \"Mixyard music\" and play \
             something.",
        )?;
        let mut db = START_DB;
        while let Some(answer) = ui.ask(&format!(
            "Music at {db} dB: + louder, - quieter, Enter done:"
        ))? {
            db = match answer.as_str() {
                "" => break,
                "+" => (db + STEP_DB).min(0),
                "-" => (db - STEP_DB).max(-60),
                _ => continue,
            };
            let level = ["music", "monitor", &db.to_string()].map(Into::into);
            engine::set(&level, &mut std::io::sink()).map_err(|e| e.and(&in_use))?;
        }
    } else {
        ui.say(&format!("Not used. Later: mixyard arm {phones}"))?;
    }

    let port = match status.config.http_settings.port {
        0 => 6498, // a daemon from before it said so
        port => port,
    };
    ui.say(&format!(
        "\nDone. In a call or recording app, choose \"Mixyard stream-mic\" as the microphone.\n\
         Levels, mutes and more: http://127.0.0.1:{port}/\n\n\
         After a restart Mixyard waits until you allow your devices again:\n  \
         mixyard apply --reviewed"
    ))?;
    if let Some(device) = microphone {
        let name = quoted(node_name(device));
        ui.say(&format!("  mixyard consent grant {name}"))?;
    }
    ui.say(&format!(
        "  mixyard arm {phones}\nSilence at once: mixyard disarm {phones}"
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
        let offered: Vec<_> = choices(&devices).into_iter().map(node_name).collect();
        assert_eq!(offered, ["one"]);
    }

    #[test]
    fn a_name_neither_acts_on_the_terminal_nor_on_the_shell() {
        assert_eq!(printable("a\u{1b}[2Jb\n\u{9b}c"), "a?[2Jb??c");
        assert_eq!(
            quoted("alsa_input.usb-Mic_1-00.x"),
            "alsa_input.usb-Mic_1-00.x"
        );
        assert_eq!(quoted("My mic's $(x)"), r"-- 'My mic'\''s $(x)'");
        assert_eq!(quoted("-x"), "-- '-x'");
    }

    #[test]
    fn only_a_clear_yes_is_one_and_a_wrong_number_is_asked_again() {
        let mut output = Vec::new();
        let mut input: &[u8] = b"\nn\nj\nyes please\n Y \nyes\n7\n\xff\n\n2\n0\n";
        let mut ui = Dialog {
            input: &mut input,
            output: &mut output,
        };
        let answers: Vec<bool> = (0..6).map(|_| ui.yes("?").unwrap()).collect();
        assert_eq!(answers, [false, false, false, false, true, true]);
        let (a, b) = (PhysicalDevice::default(), PhysicalDevice::default());
        let devices = [&a, &b];
        let chosen = ui.choose("", &devices, false).unwrap().unwrap();
        assert!(std::ptr::eq(chosen, &b));
        assert!(ui.choose("", &devices, true).unwrap().is_none());
        // The input has ended.
        assert!(!ui.yes("?").unwrap());
        assert_eq!(
            ui.choose("", &devices, true).unwrap_err().code,
            "setup-cancelled"
        );
    }
}
