//! `mixyard apps`: send an application to a channel, now and every time it runs, and take that
//! back. Like effects, routes belong to the engine's own profile: `apply` leaves them alone. So does
//! what the play and skip buttons of an output's devices act on (`mixyard media-keys`).

use crate::daemon::Engine;
use crate::engine::{not_reachable, rejected, text, transport, usage};
use crate::offline::{CliError, write_json};
use pipeweaver_ipc::commands::{APICommand, DaemonStatus};
use pipeweaver_profile::MediaKeys;
use pipeweaver_shared::{AppDefinition, DeviceType};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Write;
use ulid::Ulid;

/// What an application does with sound: it plays into a virtual source, or records a virtual
/// target. The engine calls the two sides `Source` and `Target`.
fn doing(side: DeviceType) -> &'static str {
    match side {
        DeviceType::Source => "plays",
        DeviceType::Target => "records",
    }
}

/// One application on one side: its streams now, and its route.
struct App {
    side: DeviceType,
    process: String,
    name: String,
    /// Where each running stream goes, by channel; `None` is a device outside Mixyard.
    streams: Vec<Option<Ulid>>,
    /// Its program forbids to move one of them.
    dont_move: bool,
    route: Option<Ulid>,
}

fn apps(status: &DaemonStatus) -> Vec<App> {
    let mut found = BTreeMap::new();
    let mut entry = |side: DeviceType, process: &String, name: &String| -> (bool, String, String) {
        let key = (side == DeviceType::Target, process.clone(), name.clone());
        found.entry(key.clone()).or_insert_with(|| App {
            side,
            process: process.clone(),
            name: name.clone(),
            streams: vec![],
            dont_move: false,
            route: None,
        });
        key
    };
    let mut streams = vec![];
    let mut routes = vec![];
    for side in [DeviceType::Source, DeviceType::Target] {
        for (process, names) in &status.audio.applications[side] {
            for (name, nodes) in names {
                let key = entry(side, process, name);
                streams.push((
                    key,
                    nodes.iter().map(|node| node.target_id).collect::<Vec<_>>(),
                    nodes.iter().any(|node| node.dont_move),
                ));
            }
        }
        for (process, names) in &status.audio.profile.application_routes[side] {
            for (name, target) in names {
                routes.push((entry(side, process, name), *target));
            }
        }
    }
    for (key, targets, dont_move) in streams {
        if let Some(app) = found.get_mut(&key) {
            app.dont_move = dont_move;
            app.streams = targets;
        }
    }
    for (key, target) in routes {
        if let Some(app) = found.get_mut(&key) {
            app.route = Some(target);
        }
    }
    found.into_values().collect()
}

/// The virtual sources and targets, which applications can be sent to.
fn channels(status: &DaemonStatus) -> Vec<(DeviceType, Ulid, &str)> {
    let devices = &status.audio.profile.devices;
    let sources = (devices.sources.virtual_devices.iter())
        .map(|d| (DeviceType::Source, d.description.id, &*d.description.name));
    let targets = (devices.targets.virtual_devices.iter())
        .map(|d| (DeviceType::Target, d.description.id, &*d.description.name));
    sources.chain(targets).collect()
}

/// Applications with a route that their programs do not let Mixyard follow, by name.
pub fn unmoved(status: &DaemonStatus) -> Vec<String> {
    (apps(status).into_iter())
        .filter(|app| app.dont_move && app.route.is_some())
        .map(|app| app.name)
        .collect()
}

fn describe(app: &App, status: &DaemonStatus) -> Value {
    let name = |id: Ulid| {
        (channels(status).iter())
            .find(|(_, channel, _)| *channel == id)
            .map(|(_, _, name)| name.to_string())
    };
    json!({
        "application": app.name,
        "process": app.process,
        "does": doing(app.side),
        "route": app.route.and_then(name),
        "refusesToMove": app.dont_move,
        "streams": app.streams.iter().map(|to| json!({"channel": to.and_then(name)})).collect::<Vec<_>>(),
    })
}

