use crate::handler::pipewire::components::audio_filters::pwv::effects::EFFECTS;
use crate::{APP_NAME, ICON};
use anyhow::{Result, bail};
use mixyard::dsp::rack;

use image::GenericImageView;

use crate::handler::messaging::DaemonMessage;
use crate::handler::packet::{Messenger, device_cut_ahead, handle_packet, takes_back};
use crate::handler::primary_worker::last_status;
use crate::servers::http_server::{PatchEvent, next_event};
use crate::stop::Stop;
use ksni::menu::{CheckmarkItem, StandardItem};
use ksni::{Category, Icon, MenuItem, Status, ToolTip, Tray, TrayMethods};
use log::{debug, warn};
#[cfg(test)]
use pipeweaver_ipc::commands::DaemonResponse;
use pipeweaver_ipc::commands::{
    APICommand, DaemonCommand, DaemonRequest, DaemonStatus, PWCommandResponse,
};

use pipeweaver_profile::{ButtonMute, DeviceDescription, Filter};
use pipeweaver_shared::{FilterState, FilterValue, MuteState};
use std::sync::LazyLock;
use std::time::Duration;
use tokio::sync::mpsc::Sender;
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use ulid::Ulid;

enum TrayMessages {
    Activate,
    /// With the engine the menu was made for ([`Menu::engine`]).
    Run(Vec<APICommand>, watch::Receiver<bool>),
    Quit,
}

/// How long changes may collect before the menu is made anew: a dragged fader makes many.
const REFRESH_AFTER: Duration = Duration::from_millis(200);

/// Mixyard: a channel as the menu shows it.
#[derive(Debug, Clone)]
struct Channel {
    name: String,
    output: bool,
    muted: bool,
    /// A source that its mute buttons silence in some mixes only.
    partly: bool,
    /// What mutes or unmutes it.
    switch: Vec<APICommand>,
    /// The effects' filter, and whether they are on.
    effects: Option<(Ulid, bool)>,
}

fn effects(filters: &[Filter], status: &DaemonStatus) -> Option<(Ulid, bool)> {
    filters.iter().find_map(|filter| {
        let config = status.audio.filter_config.get(&filter.id)?;
        if config.identifier != EFFECTS || config.state != FilterState::Running {
            return None;
        }
        let on = config.parameters.iter().find(|p| p.symbol == "enabled")?;
        Some((filter.id, matches!(on.value, FilterValue::Bool(true))))
    })
}

fn channels(status: &DaemonStatus) -> Vec<Channel> {
    let devices = &status.audio.profile.devices;
    let profile = &status.audio.profile;
    let source = |device: &DeviceDescription, filters: &[Filter]| {
        let mute = profile.button_mute(device.id);
        let (buttons, press) = profile.mute_switch(device.id);
        let command = |button| match press {
            true => APICommand::AddSourceMuteTarget(device.id, button),
            false => APICommand::DelSourceMuteTarget(device.id, button),
        };
        Channel {
            name: device.name.clone(),
            output: false,
            muted: mute == ButtonMute::EveryMix,
            partly: mute == ButtonMute::SomeMixes,
            switch: buttons.into_iter().map(command).collect(),
            effects: effects(filters, status),
        }
    };
    let target = |device: &DeviceDescription, mute: MuteState, filters: &[Filter]| {
        let muted = mute == MuteState::Muted;
        let next = if muted {
            MuteState::Unmuted
        } else {
            MuteState::Muted
        };
        Channel {
            name: device.name.clone(),
            output: true,
            muted,
            partly: false,
            switch: vec![APICommand::SetTargetMuteState(device.id, next)],
            effects: effects(filters, status),
        }
    };
    let (sources, targets) = (&devices.sources, &devices.targets);
    (sources.physical_devices.iter())
        .map(|d| source(&d.description, &d.filters))
        .chain((sources.virtual_devices.iter()).map(|d| source(&d.description, &d.filters)))
        .chain(
            (targets.physical_devices.iter())
                .map(|d| target(&d.description, d.mute_state, &d.filters)),
        )
        .chain(
            (targets.virtual_devices.iter())
                .map(|d| target(&d.description, d.mute_state, &d.filters)),
        )
        .collect()
}

