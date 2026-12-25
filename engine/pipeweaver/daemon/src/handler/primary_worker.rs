use crate::handler::messaging::DaemonMessage;
use crate::handler::pipewire::manager::{
    OwnedDeviceMutes, PipewireManagerConfig, run_pipewire_manager,
};
use crate::handler::primary_worker::ManagerMessage::{
    Execute, GetAudioConfiguration, SetAudioQuantum, SetMetering,
};
use crate::profile_file::{read_profile, write_profile};
use crate::servers::http_server::{MeterEvent, PatchEvent};
use crate::settings::check_settings_path;
use crate::stop::Stop;
use crate::{APP_DAEMON_NAME, APP_ID};
use crate::{APP_NAME_ID, BACKGROUND_PARAM, UI_URL};
use anyhow::bail;
use anyhow::{Context, Result, anyhow};
use ashpd::desktop::background::Background;
use ini::Ini;
use json_patch::diff;
use log::{debug, error, info, warn};
use pipeweaver_ipc::commands::{
    APICommand, AudioConfiguration, DaemonCommand, DaemonResponse, DaemonStatus, GlobalSettings,
    PWCommandResponse,
};
use pipeweaver_pipewire::PipewireStop;
use pipeweaver_profile::Profile;
use pipeweaver_shared::Quantum;
use std::collections::HashSet;
use std::fs::create_dir_all;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;
use std::{env, fs};
use tokio::sync::broadcast::Sender;
use tokio::sync::{RwLock, mpsc, oneshot, watch};
use tokio::time::sleep;
use tokio::{select, task, time};

type Manage = mpsc::Sender<ManagerMessage>;

/// Mixyard: the user service of `scripts/preview.sh`, and the start of the line that marks its unit.
const SERVICE_UNIT: &str = "mixyard-daemon.service";
const SERVICE_UNIT_MARK: &str = "# Installed by Mixyard's scripts/preview.sh";

/// Mixyard: a copy of the worker's last status, for requests that do not wait for the worker.
static LAST_STATUS: LazyLock<Mutex<DaemonStatus>> = LazyLock::new(Default::default);

pub(crate) fn last_status() -> DaemonStatus {
    (LAST_STATUS.lock().unwrap_or_else(PoisonError::into_inner)).clone()
}

pub struct PrimaryWorker {
    last_status: Option<DaemonStatus>,
    /// Mixyard: `AudioConfiguration::profile_revision` of `last_status`.
    profile_revision: u64,

    patch_broadcast: Sender<PatchEvent>,
    meter_broadcast: Sender<MeterEvent>,
    manager_alive: watch::Sender<bool>,

    shutdown: Stop,
    settings: Arc<RwLock<GlobalSettings>>,
}

impl PrimaryWorker {
    fn new(
        shutdown: Stop,
        patch: Sender<PatchEvent>,
        meter: Sender<MeterEvent>,
        manager_alive: watch::Sender<bool>,
        settings: Arc<RwLock<GlobalSettings>>,
    ) -> Self {
        Self {
            last_status: None,
            profile_revision: 0,
            patch_broadcast: patch,
            meter_broadcast: meter,
            manager_alive,

            shutdown,
            settings,
        }
    }

