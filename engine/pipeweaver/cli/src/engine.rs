//! The commands that drive the running engine: apply, status, set, mute and
//! unmute, stop, consent and arm.
//!
//! The profile store's draft is the one desired state. `apply` makes it (or a
//! new config, which becomes the draft) the engine's state; `set`, `mute` and
//! `unmute` change the draft and then that one send or output in the engine.
//! The engine's own profile is the applied state: changes made in the web UI
//! change only it, so `status` shows them as differences and the next `apply`
//! replaces them.

use crate::daemon::{Engine, Unavailable};
use crate::mapping::{self, Desired, db_to_gain};
use crate::offline::{CliError, read_json, write_json};
use crate::reconcile::{self, Step};
use crate::status;
use mixyard::Config;
use mixyard::profiles::{self, Edit, Snapshot, Store};
use pipeweaver_ipc::commands::{APICommand, DaemonStatus};
use pipeweaver_ipc::socket_path::STOP_ERROR;
use pipeweaver_profile::{MAX_SEND_DB, MIN_SEND_DB};
use pipeweaver_shared::DeviceType;
use serde_json::json;
use std::ffi::OsString;
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Passes `apply` makes at most for `desired`. Three usually suffice (create, wire,
/// clean up); near the engine's mix limit each new output takes two more (it is created
/// with a mix of its own, which goes once it plays its desired mix). `apply` also stops
/// as soon as a pass would repeat the one before.
fn max_passes(desired: &Desired) -> usize {
    2 * (desired.mixes.len() + desired.sources.len() + desired.targets.len()) + 8
}
/// The daemon's own deadline for stopping is 35 s.
const STOP_WAIT: Duration = Duration::from_secs(40);

pub const COMMANDS: [&str; 9] = [
    "apply", "status", "set", "mute", "unmute", "stop", "consent", "arm", "disarm",
];

fn usage() -> CliError {
    CliError::new("usage", crate::USAGE, 2)
}

fn not_reachable(error: Unavailable) -> CliError {
    CliError::new(
        if matches!(error, Unavailable::NotRunning(_)) {
            "daemon-not-running"
        } else {
            "daemon-unreachable"
        },
        error.message(),
        4,
    )
}

fn lock_failed(error: anyhow::Error) -> CliError {
    CliError::new("lock-failed", format!("{error:#}"), 4)
}

fn transport(error: anyhow::Error) -> CliError {
    CliError::new("daemon-unreachable", format!("{error:#}"), 4)
}

/// A transport error after the draft was saved: the engine's state is not known.
fn saved_but_unknown(mut error: CliError, revision: u64) -> CliError {
    error.message = format!(
        "Desired revision {revision} is saved, but the engine's state is unknown: {}. \
         `mixyard status` shows it once the daemon answers.",
        error.message
    );
    error
}

/// The report could not be written after the draft was saved and `steps` engine steps ran.
fn report_lost(mut error: CliError, revision: u64, steps: usize) -> CliError {
    error.message = format!(
        "Desired revision {revision} is saved and {steps} engine step(s) ran, but the report \
         could not be written: {}",
        error.message
    );
    error
}

fn rejected(message: String) -> CliError {
    CliError::new("engine-rejected", message, 6)
}

fn text(arg: &OsString) -> Result<&str, CliError> {
    arg.to_str()
        .ok_or_else(|| CliError::new("usage", "Arguments must be UTF-8", 2))
}

/// Options before the positional arguments: `--store DIR` and the given flags.
struct Options {
    store: Option<PathBuf>,
    flags: Vec<&'static str>,
    positional: Vec<OsString>,
}

fn options(args: &[OsString], flags: &[&'static str]) -> Result<Options, CliError> {
    let mut out = Options {
        store: None,
        flags: vec![],
        positional: vec![],
    };
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "--" {
            // Everything after `--` is positional, so ids that start with `-` work.
            out.positional.extend(rest.cloned());
            break;
        } else if arg == "--store" {
            let dir = rest.next().ok_or_else(usage)?;
            if out.store.replace(PathBuf::from(dir)).is_some() {
                return Err(usage());
            }
        } else if let Some(flag) = flags.iter().find(|f| arg == **f) {
            if out.flags.contains(flag) {
                return Err(usage());
            }
            out.flags.push(flag);
        } else if arg.to_str().is_some_and(|a| a.starts_with("--")) {
            return Err(usage());
        } else {
            out.positional.push(arg.clone());
        }
    }
    Ok(out)
}

/// `args` without a `--` at position `at`, which only marks the end of options.
fn without_double_dash(args: &[OsString], at: usize) -> Vec<OsString> {
    let mut args = args.to_vec();
    if args.get(at).is_some_and(|a| a == "--") {
        args.remove(at);
    }
    args
}

fn store_directory(path: Option<PathBuf>) -> Result<PathBuf, CliError> {
    Ok(match path {
        Some(p) => p,
        None => profiles::default_directory()?,
    })
}

fn open_store(path: Option<PathBuf>) -> Result<Store, CliError> {
    Ok(Store::new(store_directory(path)?)?)
}

fn removes_strips_or_mixes(plan: &reconcile::Plan) -> bool {
    plan.steps.iter().any(|s| {
        matches!(
            s.command,
            APICommand::RemoveNode(_) | APICommand::DeleteMix(_)
        )
    })
}

/// Keep the engine's layout as a file the daemon can load, in `<store>-replaced`: the store's own
/// directory may hold nothing but its data.
fn back_up_layout(store: &Path, status: &DaemonStatus) -> std::io::Result<PathBuf> {
    let store = std::path::absolute(store)?;
    let mut name = store.file_name().ok_or(ErrorKind::InvalidInput)?.to_owned();
    name.push("-replaced");
    let directory = store.with_file_name(name);
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&directory)?;
    let layout = serde_json::to_vec_pretty(&status.audio.profile)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |t| t.as_secs());
    let mut name = format!("engine-layout-{now}.json");
    for n in 1.. {
        let path = directory.join(&name);
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path);
        match file {
            Ok(mut file) => {
                file.write_all(&layout)?;
                file.sync_all()?;
                return Ok(path);
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists && n < 100 => {
                name = format!("engine-layout-{now}-{n}.json");
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

fn map(config: &Config) -> Result<Desired, CliError> {
    mapping::desired(config).map_err(|e| CliError::new(e.code, e.message, 3))
}

fn draft(snapshot: &Snapshot) -> Result<&Config, CliError> {
    snapshot.draft.as_ref().ok_or_else(|| {
        CliError::new(
            "no-desired-state",
            "The profile store has no draft yet: run `mixyard apply CONFIG.json` first",
            3,
        )
    })
}

pub fn run(args: &[OsString], output: &mut impl Write) -> Result<(), CliError> {
    let command = text(&args[0])?;
    let rest = &args[1..];
    match command {
        "apply" => apply(rest, output),
        "status" => status(rest, output),
        "set" => set(rest, output),
        "mute" | "unmute" => mute(rest, command == "mute", output),
        "stop" => stop(rest, output),
        "consent" => consent(rest, output),
        "arm" | "disarm" => arm(rest, command == "arm", output),
        _ => Err(usage()),
    }
}

/// `apply [--store DIR] [--dry-run] [--reviewed] [CONFIG.json]`
fn apply(args: &[OsString], output: &mut impl Write) -> Result<(), CliError> {
    let opts = options(args, &["--dry-run", "--reviewed"])?;
    if opts.positional.len() > 1 {
        return Err(usage());
    }
    let dry_run = opts.flags.contains(&"--dry-run");
    let directory = store_directory(opts.store)?;
    let store = Store::new(&directory)?;
    let file: Option<Config> = opts
        .positional
        .first()
        .map(|path| read_json(Path::new(path)))
        .transpose()?;

    let mut engine = Engine::connect().map_err(not_reachable)?;
    // One snapshot, read under the lock, is mapped, reviewed and applied: another
    // `mixyard` or `mixyard profiles` cannot swap the draft between the review and the run.
    let _lock = (!dry_run)
        .then(|| engine.lock().map_err(lock_failed))
        .transpose()?;
    let snapshot = store.read()?;
    let config: Config = match &file {
        Some(config) => config.clone(),
        None => draft(&snapshot)?.clone(),
    };
    let desired = map(&config)?;
    let sensitive = profiles::sensitive_paths(&config);

    if !dry_run && !sensitive.is_empty() && !opts.flags.contains(&"--reviewed") {
        return Err(CliError::new(
            "review-required",
            format!(
                "This profile routes a microphone to an output or feeds a recording input \
                 ({} path(s)); review them with `mixyard profiles preview` and run apply again \
                 with --reviewed. Nothing was changed. Paths: {}",
                sensitive.len(),
                serde_json::to_string(&sensitive).map_err(CliError::io)?
            ),
            3,
        ));
    }

    if dry_run {
        let status = engine.status().map_err(transport)?;
        let plan = reconcile::plan(&desired, &status);
        let more = !plan.waiting.is_empty()
            || plan.steps.iter().any(|s| {
                matches!(
                    s.command,
                    APICommand::CreateMix(_) | APICommand::CreateNode(..)
                )
            });
        return write_json(
            output,
            &json!({
                "schemaVersion": 1, "mode": "engine-apply", "dryRun": true,
                "steps": plan.steps, "blocked": plan.blocked, "waiting": plan.waiting,
                // Objects created by these steps get their sends and devices in a later pass.
                "laterPassesNeeded": more,
                "sensitivePaths": sensitive, "notes": desired.notes,
            }),
        );
    }
    // The config becomes the desired draft before the engine changes.
    let (store_revision, desired) = match file {
        Some(config) => {
            let changed = store.edit(snapshot.store_revision, Edit::Draft(config))?;
            let stored = map(draft(&changed)?)?;
            (changed.store_revision, stored)
        }
        None => (snapshot.store_revision, desired),
    };

    let mut done: Vec<Step> = Vec::new();
    // The engine as apply found it, saved before the first pass that removes something: that
    // can be a later one (a mix goes once no output plays it), when sends are gone already.
    let mut found = None;
    let mut backup = None;
    let mut last = None;
    let mut previous: Option<Vec<(String, String, String)>> = None;
    for _ in 0..max_passes(&desired) {
        let status = engine
            .status()
            .map_err(|e| saved_but_unknown(transport(e), desired.revision))?;
        let plan = reconcile::plan(&desired, &status);
        if plan.steps.is_empty() {
            // Nothing to run but something still waits (no room, say): the engine differs.
            if plan.waiting.is_empty() {
                last = Some(status);
            }
            break;
        }
        // The same steps again: the engine did not move (it holds no room, say).
        let this: Vec<_> = plan
            .steps
            .iter()
            .map(|s| (s.action.to_string(), s.subject.clone(), s.detail.clone()))
            .collect();
        if previous.as_ref() == Some(&this) {
            break;
        }
        previous = Some(this);
        let found = found.get_or_insert(status);
        if backup.is_none() && removes_strips_or_mixes(&plan) {
            let saved = back_up_layout(&directory, found).map_err(|e| {
                CliError::new(
                    "backup-failed",
                    format!(
                        "The engine holds strips or mixes this profile removes, and its layout \
                         could not be saved next to {} first: {e}. Nothing was removed; {} \
                         earlier step(s) were applied; desired revision {} is saved.",
                        directory.display(),
                        done.len(),
                        desired.revision
                    ),
                    4,
                )
            })?;
            backup = Some(saved);
        }
        for step in plan.steps {
            let result = engine
                .run(step.command.clone())
                .map_err(|e| saved_but_unknown(transport(e), desired.revision))?;
            match result {
                Ok(_) => done.push(step),
                Err(message) => {
                    return Err(rejected(format!(
                        "The engine refused {} {} ({}): {message}. {} earlier step(s) were \
                         applied; desired revision {} is saved; `mixyard status` shows the rest.{}",
                        step.action,
                        step.subject,
                        step.detail,
                        done.len(),
                        desired.revision,
                        backup.as_ref().map_or(String::new(), |p| format!(
                            " The layout before is saved in {}.",
                            p.display()
                        ))
                    )));
                }
            }
        }
    }
    let Some(status) = last else {
        return Err(CliError::new(
            "engine-differs",
            format!(
                "The engine still differs from desired revision {}; `mixyard status` shows \
                 the differences.",
                desired.revision
            ),
            6,
        ));
    };
    let report = status::report(Some(&desired), &status);
    let steps = done.len();
    write_json(
        output,
        &json!({
            "schemaVersion": 1, "mode": "engine-apply", "dryRun": false,
            "desiredRevision": desired.revision, "storeRevision": store_revision,
            "steps": done, "blocked": report.blocked,
            "replacedLayoutSavedAs": backup,
            "matchesDesired": report.matches_desired, "audioApplied": report.audio_applied,
            "devices": report.devices, "warnings": report.warnings, "notes": report.notes,
        }),
    )
    .map_err(|e| report_lost(e, desired.revision, steps))
}

/// `status [--store DIR]`
fn status(args: &[OsString], output: &mut impl Write) -> Result<(), CliError> {
    let opts = options(args, &[])?;
    if !opts.positional.is_empty() {
        return Err(usage());
    }
    let store = open_store(opts.store)?;
    let snapshot = store.read()?;
    // A draft the engine cannot hold is reported, not an error: the daemon's state still is.
    let (desired, desired_error) = match snapshot.draft.as_ref().map(map).transpose() {
        Ok(d) => (d, None),
        Err(e) => (None, Some(json!({"code": e.code, "message": e.message}))),
    };
    let mut report = match Engine::connect() {
        Err(e) => {
            status::Report::unreachable(e.reason(), e.message().to_string(), desired.as_ref())
        }
        Ok(mut engine) => match engine.status() {
            Ok(status) => status::report(desired.as_ref(), &status),
            Err(e) => {
                status::Report::unreachable("unreachable", format!("{e:#}"), desired.as_ref())
            }
        },
    };
    report.desired_error = desired_error;
    write_json(output, &report)
}

/// What a live change is, in reconcile's terms: the steps it may take.
struct Change {
    subject: String,
    actions: &'static [&'static str],
}

/// Change the draft with `edit` and bring the engine to it with the steps of `change`
/// only. If the engine differs from the new draft anywhere else (a strip of another
/// kind, an output on another mix, a send changed elsewhere), nothing is saved or
/// sent: `mixyard apply` brings the engine back first.
fn live_change(
    store: &Store,
    mut engine: Engine,
    change: Change,
    edit: impl FnOnce(&mut Config) -> Result<serde_json::Value, CliError>,
    output: &mut impl Write,
) -> Result<(), CliError> {
    let _lock = engine.lock().map_err(lock_failed)?;
    let snapshot = store.read()?;
    let mut config = draft(&snapshot)?.clone();
    let what = edit(&mut config)?;
    let desired = map(&config)?;
    let status = engine.status().map_err(transport)?;
    let plan = reconcile::plan(&desired, &status);
    // Devices no command can attach, also one that was attached and went away.
    let blocked = status::report(Some(&desired), &status).blocked;
    let other = plan
        .steps
        .iter()
        .find(|s| s.subject != change.subject || !change.actions.contains(&s.action))
        .map(|s| (s.action, s.subject.as_str(), s.detail.as_str()))
        .or_else(|| {
            plan.waiting
                .first()
                .map(|w| ("waiting", w.subject.as_str(), w.reason))
        });
    if let Some((action, subject, detail)) = other {
        return Err(CliError::new(
            "engine-differs",
            format!(
                "The engine differs from the desired profile beyond this change ({action} \
                 {subject}{}); nothing was changed. Run `mixyard apply` first, then try again.",
                if detail.is_empty() {
                    String::new()
                } else {
                    format!(": {detail}")
                }
            ),
            6,
        ));
    }
    let changed = store.edit(snapshot.store_revision, Edit::Draft(config))?;
    let revision = draft(&changed)?.revision;
    let mut done = Vec::new();
    for step in plan.steps {
        let result = engine
            .run(step.command.clone())
            .map_err(|e| saved_but_unknown(transport(e), revision))?;
        if let Err(message) = result {
            return Err(rejected(format!(
                "Desired revision {revision} is saved, but the engine refused {} {}: {message}",
                step.action, step.subject
            )));
        }
        done.push(step);
    }
    let steps = done.len();
    write_json(
        output,
        &json!({
            "schemaVersion": 1, "mode": "engine-live",
            "desiredRevision": revision, "storeRevision": changed.store_revision,
            "change": what, "steps": done, "applied": true,
            // What no command can fix, such as a device that is not plugged in.
            "blocked": blocked,
        }),
    )
    .map_err(|e| report_lost(e, revision, steps))
}

fn send_of<'a>(
    config: &'a mut Config,
    source: &str,
    mix: &str,
) -> Result<&'a mut mixyard::Send, CliError> {
    config
        .sends
        .iter_mut()
        .find(|s| s.source == source && s.mix == mix)
        .ok_or_else(|| no_send(source, mix))
}

