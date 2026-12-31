//! Mixyard: takes a real output into a strip that shares its volume and mute with its devices.
//!
//! Such a strip plays at full level and leaves the volume to the device, so nothing may play before
//! the device has the strip's volume. [`OutputLevel::output_take`] runs once the device is armed and
//! before it is linked, wherever it comes from (a click, a start, plugged in again, usable again):
//!
//! 1. It waits until PipeWire has reported the device's volume and mute as they are now.
//! 2. It sets the strip's volume and waits until the device reports that. Only then it unmutes.
//! 3. A device that is muted although its strip is not was muted on the desktop meanwhile. Only the
//!    user's own click unmutes it; if it comes back by itself, it stays muted, and so does the strip.
//!
//! A device that does not report the level in time is an error, and stays silent: the caller disarms
//! it. Only the devices taken here follow the strip, and the strip them (`physical_target`), until
//! [`OutputLevel::output_release`].

use crate::handler::pipewire::components::filters::FilterManagement;
use crate::handler::pipewire::components::profile::ProfileManagement;
use crate::handler::pipewire::components::volume::target_filter_volume;
use crate::handler::pipewire::manager::PipewireManager;
use anyhow::{Result, anyhow};
use log::info;
use pipeweaver_pipewire::{DeviceLevel, PipewireMessage, oneshot};
use pipeweaver_shared::MuteState;
use std::time::Duration;
use tokio::time::{Instant, sleep, timeout_at};
use ulid::Ulid;

/// Who wants a device to play.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(crate) enum By {
    /// The user said so just now.
    User,
    /// It came back, and the user is not asked.
    Itself,
}

/// How long a device may take to report its level.
const LEVEL_TIMEOUT: Duration = Duration::from_secs(2);
const LEVEL_POLL: Duration = Duration::from_millis(20);

/// How far a device's volume may be from the one that was set. Bluetooth headsets have as few as 16
/// steps for the whole range.
const VOLUME_STEP: u8 = 4;

pub(crate) trait OutputLevel {
    /// Brings an armed output to the volume and mute of a physical output strip that shares them, and
    /// records that the strip has it. On an error nothing may be linked to it.
    async fn output_take(&mut self, strip: Ulid, node_id: u32, by: By) -> Result<()>;
    /// No strip plays on it any more: it keeps its volume and mute, and no strip follows them.
    fn output_release(&mut self, node_id: u32);
}

impl OutputLevel for PipewireManager {
    async fn output_take(&mut self, strip: Ulid, node_id: u32, by: By) -> Result<()> {
        let others = match self.physical_target.get(&strip) {
            Some(outputs) if outputs.contains(&node_id) => return Ok(()),
            outputs => outputs.is_some_and(|outputs| !outputs.is_empty()),
        };
        let target = (self.get_physical_target(strip)).ok_or_else(|| anyhow!("Unknown Node"))?;
        if target.sync_with_devices {
            let (volume, strip_muted) = (target.volume, target.mute_state == MuteState::Muted);
            let stays_muted = self
                .output_level_set(node_id, volume, strip_muted, by)
                .await?;
            // Reports from before are of a level that is none of the strip's.
            self.settling_outputs.insert(node_id);
            (self.pipewire()).send_message(PipewireMessage::MarkDevice(node_id))?;
            // With another output playing, the strip's mute would silence that one too.
            if stays_muted
                && !strip_muted
                && !others
                && let Some(target) = self.get_physical_target_mut(strip)
            {
                info!("Output {node_id} was muted on the desktop, so its strip {strip} is muted");
                target.mute_state = MuteState::Muted;
                let volume = target_filter_volume(target);
                self.filter_volume_set(strip, volume).await?;
            }
        }
        self.physical_target.entry(strip).or_default().push(node_id);
        Ok(())
    }

    fn output_release(&mut self, node_id: u32) {
        for outputs in self.physical_target.values_mut() {
            outputs.retain(|output| *output != node_id);
        }
        self.settling_outputs.remove(&node_id);
    }
}

trait OutputLevelLocal {
    /// Whether the device is muted after it.
    async fn output_level_set(&self, node_id: u32, volume: u8, muted: bool, by: By)
    -> Result<bool>;
    /// Waits until the device reports a level that is `wanted`.
    async fn output_level_wait(
        &self,
        node_id: u32,
        what: &str,
        wanted: impl Fn(DeviceLevel) -> bool,
    ) -> Result<DeviceLevel>;
}

impl OutputLevelLocal for PipewireManager {
    async fn output_level_set(
        &self,
        node_id: u32,
        volume: u8,
        muted: bool,
        by: By,
    ) -> Result<bool> {
        let known = |level: DeviceLevel| level.volume.is_some() && level.muted.is_some();
        let before = self.output_level_wait(node_id, "volume", known).await?;
        let was_muted = before.muted == Some(true);
        let muted = muted || (was_muted && by == By::Itself);
        let mute = async || {
            if muted != was_muted {
                (self.pipewire()).send_message(PipewireMessage::SetDeviceMute(node_id, muted))?;
                let done = |level: DeviceLevel| level.muted == Some(muted);
                self.output_level_wait(node_id, "mute", done).await?;
            }
            anyhow::Ok(())
        };
        // The quieter step first.
        if muted {
            mute().await?;
        }
        if before.volume != Some(volume) {
            (self.pipewire()).send_message(PipewireMessage::SetDeviceVolume(node_id, volume))?;
            let near = |level: DeviceLevel| {
                level
                    .volume
                    .is_some_and(|v| v.abs_diff(volume) <= VOLUME_STEP)
            };
            self.output_level_wait(node_id, "volume", near).await?;
        }
        if !muted {
            mute().await?;
        }
        Ok(muted)
    }