    async fn run(
        &mut self,
        mut message_receiver: mpsc::Receiver<DaemonMessage>,
        config_path: PathBuf,
    ) -> Result<()> {
        let profile_path = config_path.join(format!("{}-profile.json", APP_NAME_ID));
        let mut first_run = true;
        // Mixyard: the profile is read from disk once, when the daemon starts. Every engine
        // restart (buffer size change, "restart audio", manager crash, failed start) continues
        // from the session's current profile in memory, so it keeps the session's choices and
        // cannot bring back an older state from disk, even when saving fails.
        let mut session_profile: Option<Profile> = None;
        // Mixyard: starts in a row that did not get ready. The first retry waits 2 s, each
        // further one twice as long up to 64 s, so a lasting fault does not rebuild the graph
        // every 2 s.
        let mut failed_starts: u32 = 0;
        // Mixyard: set when any stop of the audio engine in this session (shutdown, reset,
        // crash or failed start) is not reported as clean (the engine, or one of its threads,
        // panicked), so the daemon exits with an error instead of a clean shutdown.
        let mut engine_stop_failed = false;

        // Mixyard: device mutes Mixyard set, carried from one engine to the next.
        let owned_device_mutes = OwnedDeviceMutes::default();

        'main: loop {
            let _ = self.manager_alive.send(false);

            if !first_run {
                // We need to wait a couple of seconds to make sure the teardown is complete
                let wait = 2u64 << failed_starts.saturating_sub(1).min(5);
                info!("[PrimaryWorker] Restarting Pipewire Manager in {wait} seconds");
                select! {
                    _ = sleep(Duration::from_secs(wait)) => {}
                    _ = self.shutdown.recv() => {
                        info!("[PrimaryWorker] Stopping");
                        break 'main;
                    }
                }
            } else {
                first_run = false;
            }

            info!("[PrimaryWorker] Starting Primary Worker");
            let profile = match &session_profile {
                Some(profile) => Ok(profile.clone()),
                None => self.load_profile(&profile_path),
            };
            let profile = match profile {
                Ok(profile) => {
                    session_profile = Some(profile.clone());
                    profile
                }
                Err(e) => {
                    // Mixyard: never start (and later save) over a profile that could not be
                    // read or kept; stop the daemon so the failure is visible.
                    error!(
                        "[Profile] {:#}; not starting the audio engine, the profile is left as it is",
                        e
                    );
                    self.shutdown.trigger();
                    return Err(e.context("the saved profile could not be read or kept"));
                }
            };

            // Used to pass messages into the Pipewire Manager
            let (command_sender, command_receiver) = mpsc::channel(32);

            // We need to keep this one a little high, during load there may be a LOT of changes coming in (either transient or otherwise)
            // as pipewire sends in data, and we run the risk of blocking the command sender.
            let (worker_sender, mut worker_receiver) = mpsc::channel(256);
            let (stop_sender, stop_receiver) = oneshot::channel();
            let (ready_sender, mut ready_receiver) = oneshot::channel();
            let mut profile_tick = time::interval(Duration::from_secs(5));

            debug!("[PrimaryWorker] Spawning Pipewire Task..");
            let config = PipewireManagerConfig {
                profile,

                command_receiver,
                worker_sender,

                meter_sender: self.meter_broadcast.clone(),
                ready_sender: Some(ready_sender),
                owned_device_mutes: owned_device_mutes.clone(),
            };
            task::spawn(run_pipewire_manager(config, stop_sender));

            // Wait until the manager reports itself as ready. Mixyard: a
            // shutdown during the start stops the engine there. Mixyard (#193): the
            // manager waits for the devices present at the start before it reports ready
            // and may notify this worker meanwhile; take those notifications here, so it
            // never blocks on a full queue.
            let mut unread = Unread::default();
            let ready = loop {
                select! {
                    ready = &mut ready_receiver => break Some(ready),
                    Some(message) = worker_receiver.recv() => unread.note(message),
                    _ = self.shutdown.recv() => break None,
                }
            };
            let Some(ready) = ready else {
                info!("[PrimaryWorker] Stopping while the audio engine starts");
                let _ = time::timeout(
                    ENGINE_STOP_TIMEOUT,
                    command_sender.send(ManagerMessage::Quit),
                )
                .await;
                if !engine_stopped_cleanly(stop_receiver).await {
                    engine_stop_failed = true;
                }
                break 'main;
            };
            if let Err(e) = ready {
                error!("[PrimaryWorker] Pipewire Manager failed to start: {}", e);
                failed_starts = failed_starts.saturating_add(1);
                // The manager has finished by now, so its stop result follows at once.
                match engine_stop(stop_receiver).await {
                    EngineStop::Clean => {}
                    EngineStop::Unclean => engine_stop_failed = true,
                    // Mixyard: never start a second engine beside one that may still run.
                    // The daemon stops too, so its exit reports the failure.
                    EngineStop::Stuck => {
                        engine_stop_failed = true;
                        self.shutdown.trigger();
                        break 'main;
                    }
                }
                continue 'main;
            }
            failed_starts = 0;

            debug!("[PrimaryWorker] Pipewire Manager Ready, Loading Initial Status");

            // Load the initial status. Mixyard (#193): taking the engine's notifications
            // meanwhile (see read_unread). An engine that stopped, whose status could not be
            // read, or a daemon that is stopping, is not reported alive; a change noted during
            // the read is read at the top of the loop's first turn.
            let mut profile_changed = false;
            let mut early_stop = unread.stopped;
            if !early_stop {
                unread.changed = true;
                let (read, due) = self
                    .read_unread(&command_sender, &mut worker_receiver, true, &mut unread)
                    .await;
                profile_changed |= due;
                early_stop = unread.stopped;
                if read && !early_stop && !self.shutdown.triggered() {
                    // Set the manager as alive
                    let _ = self.manager_alive.send(true);
                }
            }

            loop {
                // Mixyard (#193): the manager stopped while this worker waited for it.
                if std::mem::take(&mut early_stop) {
                    break;
                }
                // Mixyard (#193): a change the engine reported is read first, before this turn
                // serves a status request or the save tick, so neither sees an older status.
                // One read per turn, so the other branches are still served under steady
                // changes.
                if unread.changed && !self.shutdown.triggered() {
                    let (_, due) = self
                        .read_unread(&command_sender, &mut worker_receiver, false, &mut unread)
                        .await;
                    profile_changed |= due;
                    if unread.stopped {
                        break;
                    }
                }
                select! {
                    Some(message) = message_receiver.recv() => {
                        // Mixyard (#202): the engine may block on a full queue of notifications
                        // before it answers, so they are taken meanwhile.
                        let handled = self.handle_message(&command_sender, message);
                        match while_noting(handled, &mut worker_receiver, &mut unread).await {
                            MessageResult::UpdateState => {
                                // Mixyard (#193): read at the top of the next turn.
                                unread.changed = true;
                                unread.profile_changed = true;
                            }
                            MessageResult::Reset => {
                                // Restart the Pipewire Manager, so continue on the main loop
                                info!("[PrimaryWorker] Restarting Pipewire Manager, Saving Profile");

                                // We should fetch the 'latest' profile from the PipeWire runner.
                                // Mixyard: bounded, so a stalled engine still gets the stop below
                                // (and its deadline); the last status is saved instead.
                                let read = self.update_status(&command_sender, false);
                                let read = while_noting(read, &mut worker_receiver, &mut unread);
                                if time::timeout(ENGINE_STOP_TIMEOUT, read).await.is_err() {
                                    warn!("[PrimaryWorker] No status from the engine before the reset");
                                }

                                if let Some(status) = &self.last_status {
                                    session_profile = Some(status.audio.profile.clone());
                                    let _ = self.save_profile(&profile_path, &status.audio.profile);
                                }
                                let _ = time::timeout(
                                    ENGINE_STOP_TIMEOUT,
                                    command_sender.send(ManagerMessage::Quit),
                                )
                                .await;

                                // Mixyard: wait here for the manager to stop, as a shutdown does,
                                // so no other command reaches (and blocks on) a stopping engine.
                                // Other requests wait in their queue for the new engine.
                                let stopped = time::timeout(ENGINE_STOP_TIMEOUT, async {
                                    while !unread.stopped
                                        && let Some(message) = worker_receiver.recv().await
                                    {
                                        unread.note(message);
                                    }
                                })
                                .await;
                                if stopped.is_err() {
                                    // Never start a second engine beside one that did not stop for
                                    // the reset; stop the daemon, so its exit reports the failure.
                                    error!("[PrimaryWorker] The audio engine did not stop for the reset");
                                    let _ = self.manager_alive.send(false);
                                    engine_stop_failed = true;
                                    self.shutdown.trigger();
                                    break 'main;
                                }
                                break;
                            }
                            MessageResult::None => {}
                        }
                        if unread.stopped {
                            break;
                        }
                    }

                    Some(message) = worker_receiver.recv() => {
                        // A device or the profile changed: the status is read at the top of the
                        // next turn. Something's stopped the manager: we need to restart it.
                        unread.note(message);
                        if unread.stopped {
                            break;
                        }
                    }

                    _ = profile_tick.tick() => {
                        if profile_changed {
                            profile_changed = false;
                            if let Some(status) = &self.last_status {
                                    let _ = self.save_profile(&profile_path, &status.audio.profile);
                            }
                        }
                    },

                    _ = self.shutdown.recv() => {
                        // Stop the handlers
                        let _ = self.manager_alive.send(false);

                        info!("[PrimaryWorker] Stopping");

                        // Mixyard (#193): a change not read yet is read for the final save,
                        // bounded so a stalled engine still gets the stop below.
                        if unread.changed {
                            let read =
                                self.read_unread(&command_sender, &mut worker_receiver, false, &mut unread);
                            if time::timeout(ENGINE_STOP_TIMEOUT, read).await.is_err() {
                                warn!("[PrimaryWorker] No status from the engine before the stop");
                            }
                        }

                        info!("[PrimaryWorker] Stopping Pipewire Manager");
                        let _ = time::timeout(ENGINE_STOP_TIMEOUT, command_sender.send(ManagerMessage::Quit)).await;

                        // Wait for the Stop message
                        if !engine_stopped_cleanly(stop_receiver).await {
                            engine_stop_failed = true;
                        }
                        break 'main;
                    }
                }
            }

            // The manager stopped, on its own or for a reset.
            info!("[PrimaryWorker] Pipewire Manager stopped");
            let _ = self.manager_alive.send(false);

            // Mixyard: the manager sends its stop result right after `ManagerStopped`; keep it, so
            // a panic here still fails the daemon's exit (also when a shutdown arrives during the
            // restart delay).
            let stop = engine_stop(stop_receiver).await;
            if stop != EngineStop::Clean {
                engine_stop_failed = true;
            }

            // Mixyard: restart from the session's current state, and save it. Never beside an
            // engine that may still run: stop instead.
            if let Some(status) = &self.last_status {
                session_profile = Some(status.audio.profile.clone());
                let _ = self.save_profile(&profile_path, &status.audio.profile);
            }
            if stop == EngineStop::Stuck {
                self.shutdown.trigger();
                break 'main;
            }
        }

