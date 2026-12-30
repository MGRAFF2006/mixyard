use crate::handler::pipewire::components::audio_filters::pwv::effects::EFFECTS;
use crate::{APP_NAME, ICON};
use anyhow::Result;
use mixyard::dsp::rack;

use image::GenericImageView;

use crate::handler::packet::{Messenger, handle_packet};
use crate::handler::primary_worker::last_status;
use crate::servers::http_server::{PatchEvent, next_event};
use crate::stop::Stop;
use ksni::menu::{CheckmarkItem, StandardItem};
use ksni::{Category, Icon, MenuItem, Status, ToolTip, Tray, TrayMethods};
use log::{debug, warn};
use pipeweaver_ipc::commands::{APICommand, DaemonCommand, DaemonRequest, DaemonStatus};
use pipeweaver_profile::{DeviceDescription, Filter, MuteStates};
use pipeweaver_shared::{FilterState, FilterValue, MuteState, MuteTarget};
use std::sync::LazyLock;
use std::time::Duration;
use tokio::sync::mpsc::Sender;
use tokio::sync::{broadcast, mpsc};
use ulid::Ulid;

enum TrayMessages {
    Activate,
    Run(APICommand),
    Quit,
}

/// How long changes may collect before the menu is made anew: a dragged fader makes many.
const REFRESH_AFTER: Duration = Duration::from_millis(200);

/// Mixyard: a channel as the menu shows it.
#[derive(Debug, Clone, PartialEq)]
struct Channel {
    id: Ulid,
    name: String,
    output: bool,
    muted: bool,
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
    let source = |device: &DeviceDescription, mutes: &MuteStates, filters: &[Filter]| Channel {
        id: device.id,
        name: device.name.clone(),
        output: false,
        muted: mutes.mute_state.contains(&MuteTarget::TargetA),
        effects: effects(filters, status),
    };
    let target = |device: &DeviceDescription, mute: MuteState, filters: &[Filter]| Channel {
        id: device.id,
        name: device.name.clone(),
        output: true,
        muted: mute == MuteState::Muted,
        effects: effects(filters, status),
    };
    let (sources, targets) = (&devices.sources, &devices.targets);
    (sources.physical_devices.iter())
        .map(|d| source(&d.description, &d.mute_states, &d.filters))
        .chain(
            (sources.virtual_devices.iter())
                .map(|d| source(&d.description, &d.mute_states, &d.filters)),
        )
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
) -> Result<()> {
    debug!("Spawning Tray");

    let (icon_tx, mut icon_rx) = mpsc::channel(20);
    let icon = TrayIcon::new(icon_tx);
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
                        let message = DaemonRequest::Daemon(DaemonCommand::OpenInterface);
                        handle_packet(message, &sender).await?;
                    },
                    TrayMessages::Run(command) => {
                        if let Err(e) = handle_packet(DaemonRequest::Pipewire(command), &sender).await {
                            warn!("A change from the tray menu failed: {e}");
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
                let channels = channels(&last_status());
                handle.update(|tray| tray.channels = channels).await;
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

struct TrayIcon {
    tx: Sender<TrayMessages>,
    channels: Vec<Channel>,
}

impl TrayIcon {
    fn new(tx: Sender<TrayMessages>) -> Self {
        Self {
            tx,
            channels: channels(&last_status()),
        }
    }

    /// A line of the menu that is on or off.
    fn switch(label: String, on: bool, command: APICommand) -> MenuItem<Self> {
        CheckmarkItem {
            label,
            checked: on,
            activate: Box::new(move |this: &mut TrayIcon| {
                let _ = this.tx.try_send(TrayMessages::Run(command.clone()));
            }),
            ..Default::default()
        }
        .into()
    }

    fn mute(channel: &Channel) -> MenuItem<Self> {
        let (id, muted) = (channel.id, channel.muted);
        let command = match (channel.output, muted) {
            (true, true) => APICommand::SetTargetMuteState(id, MuteState::Unmuted),
            (true, false) => APICommand::SetTargetMuteState(id, MuteState::Muted),
            (false, true) => APICommand::DelSourceMuteTarget(id, MuteTarget::TargetA),
            (false, false) => APICommand::AddSourceMuteTarget(id, MuteTarget::TargetA),
        };
        Self::switch(format!("Mute {}", label(&channel.name)), muted, command)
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
            let side = self.channels.iter().filter(|c| c.output == output);
            let before = menu.len();
            menu.extend(side.map(Self::mute));
            if menu.len() > before {
                menu.push(MenuItem::Separator);
            }
        }
        let before = menu.len();
        for channel in &self.channels {
            if let Some((filter, on)) = channel.effects {
                let enabled = rack::id::ENABLED as u32;
                menu.push(Self::switch(
                    format!("Effects on {}", label(&channel.name)),
                    on,
                    APICommand::SetFilterValue(filter, enabled, FilterValue::Bool(!on)),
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
        assert!(found.iter().any(|c| c.id == output && c.output && c.muted));

        let (tx, mut rx) = mpsc::channel(4);
        let mut tray = TrayIcon {
            tx,
            channels: found,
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
            Ok(TrayMessages::Run(APICommand::SetTargetMuteState(id, MuteState::Unmuted))) if id == output
        ));
        assert_eq!(label("my_mic"), "my__mic");
    }
}