/// The application called `wanted` on `side`, or on the only side it has: by PROCESS/NAME, else by
/// its name, else by its process. Of several, `routed` takes the one that has a route.
fn find<'a>(
    apps: &'a [App],
    wanted: &str,
    side: Option<DeviceType>,
    routed: bool,
) -> Result<&'a App, CliError> {
    let same = |a: &str| a.eq_ignore_ascii_case(wanted);
    let on_side: Vec<_> = (apps.iter())
        .filter(|app| side.is_none_or(|side| app.side == side))
        .collect();
    let called = |by: &dyn Fn(&App) -> bool| -> Vec<&App> {
        on_side.iter().copied().filter(|app| by(app)).collect()
    };
    let mut found = called(&|app| same(&format!("{}/{}", app.process, app.name)));
    if found.is_empty() {
        found = called(&|app| same(&app.name));
    }
    if found.is_empty() {
        found = called(&|app| same(&app.process));
    }
    if routed && found.iter().any(|app| app.route.is_some()) {
        found.retain(|app| app.route.is_some());
    }
    let list = |apps: &[&App]| {
        (apps.iter())
            .map(|app| format!("\"{}/{}\" ({})", app.process, app.name, doing(app.side)))
            .collect::<Vec<_>>()
            .join(", ")
    };
    match found.as_slice() {
        [app] => Ok(app),
        [] => {
            let all: Vec<_> = apps.iter().collect();
            Err(CliError::new(
                "no-such-application",
                format!(
                    "Mixyard sees no application {wanted:?} that does this. It must be playing or \
                     recording once. There are: {}",
                    if all.is_empty() {
                        "none".into()
                    } else {
                        list(&all)
                    }
                ),
                3,
            ))
        }
        several => Err(CliError::new(
            "ambiguous-application",
            format!(
                "{wanted:?} fits several; name one as PROCESS/NAME: {}",
                list(several)
            ),
            3,
        )),
    }
}

pub fn run(args: &[OsString], output: &mut impl Write) -> Result<(), CliError> {
    let args = args.iter().map(text).collect::<Result<Vec<_>, _>>()?;
    let side = match args.as_slice() {
        [] | ["route", _, _] | ["release", _] => None,
        ["release", _, "plays"] => Some(DeviceType::Source),
        ["release", _, "records"] => Some(DeviceType::Target),
        _ => return Err(usage()),
    };
    let mut engine = Engine::connect().map_err(not_reachable)?;
    let status = engine.status().map_err(transport)?;
    let known = apps(&status);
    let command = match args.as_slice() {
        ["route", app, channel] => {
            let mut fits = (channels(&status).into_iter()).filter(|(.., name)| name == channel);
            let Some((side, id, _)) = fits.next() else {
                let names: Vec<_> = channels(&status).iter().map(|(.., name)| *name).collect();
                return Err(CliError::new(
                    "no-such-channel",
                    format!(
                        "There is no virtual source or output {channel:?} to send an application \
                         to; there are: {}",
                        names.join(", ")
                    ),
                    3,
                ));
            };
            let app = find(&known, app, Some(side), false)?;
            Some(APICommand::SetApplicationRoute(definition(app), id))
        }
        ["release", app, ..] => Some(APICommand::ClearApplicationRoute(definition(find(
            &known, app, side, true,
        )?))),
        _ => None,
    };
    let status = match command {
        Some(command) => {
            engine.run(command).map_err(transport)?.map_err(rejected)?;
            // The streams' new places arrive from PipeWire a moment later.
            std::thread::sleep(std::time::Duration::from_millis(300));
            engine.status().map_err(transport)?
        }
        None => status,
    };
    let list: Vec<_> = apps(&status)
        .iter()
        .map(|app| describe(app, &status))
        .collect();
    write_json(
        output,
        &json!({"schemaVersion": 1, "mode": "applications", "applications": list}),
    )
}