        if let Some(status) = &self.last_status {
            let _ = self.save_profile(&profile_path, &status.audio.profile);
        }
        if engine_stop_failed {
            bail!("the audio engine did not stop cleanly");
        }
        info!("[PrimaryWorker] Stopped");
        Ok(())
    }

    async fn handle_message(&mut self, pw_tx: &Manage, message: DaemonMessage) -> MessageResult {
        let mut update = false;
        let mut reset = false;

        match message {
            DaemonMessage::GetStatus(tx) => {
                if let Some(status) = &self.last_status {
                    let _ = tx.send(status.clone());
                } else {
                    let _ = tx.send(DaemonStatus::default());
                }
            }
            DaemonMessage::RunDaemon(command, tx) => {
                let mut response = DaemonResponse::Ok;
                match command {
                    DaemonCommand::SetMetering(enabled) => {
                        let _ = pw_tx.send(SetMetering(enabled)).await;
                    }
                    DaemonCommand::SetUseBrowser(_) => {
                        // Mixyard: the UI always opens in the browser, so this setting would
                        // have no effect; say so instead of reporting success.
                        let message = "This setting has no effect: Mixyard always opens its UI in your browser";
                        let _ = tx.send(DaemonResponse::Err(String::from(message)));
                        return MessageResult::None;
                    }
                    DaemonCommand::SetAudioQuantum(value) => {
                        // Mixyard: acknowledge only once the session holds the new value (as for
                        // RunPipewire), so the engine restart that applies it cannot lose it.
                        let (quantum_tx, quantum_rx) = oneshot::channel();
                        let kept = pw_tx.send(SetAudioQuantum(value, quantum_tx)).await.is_ok()
                            && quantum_rx.await.is_ok()
                            && self.update_status(pw_tx, false).await;
                        if !kept {
                            let message = "The audio engine stopped before the change could be \
                                           kept; it restarts from the previous state";
                            let _ = tx.send(DaemonResponse::Err(String::from(message)));
                            return MessageResult::None;
                        }
                        reset = true;
                    }
                    DaemonCommand::OpenInterface => {
                        // Mixyard has no native UI wrapper: never search the working directory or
                        // $PATH for one, always open the daemon's own loopback page.
                        if let Err(e) = open::that_detached(UI_URL) {
                            warn!("Unable to open web interface: {}", e);
                        }
                    }
                    DaemonCommand::ResetAudio => reset = true,
                    // Mixyard: the same shutdown as SIGTERM; the reply goes out first.
                    DaemonCommand::Stop => self.shutdown.trigger(),
                    DaemonCommand::SetAutoStart(enabled) => {
                        if let Err(e) = set_autostart(enabled).await {
                            warn!("Unable to change start on login: {e:#}");
                            response = DaemonResponse::Err(format!("{e:#}"));
                        }
                    }
                }
                let _ = tx.send(response);
                update = true;
            }
            DaemonMessage::RunPipewire(command, response) => {
                let (result, handled) = self.run_pipewire(pw_tx, command).await;
                let _ = response.send(result);
                update = handled;
            }
            DaemonMessage::RunPipewireAt(revision, command, response) => {
                // The desktop changes volumes and mutes past this worker, so look first.
                if !self.update_status(pw_tx, false).await {
                    let message = String::from("The audio engine is not running");
                    let _ = response.send(Some((revision, PWCommandResponse::Err(message))));
                    return MessageResult::None;
                }
                if revision != self.profile_revision {
                    let _ = response.send(None);
                    return MessageResult::None;
                }
                let (result, handled) = self.run_pipewire(pw_tx, command).await;
                let _ = response.send(Some((self.profile_revision, result)));
                update = handled;
            }
        }
        if reset {
            return MessageResult::Reset;
        }
        if update {
            return MessageResult::UpdateState;
        }
        MessageResult::None
    }

    /// Runs one command on the engine. Returns its answer, and whether the engine gave one, so
    /// that the state may have changed.
    async fn run_pipewire(
        &mut self,
        pw_tx: &Manage,
        command: APICommand,
    ) -> (PWCommandResponse, bool) {
        let (tx, rx) = oneshot::channel();
        if let Err(e) = pw_tx.send(Execute(command, tx)).await {
            return (PWCommandResponse::Err(e.to_string()), false);
        }
        let response = match rx.await {
            Ok(response) => response,
            Err(e) => return (PWCommandResponse::Err(e.to_string()), false),
        };
        // Mixyard: take the session's new state before acknowledging a change, so an engine
        // restart right after it continues from that state. If the engine is already gone, the
        // change cannot be kept: say so.
        let changed = !matches!(response, PWCommandResponse::Err(_));
        if changed && !self.update_status(pw_tx, false).await {
            let message = "The audio engine stopped before the change could be kept; it restarts \
                           from the previous state";
            return (PWCommandResponse::Err(String::from(message)), false);
        }
        (response, true)
    }

    /// Mixyard (#193): reads the status while taking the engine's notifications, so an engine
    /// blocked on a full worker queue still answers. The changes in `unread` before the read are
    /// covered by it; those noted during it stay in `unread`. Returns whether the read
    /// succeeded, and whether a profile change is now in the status and due for saving. After
    /// a failed read the profile change stays unread.
    async fn read_unread(
        &mut self,
        pw_tx: &Manage,
        receiver: &mut mpsc::Receiver<WorkerMessage>,
        initial: bool,
        unread: &mut Unread,
    ) -> (bool, bool) {
        let profile_covered = std::mem::take(&mut unread.profile_changed);
        unread.changed = false;
        let read = self.update_status(pw_tx, initial);
        if !while_noting(read, receiver, unread).await {
            unread.profile_changed |= profile_covered;
            return (false, false);
        }
        (true, profile_covered)
    }

    /// Refreshes `last_status` from the PipeWire manager; false if it could not be reached.
    async fn update_status(&mut self, pw_tx: &Manage, initial: bool) -> bool {
        let mut status = DaemonStatus::default();

        let (cmd_tx, cmd_rx) = oneshot::channel();

        if pw_tx.send(GetAudioConfiguration(cmd_tx)).await.is_err() {
            warn!("Unable to Send GetConfig Request");
            return false;
        }

        let Ok(config) = cmd_rx.await else {
            error!("Unable to Obtain Audio Configuration from Pipewire Manager");
            return false;
        };

        status.audio = config;
        let previous = self.last_status.as_ref().map(|s| &s.audio.profile);
        if !previous.is_some_and(|p| same_profile(p, &status.audio.profile)) {
            self.profile_revision += 1;
        }
        status.audio.profile_revision = self.profile_revision;

        // TODO: We can probably cache this value somewhere instead of querying it every time
        status.config.auto_start = has_autostart().unwrap_or_else(|e| {
            warn!("Unable to obtain autostart status: {}", e);
            false
        });
        status.config.global_settings = *self.settings.read().await;

        if self.patch_broadcast.receiver_count() > 0 && !initial {
            let previous = serde_json::to_value(&self.last_status).unwrap();
            let new = serde_json::to_value(&status).unwrap();

            let patch = diff(&previous, &new);
            if !patch.is_empty() {
                // Something has changed in our config, broadcast it to listeners
                let _ = self.patch_broadcast.send(PatchEvent { data: patch });
            }
        }

        LAST_STATUS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone_from(&status);
        self.last_status = Some(status);
        true
    }

    fn load_profile(&self, path: &PathBuf) -> Result<Profile> {
        info!("[Profile] Loading from {:?}", path);
        // Mixyard: an unreadable profile is moved aside rather than overwritten later; an A/B
        // profile is backed up and migrated to the mix matrix.
        let (mut profile, migrated) = read_profile(path)?;
        if migrated {
            info!("[Profile] Migrated from A/B mixes; saving the result");
        }

        // Mixyard: make the mix matrix consistent (dangling sends, orphan targets, ...).
        // A profile the matrix cannot hold stays as it is on disk.
        let notes = profile.repair_matrix().map_err(|e| {
            anyhow!(
                "The profile at {path:?} does not fit the mix matrix ({e}); it was left as it is"
            )
        })?;
        for note in notes {
            warn!("[Profile] {}", note);
        }

        // This section primarily fixes historical issues with the profile.

        // 1: Attached Physical Devices can be duplicated, clear duplicates.
        for dev in &mut profile.devices.sources.physical_devices {
            let mut seen = HashSet::new();
            dev.attached_devices.retain(|i| seen.insert(i.clone()));
        }

        for dev in &mut profile.devices.targets.physical_devices {
            let mut seen = HashSet::new();
            dev.attached_devices.retain(|i| seen.insert(i.clone()));
        }

        for dev in &mut profile.devices.targets.virtual_devices {
            let mut seen = HashSet::new();
            dev.attached_devices.retain(|i| seen.insert(i.clone()));
        }

        // Mixyard: attachments to real devices and application assignments last for one daemon
        // session. Starting the daemon (also after a crash) must not silently reconnect a
        // microphone or speakers, or move applications; the user sets them up again. The result
        // is written back at once, so the file no longer holds the old choices (and a migrated
        // A/B profile is read only once). This holds until Mixyard's consent and arming model
        // replaces it.
        profile.forget_session_choices();
        if let Err(e) = self.save_profile(path, &profile) {
            warn!("[Profile] Unable to save the new session's profile: {}", e);
        }

        Ok(profile)
    }

    fn save_profile(&self, path: &PathBuf, profile: &Profile) -> Result<()> {
        info!("[Profile] Saving to {:?}", path);
        check_settings_path(path)?;
        write_profile(path, profile)
    }
}