/// `set [--store DIR] SOURCE MIX DB`
fn set(args: &[OsString], output: &mut impl Write) -> Result<(), CliError> {
    let opts = options(args, &[])?;
    let [source, mix, db] = opts.positional.as_slice() else {
        return Err(usage());
    };
    let (source, mix) = (text(source)?, text(mix)?);
    let db: f32 = text(db)?
        .parse()
        .ok()
        .filter(|db: &f32| db.is_finite() && (MIN_SEND_DB..=MAX_SEND_DB).contains(db))
        .ok_or_else(|| {
            CliError::new(
                "usage",
                format!("The level must be a number of dB from {MIN_SEND_DB} to +{MAX_SEND_DB}"),
                2,
            )
        })?;
    let store = open_store(opts.store)?;
    let engine = Engine::connect().map_err(not_reachable)?;
    live_change(
        &store,
        engine,
        Change {
            subject: format!("{source} -> {mix}"),
            actions: &["set-send"],
        },
        |config| {
            let send = send_of(config, source, mix)?;
            // The send's own gain; the engine's level also includes the mix master.
            send.gain = db_to_gain(db).min(mixyard::MAX_SEND_GAIN);
            Ok(json!({"source": source, "mix": mix, "gain": send.gain, "db": db}))
        },
        output,
    )
}