pub async fn spawn_tray(
    mut shutdown: Stop,
    sender: Messenger,
    mut changes: broadcast::Receiver<PatchEvent>,
    mut alive: watch::Receiver<bool>,
) -> Result<()> {
    debug!("Spawning Tray");

    let (icon_tx, mut icon_rx) = mpsc::channel(20);
    // Requests wait for the daemon, which may wait for PipeWire: the menu, and "Stop" in it, may
    // not. They run one after the other.
    let (request_tx, request_rx) = mpsc::channel(20);
    tokio::spawn(run_requests(request_rx, sender));
    let icon = TrayIcon {
        tx: icon_tx,
        menu: current_menu(&mut alive),
    };
    let handle = icon
        .disable_dbus_name(ashpd::is_sandboxed())
        .assume_sni_available(true)
        .spawn()
        .await?;

    loop {
        tokio::select! {
            Some(msg) = icon_rx.recv() => {
                match msg {
                    TrayMessages::Activate => {
                        debug!("Activate Triggered");
                        let open = DaemonRequest::Daemon(DaemonCommand::OpenInterface);
                        let _ = request_tx.try_send((open, alive.clone()));
                    },
                    TrayMessages::Run(commands, engine) => {
                        for command in commands {
                            let request = DaemonRequest::Pipewire(command);
                            let _ = request_tx.try_send((request, engine.clone()));
                        }
                    }
                    TrayMessages::Quit => {
                        debug!("Quit Triggered");
                        shutdown.trigger();
                        break;
                    }
                }
            },
            // The end of the changes is the daemon's.
            Some(_) = next_event(&mut changes) => {
                tokio::time::sleep(REFRESH_AFTER).await;
                changes = changes.resubscribe();
                let menu = current_menu(&mut alive);
                handle.update(|tray| tray.menu = menu).await;
            }
            // The first status of an engine that started is no change.
            Ok(()) = alive.changed() => {
                let menu = current_menu(&mut alive);
                handle.update(|tray| tray.menu = menu).await;
            }
            () = shutdown.recv() => {
                break;
            }
        }
    }

    debug!("Stopping Tray");
    if !handle.is_closed() {
        handle.shutdown();
    }

    // Remove the temporary icon file
    debug!("Tray Stopped");
    Ok(())
}

/// What the menu shows, and for which engine.
struct Menu {
    channels: Vec<Channel>,
    /// Reports a change once this engine stopped, also if the next one runs already.
    engine: watch::Receiver<bool>,
}

/// The channels now, or none while there is no engine that could change them.
fn current_menu(alive: &mut watch::Receiver<bool>) -> Menu {
    let channels = match *alive.borrow_and_update() {
        true => channels(&last_status()),
        false => vec![],
    };
    Menu {
        channels,
        engine: alive.clone(),
    }
}

/// Run the menu's requests. A change is for the engine its menu was made for, and dropped once that
/// stopped: a microphone must not be unmuted whenever the next one comes.
async fn run_requests(
    mut requests: mpsc::Receiver<(DaemonRequest, watch::Receiver<bool>)>,
    sender: Messenger,
) {
    while let Some((request, engine)) = requests.recv().await {
        let result = match request {
            DaemonRequest::Pipewire(command) => run_change(command, &sender, engine).await,
            request => handle_packet(request, &sender).await.map(|_| ()),
        };
        if let Err(e) = result {
            warn!("A request from the tray menu failed: {e}");
        }
    }
}

/// A change by the engine that runs now, or by none: the worker leaves out a command whose answer
/// nobody waits for. Only what takes a device back holds for whichever comes next.
async fn run_change(
    command: APICommand,
    sender: &Messenger,
    mut engine: watch::Receiver<bool>,
) -> Result<()> {
    let takes_back = takes_back(&command);
    if !takes_back && (engine.has_changed()? || !*engine.borrow()) {
        bail!("the audio engine it was for does not run");
    }
    let _cut = device_cut_ahead(&command);
    let (tx, rx) = oneshot::channel();
    let answer = async {
        sender.send(DaemonMessage::RunPipewire(command, tx)).await?;
        anyhow::Ok(rx.await?)
    };
    tokio::select! {
        answer = answer => match answer? {
            PWCommandResponse::Err(e) => bail!(e),
            _ => Ok(()),
        },
        // Any change: it stopped, even if the next one runs already.
        _ = engine.changed(), if !takes_back => bail!("the audio engine stopped"),
    }
}

