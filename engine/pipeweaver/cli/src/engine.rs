//! The commands that drive the running engine: apply, status, set, mute and
//! unmute, stop, consent, arm, resume and at-start.
//!
//! The profile store's draft is the one desired state. `apply` makes it (or a
//! new config, which becomes the draft) the engine's state; `set`, `mute` and
//! `unmute` change the draft and then that one send or output in the engine.
//! The engine's own profile is the applied state: changes made in the web UI
//! change only it, so `status` shows them as differences and the next `apply`
//! replaces them.

use crate::daemon::{DaemonLock, Engine, Ran, Unavailable};
use crate::mapping::{self, Desired, db_to_gain};
use crate::offline::{CliError, read_json, write_json};
use crate::reconcile::{self, Plan, Step};
use crate::status;
use anyhow::anyhow;
use mixyard::Config;
use mixyard::profiles::{self, Edit, Snapshot, Store};
use pipeweaver_ipc::commands::{
    APICommand, DaemonStatus, ENGINE_STOPPED, KnownDeviceState, KnownDeviceStatus, PhysicalDevice,
};
use pipeweaver_profile::{MAX_SEND_DB, MIN_SEND_DB};
use pipeweaver_shared::DeviceType;
use serde_json::{Value, json};
use std::collections::BTreeSet;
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

pub const COMMANDS: [&str; 11] = [
    "apply", "status", "set", "mute", "unmute", "stop", "consent", "arm", "disarm", "resume",
    "at-start",
];

pub fn usage() -> CliError {
    CliError::new("usage", crate::USAGE, 2)
}

const UNREACHABLE: &str = "daemon-unreachable";

pub fn not_reachable(error: Unavailable) -> CliError {
    CliError::new(
        if matches!(error, Unavailable::NotRunning(_)) {
            "daemon-not-running"
        } else {
            UNREACHABLE
        },
        error.message(),
        4,
    )
}

fn lock_failed(error: anyhow::Error) -> CliError {
    CliError::new("lock-failed", format!("{error:#}"), 4)
}

pub fn transport(error: anyhow::Error) -> CliError {
    CliError::new(UNREACHABLE, format!("{error:#}"), 4)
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

fn keeps_changing(revision: u64) -> CliError {
    rejected(format!(
        "Desired revision {revision} is saved, but another program keeps changing the engine; run \
         `mixyard apply` once it is done"
    ))
}

pub fn rejected(message: String) -> CliError {
    CliError::new("engine-rejected", message, 6)
}

pub fn text(arg: &OsString) -> Result<&str, CliError> {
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

/// Whether applying `plan` and those of the passes after it loses strips, mixes or sends between
/// mixes the engine holds now. A mix can go in a later pass, once no output plays it, after its
/// sends went in this one.
fn loses_layout(desired: &Desired, status: &DaemonStatus, plan: &reconcile::Plan) -> bool {
    let mut kept = BTreeSet::new();
    (status.audio.profile.mixes.iter())
        .any(|m| !desired.mixes.contains(&m.name) || !kept.insert(&m.name))
        || (plan.steps.iter()).any(|s| {
            let command = &s.command;
            matches!(
                command,
                APICommand::RemoveNode(_) | APICommand::RemoveSubmixSend(..)
            )
        })
}

/// Where the layouts go that `apply` replaces, for the profile store in `store`.
fn replaced_directory(store: &Path) -> std::io::Result<PathBuf> {
    let store = std::path::absolute(store)?;
    let mut name = store.file_name().ok_or(ErrorKind::InvalidInput)?.to_owned();
    name.push("-replaced");
    Ok(store.with_file_name(name))
}

/// [`replaced_directory`] of the user's own store, for a message.
pub fn default_replaced_directory() -> String {
    let directory =
        store_directory(None).and_then(|s| replaced_directory(&s).map_err(CliError::io));
    directory.map_or_else(|e| e.message, |d| d.display().to_string())
}

/// Keep the engine's layout as a file the daemon can load, in `<store>-replaced`: the store's own
/// directory may hold nothing but its data.
fn back_up_layout(store: &Path, status: &DaemonStatus) -> std::io::Result<PathBuf> {
    let directory = replaced_directory(store)?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&directory)?;
    // Not through a symbolic link: `preview.sh uninstall --purge` leaves such a directory alone.
    if !directory.symlink_metadata()?.is_dir() {
        return Err(std::io::Error::new(
            ErrorKind::NotADirectory,
            format!("{} is a symbolic link", directory.display()),
        ));
    }
    let mut layout = status.audio.profile.clone();
    // Whoever goes back to this layout later has perhaps revoked a device meanwhile.
    layout.known_devices = Default::default();
    let layout = serde_json::to_vec_pretty(&layout)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |t| t.as_secs());
    let names = std::iter::once(format!("engine-layout-{now}.json"))
        .chain((1..).map(|n| format!("engine-layout-{now}-{n}.json")));
    // Complete and on disk under its name before the engine changes.
    let path = (names.map(|name| directory.join(name)))
        .find_map(|path| match write_new(&path, &layout) {
            Err(e) if e.kind() == ErrorKind::AlreadyExists => None,
            written => Some(written.map(|()| path)),
        })
        .expect("the names do not end")?;
    for directory in [Some(directory.as_path()), directory.parent()] {
        std::fs::File::open(directory.expect("the store has a parent"))?.sync_all()?;
    }
    Ok(path)
}