fn no_send(source: &str, mix: &str) -> CliError {
    CliError::new(
        "no-such-send",
        format!(
            "The desired profile has no send from {source:?} into {mix:?}; add it to the \
             config and run `mixyard apply CONFIG.json`"
        ),
        3,
    )
}

/// `mute|unmute [--store DIR] SOURCE MIX` (a send) or `mute|unmute [--store DIR] OUTPUT`.
fn mute(args: &[OsString], muted: bool, output: &mut impl Write) -> Result<(), CliError> {
    let opts = options(args, &[])?;
    if !matches!(opts.positional.len(), 1 | 2) {
        return Err(usage());
    }
    let store = open_store(opts.store)?;
    match opts.positional.as_slice() {
        [source, mix] => {
            let (source, mix) = (text(source)?, text(mix)?);
            let engine = Engine::connect().map_err(not_reachable)?;
            live_change(
                &store,
                engine,
                Change {
                    subject: format!("{source} -> {mix}"),
                    actions: &["mute-send", "unmute-send"],
                },
                |config| {
                    send_of(config, source, mix)?.mute = muted;
                    Ok(json!({"source": source, "mix": mix, "muted": muted}))
                },
                output,
            )
        }
        [target] => {
            let target = text(target)?;
            let engine = Engine::connect().map_err(not_reachable)?;
            live_change(
                &store,
                engine,
                Change {
                    subject: target.to_string(),
                    actions: &["mute-output", "unmute-output"],
                },
                |config| {
                    config
                        .outputs
                        .iter_mut()
                        .find(|o| o.id == target)
                        .ok_or_else(|| {
                            CliError::new(
                                "no-such-output",
                                format!("The desired profile has no output {target:?}"),
                                3,
                            )
                        })?
                        .mute = muted;
                    Ok(json!({"output": target, "muted": muted}))
                },
                output,
            )
        }
        _ => Err(usage()),
    }
}