    async fn output_level_wait(
        &self,
        node_id: u32,
        what: &str,
        wanted: impl Fn(DeviceLevel) -> bool,
    ) -> Result<DeviceLevel> {
        let deadline = Instant::now() + LEVEL_TIMEOUT;
        loop {
            let (tx, rx) = oneshot::channel();
            (self.pipewire()).send_message(PipewireMessage::GetDeviceLevel(node_id, tx))?;
            let late = || anyhow!("it did not confirm its {what} in time, so it stays silent");
            let level = timeout_at(deadline, rx).await.map_err(|_| late())?;
            let level = level.map_err(|_| anyhow!("PipeWire does not answer"))??;
            if wanted(level) {
                return Ok(level);
            }
            if Instant::now() >= deadline {
                return Err(late());
            }
            sleep(LEVEL_POLL).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handler::pipewire::components::session::SessionGrants;
    use crate::handler::pipewire::components::testing::{Controls, Engine, bluetooth, device};
    use crate::handler::pipewire::components::volume::VolumeManager;
    use pipeweaver_pipewire::MediaClass;
    use pipeweaver_shared::DeviceType::Target;

    fn at(volume: u8, muted: bool) -> Controls {
        Controls {
            level: DeviceLevel {
                volume: Some(volume),
                muted: Some(muted),
            },
            ..Controls::default()
        }
    }

    /// An output strip at 40 that shares its level with the headphones, which are at `controls`.
    fn engine(controls: Controls) -> (Engine, Ulid, Ulid) {
        let mut engine = Engine::new();
        let strip = engine.strip(Target, Some("phones"));
        let target = engine.manager.get_physical_target_mut(strip).unwrap();
        (target.sync_with_devices, target.volume) = (true, 40);
        let phones = bluetooth("80:C3:BA:00:00:01");
        let phones = device(40, "phones", MediaClass::Sink, phones);
        let listing = engine.plug(phones, controls);
        (engine, strip, listing)
    }

    #[tokio::test]
    async fn the_volume_is_there_before_the_sound_and_nothing_changes_before_arming() {
        let (mut engine, strip, listing) = engine(at(100, true));
        let link = engine.manager.playback_link(strip, 40, By::Itself);
        link.await.unwrap();
        assert!(engine.did().is_empty(), "nobody armed it");

        let armed = engine.manager.output_arm(40, listing, By::User);
        armed.await.unwrap();
        assert_eq!(engine.did(), ["volume 40 40", "mute 40 false", "link 40"]);
        // What it reported before must not move the strip.
        engine.manager.device_sync_volume(40, 100).await.unwrap();
        assert_eq!(
            engine.manager.get_physical_target(strip).unwrap().volume,
            40
        );
        engine.manager.settling_outputs.clear(); // the mark's answer
        engine.manager.device_sync_volume(40, 55).await.unwrap();
        assert_eq!(
            engine.manager.get_physical_target(strip).unwrap().volume,
            55
        );
    }

    #[tokio::test]
    async fn an_output_whose_volume_is_not_confirmed_stays_silent() {
        for controls in [
            Controls {
                deaf: true,
                ..at(100, false)
            },
            Controls::default(),
            Controls {
                mum: true,
                ..at(40, false)
            },
        ] {
            let (mut engine, _, listing) = engine(controls);
            let armed = engine.manager.output_arm(40, listing, By::User).await;
            let error = armed.unwrap_err().to_string();
            assert!(error.contains("did not confirm its volume"), "{error}");
            assert!(!engine.manager.playback_allowed(40));
            assert!(!engine.did().contains(&"link 40".to_string()));
        }
    }

    #[tokio::test]
    async fn muted_on_the_desktop_it_stays_so_unless_the_user_clicks() {
        let (mut engine, strip, listing) = engine(at(40, true));
        let armed = engine.manager.output_arm(40, listing, By::Itself);
        armed.await.unwrap();
        assert_eq!(engine.did(), ["strip UInt8(0)", "link 40"]);
        let target = engine.manager.get_physical_target(strip).unwrap();
        assert_eq!(target.mute_state, MuteState::Muted);

        let (mut engine, strip, listing) = self::engine(at(40, true));
        let armed = engine.manager.output_arm(40, listing, By::User);
        armed.await.unwrap();
        assert_eq!(engine.did(), ["mute 40 false", "link 40"]);
        let target = engine.manager.get_physical_target(strip).unwrap();
        assert_eq!(target.mute_state, MuteState::Unmuted);
    }

    #[tokio::test]
    async fn a_muted_strip_mutes_the_device_before_it_sets_its_volume() {
        let (mut engine, strip, listing) = engine(at(10, false));
        let target = engine.manager.get_physical_target_mut(strip).unwrap();
        target.mute_state = MuteState::Muted;
        let armed = engine.manager.output_arm(40, listing, By::User);
        armed.await.unwrap();
        assert_eq!(engine.did(), ["mute 40 true", "volume 40 40", "link 40"]);
    }
}