/// Mixyard: whether two profiles hold the same; the order in their maps does not count.
fn same_profile(a: &Profile, b: &Profile) -> bool {
    matches!((serde_json::to_value(a), serde_json::to_value(b)), (Ok(a), Ok(b)) if a == b)
}

/// Mixyard: how long a stopping engine may take. One stuck in a PipeWire
/// request that never completes counts as an unclean stop, so a shutdown
/// never hangs on it.
const ENGINE_STOP_TIMEOUT: Duration = Duration::from_secs(15);

/// Mixyard: how the audio engine stopped.
#[derive(Debug, PartialEq)]
enum EngineStop {
    Clean,
    /// One of its threads panicked, or the manager did (a dropped sender).
    Unclean,
    /// It may still hold the PipeWire graph: no result within [`ENGINE_STOP_TIMEOUT`], or
    /// the matrix filter was leaked.
    Stuck,
}

/// Mixyard: waits for the audio engine's stop result.
async fn engine_stop(stop_receiver: oneshot::Receiver<PipewireStop>) -> EngineStop {
    engine_stop_within(stop_receiver, ENGINE_STOP_TIMEOUT).await
}

async fn engine_stop_within(
    stop_receiver: oneshot::Receiver<PipewireStop>,
    limit: Duration,
) -> EngineStop {
    let stop = match time::timeout(limit, stop_receiver).await {
        Ok(Ok(PipewireStop::Clean)) => EngineStop::Clean,
        Ok(Ok(PipewireStop::Leaked)) => EngineStop::Stuck,
        Ok(_) => EngineStop::Unclean,
        Err(_) => EngineStop::Stuck,
    };
    if stop != EngineStop::Clean {
        error!("[PrimaryWorker] The audio engine did not report a clean stop: {stop:?}");
    }
    stop
}