struct TrayIcon {
    tx: Sender<TrayMessages>,
    menu: Menu,
}

impl TrayIcon {
    /// A line of the menu that is on or off. It keeps its engine with its commands: a click may
    /// come when the tray has another already and this line is still shown.
    fn switch(&self, label: String, on: bool, commands: Vec<APICommand>) -> MenuItem<Self> {
        let engine = self.menu.engine.clone();
        CheckmarkItem {
            label,
            checked: on,
            activate: Box::new(move |this: &mut TrayIcon| {
                let _ = this
                    .tx
                    .try_send(TrayMessages::Run(commands.clone(), engine.clone()));
            }),
            ..Default::default()
        }
        .into()
    }

    fn mute(&self, channel: &Channel) -> MenuItem<Self> {
        let name = label(&channel.name);
        let releases = |c: &APICommand| matches!(c, APICommand::DelSourceMuteTarget(..));
        let text = match channel.partly {
            false => format!("Mute {name}"),
            true if channel.switch.iter().any(releases) => {
                format!("Unmute {name} (muted in some mixes)")
            }
            true => format!("Mute {name} (muted in some mixes)"),
        };
        self.switch(text, channel.muted, channel.switch.clone())
    }
}

impl Tray for TrayIcon {
    fn id(&self) -> String {
        APP_NAME.to_string()
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.tx.try_send(TrayMessages::Activate);
    }
    fn category(&self) -> Category {
        Category::SystemServices
    }
    fn title(&self) -> String {
        APP_NAME.to_string()
    }
    fn status(&self) -> Status {
        Status::Active
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        static TRAY_ICON: LazyLock<Icon> = LazyLock::new(|| {
            let img = image::load_from_memory_with_format(ICON, image::ImageFormat::Png)
                .expect("Unable to Load Image");

            let (width, height) = img.dimensions();
            let mut data = img.into_rgba8().into_vec();

            for pixel in data.as_chunks_mut::<4>().0 {
                pixel.rotate_right(1) // RGBA to ARGB
            }

            Icon {
                width: width as i32,
                height: height as i32,
                data,
            }
        });

        vec![TRAY_ICON.clone()]
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: String::from(APP_NAME),
            description: String::from("Mixyard Audio Router"),
            ..Default::default()
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let mut menu = vec![
            StandardItem {
                label: String::from("Open Mixyard"),
                activate: Box::new(|this: &mut TrayIcon| {
                    let _ = this.tx.try_send(TrayMessages::Activate);
                }),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
        ];
        for output in [false, true] {
            let side = self.menu.channels.iter().filter(|c| c.output == output);
            let before = menu.len();
            menu.extend(side.map(|channel| self.mute(channel)));
            if menu.len() > before {
                menu.push(MenuItem::Separator);
            }
        }
        let before = menu.len();
        for channel in &self.menu.channels {
            if let Some((filter, on)) = channel.effects {
                let enabled = rack::id::ENABLED as u32;
                menu.push(self.switch(
                    format!("Effects on {}", label(&channel.name)),
                    on,
                    vec![APICommand::SetFilterValue(
                        filter,
                        enabled,
                        FilterValue::Bool(!on),
                    )],
                ));
            }
        }
        if menu.len() > before {
            menu.push(MenuItem::Separator);
        }
        menu.push(
            StandardItem {
                label: String::from("Stop Mixyard"),
                activate: Box::new(|this: &mut TrayIcon| {
                    let _ = this.tx.try_send(TrayMessages::Quit);
                }),
                ..Default::default()
            }
            .into(),
        );
        menu
    }
}

/// A name in a menu, where an underscore would mark an access key.
fn label(name: &str) -> String {
    name.replace('_', "__")
}

#[cfg(test)]
mod tests {
    use super::*;
    use pipeweaver_profile::Profile;

