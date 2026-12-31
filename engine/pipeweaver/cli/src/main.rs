//! `mixyard`: Mixyard's command line. Offline commands check, plan and explain
//! routing setups and keep the local profile store; engine commands bring the
//! running `mixyard-daemon` to the desired profile and change it live.
//!
//! Results are one JSON object on stdout; errors one JSON object on stderr.
//! Help is plain text.

mod apps;
mod daemon;
mod effects;
mod engine;
mod mapping;
mod offline;
mod reconcile;
mod setup;
mod status;

use offline::{CliError, write_json};
use std::{
    env,
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};

pub const USAGE: &str = "\
Usage:
  mixyard setup
  mixyard validate CONFIG.json
  mixyard plan|inspect|explain CONFIG.json INVENTORY.json
  mixyard plan-media CONFIG.json INVENTORY.json REQUEST.json
  mixyard profiles [--store DIRECTORY] COMMAND ...
  mixyard apply [--store DIRECTORY] [--dry-run] [--reviewed] [CONFIG.json]
  mixyard status [--store DIRECTORY]
  mixyard set [--store DIRECTORY] SOURCE MIX DB
  mixyard mute|unmute [--store DIRECTORY] SOURCE MIX
  mixyard mute|unmute [--store DIRECTORY] OUTPUT
  mixyard consent grant|revoke DEVICE
  mixyard arm|disarm DEVICE
  mixyard resume [DEVICE ...]
  mixyard at-start DEVICE on|off
  mixyard effects [presets]
  mixyard effects show|on|off|remove CHANNEL
  mixyard effects preset CHANNEL PRESET
  mixyard effects set CHANNEL PARAMETER VALUE [PARAMETER VALUE ...]
  mixyard effects levels CHANNEL [SECONDS]
  mixyard apps
  mixyard apps route APPLICATION CHANNEL
  mixyard apps release APPLICATION [plays|records]
  mixyard keep-level OUTPUT on|off
  mixyard media-keys OUTPUT off|heard|primary APPLICATION
  mixyard stop

Start with `setup`: it asks for your microphone and headphones, sets up two
mixes and asks before it uses either.

Offline commands read JSON files and need no daemon. Profiles: list, show,
save REV NAME CONFIG [ID], rename REV ID NAME, draft REV CONFIG, load REV ID,
undo REV, preview CONFIG INVENTORY, preview-profile ID INVENTORY,
preview-undo INVENTORY.

Engine commands talk to the running mixyard-daemon over its private local
socket. The profile store's draft is the desired state: `apply CONFIG.json`
makes the config the draft and the engine's state (`apply` alone re-applies
the draft); `set` (send level in dB), `mute` and `unmute` change the draft and
the engine together; `status` compares the engine with the draft. `apply`
needs --reviewed when the profile routes a microphone or feeds a recording
input. DEVICE is a PipeWire node id or node.name.

After a restart `resume` attaches and allows the devices you used before, and
changes nothing else (`apply` would put your levels back to the draft's). With
`at-start DEVICE on` Mixyard does that by itself at every start, for a device
it recognises for certain: outputs have it on from the first `arm`, microphones
only when you switch it on. `consent revoke` and `disarm` end it.

`effects` changes what a source or output (CHANNEL) sounds like, at once:
`effects presets` lists ready-made settings and every parameter, `effects
levels` what the effects measure while you speak or stay silent. Effects are
the engine's own: `apply` and `status` leave them alone.

`apps route` sends an application to a virtual source it plays into, or a
virtual output it records from, now and every time it runs; `apps release`
takes that back. An output keeps its level when a program such as a call app
changes it, unless `keep-level` is off.

`media-keys` lets the play and skip buttons on an output's headset or speaker
act on the players heard there, or on one application (PROCESS/NAME), instead
of on what the desktop takes for the current player. A player that is heard on
several outputs pauses on all of them.

Exit codes: 0 done (a status or plan may still report problems), 2 usage,
3 invalid input or policy, 4 I/O or no daemon, 5 profile store conflict,
6 the engine refused a change or differs from the desired draft.";

fn run(args: &[OsString], output: &mut impl Write) -> Result<(), CliError> {
    let Some(command) = args.first() else {
        return Err(CliError::new("usage", USAGE, 2));
    };
    if command == "--help" || command == "-h" {
        if args.len() != 1 {
            return Err(CliError::new("usage", USAGE, 2));
        }
        return writeln!(output, "{USAGE}").map_err(CliError::io);
    }
    let name = command.to_str().unwrap_or("");
    if name == "profiles" || offline::COMMANDS.contains(&name) {
        return offline::run(args, output);
    }
    if name == "setup" {
        if args.len() != 1 {
            return Err(CliError::new("usage", USAGE, 2));
        }
        return setup::run(&mut io::stdin().lock(), output);
    }
    if name == "apps" {
        return apps::run(&args[1..], output);
    }
    if name == "keep-level" {
        return apps::keep_level(&args[1..], output);
    }
    if name == "media-keys" {
        return apps::media_keys(&args[1..], output);
    }
    if name == "effects" {
        return effects::run(&args[1..], output);
    }
    if engine::COMMANDS.contains(&name) {
        return engine::run(args, output);
    }
    Err(CliError::new(
        "usage",
        format!("Unknown command {:?}.\n{USAGE}", command.to_string_lossy()),
        2,
    ))
}

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match run(&args, &mut io::stdout().lock()) {
        Ok(()) => ExitCode::SUCCESS,
        // `setup` talks to a person.
        Err(error) if args.first().is_some_and(|a| a == "setup") => {
            eprintln!("\n{}", error.message);
            ExitCode::from(error.exit_code)
        }
        Err(error) => {
            // If stderr itself fails there is no further channel to report it;
            // still keep the classified exit code.
            if write_json(&mut io::stderr().lock(), &error).is_err() {
                return ExitCode::from(4);
            }
            ExitCode::from(error.exit_code)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_commands_are_usage_errors_naming_the_command() {
        let mut output = Vec::new();
        let error = run(&["frobnicate".into()], &mut output).unwrap_err();
        assert_eq!(error.code, "usage");
        assert_eq!(error.exit_code, 2);
        assert!(
            error
                .message
                .starts_with("Unknown command \"frobnicate\".\nUsage:")
        );
        assert!(output.is_empty());
    }

    #[test]
    fn argument_errors_precede_file_and_daemon_access() {
        for args in [
            vec![],
            vec!["validate"],
            vec!["plan", "absent.json"],
            vec!["set", "voice", "stream"],
            vec!["set", "voice", "stream", "loud"],
            vec!["set", "voice", "stream", "13"],
            vec!["mute"],
            vec!["consent", "allow", "mic"],
            vec!["arm"],
            vec!["at-start", "mic"],
            vec!["at-start", "mic", "maybe"],
            vec!["stop", "now"],
            vec!["setup", "now"],
            vec!["apply", "a.json", "b.json"],
        ] {
            let args: Vec<OsString> = args.into_iter().map(OsString::from).collect();
            let mut output = Vec::new();
            let error = run(&args, &mut output).unwrap_err();
            assert_eq!(error.code, "usage", "{args:?}: {}", error.message);
            assert_eq!(error.exit_code, 2);
            assert!(output.is_empty());
        }
    }
}
