use crate::handler::pipewire::components::application::ApplicationManagement;
use crate::handler::pipewire::components::defaults::DefaultHandlers;
use crate::handler::pipewire::components::filters::FilterManagement;
use crate::handler::pipewire::components::known::KnownManagement;
use crate::handler::pipewire::components::level::By;
use crate::handler::pipewire::components::load_profile::LoadProfile;
use crate::handler::pipewire::components::matrix::MatrixManagement;
use crate::handler::pipewire::components::mute::MuteManager;
use crate::handler::pipewire::components::node::NodeManagement;
use crate::handler::pipewire::components::physical::PhysicalDevices;
use crate::handler::pipewire::components::profile::ProfileManagement;
use crate::handler::pipewire::components::session::SessionGrants;
use crate::handler::pipewire::components::volume::VolumeManager;
use crate::handler::pipewire::manager::PipewireManager;
use anyhow::{Error, anyhow, bail};
use log::warn;
use pipeweaver_ipc::commands::{APICommand, PWCommandResponse};
use pipeweaver_shared::DeviceType::{Source, Target};
use pipeweaver_shared::MuteState::{Muted, Unmuted};
use ulid::Ulid;

type Cmd = APICommand;
type Resp = PWCommandResponse;
pub(crate) trait IPCHandler {
    async fn handle_command(&mut self, command: Cmd) -> Result<Resp, Error>;
}

impl IPCHandler for PipewireManager {
    async fn handle_command(&mut self, command: Cmd) -> Result<Resp, Error> {
        // An output hears nothing of a send that was removed or turned down just before (#184):
        // its fade ends first. Without the matrix's word for that, the output stays as it is.
        let waits = match command {
            Cmd::SetTargetMix(target, mix) => !self.plays(target, mix),
            Cmd::AttachPhysicalNode(..)
            | Cmd::SetOutputArmed(_, _, true)
            | Cmd::ResumeDevices(_) => true,
            _ => false,
        };
        // An output that was silent and is heard from now on.
        let opened = match command {
            Cmd::SetTargetMuteState(target, Unmuted) => {
                (self.get_target_mute_state(target).await.ok() == Some(Muted)).then_some(target)
            }
            Cmd::SetTargetVolume(target, volume) if volume > 0 => {
                (self.get_node_volume(target).ok() == Some(0)).then_some(target)
            }
            _ => None,
        };
        if waits {
            self.matrix_wait_fade().await?;
        }
        if let Some(target) = opened {
            self.output_opens(target).await?;
        }
        let muted_before = self.synced_device_mutes();
        let response = self.handle_command_inner(command).await;
        // Sends, levels and mutes live in the profile; push them to the matrix
        // after every command, failed ones too: a command can fail after part
        // of its change (or its rollback) is in the profile. The matrix
        // ignores what did not change.
        let applied = self.matrix_apply().await;
        let synced = self.sync_device_mutes(&muted_before).await;
        let response = response?;
        applied?;
        synced?;
        Ok(response)
    }
}

/// Profile matrix errors are plain strings.
fn profile_err(e: String) -> Error {
    anyhow!(e)
}

trait IPCHandlerLocal {
    async fn handle_command_inner(&mut self, command: Cmd) -> Result<Resp, Error>;
    /// Takes a strip's device at this place away, and forgets it there.
    async fn detach_device(&mut self, strip: Ulid, index: usize) -> Result<(), Error>;
    /// The target is on this mix and linked to it: there is nothing to switch.
    fn plays(&self, target: Ulid, mix: Ulid) -> bool;
    async fn set_target_mix(&mut self, target: Ulid, mix: Ulid) -> Result<(), Error>;
    async fn delete_mix(&mut self, mix: Ulid) -> Result<(), Error>;
}

impl IPCHandlerLocal for PipewireManager {
    async fn detach_device(&mut self, strip: Ulid, index: usize) -> Result<(), Error> {
        let direction = self.device_direction(strip);
        let name = self.profile.attached_names(strip).into_iter().nth(index);
        let removed = self.remove_device_from_node(strip, index).await;
        if let Some(Some(name)) = name
            && !self.profile.strip_lists(strip, direction, &name)
        {
            self.profile.device_detached(direction, &name, strip);
        }
        removed
    }

