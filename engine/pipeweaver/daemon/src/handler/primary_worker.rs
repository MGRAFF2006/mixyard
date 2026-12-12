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
use anyhow::{Result, anyhow};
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
use std::sync::Arc;
use std::time::Duration;
use std::{env, fs};
use tokio::sync::broadcast::Sender;
use tokio::sync::{RwLock, mpsc, oneshot, watch};
use tokio::time::sleep;
use tokio::{select, task, time};

type Manage = mpsc::Sender<ManagerMessage>;

pub struct PrimaryWorker {
    last_status: Option<DaemonStatus>,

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
            let mut notes = StartNotes::default();
            let ready = loop {
                select! {
                    ready = &mut ready_receiver => break Some(ready),
                    Some(message) = worker_receiver.recv() => notes.note(message),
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

            // Load the initial status and set the manager as alive. Mixyard (#193): see
            // report_started.
            let started = self
                .report_started(&command_sender, &mut worker_receiver, &mut notes)
                .await;
            let mut profile_changed = notes.profile_changed;
            let mut early_stop = notes.stopped;
            // Mixyard (#193): a change during the start's last status read, read below.
            let mut refresh = started && notes.changed;

            loop {
                // Mixyard (#193): the manager stopped while this worker waited for it.
                if std::mem::take(&mut early_stop) {
                    break;
                }
                select! {
                    // Mixyard (#193): a change left from the start, read while taking the
                    // notifications. A change during this read is read on a later turn, so the
                    // other branches are served in between.
                    _ = std::future::ready(()), if refresh => {
                        let notes = self
                            .read_status_noting(&command_sender, &mut worker_receiver)
                            .await;
                        refresh = notes.changed;
                        profile_changed |= notes.profile_changed;
                        if notes.stopped {
                            break;
                        }
                    }
                    Some(message) = message_receiver.recv() => {
                        match self.handle_message(&command_sender, message).await {
                            MessageResult::UpdateState => {
                                self.update_status(&command_sender, false).await;
                                profile_changed = true;
                            }
                            MessageResult::Reset => {
                                // Restart the Pipewire Manager, so continue on the main loop
                                info!("[PrimaryWorker] Restarting Pipewire Manager, Saving Profile");

                                // We should fetch the 'latest' profile from the PipeWire runner.
                                // Mixyard: bounded, so a stalled engine still gets the stop below
                                // (and its deadline); the last status is saved instead.
                                if time::timeout(
                                    ENGINE_STOP_TIMEOUT,
                                    self.update_status(&command_sender, false),
                                )
                                .await
                                .is_err()
                                {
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
                                    while let Some(message) = worker_receiver.recv().await {
                                        if matches!(message, WorkerMessage::ManagerStopped) {
                                            break;
                                        }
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
                    }

                    Some(message) = worker_receiver.recv() => {
                        match message {
                            WorkerMessage::TransientChange => {
                                // A physical device has changed, we need to update the main
                                // status to include it.
                                self.update_status(&command_sender, false).await;
                            }
                            WorkerMessage::ProfileChanged => {
                                // Something's been changed in the Profile
                                self.update_status(&command_sender, false).await;
                                profile_changed = true;
                            }
                            // Something's stopped the manager, we need to restart it.
                            WorkerMessage::ManagerStopped => break,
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
                        let _ = set_autostart(enabled).await;
                    }
                }
                let _ = tx.send(DaemonResponse::Ok);
                update = true;
            }
            DaemonMessage::RunPipewire(command, response) => {
                let (tx, rx) = oneshot::channel();
                if let Err(e) = pw_tx.send(Execute(command, tx)).await {
                    let _ = response.send(PWCommandResponse::Err(e.to_string()));
                    return MessageResult::None;
                }
                match rx.await {
                    Ok(command_response) => {
                        // Mixyard: take the session's new state before acknowledging a change, so
                        // an engine restart right after it continues from that state. If the
                        // engine is already gone, the change cannot be kept: say so.
                        let changed = !matches!(command_response, PWCommandResponse::Err(_));
                        if changed && !self.update_status(pw_tx, false).await {
                            let message = "The audio engine stopped before the change could be kept; \
                                           it restarts from the previous state";
                            let _ = response.send(PWCommandResponse::Err(String::from(message)));
                            return MessageResult::None;
                        }
                        let _ = response.send(command_response);
                        update = true;
                    }
                    Err(e) => {
                        let _ = response.send(PWCommandResponse::Err(e.to_string()));
                    }
                }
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

    /// Mixyard (#193): reads the status once the engine is ready, then reports the engine
    /// alive. An engine that stopped while starting, or whose status could not be read, is not
    /// reported alive. A change during the last read stays in `notes.changed`, for the main
    /// loop to read.
    async fn report_started(
        &mut self,
        pw_tx: &Manage,
        receiver: &mut mpsc::Receiver<WorkerMessage>,
        notes: &mut StartNotes,
    ) -> bool {
        if notes.stopped || !self.read_first_status(pw_tx, receiver, notes).await {
            return false;
        }
        if notes.stopped {
            return false;
        }
        let _ = self.manager_alive.send(true);
        true
    }

    /// Mixyard (#193): reads the status while taking the engine's notifications, so an engine
    /// blocked on a full worker queue still answers. Returns what it noted meanwhile.
    async fn read_status_noting(
        &mut self,
        pw_tx: &Manage,
        receiver: &mut mpsc::Receiver<WorkerMessage>,
    ) -> StartNotes {
        let mut notes = StartNotes::default();
        let read = self.update_status(pw_tx, false);
        while_noting(read, receiver, &mut notes).await;
        notes
    }

    /// Mixyard (#193): reads the status once the engine is ready. The engine's notifications
    /// are taken meanwhile, so an engine blocked on a full worker queue still answers; a change
    /// during a read is read again, a few times at most. False if a read failed.
    async fn read_first_status(
        &mut self,
        pw_tx: &Manage,
        receiver: &mut mpsc::Receiver<WorkerMessage>,
        notes: &mut StartNotes,
    ) -> bool {
        let mut initial = true;
        for _ in 0..FIRST_STATUS_READS {
            // The read covers every change before it.
            notes.changed = false;
            let read = self.update_status(pw_tx, initial);
            if !while_noting(read, receiver, notes).await {
                return false;
            }
            if notes.stopped || !notes.changed {
                break;
            }
            initial = false;
        }
        true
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

/// Mixyard: how long a stopping engine may take. One stuck in a PipeWire
/// request that never completes counts as an unclean stop, so a shutdown
/// never hangs on it.
const ENGINE_STOP_TIMEOUT: Duration = Duration::from_secs(15);
/// Mixyard (#193): the most status reads before the engine is reported alive. A change
/// during the last one is read by the main loop.
const FIRST_STATUS_READS: usize = 4;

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

async fn set_autostart(enabled: bool) -> Result<()> {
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
    let autostart_file = get_autostart_file()?;
    Ok(autostart_file.exists())
}

pub fn get_autostart_file() -> Result<PathBuf> {
    let config_dir = if let Ok(config) = env::var("XDG_CONFIG_HOME") {
        config
    } else if let Ok(home) = env::var("HOME") {
        format!("{home}/.config")
    } else {
        bail!("Unable to obtain XDG Config Directory")
    };

    // Create the Autostart directory if it doesn't exist
    if !PathBuf::from(format!("{config_dir}/autostart")).exists() {
        create_dir_all(format!("{config_dir}/autostart"))?;
    }

    let filename = format!("{APP_ID}.desktop");
    let file_path = PathBuf::from(&config_dir).join("autostart").join(filename);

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
    let bad_path = PathBuf::from(&config_dir).join("autostart").join(bad_file);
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

/// Mixyard (#193): what the manager reported while the worker waited for its start.
#[derive(Default)]
struct StartNotes {
    changed: bool,
    profile_changed: bool,
    stopped: bool,
}

impl StartNotes {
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
    notes: &mut StartNotes,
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

    async fn first_status(busy: usize) -> (bool, StartNotes, usize) {
        let (pw_tx, mut worker_rx, answered) = busy_engine(busy);
        let mut notes = StartNotes::default();
        let mut worker = worker();
        let read = worker.read_first_status(&pw_tx, &mut worker_rx, &mut notes);
        let read = time::timeout(Duration::from_secs(5), read).await;
        let read = read.expect("the engine blocked");
        (read, notes, answered.load(Ordering::SeqCst))
    }

    /// Mixyard (#193): the status reads after the start take the engine's notifications
    /// meanwhile; without that, an engine blocked on the full queue never answers.
    #[tokio::test]
    async fn the_first_status_is_read_while_the_engine_reports_changes() {
        // Changes during the first two reads: a third, quiet read follows.
        let (read, notes, answered) = first_status(2).await;
        assert!(read && notes.profile_changed && !notes.changed && !notes.stopped);
        assert_eq!(answered, 3);

        // An engine that keeps changing is still reported, after a bounded number of reads.
        let (read, notes, answered) = first_status(usize::MAX).await;
        assert!(read && notes.changed);
        assert_eq!(answered, FIRST_STATUS_READS);

        // A change during the last read is left for the main loop, which reads it while
        // taking notifications: once more if the engine keeps changing (here before its fifth
        // answer), and then no more once it is quiet.
        let (pw_tx, mut worker_rx, answered) = busy_engine(FIRST_STATUS_READS + 1);
        let (alive, alive_rx) = watch::channel(false);
        let mut worker = worker();
        worker.manager_alive = alive;
        let mut notes = StartNotes::default();
        let started = worker.report_started(&pw_tx, &mut worker_rx, &mut notes);
        let started = time::timeout(Duration::from_secs(5), started).await;
        assert_eq!(started.ok(), Some(true), "the engine blocked");
        assert!(*alive_rx.borrow() && notes.changed);
        assert_eq!(answered.load(Ordering::SeqCst), FIRST_STATUS_READS);
        for (reads, changed) in [
            (FIRST_STATUS_READS + 1, true),
            (FIRST_STATUS_READS + 2, false),
        ] {
            let refresh = worker.read_status_noting(&pw_tx, &mut worker_rx);
            let notes = time::timeout(Duration::from_secs(5), refresh).await;
            let notes = notes.expect("the engine blocked");
            assert_eq!(notes.changed, changed);
            assert_eq!(answered.load(Ordering::SeqCst), reads);
        }

        // Without taking the notifications, the engine never answers.
        let (pw_tx, _worker_rx, _) = busy_engine(1);
        let short = Duration::from_millis(200);
        let plain = time::timeout(short, worker.update_status(&pw_tx, true)).await;
        assert!(plain.is_err(), "without the notes the engine never answers");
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