/// Writes the file `path` completely or not at all; never over another file.
fn write_new(path: &Path, content: &[u8]) -> std::io::Result<()> {
    let unfinished = path.with_extension("json.tmp");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&unfinished)?;
    let written = (file.write_all(content))
        .and_then(|()| file.sync_all())
        // Unlike a rename, a link does not replace a file that has the name.
        .and_then(|()| std::fs::hard_link(&unfinished, path));
    std::fs::remove_file(&unfinished).and(written)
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
        "resume" => resume(rest, output),
        "at-start" => at_start(rest, output),
        _ => Err(usage()),
    }
}

/// `apply [--store DIR] [--dry-run] [--reviewed] [CONFIG.json]`
fn apply(args: &[OsString], output: &mut impl Write) -> Result<(), CliError> {
    let opts = options(args, &["--dry-run", "--reviewed"])?;
    if opts.positional.len() > 1 {
        return Err(usage());
    }
    let file: Option<Config> = opts
        .positional
        .first()
        .map(|path| read_json(Path::new(path)))
        .transpose()?;
    let set = |flag| opts.flags.contains(&flag);
    apply_config(
        opts.store.clone(),
        file,
        set("--dry-run"),
        set("--reviewed"),
        false,
        output,
    )
}

/// Apply `file`, or the draft. `fresh`: everything the engine holds goes first, so that no strip
/// keeps what a profile does not name (its effects, say).
pub fn apply_config(
    store: Option<PathBuf>,
    file: Option<Config>,
    dry_run: bool,
    reviewed: bool,
    mut fresh: bool,
    output: &mut impl Write,
) -> Result<(), CliError> {
    let directory = store_directory(store)?;
    let store = Store::new(&directory)?;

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

    if !dry_run && !sensitive.is_empty() && !reviewed {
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
    let mut backups: Vec<PathBuf> = Vec::new();
    let mut last = None;
    let mut previous: Option<Vec<(String, String, String)>> = None;
    // The revision this run left the engine at. Another one means that another program changed it.
    let mut left_at = None;
    let (mut passes, mut replans) = (0, 0);
    let nothing = Desired::default();
    'pass: while passes < max_passes(&desired) {
        let status = engine
            .status()
            .map_err(|e| saved_but_unknown(transport(e), desired.revision))?;
        let target = if fresh { &nothing } else { &desired };
        let plan = reconcile::plan(target, &status);
        if fresh && plan.steps.is_empty() {
            fresh = false;
            continue;
        }
        if plan.steps.is_empty() {
            // Nothing to run but something still waits (no room, say): the engine differs.
            if plan.waiting.is_empty() {
                last = Some(status);
            }
            break;
        }
        let untouched = left_at == Some(status.audio.profile_revision);
        // The same steps again, and nobody else's doing: the engine did not move (it holds no
        // room, say).
        let this: Vec<_> = plan
            .steps
            .iter()
            .map(|s| (s.action.to_string(), s.subject.clone(), s.detail.clone()))
            .collect();
        if untouched && previous.as_ref() == Some(&this) {
            break;
        }
        previous = Some(this);
        // A layout this run has not changed itself is saved before anything of it goes.
        if !untouched && loses_layout(target, &status, &plan) {
            let saved = back_up_layout(&directory, &status).map_err(|e| {
                CliError::new(
                    "backup-failed",
                    format!(
                        "The engine holds strips, mixes or sends between mixes this profile removes, and its layout \
                         could not be saved next to {} first: {e}. {} engine step(s) ran before; \
                         desired revision {} is saved.",
                        directory.display(),
                        done.len(),
                        desired.revision
                    ),
                    4,
                )
            })?;
            backups.push(saved);
        }
        let mut revision = status.audio.profile_revision;
        for step in plan.steps {
            let result = engine
                .run_at(&mut revision, step.command.clone())
                .map_err(|e| saved_but_unknown(transport(e), desired.revision))?;
            match result {
                Ran::Done => done.push(step),
                // Plan again from what the engine holds now.
                Ran::Outdated if replans < MAX_REPLANS => {
                    replans += 1;
                    previous = None;
                    continue 'pass;
                }
                Ran::Outdated => return Err(keeps_changing(desired.revision)),
                Ran::Refused(message) => {
                    return Err(rejected(format!(
                        "The engine refused {} {} ({}): {message}. {} earlier step(s) were \
                         applied; desired revision {} is saved; `mixyard status` shows the rest.{}",
                        step.action,
                        step.subject,
                        step.detail,
                        done.len(),
                        desired.revision,
                        backups.first().map_or(String::new(), |p| format!(
                            " The layout before is saved in {}.",
                            p.display()
                        ))
                    )));
                }
            }
        }
        left_at = Some(revision);
        passes += 1;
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
            "replacedLayoutSavedAs": backups.first(),
            // What other programs added meanwhile, before it went too.
            "laterLayoutsSavedAs": backups.get(1..).unwrap_or_default(),
            "replans": replans,
            "matchesDesired": report.matches_desired, "audioApplied": report.audio_applied,
            "devices": report.devices, "resume": report.resume,
            "warnings": report.warnings, "notes": report.notes,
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
                let reason = (e.downcast_ref()).map_or("unreachable", Unavailable::reason);
                status::Report::unreachable(reason, format!("{e:#}"), desired.as_ref())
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
    let (mut status, mut plan) = only_this_change(&mut engine, &desired, &change)?;
    let changed = store.edit(snapshot.store_revision, Edit::Draft(config))?;
    let revision = draft(&changed)?.revision;
    let mut done = Vec::new();
    let mut replans = 0;
    'plan: loop {
        let mut at = status.audio.profile_revision;
        for step in plan.steps {
            let result = engine
                .run_at(&mut at, step.command.clone())
                .map_err(|e| saved_but_unknown(transport(e), revision))?;
            match result {
                Ran::Done => done.push(step),
                Ran::Refused(message) => {
                    return Err(rejected(format!(
                        "Desired revision {revision} is saved, but the engine refused {} {}: \
                         {message}",
                        step.action, step.subject
                    )));
                }
                // Another program changed something: look again whether the rest still fits.
                Ran::Outdated if replans < MAX_REPLANS => {
                    replans += 1;
                    (status, plan) = only_this_change(&mut engine, &desired, &change)
                        .map_err(|e| saved_but_changed(e, revision))?;
                    continue 'plan;
                }
                Ran::Outdated => return Err(keeps_changing(revision)),
            }
        }
        break;
    }
    // Devices no command can attach, also one that was attached and went away.
    let blocked = status::report(Some(&desired), &status).blocked;
    let steps = done.len();
    write_json(
        output,
        &json!({
            "schemaVersion": 1, "mode": "engine-live",
            "desiredRevision": revision, "storeRevision": changed.store_revision,
            "change": what, "steps": done, "applied": true, "replans": replans,
            // What no command can fix, such as a device that is not plugged in.
            "blocked": blocked,
        }),
    )
    .map_err(|e| report_lost(e, revision, steps))
}