    fn plays(&self, target: Ulid, mix: Ulid) -> bool {
        self.profile.target_mix(target) == Some(mix) && self.matrix.target_wired(target)
    }

    async fn set_target_mix(&mut self, target: Ulid, mix: Ulid) -> Result<(), Error> {
        if self.plays(target, mix) {
            // Mixyard: no error, as it may be another client that wired it just now.
            return Ok(());
        }
        if self.profile.target_mix(target) == Some(mix) {
            // A switch whose rollback also failed left the target unwired on
            // this mix: asking for the mix again wires it.
            return self.matrix_attach_target(target).await;
        }
        if !self.profile.is_target(target) {
            bail!("Target not found");
        }
        if self.profile.mix(mix).is_none() {
            bail!("Mix not found");
        }
        let Some(previous) = self.profile.target_mix(target) else {
            bail!("Target has no mix");
        };
        self.matrix_detach_target(target).await?;
        // Nor is anything of the old mix heard in the new one from the output's effects, such as a
        // delay's repeats. Again below, as the old mix may have played on for a cycle.
        self.effects_flush(target);
        self.profile
            .set_target_mix(target, mix)
            .map_err(profile_err)?;
        if let Err(e) = self.matrix_attach_target(target).await {
            // Put the target back on the mix it played.
            self.profile
                .set_target_mix(target, previous)
                .map_err(profile_err)?;
            if let Err(restore) = self.matrix_attach_target(target).await {
                warn!("Could not restore target {target} to its mix: {restore}");
                return Err(e.context(format!(
                    "the target is not connected; set its mix to {previous} again to retry"
                )));
            }
            return Err(e);
        }
        self.effects_flush(target);
        Ok(())
    }

    async fn delete_mix(&mut self, mix: Ulid) -> Result<(), Error> {
        self.profile.delete_mix(mix).map_err(profile_err)?;
        // The deletion stands either way: no target plays the mix, and its
        // slot stays retired (never reused) until a later sync confirms the
        // callback no longer renders it.
        if let Err(e) = self.matrix_sync_mixes().await {
            warn!("Deleted mix {mix}; the matrix has not confirmed it yet: {e}");
        }
        Ok(())
    }