/// Mixyard: only a clean stop counts as one (see [`engine_stop`]).
async fn engine_stopped_cleanly(stop_receiver: oneshot::Receiver<PipewireStop>) -> bool {
    engine_stop(stop_receiver).await == EngineStop::Clean
}

/// Mixyard: the systemd user unit that `scripts/preview.sh install` writes, if it is there.
fn service_unit() -> Option<PathBuf> {
    let unit = user_config_dir()
        .ok()?
        .join("systemd/user")
        .join(SERVICE_UNIT);
    let text = fs::read_to_string(&unit).ok()?;
    text.contains(SERVICE_UNIT_MARK).then_some(unit)
}

async fn set_autostart(enabled: bool) -> Result<()> {
    // With the service installed, it is what starts Mixyard at login. A desktop entry next to it
    // would start a second daemon, which systemd does not control.
    if service_unit().is_some() {
        let verb = if enabled { "enable" } else { "disable" };
        let output = tokio::process::Command::new("systemctl")
            .args(["--user", verb, SERVICE_UNIT])
            .kill_on_drop(true)
            .output();
        let output = tokio::time::timeout(Duration::from_secs(5), output)
            .await
            .context("systemctl does not answer")?
            .context("Cannot run systemctl")?;
        if !output.status.success() {
            bail!(
                "systemctl --user {verb} {SERVICE_UNIT}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        // One made before the service was installed.
        let entry = get_autostart_file()?;
        if entry.exists() {
            fs::remove_file(entry)?;
        }
        return Ok(());
    }
    if ashpd::is_sandboxed() {
        println!("Running inside Sandbox, using Background Portal");

        let reason = "Run Mixyard on Startup";
        let request = Background::request()
            .identifier(None)
            .reason(reason)
            .auto_start(enabled)
            .dbus_activatable(false)
            .command::<Vec<_>, String>(vec![
                String::from(APP_DAEMON_NAME),
                String::from(BACKGROUND_PARAM),
            ]);

        debug!("Requesting Background Access");

        match request.send().await.and_then(|r| r.response()) {
            Ok(response) => {
                debug!("{response:?}");
            }
            Err(e) => {
                bail!("Failed to request autostart run: {e}");
            }
        };
        Ok(())
    } else {
        debug!("Running Outside Sandbox, manually handling");
        match get_autostart_file() {
            Ok(path) => {
                if path.exists() {
                    fs::remove_file(path.clone())?;
                }
                if enabled {
                    let parent_err = anyhow!("Failed to get Parent Directory");

                    let exe = env::current_exe()?;
                    let exe_path = exe.parent().ok_or(parent_err)?;

                    let mut conf = Ini::new();
                    let exe = exe.to_string_lossy().to_string();
                    let exe_path = exe_path.to_string_lossy().to_string();

                    conf.with_section(Some("Desktop Entry"))
                        .set("Type", "Application")
                        .set("Name", "Mixyard")
                        .set("Comment", "Audio Control and Routing")
                        .set("Path", exe_path)
                        .set("Exec", format!("{exe:?} {BACKGROUND_PARAM}"))
                        .set("Terminal", "false");

                    conf.write_to_file(path)?;
                }
            }
            Err(e) => {
                bail!("Failed to obtain autostart file path: {e}");
            }
        }

        Ok(())
    }
}

fn has_autostart() -> Result<bool> {
    if let Some(unit) = service_unit() {
        // The link that `systemctl --user enable` makes for `WantedBy=default.target`.
        let wants = unit.with_file_name("default.target.wants");
        return Ok(wants.join(SERVICE_UNIT).is_symlink());
    }
    let autostart_file = get_autostart_file()?;
    Ok(autostart_file.exists())
}

/// `$XDG_CONFIG_HOME`, or its default when that is unset or empty (XDG specification).
fn user_config_dir() -> Result<PathBuf> {
    if let Some(config) = env::var_os("XDG_CONFIG_HOME").filter(|c| !c.is_empty()) {
        Ok(PathBuf::from(config))
    } else if let Some(home) = env::var_os("HOME") {
        Ok(PathBuf::from(home).join(".config"))
    } else {
        bail!("Unable to obtain XDG Config Directory")
    }
}

pub fn get_autostart_file() -> Result<PathBuf> {
    let config_dir = user_config_dir()?;

    // Create the Autostart directory if it doesn't exist
    if !config_dir.join("autostart").exists() {
        create_dir_all(config_dir.join("autostart"))?;
    }

    let filename = format!("{APP_ID}.desktop");
    let file_path = config_dir.join("autostart").join(filename);

    // If we're in the sandbox environment, we're already good.
    if ashpd::is_sandboxed() {
        return Ok(file_path);
    }

    // This fixes an issue where the non-flatpak version was placing the autostart into a different
    // location to the flatpak version, and the 'autostart checker' was expecting it to be there.
    //
    // We'll instead defer to where flatpack (via the XDG background portal) places the file,
    // and move any files in the previously wrong place.
    let bad_file = format!("{APP_ID}.{APP_NAME_ID}.desktop");
    let bad_path = config_dir.join("autostart").join(bad_file);
    if bad_path.exists() {
        // If the place we're going already exists, remove it and replace it with ours.
        if file_path.exists() {
            fs::remove_file(&file_path)?;
        }
        fs::rename(bad_path, &file_path)?;
    }

    Ok(file_path)
}

pub enum MessageResult {
    UpdateState,
    Reset,
    None,
}

#[derive(Debug)]
pub enum ManagerMessage {
    Execute(APICommand, oneshot::Sender<PWCommandResponse>),
    GetAudioConfiguration(oneshot::Sender<AudioConfiguration>),
    SetMetering(bool),
    SetAudioQuantum(Option<Quantum>, oneshot::Sender<()>),
    Quit,
}

pub enum WorkerMessage {
    TransientChange,
    ProfileChanged,
    ManagerStopped,
}

/// Mixyard (#193): what the manager reported that `last_status` does not hold yet.
#[derive(Default)]
struct Unread {
    /// The status changed.
    changed: bool,
    /// The profile changed; it is due for saving once a read covers it.
    profile_changed: bool,
    /// The manager stopped.
    stopped: bool,
}

impl Unread {
    fn note(&mut self, message: WorkerMessage) {
        match message {
            WorkerMessage::TransientChange => self.changed = true,
            WorkerMessage::ProfileChanged => {
                self.changed = true;
                self.profile_changed = true;
            }
            WorkerMessage::ManagerStopped => self.stopped = true,
        }
    }
}

/// Mixyard (#193): runs `future` while taking the manager's notifications, so a manager
/// that `future` waits for never blocks on a full worker queue meanwhile.
async fn while_noting<F: std::future::Future>(
    future: F,
    receiver: &mut mpsc::Receiver<WorkerMessage>,
    notes: &mut Unread,
) -> F::Output {
    tokio::pin!(future);
    loop {
        select! {
            output = &mut future => return output,
            Some(message) = receiver.recv() => notes.note(message),
        }
    }
}

pub async fn start_primary_worker(
    message_receiver: mpsc::Receiver<DaemonMessage>,
    shutdown: Stop,
    broadcast_tx: Sender<PatchEvent>,
    meter_tx: Sender<MeterEvent>,
    manager_alive_tx: watch::Sender<bool>,
    config_path: PathBuf,
    settings: Arc<RwLock<GlobalSettings>>,
) -> Result<()> {
    let mut manager =
        PrimaryWorker::new(shutdown, broadcast_tx, meter_tx, manager_alive_tx, settings);
    manager.run(message_receiver, config_path).await
}

#[cfg(test)]
mod tests {
    //! Mixyard: a change is acknowledged only once the session's state holds it, so an engine
    //! restart right after the acknowledgement cannot undo it.
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::broadcast;
    use ulid::Ulid;

    fn worker() -> PrimaryWorker {
        let (patch, _) = broadcast::channel(4);
        let (meter, _) = broadcast::channel(4);
        let (alive, _) = watch::channel(true);
        let settings = Arc::new(RwLock::new(GlobalSettings::default()));
        PrimaryWorker::new(Stop::new(), patch, meter, alive, settings)
    }

    /// A stand-in for the engine: it applies the change, then either answers the status request
    /// (`stays`) or stops, dropping its end of the channel before the worker takes the state.
    fn engine(stays: bool) -> (Manage, task::JoinHandle<()>) {
        let (tx, mut rx) = mpsc::channel(8);
        let handle = tokio::spawn(async move {
            match rx.recv().await {
                Some(ManagerMessage::Execute(_, reply)) => {
                    let _ = reply.send(PWCommandResponse::Ok);
                }
                Some(ManagerMessage::SetAudioQuantum(_, reply)) => {
                    let _ = reply.send(());
                }
                other => panic!("unexpected first message: {other:?}"),
            }
            if !stays {
                return;
            }
            match rx.recv().await {
                Some(ManagerMessage::GetAudioConfiguration(reply)) => {
                    let _ = reply.send(AudioConfiguration::default());
                }
                other => panic!("expected a status request, got {other:?}"),
            }
        });
        (tx, handle)
    }

    async fn run_pipewire(stays: bool) -> PWCommandResponse {
        let (pw_tx, engine) = engine(stays);
        let (tx, rx) = oneshot::channel();
        let command = APICommand::RemoveNode(Ulid::nil());
        let _ = worker()
            .handle_message(&pw_tx, DaemonMessage::RunPipewire(command, tx))
            .await;
        engine.await.unwrap();
        rx.await.unwrap()
    }

    async fn set_quantum(stays: bool) -> (DaemonResponse, MessageResult) {
        let (pw_tx, engine) = engine(stays);
        let (tx, rx) = oneshot::channel();
        let command = DaemonCommand::SetAudioQuantum(None);
        let result = worker()
            .handle_message(&pw_tx, DaemonMessage::RunDaemon(command, tx))
            .await;
        engine.await.unwrap();
        (rx.await.unwrap(), result)
    }

    #[tokio::test]
    async fn a_change_is_acknowledged_once_the_state_is_taken() {
        assert!(matches!(run_pipewire(true).await, PWCommandResponse::Ok));
        let (response, result) = set_quantum(true).await;
        assert!(matches!(response, DaemonResponse::Ok));
        assert!(matches!(result, MessageResult::Reset));
    }

    /// Mixyard: only a clean stop result is clean; no result at all, or a leaked matrix filter,
    /// is a stuck engine, which ends the daemon rather than being restarted beside.
    #[tokio::test]
    async fn an_engine_without_a_stop_result_is_stuck() {
        let limit = Duration::from_millis(20);
        let stop = |result: Option<PipewireStop>| async move {
            let (tx, rx) = oneshot::channel();
            if let Some(result) = result {
                let _ = tx.send(result);
                engine_stop_within(rx, limit).await
            } else {
                // The sender stays alive: no result, no drop.
                let stop = engine_stop_within(rx, limit).await;
                drop(tx);
                stop
            }
        };
        assert_eq!(stop(Some(PipewireStop::Clean)).await, EngineStop::Clean);
        assert_eq!(stop(Some(PipewireStop::Unclean)).await, EngineStop::Unclean);
        assert_eq!(stop(Some(PipewireStop::Leaked)).await, EngineStop::Stuck);
        assert_eq!(stop(None).await, EngineStop::Stuck);
        let (tx, rx) = oneshot::channel::<PipewireStop>();
        drop(tx);
        assert_eq!(engine_stop_within(rx, limit).await, EngineStop::Unclean);
    }

    /// A stand-in for an engine that, before it answers each of its first `busy` status
    /// requests, reports more changes than the worker queue holds, as the real one may while
    /// it starts, and answers once the worker took them. Later requests are answered at once.
    /// Counts the requests it answered.
    fn busy_engine(busy: usize) -> (Manage, mpsc::Receiver<WorkerMessage>, Arc<AtomicUsize>) {
        let (tx, mut rx) = mpsc::channel(8);
        let (worker_tx, worker_rx) = mpsc::channel(4);
        let answered = Arc::new(AtomicUsize::new(0));
        let count = answered.clone();
        tokio::spawn(async move {
            let _ = worker_tx.send(WorkerMessage::ProfileChanged).await;
            for round in 0.. {
                if round < busy {
                    for _ in 0..16 {
                        let _ = worker_tx.send(WorkerMessage::TransientChange).await;
                    }
                    // Answer once the worker took them all, so no change is left for later.
                    while worker_tx.capacity() < worker_tx.max_capacity() {
                        task::yield_now().await;
                    }
                }
                let Some(ManagerMessage::GetAudioConfiguration(reply)) = rx.recv().await else {
                    break;
                };
                count.fetch_add(1, Ordering::SeqCst);
                let _ = reply.send(AudioConfiguration::default());
            }
        });
        (tx, worker_rx, answered)
    }

    /// Mixyard (#193): a status read takes the engine's notifications meanwhile; without that,
    /// an engine blocked on the full queue never answers. A profile change is due for saving
    /// once a read covers it, not when it is noted.
    #[tokio::test]
    async fn the_status_is_read_while_the_engine_reports_changes() {
        let limit = Duration::from_secs(5);
        let (pw_tx, mut worker_rx, answered) = busy_engine(2);
        let mut worker = worker();
        let mut unread = Unread {
            changed: true,
            ..Unread::default()
        };

        // The engine reports a profile change, then overfills the queue before it answers.
        let read = worker.read_unread(&pw_tx, &mut worker_rx, true, &mut unread);
        let read = time::timeout(limit, read)
            .await
            .expect("the engine blocked");
        assert_eq!(read, (true, false), "the change came during the read");
        assert!(unread.changed && unread.profile_changed && !unread.stopped);

        // The next read covers it; the engine overfills the queue again meanwhile.
        let read = worker.read_unread(&pw_tx, &mut worker_rx, false, &mut unread);
        let read = time::timeout(limit, read)
            .await
            .expect("the engine blocked");
        assert_eq!(read, (true, true));
        assert!(unread.changed && !unread.profile_changed);

        // A quiet engine: nothing is left unread.
        let read = worker.read_unread(&pw_tx, &mut worker_rx, false, &mut unread);
        let read = time::timeout(limit, read)
            .await
            .expect("the engine blocked");
        assert_eq!(read, (true, false));
        assert!(!unread.changed && !unread.profile_changed);
        assert_eq!(answered.load(Ordering::SeqCst), 3);

        // A read that fails (the engine is gone) leaves the profile change unread.
        let (gone_tx, _) = mpsc::channel(1);
        unread.changed = true;
        unread.profile_changed = true;
        let read = worker.read_unread(&gone_tx, &mut worker_rx, false, &mut unread);
        assert_eq!(read.await, (false, false));
        assert!(unread.profile_changed);

        // Without taking the notifications, the engine never answers.
        let (pw_tx, _worker_rx, _) = busy_engine(1);
        let short = Duration::from_millis(200);
        let plain = time::timeout(short, worker.update_status(&pw_tx, true)).await;
        assert!(
            plain.is_err(),
            "without taking the notifications the engine never answers"
        );
    }

    /// Mixyard (#184): a command decided on an older profile does not reach the engine.
    #[tokio::test]
    async fn a_command_runs_only_at_its_profile_revision() {
        let (pw_tx, mut rx) = mpsc::channel(8);
        let engine = tokio::spawn(async move {
            // Its profile gets a mix with each command, and one from elsewhere after the first.
            let (mut profile, mut executed) = (Profile::default(), 0);
            while let Some(message) = rx.recv().await {
                match message {
                    ManagerMessage::Execute(_, reply) => {
                        executed += 1;
                        profile.mixes.push(mix());
                        let _ = reply.send(PWCommandResponse::Ok);
                    }
                    ManagerMessage::GetAudioConfiguration(reply) => {
                        let audio = AudioConfiguration {
                            profile: profile.clone(),
                            ..AudioConfiguration::default()
                        };
                        let _ = reply.send(audio);
                    }
                    ManagerMessage::SetMetering(_) => profile.mixes.push(mix()),
                    other => panic!("unexpected message: {other:?}"),
                }
            }
            executed
        });
        let mut worker = worker();
        assert!(worker.update_status(&pw_tx, true).await);
        let start = worker.profile_revision;
        assert!(worker.update_status(&pw_tx, false).await);
        assert_eq!(worker.profile_revision, start, "nothing changed");
        async fn at(
            worker: &mut PrimaryWorker,
            pw_tx: &Manage,
            revision: u64,
        ) -> Option<(u64, PWCommandResponse)> {
            let (tx, rx) = oneshot::channel();
            let command = APICommand::RemoveNode(Ulid::nil());
            let message = DaemonMessage::RunPipewireAt(revision, command, tx);
            let _ = worker.handle_message(pw_tx, message).await;
            rx.await.unwrap()
        }

        let Some((next, PWCommandResponse::Ok)) = at(&mut worker, &pw_tx, start).await else {
            panic!("the command did not run");
        };
        assert!(next > start);
        assert!(at(&mut worker, &pw_tx, start).await.is_none(), "own change");
        // A change that this worker has not read yet.
        pw_tx.send(SetMetering(true)).await.unwrap();
        assert!(at(&mut worker, &pw_tx, next).await.is_none(), "elsewhere");
        let now = worker.profile_revision;
        assert!(at(&mut worker, &pw_tx, now).await.is_some());
        drop(pw_tx);
        assert_eq!(engine.await.unwrap(), 2);
    }

    fn mix() -> pipeweaver_profile::Mix {
        pipeweaver_profile::Mix {
            id: Ulid::generate(),
            name: String::from("Mix"),
        }
    }

    #[tokio::test]
    async fn a_change_the_engine_could_not_keep_is_an_error() {
        assert!(matches!(
            run_pipewire(false).await,
            PWCommandResponse::Err(_)
        ));
        let (response, result) = set_quantum(false).await;
        assert!(matches!(response, DaemonResponse::Err(_)));
        assert!(matches!(result, MessageResult::None));
    }
}