fn definition(app: &App) -> AppDefinition {
    AppDefinition {
        device_type: app.side,
        process: app.process.clone(),
        name: app.name.clone(),
    }
}

/// `keep-level OUTPUT on|off`
pub fn keep_level(args: &[OsString], output: &mut impl Write) -> Result<(), CliError> {
    let args = args.iter().map(text).collect::<Result<Vec<_>, _>>()?;
    let (name, keep) = match args.as_slice() {
        [name, "on"] => (*name, true),
        [name, "off"] => (*name, false),
        _ => return Err(usage()),
    };
    let mut engine = Engine::connect().map_err(not_reachable)?;
    let status = engine.status().map_err(transport)?;
    let id = (channels(&status).iter())
        .find(|(side, _, channel)| *side == DeviceType::Target && *channel == name)
        .map(|(_, id, _)| *id)
        .ok_or_else(|| {
            CliError::new(
                "no-such-output",
                format!("There is no virtual output {name:?}, which programs can record from"),
                3,
            )
        })?;
    (engine.run(APICommand::SetTargetKeepLevel(id, keep)))
        .map_err(transport)?
        .map_err(rejected)?;
    write_json(
        output,
        &json!({"schemaVersion": 1, "mode": "keep-level", "output": name, "keepsLevel": keep}),
    )
}