    async fn handle_command_inner(&mut self, command: Cmd) -> Result<Resp, Error> {
        match command {
            Cmd::CreateNode(node_type, id) => self.node_new(node_type, id).await.map(Resp::Id),

            Cmd::RenameNode(id, new) => self.node_rename(id, new).await.map(|_| Resp::Ok),
            Cmd::SetNodeColour(id, colour) => {
                self.node_set_colour(id, colour).await.map(|_| Resp::Ok)
            }
            Cmd::RemoveNode(id) => {
                let removed = self.node_remove(id).await;
                self.profile.known_strips_gone();
                removed.map(|_| Resp::Ok)
            }
            Cmd::SetSourceVolume(id, volume) => self
                .set_source_volume(id, volume, true)
                .await
                .map(|_| Resp::Ok),
            Cmd::SetTargetVolume(id, volume) => self
                .set_target_volume(id, volume, true)
                .await
                .map(|_| Resp::Ok),
            Cmd::SetTargetMediaKeys(id, keys) => {
                let target = self.get_physical_target_mut(id);
                let target = target.ok_or_else(|| anyhow!("Only a real output has buttons"))?;
                target.media_keys = keys;
                Ok(Resp::Ok)
            }
            Cmd::SetTargetKeepLevel(id, keep) => {
                self.set_target_keep_level(id, keep).await.map(|_| Resp::Ok)
            }
            Cmd::CreateMix(name) => {
                let id = self.profile.create_mix(&name).map_err(profile_err)?;
                if let Err(e) = self.matrix_sync_mixes().await {
                    // A mix without an output would be one nobody can hear.
                    if let Err(undo) = self.profile.delete_mix(id) {
                        warn!("Could not undo mix {id}: {undo}");
                    }
                    return Err(e);
                }
                Ok(Resp::Id(id))
            }
            Cmd::RenameMix(id, name) => self
                .profile
                .rename_mix(id, &name)
                .map(|_| Resp::Ok)
                .map_err(profile_err),
            Cmd::DeleteMix(id) => self.delete_mix(id).await.map(|_| Resp::Ok),
            Cmd::AddSend(source, mix, gain_db) => self
                .profile
                .add_send(source, mix, gain_db)
                .map(|_| Resp::Ok)
                .map_err(profile_err),
            Cmd::RemoveSend(source, mix) => self
                .profile
                .remove_send(source, mix)
                .map(|_| Resp::Ok)
                .map_err(profile_err),
            Cmd::SetSendGain(source, mix, gain_db) => self
                .profile
                .set_send_gain(source, mix, gain_db)
                .map(|_| Resp::Ok)
                .map_err(profile_err),
            Cmd::SetSendMute(source, mix, muted) => self
                .profile
                .set_send_mute(source, mix, muted)
                .map(|_| Resp::Ok)
                .map_err(profile_err),
            Cmd::AddSubmixSend(from, into, gain_db) => self
                .profile
                .add_submix_send(from, into, gain_db)
                .map(|_| Resp::Ok)
                .map_err(profile_err),
            Cmd::RemoveSubmixSend(from, into) => self
                .profile
                .remove_submix_send(from, into)
                .map(|_| Resp::Ok)
                .map_err(profile_err),
            Cmd::SetSubmixSendGain(from, into, gain_db) => self
                .profile
                .set_submix_send_gain(from, into, gain_db)
                .map(|_| Resp::Ok)
                .map_err(profile_err),
            Cmd::SetSubmixSendMute(from, into, muted) => self
                .profile
                .set_submix_send_mute(from, into, muted)
                .map(|_| Resp::Ok)
                .map_err(profile_err),
            Cmd::SetTargetMix(target, mix) => {
                self.set_target_mix(target, mix).await.map(|_| Resp::Ok)
            }

            Cmd::AddSourceMuteTarget(id, target) => self
                .set_source_mute_state(id, target, Muted)
                .await
                .map(|_| Resp::Ok),

            Cmd::DelSourceMuteTarget(id, target) => self
                .set_source_mute_state(id, target, Unmuted)
                .await
                .map(|_| Resp::Ok),

            Cmd::AddMuteTargetMix(id, button, mix) => self
                .set_mute_button_mix(id, button, mix, true)
                .await
                .map(|_| Resp::Ok),

            Cmd::DelMuteTargetMix(id, button, mix) => self
                .set_mute_button_mix(id, button, mix, false)
                .await
                .map(|_| Resp::Ok),

            Cmd::ClearMuteTargetNodes(id, target) => self
                .clear_mute_button_mixes(id, target)
                .await
                .map(|_| Resp::Ok),

            Cmd::SetTargetMuteState(id, state) => self
                .set_target_mute_state(id, state)
                .await
                .map(|_| Resp::Ok),

            Cmd::AttachPhysicalNode(id, node_id) => {
                self.add_device_to_node(id, node_id, By::User).await?;
                self.known_used(self.device_direction(id), node_id);
                Ok(Resp::Ok)
            }

            Cmd::SetMicConsent(node_id, listing, true) => {
                self.mic_consent(node_id, listing).await?;
                self.known_used(Source, node_id);
                Ok(Resp::Ok)
            }
            Cmd::SetOutputArmed(node_id, listing, true) => {
                self.output_arm(node_id, listing, By::User).await?;
                self.known_used(Target, node_id);
                Ok(Resp::Ok)
            }
            Cmd::SetMicConsent(node_id, listing, false) => self
                .known_withdraw_listed(Source, node_id, listing)
                .await
                .map(|_| Resp::Ok),
            Cmd::SetOutputArmed(node_id, listing, false) => self
                .known_withdraw_listed(Target, node_id, listing)
                .await
                .map(|_| Resp::Ok),
            Cmd::WithdrawDevice(direction, name) => self
                .known_withdraw(direction, &name)
                .await
                .map(|_| Resp::Ok),
            Cmd::ResumeDevices(devices) => Ok(Resp::Resumed(self.known_resume(devices).await)),
            Cmd::SetAllowedAtStart(direction, name, listing, on) => self
                .known_set_at_start(direction, &name, listing, on)
                .map(|_| Resp::Ok),
            Cmd::ForgetDevice(direction, name, strip) => {
                self.profile.device_detached(direction, &name, strip);
                Ok(Resp::Ok)
            }

            Cmd::RemovePhysicalNode(id, index) => {
                self.detach_device(id, index).await.map(|_| Resp::Ok)
            }
            Cmd::DetachDevice(id, name) => {
                if self.get_node_type(id).is_none() {
                    bail!("There is no such channel any more");
                }
                // One that is not in the list any more must not come back to it either.
                self.profile
                    .device_detached(self.device_direction(id), &name, id);
                let named = Some(name);
                let mut result = Ok(());
                while let Some(index) =
                    (self.profile.attached_names(id).iter()).position(|name| *name == named)
                {
                    result = result.and(self.detach_device(id, index).await);
                }
                result.map(|_| Resp::Ok)
            }

            Cmd::SetApplicationRoute(definition, target_id) => self
                .set_application_target(definition, target_id)
                .await
                .map(|_| Resp::Ok),

            Cmd::ClearApplicationRoute(definition) => self
                .clear_application_target(definition)
                .await
                .map(|_| Resp::Ok),

            Cmd::SetTransientApplicationRoute(id, route) => self
                .set_application_transient_target(id, route)
                .await
                .map(|_| Resp::Ok),

            Cmd::ClearTransientApplicationRoute(id) => self
                .clear_application_transient_target(id)
                .await
                .map(|_| Resp::Ok),

            Cmd::SetApplicationVolume(id, volume) => self
                .set_application_volume(id, volume)
                .await
                .map(|_| Resp::Ok),

            Cmd::SetApplicationMute(id, state) => {
                self.set_application_mute(id, state).await.map(|_| Resp::Ok)
            }

            Cmd::SetPhysicalDeviceVolume(id, volume) => {
                self.set_device_volume(id, volume).await.map(|_| Resp::Ok)
            }
            Cmd::SetPhysicalDeviceMute(id, muted) => {
                self.set_device_mute(id, muted).await.map(|_| Resp::Ok)
            }

            Cmd::SetOrderGroup(id, group) => self.node_set_group(id, group).await.map(|_| Resp::Ok),
            Cmd::SetOrderGroupByName(name, group) => {
                if let Some(id) = self.get_node_id_by_name(&name) {
                    self.node_set_group(id, group).await.map(|_| Resp::Ok)
                } else {
                    bail!("Node name {} not Found", name);
                }
            }
            Cmd::SetOrder(id, position) => {
                self.node_set_position(id, position).await.map(|_| Resp::Ok)
            }
            Cmd::SetOrderByName(name, position) => {
                if let Some(id) = self.get_node_id_by_name(&name) {
                    self.node_set_position(id, position).await.map(|_| Resp::Ok)
                } else {
                    bail!("Node name {} not Found", name);
                }
            }
            Cmd::CreatePhysicalNodePortMap(_, _, _, _) => {
                bail!("Not Implemented");
            }
            Cmd::DeletePhysicalNodePortMap(_) => {
                bail!("Not Implemented");
            }
            Cmd::AttachPhysicalNodePortMap(_, _) => {
                bail!("Not Implemented");
            }
            Cmd::DetachPhysicalNodePortMap(_, _) => {
                bail!("Not Implemented");
            }

            Cmd::SetDefaultInput(id) => self.set_default_input(id).await.map(|_| Resp::Ok),
            Cmd::SetDefaultOutput(id) => self.set_default_output(id).await.map(|_| Resp::Ok),
            Cmd::AddFilterToNode(id, filter) => self
                .filter_custom_create(id, filter)
                .await
                .map(|_| Resp::Ok),
            Cmd::SetFilterValue(filter, id, value) => self
                .filter_set_value(filter, id, value)
                .await
                .map(|_| Resp::Ok),
            Cmd::SetFilterValues(filter, values) => self
                .filter_set_values(filter, values)
                .await
                .map(|_| Resp::Ok),
            Cmd::RemoveFilter(id) => self.filter_custom_remove(id).await.map(|_| Resp::Ok),
            Cmd::SetEffectPreset(id, preset) => {
                self.effects_preset(id, &preset).await.map(|_| Resp::Ok)
            }
            Cmd::GetEffectLevels(id, millis) => {
                self.effects_levels(id, millis).map(Resp::EffectLevels)
            }
            Cmd::MoveFilter(id, position) => self
                .filter_custom_move(id, position)
                .await
                .map(|_| Resp::Ok),
        }
    }
}