/// `stop`: ask the daemon to stop and wait until its process has ended, so that its devices are
/// gone and another daemon can start.
fn stop(args: &[OsString], output: &mut impl Write) -> Result<(), CliError> {
    if !args.is_empty() {
        return Err(usage());
    }
    let mut engine = match Engine::connect() {
        Ok(engine) => engine,
        Err(Unavailable::NotRunning(message)) => {
            return write_json(
                output,
                &json!({"schemaVersion": 1, "mode": "engine-stop", "wasRunning": false,
                    "stopped": true, "message": message}),
            );
        }
        Err(e) => return Err(not_reachable(e)),
    };
    let socket = engine.socket.clone();
    let process = engine.process();
    let mut asked = engine.stop();
    drop(engine);
    // A PipeWire manager that goes down right then ends the connection with the request unread;
    // a new one takes it then (#180). Only if it reaches the same daemon, not its successor.
    if asked.is_err()
        && let Some(process) = &process
        && let Ok(mut again) = Engine::connect()
        && process.serves(&again)
    {
        asked = again.stop();
    }
    // The daemon may also close the connection as it stops: an error counts only if it stays.
    let unanswered = match asked {
        Ok(()) => String::new(),
        Err(e) => format!(" (its answer: {e:#})"),
    };
    // Without a process to watch, the socket is the only sign.
    let stopped = || match &process {
        Some(process) => process.ended(),
        None => (socket.symlink_metadata()).is_err_and(|e| e.kind() == ErrorKind::NotFound),
    };
    let started = Instant::now();
    while !stopped() {
        if started.elapsed() > STOP_WAIT {
            return Err(CliError::new(
                "stop-timeout",
                format!(
                    "The daemon at {} was asked to stop, but still runs after {STOP_WAIT:?}: it \
                     did not stop, or did not take the request{unanswered}",
                    socket.display()
                ),
                4,
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if process.is_none() {
        // The daemon may still be stopping, and may fail to.
        return write_json(
            output,
            &json!({"schemaVersion": 1, "mode": "engine-stop", "wasRunning": true, "stopped": null,
                "message": "The daemon took down its socket, but this system does not tell when \
                            its process ends"}),
        );
    }
    // Left in place, as another `mixyard stop` may be waiting for the same daemon.
    if let Ok(reason) = std::fs::read_to_string(socket.with_file_name(STOP_ERROR)) {
        return Err(CliError::new(
            "stop-failed",
            format!(
                "The daemon has ended, but it did not stop cleanly: {reason}. Its log has the \
                 details. The systemd service, if it runs as one, starts it again."
            ),
            4,
        ));
    }
    write_json(
        output,
        &json!({"schemaVersion": 1, "mode": "engine-stop", "wasRunning": true, "stopped": true}),
    )
}

/// A real device by PipeWire node id or `node.name`: its node id, serial and name.
fn find_device(
    status: &DaemonStatus,
    side: DeviceType,
    device: &str,
) -> Result<(u32, u32, String), CliError> {
    let devices = &status.audio.devices[side];
    let by_name = devices.iter().find(|d| d.name.as_deref() == Some(device));
    let by_id = device
        .parse::<u32>()
        .ok()
        .and_then(|id| devices.iter().find(|d| d.node_id == id));
    let found = match (by_id, by_name) {
        (Some(a), Some(b)) if a.node_id != b.node_id => {
            return Err(CliError::new(
                "ambiguous-device",
                format!(
                    "{device:?} is the node id of {:?} and the node.name of node {}; nothing \
                     was changed",
                    a.name.as_deref().unwrap_or("?"),
                    b.node_id
                ),
                3,
            ));
        }
        (a, b) => a.or(b),
    };
    found
        .map(|d| (d.node_id, d.serial, d.name.clone().unwrap_or_default()))
        .ok_or_else(|| {
            let kind = if side == DeviceType::Source {
                "input"
            } else {
                "output"
            };
            CliError::new(
                "no-such-device",
                format!("The daemon lists no {kind} device {device:?}"),
                3,
            )
        })
}

fn device_command(
    side: DeviceType,
    device: &str,
    on: bool,
    mode: &'static str,
    output: &mut impl Write,
) -> Result<(), CliError> {
    let mut engine = Engine::connect().map_err(not_reachable)?;
    let status = engine.status().map_err(transport)?;
    let (node_id, serial, name) = find_device(&status, side, device)?;
    let command = if side == DeviceType::Source {
        APICommand::SetMicConsent(node_id, serial, name.clone(), on)
    } else {
        APICommand::SetOutputArmed(node_id, serial, name.clone(), on)
    };
    if let Err(message) = engine.run(command).map_err(transport)? {
        return Err(rejected(message));
    }
    write_json(
        output,
        &json!({"schemaVersion": 1, "mode": mode, "device": name, "nodeId": node_id,
            "serial": serial, "enabled": on,
            "until": "the audio engine restarts or the device goes away"}),
    )
}

/// `consent grant|revoke DEVICE`
fn consent(args: &[OsString], output: &mut impl Write) -> Result<(), CliError> {
    let args = without_double_dash(args, 1);
    let [action, device] = args.as_slice() else {
        return Err(usage());
    };
    let granted = match text(action)? {
        "grant" => true,
        "revoke" => false,
        _ => return Err(usage()),
    };
    device_command(
        DeviceType::Source,
        text(device)?,
        granted,
        "engine-consent",
        output,
    )
}

/// `arm|disarm DEVICE`
fn arm(args: &[OsString], armed: bool, output: &mut impl Write) -> Result<(), CliError> {
    let args = without_double_dash(args, 0);
    let [device] = args.as_slice() else {
        return Err(usage());
    };
    device_command(
        DeviceType::Target,
        text(device)?,
        armed,
        "engine-arm",
        output,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn options_take_store_and_flags_in_any_order() {
        let o = options(
            &os(&["--dry-run", "cfg.json", "--store", "/tmp/s"]),
            &["--dry-run", "--reviewed"],
        )
        .unwrap();
        assert_eq!(o.store, Some(PathBuf::from("/tmp/s")));
        assert_eq!(o.flags, vec!["--dry-run"]);
        assert_eq!(o.positional, os(&["cfg.json"]));
    }

    #[test]
    fn a_device_is_found_by_node_id_or_name_and_an_ambiguous_selector_is_refused() {
        use pipeweaver_ipc::commands::PhysicalDevice;
        let mut status = DaemonStatus::default();
        for (node_id, name) in [(42, "mic.node"), (7, "42")] {
            status.audio.devices[DeviceType::Source].push(PhysicalDevice {
                node_id,
                name: Some(name.into()),
                ..Default::default()
            });
        }
        let found = |selector: &str| find_device(&status, DeviceType::Source, selector);
        assert_eq!(found("mic.node").unwrap().0, 42);
        assert_eq!(found("7").unwrap().0, 7);
        // "42" is mic.node's id and the other device's node.name.
        assert_eq!(found("42").unwrap_err().code, "ambiguous-device");
        assert_eq!(found("nope").unwrap_err().code, "no-such-device");
        assert_eq!(
            find_device(&status, DeviceType::Target, "mic.node")
                .unwrap_err()
                .code,
            "no-such-device"
        );
    }

    #[test]
    fn arguments_after_a_double_dash_are_positional() {
        let o = options(
            &os(&["--store", "/tmp/s", "--", "--phones", "--store"]),
            &[],
        )
        .unwrap();
        assert_eq!(o.store, Some(PathBuf::from("/tmp/s")));
        assert_eq!(o.positional, os(&["--phones", "--store"]));
    }

    #[test]
    fn unknown_or_repeated_options_are_usage_errors() {
        for args in [
            vec!["--force"],
            vec!["--store"],
            vec!["--store", "a", "--store", "b"],
            vec!["--dry-run", "--dry-run"],
        ] {
            let error = options(&os(&args), &["--dry-run"]).err().unwrap();
            assert_eq!(error.code, "usage", "{args:?}");
        }
    }
}