/// `media-keys OUTPUT off|heard|primary APPLICATION`
pub fn media_keys(args: &[OsString], output: &mut impl Write) -> Result<(), CliError> {
    let args = args.iter().map(text).collect::<Result<Vec<_>, _>>()?;
    let (name, application) = match args.as_slice() {
        [name, "off" | "heard"] => (*name, None),
        [name, "primary", application] => (*name, Some(*application)),
        _ => return Err(usage()),
    };
    let mut engine = Engine::connect().map_err(not_reachable)?;
    let status = engine.status().map_err(transport)?;
    let outputs = &status.audio.profile.devices.targets.physical_devices;
    let fits = |output: &&pipeweaver_profile::PhysicalTargetDevice| output.description.name == name;
    let id = match outputs.iter().find(fits) {
        Some(output) => output.description.id,
        None => {
            let names: Vec<_> = outputs.iter().map(|o| &*o.description.name).collect();
            return Err(CliError::new(
                "no-such-output",
                format!(
                    "There is no output {name:?} for a device with buttons; there are: {}",
                    names.join(", ")
                ),
                3,
            ));
        }
    };
    let keys = match application {
        Some(application) => primary(&apps(&status), application)?,
        None if args[1] == "heard" => MediaKeys::Heard,
        None => MediaKeys::Off,
    };
    let on = keys != MediaKeys::Off;
    (engine.run(APICommand::SetTargetMediaKeys(id, keys)))
        .map_err(transport)?
        .map_err(rejected)?;
    if on {
        // The daemon looks for the buttons and the players now.
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    let status = engine.status().map_err(transport)?;
    let report = (crate::status::media_keys(&status).into_iter()).find(|r| r.output == name);
    write_json(
        output,
        &json!({"schemaVersion": 1, "mode": "media-keys", "output": name, "on": on, "state": report}),
    )
}

/// The application called `wanted`, or one that Mixyard does not see now by PROCESS/NAME.
fn primary(apps: &[App], wanted: &str) -> Result<MediaKeys, CliError> {
    let (process, name) = match find(apps, wanted, Some(DeviceType::Source), false) {
        Ok(app) => (app.process.clone(), app.name.clone()),
        Err(error) => match wanted.split_once('/') {
            Some((process, name))
                if error.code == "no-such-application"
                    && !process.is_empty()
                    && !name.is_empty() =>
            {
                (process.into(), name.into())
            }
            _ => return Err(error),
        },
    };
    Ok(MediaKeys::Primary { process, name })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(side: DeviceType, process: &str, name: &str) -> App {
        App {
            side,
            process: process.into(),
            name: name.into(),
            streams: vec![],
            dont_move: false,
            route: None,
        }
    }

    #[test]
    fn an_application_is_found_by_name_or_process_on_the_side_that_is_meant() {
        let apps = [
            app(DeviceType::Source, "discord", "Discord"),
            app(DeviceType::Target, "discord", "WEBRTC VoiceEngine"),
            app(DeviceType::Source, "firefox", "Firefox"),
        ];
        let find = |wanted: &str, side| find(&apps, wanted, side, false);
        assert_eq!(find("FIREFOX", None).unwrap().process, "firefox");
        // A name counts before a process.
        assert_eq!(find("discord", None).unwrap().name, "Discord");
        let records = find("discord", Some(DeviceType::Target)).unwrap();
        assert_eq!(records.name, "WEBRTC VoiceEngine");
        let missing = find("firefox", Some(DeviceType::Target)).err().unwrap();
        assert!(
            missing.message.contains("\"discord/Discord\" (plays)"),
            "{}",
            missing.message
        );
    }

    #[test]
    fn programs_that_share_a_name_are_told_apart() {
        let mut apps = [
            app(DeviceType::Source, "Discord", "Chromium"),
            app(DeviceType::Source, "Discord", "WEBRTC VoiceEngine"),
            app(DeviceType::Source, "slack", "Chromium"),
        ];
        for wanted in ["Discord", "Chromium"] {
            let error = find(&apps, wanted, None, false).err().unwrap();
            assert_eq!(error.code, "ambiguous-application");
            assert!(error.message.contains("\"Discord/Chromium\" (plays)"));
        }
        let found = find(&apps, "discord/chromium", None, false).unwrap();
        assert_eq!((&*found.process, &*found.name), ("Discord", "Chromium"));
        // Only one of them has a route to take back.
        apps[2].route = Some(Ulid::nil());
        let found = find(&apps, "Chromium", None, true).unwrap();
        assert_eq!(found.process, "slack");
    }

    #[test]
    fn a_primary_application_need_not_run() {
        let apps = [
            app(DeviceType::Source, "firefox", "Firefox"),
            app(DeviceType::Target, "obs", "OBS"),
        ];
        let is = |wanted: &str| match primary(&apps, wanted) {
            Ok(MediaKeys::Primary { process, name }) => format!("{process}/{name}"),
            Ok(other) => panic!("{other:?}"),
            Err(error) => error.code.to_string(),
        };
        assert_eq!(is("firefox"), "firefox/Firefox");
        assert_eq!(is("FIREFOX/firefox"), "firefox/Firefox");
        assert_eq!(is("spotify/Spotify"), "spotify/Spotify");
        // It records, so no button acts on it; and a name alone could be anything.
        assert_eq!(is("obs"), "no-such-application");
        assert_eq!(is("spotify/"), "no-such-application");
    }

    #[test]
    fn wrong_arguments_are_usage_errors_before_the_engine_is_asked() {
        for args in [
            &["route", "obs"][..],
            &["release", "obs", "both"],
            &["move", "a", "b"],
        ] {
            let args: Vec<OsString> = args.iter().map(OsString::from).collect();
            assert_eq!(run(&args, &mut Vec::new()).unwrap_err().code, "usage");
        }
        assert_eq!(
            keep_level(&["call".into()], &mut Vec::new())
                .unwrap_err()
                .code,
            "usage"
        );
        for args in [&["Phones"][..], &["Phones", "on"], &["Phones", "primary"]] {
            let args: Vec<OsString> = args.iter().map(OsString::from).collect();
            assert_eq!(
                media_keys(&args, &mut Vec::new()).unwrap_err().code,
                "usage"
            );
        }
    }
}