/// How often a command plans again because another program changed the engine meanwhile, such as
/// a level dragged in the web UI.
const MAX_REPLANS: usize = 20;

/// The engine's status and the steps to `desired`, or an error if they go beyond `change`.
fn only_this_change(
    engine: &mut Engine,
    desired: &Desired,
    change: &Change,
) -> Result<(DaemonStatus, Plan), CliError> {
    let status = engine.status().map_err(transport)?;
    let plan = reconcile::plan(desired, &status);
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
    Ok((status, plan))
}

/// The engine stopped fitting a live change after its draft was saved.
fn saved_but_changed(e: CliError, revision: u64) -> CliError {
    if e.code != "engine-differs" {
        return saved_but_unknown(e, revision);
    }
    CliError::new(
        "engine-differs",
        format!(
            "Desired revision {revision} is saved, but another program changed the engine before \
             it got this change; `mixyard status` shows the differences, `mixyard apply` brings \
             the engine to the desired profile."
        ),
        6,
    )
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
pub fn set(args: &[OsString], output: &mut impl Write) -> Result<(), CliError> {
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
    // Looked at before the socket, which goes first: a daemon whose socket is gone by then may
    // still be stopping, or have ended with a failure since.
    let running = || DaemonLock::newest().filter(|lock| !lock.ended());
    let (mut lock, mut engine) = loop {
        let lock = running();
        match (lock, Engine::connect()) {
            (Some(lock), Ok(engine)) => break (lock, Some(engine)),
            (Some(lock), Err(Unavailable::NotRunning(_))) => break (lock, None),
            // A daemon started just now. Look again: a lock taken only now could already be that
            // of the daemon after the one connected to.
            (None, Ok(_)) if running().is_some() => {}
            // An older version (another's old file may lie there).
            (None, Ok(engine)) => return stop_unlocked(engine, output),
            (None, Err(Unavailable::NotRunning(message))) => {
                return write_json(
                    output,
                    &json!({"schemaVersion": 1, "mode": "engine-stop", "wasRunning": false,
                        "stopped": true, "message": message}),
                );
            }
            (_, Err(e)) => return Err(not_reachable(e)),
        }
    };
    let started = Instant::now();
    let mut taken = false;
    let mut answer = String::new();
    loop {
        // A PipeWire manager that goes down right then ends the connection with the request
        // unread (#180), so ask until the daemon takes it; never a daemon that started since.
        if let Some(mut engine) = engine.take()
            && lock.is_newest()
        {
            match engine.stop() {
                Ok(()) => taken = true,
                Err(e) => answer = format!(" (its answer: {e:#})"),
            }
        }
        if lock.ended() {
            break;
        }
        if started.elapsed() > STOP_WAIT {
            return Err(CliError::new(
                "stop-timeout",
                format!(
                    "The daemon still runs after {} s: it did not stop, or did not take the \
                     request{answer}",
                    started.elapsed().as_secs()
                ),
                4,
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
        if !taken {
            engine = Engine::connect().ok();
        }
    }
    if let Some(reason) = lock.failure() {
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

/// Stops a daemon from before [`DaemonLock`]: when its process ends cannot be told.
fn stop_unlocked(mut engine: Engine, output: &mut impl Write) -> Result<(), CliError> {
    engine.stop().map_err(transport)?;
    write_json(
        output,
        &json!({"schemaVersion": 1, "mode": "engine-stop", "wasRunning": true, "stopped": null,
            "message": "The daemon took the request. It is an older version that does not tell \
                        when its process has ended"}),
    )
}

/// A real device by PipeWire node id or `node.name`.
fn find_device<'a>(
    status: &'a DaemonStatus,
    side: DeviceType,
    device: &str,
) -> Result<&'a PhysicalDevice, CliError> {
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
    found.ok_or_else(|| {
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

/// Allow the microphone or arm the output `device`, as it was listed.
fn permission(side: DeviceType, device: &PhysicalDevice) -> APICommand {
    if side == DeviceType::Source {
        APICommand::SetMicConsent(device.node_id, device.id, true)
    } else {
        APICommand::SetOutputArmed(device.node_id, device.id, true)
    }
}

/// Allow or arm `device`, as it was listed when the user chose it, but only while the engine
/// holds `config`: a yes to one setup is none to another.
pub fn permit_in(
    config: &Config,
    side: DeviceType,
    device: &PhysicalDevice,
) -> Result<(), CliError> {
    let desired = map(config)?;
    let mut engine = Engine::connect().map_err(not_reachable)?;
    for _ in 0..=MAX_REPLANS {
        let status = engine.status().map_err(transport)?;
        let plan = reconcile::plan(&desired, &status);
        if !(plan.steps.is_empty() && plan.waiting.is_empty() && plan.blocked.is_empty()) {
            return Err(rejected(
                "Mixyard's setup or a device changed meanwhile, so this was not allowed".into(),
            ));
        }
        let mut revision = status.audio.profile_revision;
        match engine
            .run_at(&mut revision, permission(side, device))
            .map_err(transport)?
        {
            Ran::Done => return Ok(()),
            Ran::Refused(message) => return Err(rejected(message)),
            Ran::Outdated => {}
        }
    }
    Err(rejected(
        "Another program keeps changing Mixyard's setup".into(),
    ))
}

pub fn device_command(
    side: DeviceType,
    device: &str,
    on: bool,
    mode: &'static str,
    output: &mut impl Write,
) -> Result<(), CliError> {
    let mut engine = Engine::connect().map_err(not_reachable)?;
    if !on {
        return withdraw(engine, side, device, mode, output);
    }
    let status = engine.status().map_err(transport)?;
    let found = find_device(&status, side, device)?;
    let command = permission(side, found);
    if let Err(message) = engine.run(command).map_err(transport)? {
        return Err(rejected(message));
    }
    // It is done, whatever comes of this question. The yes to every start can be for another device
    // of its name.
    let after = engine.status().ok();
    let known = after.iter().flat_map(|status| &status.audio.known_devices);
    let every_start = known
        .filter(|known| known.at_start && known.state == KnownDeviceState::InUse)
        .find(|known| known.is(side, found.name.as_deref()));
    let until = match every_start {
        Some(_) => "you take it back: Mixyard uses it again at every start (see at-start)",
        None => "the audio engine restarts or the device goes away (see resume)",
    };
    write_json(
        output,
        &json!({"schemaVersion": 1, "mode": mode, "device": found.name, "nodeId": found.node_id,
            "serial": found.serial, "enabled": true, "atStart": every_start.is_some(),
            "until": until, "note": every_start.and_then(status::built_in_note)}),
    )
}

/// Revoke or disarm `device` by its name, whether it is connected or not.
fn withdraw(
    mut engine: Engine,
    side: DeviceType,
    device: &str,
    mode: &'static str,
    output: &mut impl Write,
) -> Result<(), CliError> {
    let report = match take_back(&mut engine, side, device, mode) {
        // The daemon ends its connections when its audio engine stops, and takes this back also
        // without one. Twice does no harm.
        Err(e) if e.code == UNREACHABLE => {
            let mut engine = Engine::connect().map_err(not_reachable)?;
            take_back(&mut engine, side, device, mode)?
        }
        report => report?,
    };
    write_json(output, &report)
}

fn take_back(
    engine: &mut Engine,
    side: DeviceType,
    device: &str,
    mode: &'static str,
) -> Result<Value, CliError> {
    // This does not wait for a command before it. The daemon may list a new device only once that
    // one is done.
    let last = engine.last_status().map_err(transport)?;
    let (status, engine_runs) = match find_device(&last, side, device) {
        Ok(_) => (last, true),
        Err(_) => match engine.status() {
            Ok(status) => (status, true),
            Err(e) if matches!(e.downcast_ref(), Some(Unavailable::EngineNotReady)) => {
                (last, false)
            }
            Err(e) => return Err(transport(e)),
        },
    };
    let (found, missing) = match find_device(&status, side, device) {
        Ok(found) => (Some(found), None),
        // A number that no device has says nothing about which one it was.
        Err(e) if e.code != "no-such-device" || device.parse::<u32>().is_ok() => return Err(e),
        Err(e) => (None, Some(e)),
    };
    let name = found.and_then(|found| found.name.as_deref());
    let name = name.unwrap_or(device);
    let known = (status.audio.known_devices.iter()).any(|known| known.is(side, Some(name)));
    // Also for a name the daemon does not know: it may have failed to save that it forgot it.
    let command = APICommand::WithdrawDevice(side, name.into());
    match engine.run(command).map_err(transport)? {
        Ok(_) => {}
        Err(message) if message == ENGINE_STOPPED => return Err(transport(anyhow!(message))),
        Err(message) => return Err(rejected(message)),
    }
    // Before the engine has listed the devices, nobody can say that there is none of that name.
    if let Some(missing) = missing.filter(|_| !known && engine_runs) {
        return Err(missing);
    }
    Ok(json!({"schemaVersion": 1, "mode": mode, "device": name,
            "nodeId": found.map(|found| found.node_id), "serial": found.map(|found| found.serial),
            "enabled": false, "atStart": false, "until": "you allow it again"}))
}

/// The one known device by PipeWire node id or `node.name`.
fn known_device<'a>(
    status: &'a DaemonStatus,
    device: &str,
) -> Result<&'a KnownDeviceStatus, CliError> {
    let id = device.parse::<u32>().ok();
    // By the listing, not the name: another device of that name is not the known one.
    let with_id = |known: &KnownDeviceStatus| {
        let devices = &status.audio.devices[known.direction];
        (devices.iter()).any(|d| Some(d.node_id) == id && Some(d.id) == known.listing)
    };
    let found: Vec<_> = (status.audio.known_devices.iter())
        .filter(|known| known.name == device || with_id(known))
        .collect();
    match found[..] {
        [known] => Ok(known),
        [] => Err(CliError::new(
            "no-such-device",
            format!(
                "Mixyard knows no device {device:?} that you have allowed; `mixyard consent grant` \
                 and `mixyard arm` allow one"
            ),
            3,
        )),
        _ => {
            let candidate = |known: &&KnownDeviceStatus| {
                let kind = status::kind(known.direction);
                let listed = (status.audio.devices[known.direction].iter())
                    .find(|device| Some(device.id) == known.listing);
                let node = listed.map_or("not connected".into(), |d| format!("node {}", d.node_id));
                let label = known.description.as_deref().unwrap_or(&known.name);
                format!("the {kind} {label:?} ({:?}, {node})", known.name)
            };
            let candidates: Vec<_> = found.iter().map(candidate).collect();
            Err(CliError::new(
                "ambiguous-device",
                format!(
                    "{device:?} can be {}; nothing was changed. Choose by the node id, or in the web \
                     UI",
                    candidates.join(" or ")
                ),
                3,
            ))
        }
    }
}

/// `resume [DEVICE ...]`: the devices from before the start, attached and allowed again. Nothing
/// else changes.
fn resume(args: &[OsString], output: &mut impl Write) -> Result<(), CliError> {
    let args = without_double_dash(args, 0);
    let mut engine = Engine::connect().map_err(not_reachable)?;
    let status = engine.status().map_err(transport)?;
    let mut wanted: Vec<&KnownDeviceStatus> = vec![];
    for device in &args {
        let known = known_device(&status, text(device)?)?;
        if !wanted
            .iter()
            .any(|w| w.is(known.direction, Some(&known.name)))
        {
            wanted.push(known);
        }
    }
    if args.is_empty() {
        wanted.extend(&status.audio.known_devices);
    }
    let takes = |known: &KnownDeviceStatus| match known.state {
        KnownDeviceState::Waiting | KnownDeviceState::Unsure => true,
        // Not the device the user allowed: only when named.
        KnownDeviceState::Different => !args.is_empty(),
        _ => false,
    };
    let taken: Vec<_> = (wanted.iter().filter(|known| takes(known)))
        .filter_map(|known| Some((known.direction, known.name.clone(), known.listing?)))
        .collect();
    let results = match taken.is_empty() {
        true => vec![],
        false => engine
            .resume(taken.clone())
            .map_err(transport)?
            .map_err(rejected)?,
    };
    let after = engine.status().map_err(transport)?;
    let report = |resumed: bool| {
        let taken = |known: &KnownDeviceStatus| {
            (taken.iter()).any(|(side, name, _)| known.is(*side, Some(name)))
        };
        let known = after.audio.known_devices.iter();
        let known = known.filter(|k| wanted.iter().any(|w| k.is(w.direction, Some(&w.name))));
        known
            .filter(|k| match resumed {
                true => taken(k) && k.state == KnownDeviceState::InUse,
                false => k.state != KnownDeviceState::InUse,
            })
            .map(|known| status::known_report(known, &after))
            .collect::<Vec<_>>()
    };
    let problems: Vec<_> = (results.iter())
        .filter_map(|device| Some((device, device.problem.as_ref()?)))
        .collect();
    write_json(
        output,
        &json!({"schemaVersion": 1, "mode": "engine-resume", "resumed": report(true),
            "notResumed": report(false),
            "problems": problems.iter().map(|(device, problem)| json!({
                "device": device.name, "kind": status::kind(device.direction),
                "used": device.used, "message": problem,
            })).collect::<Vec<_>>()}),
    )?;
    if problems.is_empty() {
        return Ok(());
    }
    let problems = (problems.iter()).map(|(device, problem)| format!("{}: {problem}", device.name));
    Err(rejected(format!(
        "Not everything is back; the report says what is. {}",
        problems.collect::<Vec<_>>().join("; ")
    )))
}

/// `at-start DEVICE on|off`
fn at_start(args: &[OsString], output: &mut impl Write) -> Result<(), CliError> {
    let args = without_double_dash(args, 0);
    let [device, on] = args.as_slice() else {
        return Err(usage());
    };
    let on = match text(on)? {
        "on" => true,
        "off" => false,
        _ => return Err(usage()),
    };
    let mut engine = Engine::connect().map_err(not_reachable)?;
    let status = engine.status().map_err(transport)?;
    let known = known_device(&status, text(device)?)?;
    let command =
        APICommand::SetAllowedAtStart(known.direction, known.name.clone(), known.listing, on);
    if let Err(message) = engine.run(command).map_err(transport)? {
        return Err(rejected(message));
    }
    let message = match (known.direction, on) {
        (DeviceType::Source, true) => "Mixyard listens to it from every start on, without asking",
        (DeviceType::Target, true) => "Mixyard plays on it from every start on, without asking",
        (_, false) => "Mixyard asks before it uses it after a start",
    };
    let built_in = on.then(|| status::built_in_note(known)).flatten();
    write_json(
        output,
        &json!({"schemaVersion": 1, "mode": "engine-at-start", "device": known.name, "atStart": on,
            "message": message, "note": built_in}),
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
        let mut status = DaemonStatus::default();
        for (node_id, name) in [(42, "mic.node"), (7, "42")] {
            status.audio.devices[DeviceType::Source].push(PhysicalDevice {
                node_id,
                name: Some(name.into()),
                ..Default::default()
            });
        }
        let found = |selector: &str| find_device(&status, DeviceType::Source, selector);
        assert_eq!(found("mic.node").unwrap().node_id, 42);
        assert_eq!(found("7").unwrap().node_id, 7);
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
    fn a_known_device_is_taken_only_if_just_one_is_meant() {
        let mut status = DaemonStatus::default();
        let mut add = |direction, node_id, name: &str| {
            let listing = ulid::Ulid::generate();
            status.audio.devices[direction].push(PhysicalDevice {
                id: listing,
                node_id,
                name: Some(name.into()),
                ..Default::default()
            });
            status.audio.known_devices.push(KnownDeviceStatus {
                direction,
                name: name.into(),
                description: Some(format!("The {name}")),
                strips: vec![],
                state: KnownDeviceState::Waiting,
                listing: Some(listing),
                at_start: false,
                unrecognisable: None,
                built_in: false,
                problem: None,
                by_itself: false,
            });
        };
        add(DeviceType::Source, 42, "headset");
        add(DeviceType::Target, 43, "headset");
        add(DeviceType::Target, 44, "42");
        let error = known_device(&status, "headset").unwrap_err();
        assert_eq!(error.code, "ambiguous-device");
        for part in ["microphone", "output", "node 42", "node 43"] {
            assert!(error.message.contains(part), "{}", error.message);
        }
        // The node id of one, and the name of another.
        let error = known_device(&status, "42").unwrap_err();
        assert_eq!(error.code, "ambiguous-device");
        assert_eq!(known_device(&status, "43").unwrap().name, "headset");
        // A second device of the name is not the one that is known.
        status.audio.devices[DeviceType::Target].push(PhysicalDevice {
            id: ulid::Ulid::generate(),
            node_id: 45,
            name: Some("headset".into()),
            ..Default::default()
        });
        let error = known_device(&status, "45").unwrap_err();
        assert_eq!(error.code, "no-such-device");
        assert_eq!(
            known_device(&status, "x").unwrap_err().code,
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