    #[tokio::test]
    async fn a_change_that_waits_when_the_engine_stops_is_given_up() {
        let (sender, mut queue) = mpsc::channel(4);
        let (engine, alive) = watch::channel(true);
        let command = || APICommand::SetTargetMuteState(Ulid::nil(), MuteState::Unmuted);
        let change = tokio::spawn({
            let alive = alive.clone();
            let sender = sender.clone();
            async move { run_change(command(), &sender, alive).await }
        });
        let Some(DaemonMessage::RunPipewire(_, answer)) = queue.recv().await else {
            panic!("no command");
        };
        assert!(!answer.is_closed());
        engine.send(false).unwrap();
        engine.send(true).unwrap();
        assert!(change.await.unwrap().is_err());
        assert!(answer.is_closed(), "the worker sees that nobody waits");
        engine.send(false).unwrap();
        assert!(run_change(command(), &sender, alive).await.is_err());
        assert!(queue.try_recv().is_err(), "nothing is asked of no engine");
    }

    #[tokio::test]
    async fn a_change_behind_a_request_that_outlasts_the_engine_is_dropped() {
        let (sender, mut queue) = mpsc::channel(4);
        let (running, mut alive) = watch::channel(true);
        let engine = current_menu(&mut alive).engine;
        let (requests, waiting) = mpsc::channel(4);
        let open = DaemonRequest::Daemon(DaemonCommand::OpenInterface);
        let unmute = APICommand::SetTargetMuteState(Ulid::nil(), MuteState::Unmuted);
        let unmute = DaemonRequest::Pipewire(unmute);
        requests.try_send((open, engine.clone())).unwrap();
        requests.try_send((unmute, engine)).unwrap();
        drop(requests);
        let run = tokio::spawn(run_requests(waiting, sender));
        let Some(DaemonMessage::RunDaemon(_, answer)) = queue.recv().await else {
            panic!("no request to open the UI");
        };
        running.send(false).unwrap();
        running.send(true).unwrap();
        answer.send(DaemonResponse::Ok).unwrap();
        run.await.unwrap();
        assert!(queue.recv().await.is_none(), "the next engine gets nothing");
    }

    #[test]
    fn the_menu_has_a_mute_for_every_channel_that_says_what_it_does_next() {
        let mut status = DaemonStatus::default();
        status.audio.profile = Profile::base_settings();
        let targets = &mut status.audio.profile.devices.targets.virtual_devices;
        targets[0].mute_state = MuteState::Muted;
        let output = targets[0].description.id;

        let found = channels(&status);
        let sources = found.iter().filter(|c| !c.output).count();
        assert_eq!(
            sources,
            status.audio.profile.devices.sources.virtual_devices.len()
        );
        assert!(found.iter().any(|c| c.output && c.muted));

        let (tx, mut rx) = mpsc::channel(4);
        let (running, engine) = watch::channel(true);
        let mut tray = TrayIcon {
            tx,
            menu: Menu {
                channels: found,
                engine,
            },
        };
        let menu = tray.menu();
        let item = menu.iter().find_map(|item| match item {
            MenuItem::Checkmark(item) if item.label == "Mute Chat Mic" => Some(item),
            _ => None,
        });
        let item = item.expect("the output has a line");
        assert!(item.checked);
        (item.activate)(&mut tray);
        assert!(matches!(
            rx.try_recv(),
            Ok(TrayMessages::Run(commands, _))
                if matches!(commands[..], [APICommand::SetTargetMuteState(id, MuteState::Unmuted)] if id == output)
        ));
        // The next engine is there, and the tray knows it, before the old line is clicked.
        running.send(false).unwrap();
        running.send(true).unwrap();
        tray.menu.engine.mark_unchanged();
        (item.activate)(&mut tray);
        let Ok(TrayMessages::Run(_, engine)) = rx.try_recv() else {
            panic!("no change");
        };
        assert!(engine.has_changed().unwrap(), "it is for the old engine");
        assert_eq!(label("my_mic"), "my__mic");
    }
}
