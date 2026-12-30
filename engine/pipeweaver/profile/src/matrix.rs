//! The N-mix matrix as stored in the profile: mixes, source-to-mix sends and
//! the mix each target plays. Every change goes through a method here, so the
//! daemon and its tests share one set of rules.

use crate::{Mix, MixSend, Profile};
use pipeweaver_shared::MuteTarget;
use std::collections::HashSet;
use ulid::Ulid;

/// A send at or below this level is silent.
pub const MIN_SEND_DB: f32 = -90.0;
/// The loudest send: +12 dB. A mix may sum above full scale; nothing limits it.
pub const MAX_SEND_DB: f32 = 12.0;
/// Mixes one profile can hold (the engine matrix has this many outputs).
pub const MAX_MIXES: usize = 32;
/// Sources one profile can hold (the engine matrix has this many inputs).
pub const MAX_SOURCES: usize = 64;
pub const MAX_MIX_NAME_LENGTH: usize = 32;

/// Linear gain of a send level: [`MIN_SEND_DB`] and below is exact silence.
pub fn db_to_gain(db: f32) -> f32 {
    if db <= MIN_SEND_DB {
        0.0
    } else {
        10f32.powf(db / 20.0)
    }
}

fn check_db(gain_db: f32) -> Result<(), String> {
    if gain_db.is_finite() && (MIN_SEND_DB..=MAX_SEND_DB).contains(&gain_db) {
        Ok(())
    } else {
        Err(format!(
            "Send level must be between {MIN_SEND_DB} and +{MAX_SEND_DB} dB"
        ))
    }
}

fn check_name(name: &str) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_MIX_NAME_LENGTH {
        return Err(format!(
            "Mix name must be 1 to {MAX_MIX_NAME_LENGTH} characters"
        ));
    }
    // Clients take a mix by id or by name; a name must never read as an id.
    if name.parse::<Ulid>().is_ok() {
        return Err("A mix name cannot look like a mix id".into());
    }
    Ok(name.to_string())
}

/// Where a source's mute buttons silence it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonMute {
    None,
    SomeMixes,
    EveryMix,
}

impl Profile {
    /// Every source id, physical first.
    pub fn source_ids(&self) -> Vec<Ulid> {
        let sources = &self.devices.sources;
        sources
            .physical_devices
            .iter()
            .map(|d| d.description.id)
            .chain(sources.virtual_devices.iter().map(|d| d.description.id))
            .collect()
    }

    /// Every target id, physical first.
    pub fn target_ids(&self) -> Vec<Ulid> {
        let targets = &self.devices.targets;
        targets
            .physical_devices
            .iter()
            .map(|d| d.description.id)
            .chain(targets.virtual_devices.iter().map(|d| d.description.id))
            .collect()
    }

    pub fn is_source(&self, id: Ulid) -> bool {
        self.source_ids().contains(&id)
    }

    pub fn is_target(&self, id: Ulid) -> bool {
        self.target_ids().contains(&id)
    }

    pub fn mix(&self, id: Ulid) -> Option<&Mix> {
        self.mixes.iter().find(|m| m.id == id)
    }

    pub fn send(&self, source: Ulid, mix: Ulid) -> Option<&MixSend> {
        self.sends
            .iter()
            .find(|s| s.source == source && s.mix == mix)
    }

    fn send_mut(&mut self, source: Ulid, mix: Ulid) -> Result<&mut MixSend, String> {
        self.sends
            .iter_mut()
            .find(|s| s.source == source && s.mix == mix)
            .ok_or_else(|| "Send not found".to_string())
    }

    /// The mix a target plays.
    pub fn target_mix(&self, target: Ulid) -> Option<Ulid> {
        let targets = &self.devices.targets;
        targets
            .physical_devices
            .iter()
            .find(|d| d.description.id == target)
            .map(|d| d.mix)
            .or_else(|| {
                targets
                    .virtual_devices
                    .iter()
                    .find(|d| d.description.id == target)
                    .map(|d| d.mix)
            })
    }

    /// Targets playing `mix`.
    pub fn targets_of_mix(&self, mix: Ulid) -> Vec<Ulid> {
        self.target_ids()
            .into_iter()
            .filter(|&t| self.target_mix(t) == Some(mix))
            .collect()
    }

    pub fn create_mix(&mut self, name: &str) -> Result<Ulid, String> {
        let name = check_name(name)?;
        if self.mixes.len() >= MAX_MIXES {
            return Err(format!("A profile holds at most {MAX_MIXES} mixes"));
        }
        if self.mixes.iter().any(|m| m.name == name) {
            return Err(format!("A mix named '{name}' already exists"));
        }
        let id = Ulid::generate();
        self.mixes.push(Mix { id, name });
        Ok(id)
    }

    pub fn rename_mix(&mut self, id: Ulid, name: &str) -> Result<(), String> {
        let name = check_name(name)?;
        if self.mixes.iter().any(|m| m.id != id && m.name == name) {
            return Err(format!("A mix named '{name}' already exists"));
        }
        let mix = self
            .mixes
            .iter_mut()
            .find(|m| m.id == id)
            .ok_or("Mix not found")?;
        mix.name = name;
        Ok(())
    }

    /// Delete a mix no target plays, with its sends and mute assignments.
    pub fn delete_mix(&mut self, id: Ulid) -> Result<(), String> {
        if self.mix(id).is_none() {
            return Err("Mix not found".into());
        }
        if !self.targets_of_mix(id).is_empty() {
            return Err("Mix is in use by a target; assign the target another mix first".into());
        }
        self.mixes.retain(|m| m.id != id);
        self.sends.retain(|s| s.mix != id);
        let mixes: HashSet<Ulid> = self.mixes.iter().map(|m| m.id).collect();
        self.prune_mute_mixes(&mixes);
        Ok(())
    }

    /// Drop mute button entries for mixes not in `keep`. An empty list means
    /// every mix, so a button whose list this empties is released rather than
    /// left to mute every mix. Returns how many buttons were released.
    fn prune_mute_mixes(&mut self, keep: &HashSet<Ulid>) -> usize {
        let mut released = 0;
        for states in self.mute_states_mut() {
            for (button, mixes) in states.mute_targets.iter_mut() {
                if mixes.is_empty() {
                    continue;
                }
                mixes.retain(|m| keep.contains(m));
                if mixes.is_empty() && states.mute_state.remove(&button) {
                    released += 1;
                }
            }
        }
        released
    }

    pub fn add_send(&mut self, source: Ulid, mix: Ulid, gain_db: f32) -> Result<(), String> {
        check_db(gain_db)?;
        if !self.is_source(source) {
            return Err("Source not found".into());
        }
        if self.mix(mix).is_none() {
            return Err("Mix not found".into());
        }
        if self.send(source, mix).is_some() {
            return Err("Send already exists".into());
        }
        self.sends.push(MixSend {
            source,
            mix,
            gain_db,
            muted: false,
        });
        Ok(())
    }

    pub fn remove_send(&mut self, source: Ulid, mix: Ulid) -> Result<(), String> {
        let before = self.sends.len();
        self.sends.retain(|s| !(s.source == source && s.mix == mix));
        if self.sends.len() == before {
            return Err("Send not found".into());
        }
        Ok(())
    }

    pub fn set_send_gain(&mut self, source: Ulid, mix: Ulid, gain_db: f32) -> Result<(), String> {
        check_db(gain_db)?;
        self.send_mut(source, mix)?.gain_db = gain_db;
        Ok(())
    }

    pub fn set_send_mute(&mut self, source: Ulid, mix: Ulid, muted: bool) -> Result<(), String> {
        self.send_mut(source, mix)?.muted = muted;
        Ok(())
    }

    pub fn set_target_mix(&mut self, target: Ulid, mix: Ulid) -> Result<(), String> {
        if self.mix(mix).is_none() {
            return Err("Mix not found".into());
        }
        let targets = &mut self.devices.targets;
        if let Some(device) = targets
            .physical_devices
            .iter_mut()
            .find(|d| d.description.id == target)
        {
            device.mix = mix;
            return Ok(());
        }
        if let Some(device) = targets
            .virtual_devices
            .iter_mut()
            .find(|d| d.description.id == target)
        {
            device.mix = mix;
            return Ok(());
        }
        Err("Target not found".into())
    }

    /// Drop a removed source's sends.
    pub fn forget_source(&mut self, source: Ulid) {
        self.sends.retain(|s| s.source != source);
    }

    fn mute_states_mut(&mut self) -> impl Iterator<Item = &mut crate::MuteStates> {
        let sources = &mut self.devices.sources;
        sources
            .physical_devices
            .iter_mut()
            .map(|d| &mut d.mute_states)
            .chain(
                sources
                    .virtual_devices
                    .iter_mut()
                    .map(|d| &mut d.mute_states),
            )
    }

    fn mute_states(&self, source: Ulid) -> Option<&crate::MuteStates> {
        let sources = &self.devices.sources;
        sources
            .physical_devices
            .iter()
            .find(|d| d.description.id == source)
            .map(|d| &d.mute_states)
            .or_else(|| {
                sources
                    .virtual_devices
                    .iter()
                    .find(|d| d.description.id == source)
                    .map(|d| &d.mute_states)
            })
    }

    /// Whether an active mute button of `source` covers `mix`.
    pub fn is_muted_by_button(&self, source: Ulid, mix: Ulid) -> bool {
        let Some(states) = self.mute_states(source) else {
            return false;
        };
        states.mute_state.iter().any(|&button| {
            let mixes = &states.mute_targets[button];
            mixes.is_empty() || mixes.contains(&mix)
        })
    }

    /// How much of `source` its mute buttons silence.
    pub fn button_mute(&self, source: Ulid) -> ButtonMute {
        let pressed = (self.mute_states(source)).is_some_and(|s| !s.mute_state.is_empty());
        if !pressed {
            ButtonMute::None
        } else if (self.mixes.iter()).all(|mix| self.is_muted_by_button(source, mix.id)) {
            ButtonMute::EveryMix
        } else {
            ButtonMute::SomeMixes
        }
    }

    /// For a switch that mutes `source` everywhere or not at all: the buttons it changes, and
    /// whether to press them. To mute, one that covers every mix, else all that are left; once
    /// nothing is left to press, or every mix is muted, it releases them.
    pub fn mute_switch(&self, source: Ulid) -> (Vec<MuteTarget>, bool) {
        let Some(states) = self.mute_states(source) else {
            return (vec![], false);
        };
        let both = [MuteTarget::TargetA, MuteTarget::TargetB];
        let (pressed, free): (Vec<_>, Vec<_>) = both
            .into_iter()
            .partition(|b| states.mute_state.contains(b));
        if free.is_empty() || self.button_mute(source) == ButtonMute::EveryMix {
            return (pressed, false);
        }
        match (free.iter()).find(|button| states.mute_targets[**button].is_empty()) {
            Some(button) => (vec![*button], true),
            None => (free, true),
        }
    }

    /// The linear gain the engine renders for one send: 0 when the send or a
    /// covering mute button is muted, otherwise its level.
    pub fn effective_send_gain(&self, send: &MixSend) -> f32 {
        if send.muted || self.is_muted_by_button(send.source, send.mix) {
            0.0
        } else {
            db_to_gain(send.gain_db)
        }
    }

    /// Whether `source` is silent in every mix (no send is audible).
    pub fn is_source_silent(&self, source: Ulid) -> bool {
        self.sends
            .iter()
            .filter(|s| s.source == source)
            .all(|s| self.effective_send_gain(s) == 0.0)
    }

    /// Add `mix` to (or remove it from) the list of a source's mute button.
    /// The empty list means "mute to all"; covering a mix starts a list, and a
    /// list covering every mix collapses back to the empty one. Removing a mix
    /// from "all" narrows it to the others. Removing the last listed mix is
    /// refused: the empty list would mean every mix.
    pub fn set_mute_button_mix(
        &mut self,
        source: Ulid,
        button: MuteTarget,
        mix: Ulid,
        covered: bool,
    ) -> Result<(), String> {
        if self.mix(mix).is_none() {
            return Err("Mix not found".into());
        }
        let all: HashSet<Ulid> = self.mixes.iter().map(|m| m.id).collect();
        let ids = self.source_ids();
        let states = self
            .mute_states_mut()
            .zip(ids)
            .find(|(_, id)| *id == source)
            .map(|(states, _)| states)
            .ok_or("Source not found")?;
        let mixes = &mut states.mute_targets[button];
        let mut list = if mixes.is_empty() && !covered {
            all.clone()
        } else {
            mixes.clone()
        };
        if covered {
            if !list.insert(mix) {
                return Err("Mix already covered by this mute button".into());
            }
        } else {
            if !list.remove(&mix) {
                return Err("Mix not covered by this mute button".into());
            }
            if list.is_empty() {
                return Err("A mute button covers at least one mix".into());
            }
        }
        *mixes = if list == all { HashSet::new() } else { list };
        Ok(())
    }

    /// Make the stored matrix consistent: drop sends and mute assignments to
    /// unknown sources or mixes and duplicate sends, clamp levels, release mute
    /// buttons whose mixes are all gone, and give a target without a valid mix
    /// a silent one: a mix without sends, or a new empty mix.
    /// Returns what was changed. A profile the matrix cannot hold (more sources
    /// or mixes than it has, or a target without a mix when every mix is
    /// audible and there is no room for another) is an error: repairing it
    /// would drop or silence something the user set up.
    pub fn repair_matrix(&mut self) -> Result<Vec<String>, String> {
        let mut notes = vec![];
        let sources: HashSet<Ulid> = self.source_ids().into_iter().collect();
        if sources.len() > MAX_SOURCES {
            return Err(format!(
                "{} sources; the matrix holds {MAX_SOURCES}",
                sources.len()
            ));
        }
        let mut seen_mixes = HashSet::new();
        self.mixes.retain(|m| seen_mixes.insert(m.id));
        if self.mixes.len() > MAX_MIXES {
            return Err(format!(
                "{} mixes; the matrix holds {MAX_MIXES}",
                self.mixes.len()
            ));
        }
        let mixes: HashSet<Ulid> = self.mixes.iter().map(|m| m.id).collect();

        let mut pairs = HashSet::new();
        let before = self.sends.len();
        self.sends.retain(|s| {
            sources.contains(&s.source) && mixes.contains(&s.mix) && pairs.insert((s.source, s.mix))
        });
        if self.sends.len() != before {
            notes.push(format!(
                "dropped {} dangling or duplicate sends",
                before - self.sends.len()
            ));
        }
        for send in &mut self.sends {
            let clamped = if send.gain_db.is_finite() {
                send.gain_db.clamp(MIN_SEND_DB, MAX_SEND_DB)
            } else {
                MIN_SEND_DB
            };
            if clamped.to_bits() != send.gain_db.to_bits() {
                notes.push(format!("clamped send level {}", send.gain_db));
                send.gain_db = clamped;
            }
        }
        let released = self.prune_mute_mixes(&mixes);
        if released > 0 {
            notes.push(format!(
                "released {released} mute buttons whose mixes no longer exist"
            ));
        }

        let targets = self.target_ids();
        let orphaned: Vec<Ulid> = targets
            .into_iter()
            .filter(|&t| self.target_mix(t).is_none_or(|m| !mixes.contains(&m)))
            .collect();
        if !orphaned.is_empty() {
            // Never an audible mix: a target must not start playing audio
            // meant for another one.
            let silent = self
                .mixes
                .iter()
                .find(|m| !self.sends.iter().any(|s| s.mix == m.id))
                .map(|m| m.id);
            let fallback = match silent {
                Some(id) => id,
                None if self.mixes.len() < MAX_MIXES => {
                    let id = Ulid::generate();
                    let mut name = "Unassigned".to_string();
                    let mut n = 2;
                    while self.mixes.iter().any(|m| m.name == name) {
                        name = format!("Unassigned {n}");
                        n += 1;
                    }
                    self.mixes.push(Mix { id, name });
                    id
                }
                None => {
                    return Err(format!(
                        "{} targets have no mix, every one of the {MAX_MIXES} mixes is audible \
                         and there is no room for another",
                        orphaned.len()
                    ));
                }
            };
            for target in orphaned {
                notes.push(format!("target {target} had no valid mix"));
                let _ = self.set_target_mix(target, fallback);
            }
        }
        Ok(notes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DeviceDescription, VirtualSourceDevice, VirtualTargetDevice};

    fn profile() -> (Profile, Ulid, Ulid) {
        let profile = Profile::base_settings();
        let source = profile.devices.sources.virtual_devices[0].description.id;
        let target = profile.devices.targets.virtual_devices[0].description.id;
        (profile.clone(), source, target)
    }

    #[test]
    fn mixes_are_named_uniquely_and_deleted_only_when_unused() {
        let (mut p, source, target) = profile();
        let used = p.target_mix(target).unwrap();
        let mix = p.create_mix("Stream").unwrap();
        assert!(p.create_mix("Stream").is_err());
        assert!(p.create_mix("  ").is_err());
        assert!(p.create_mix(&"x".repeat(MAX_MIX_NAME_LENGTH + 1)).is_err());
        assert!(
            p.rename_mix(mix, &p.mix(used).unwrap().name.clone())
                .is_err()
        );
        p.rename_mix(mix, " VOD ").unwrap();
        assert_eq!(p.mix(mix).unwrap().name, "VOD");

        p.add_send(source, mix, 0.0).unwrap();
        p.set_mute_button_mix(source, MuteTarget::TargetA, mix, true)
            .unwrap();
        p.devices.sources.virtual_devices[0]
            .mute_states
            .mute_state
            .insert(MuteTarget::TargetA);
        assert!(p.delete_mix(used).is_err(), "a target plays it");
        p.delete_mix(mix).unwrap();
        assert!(
            p.devices.sources.virtual_devices[0]
                .mute_states
                .mute_state
                .is_empty(),
            "a button that muted only the deleted mix is released, not turned into mute-all"
        );
        assert!(p.mix(mix).is_none());
        assert!(p.send(source, mix).is_none());
        assert!(
            p.devices.sources.virtual_devices[0]
                .mute_states
                .mute_targets[MuteTarget::TargetA]
                .is_empty()
        );
        assert!(p.delete_mix(mix).is_err());
    }

    #[test]
    fn mix_count_is_bounded() {
        let (mut p, _, _) = profile();
        while p.mixes.len() < MAX_MIXES {
            let n = p.mixes.len();
            p.create_mix(&format!("m{n}")).unwrap();
        }
        assert!(p.create_mix("one more").is_err());
    }

    #[test]
    fn sends_validate_levels_and_references() {
        let (mut p, source, target) = profile();
        let mix = p.target_mix(target).unwrap();
        assert!(p.add_send(source, mix, 12.001).is_err());
        assert!(p.add_send(source, mix, -90.001).is_err());
        assert!(p.add_send(source, mix, f32::NAN).is_err());
        assert!(
            p.add_send(target, mix, 0.0).is_err(),
            "a target is not a source"
        );
        assert!(p.add_send(source, Ulid::generate(), 0.0).is_err());
        p.add_send(source, mix, 12.0).unwrap();
        assert!(p.add_send(source, mix, 0.0).is_err(), "duplicate");
        p.set_send_gain(source, mix, -90.0).unwrap();
        assert!(p.set_send_gain(source, mix, f32::INFINITY).is_err());
        assert_eq!(p.send(source, mix).unwrap().gain_db, -90.0);
        p.set_send_mute(source, mix, true).unwrap();
        assert!(p.send(source, mix).unwrap().muted);
        p.remove_send(source, mix).unwrap();
        assert!(p.remove_send(source, mix).is_err());
        assert!(p.set_send_gain(source, mix, 0.0).is_err());
        assert!(p.set_send_mute(source, mix, false).is_err());
    }

    #[test]
    fn effective_gain_follows_send_mute_and_mute_buttons() {
        let (mut p, source, target) = profile();
        let a = p.target_mix(target).unwrap();
        let b = p.create_mix("B").unwrap();
        p.add_send(source, a, 6.0).unwrap();
        p.add_send(source, b, -6.0).unwrap();
        let gain = |p: &Profile, mix| p.effective_send_gain(p.send(source, mix).unwrap());
        assert!((gain(&p, a) - 10f32.powf(0.3)).abs() < 1e-6);

        p.set_send_mute(source, a, true).unwrap();
        assert_eq!(gain(&p, a), 0.0);
        assert!(gain(&p, b) > 0.0);
        p.set_send_mute(source, a, false).unwrap();

        // A button covering only B.
        p.set_mute_button_mix(source, MuteTarget::TargetB, b, true)
            .unwrap();
        assert!(gain(&p, b) > 0.0, "button not active yet");
        let states = &mut p.devices.sources.virtual_devices[0].mute_states;
        states.mute_state.insert(MuteTarget::TargetB);
        assert_eq!(gain(&p, b), 0.0);
        assert!(gain(&p, a) > 0.0);
        assert!(!p.is_source_silent(source));

        // Button A with an empty list mutes everywhere.
        let states = &mut p.devices.sources.virtual_devices[0].mute_states;
        states.mute_state.insert(MuteTarget::TargetA);
        assert_eq!(gain(&p, a), 0.0);
        assert!(p.is_source_silent(source));
    }

    #[test]
    fn a_button_covering_every_mix_becomes_mute_to_all() {
        let (mut p, source, target) = profile();
        let a = p.target_mix(target).unwrap();
        let b = p.create_mix("B").unwrap();
        p.set_mute_button_mix(source, MuteTarget::TargetA, a, true)
            .unwrap();
        assert!(
            p.set_mute_button_mix(source, MuteTarget::TargetA, a, true)
                .is_err()
        );
        p.set_mute_button_mix(source, MuteTarget::TargetA, b, true)
            .unwrap();
        let list = |p: &Profile| {
            p.devices.sources.virtual_devices[0]
                .mute_states
                .mute_targets[MuteTarget::TargetA]
                .clone()
        };
        assert!(list(&p).is_empty());
        // Removing one from "all" narrows it to the others; the last one stays.
        p.set_mute_button_mix(source, MuteTarget::TargetA, b, false)
            .unwrap();
        assert_eq!(list(&p), HashSet::from([a]));
        assert!(
            p.set_mute_button_mix(source, MuteTarget::TargetA, a, false)
                .is_err()
        );
        assert_eq!(list(&p), HashSet::from([a]));
    }

    #[test]
    fn target_mix_assignment_needs_an_existing_mix_and_target() {
        let (mut p, source, target) = profile();
        let b = p.create_mix("B").unwrap();
        p.set_target_mix(target, b).unwrap();
        assert_eq!(p.target_mix(target), Some(b));
        assert!(p.set_target_mix(target, Ulid::generate()).is_err());
        assert!(p.set_target_mix(source, b).is_err());
    }

    #[test]
    fn repair_drops_dangling_references_and_reassigns_orphans() {
        let (mut p, source, target) = profile();
        let a = p.target_mix(target).unwrap();
        let ghost = Ulid::generate();
        p.sends.push(MixSend {
            source,
            mix: a,
            gain_db: 40.0,
            muted: false,
        });
        p.sends.push(MixSend {
            source,
            mix: a,
            gain_db: 0.0,
            muted: false,
        });
        p.sends.push(MixSend {
            source: ghost,
            mix: a,
            gain_db: 0.0,
            muted: false,
        });
        p.devices.sources.virtual_devices[0]
            .mute_states
            .mute_targets[MuteTarget::TargetA]
            .insert(ghost);
        p.devices.sources.virtual_devices[0]
            .mute_states
            .mute_state
            .insert(MuteTarget::TargetA);
        p.devices.targets.virtual_devices.push(VirtualTargetDevice {
            description: DeviceDescription {
                id: Ulid::generate(),
                name: "Orphan".into(),
                colour: Default::default(),
            },
            mix: ghost,
            ..Default::default()
        });
        p.devices
            .sources
            .virtual_devices
            .push(VirtualSourceDevice::default());

        let notes = p.repair_matrix().unwrap();
        assert!(!notes.is_empty());
        assert_eq!(p.sends.len(), 1);
        assert_eq!(p.sends[0].gain_db, MAX_SEND_DB);
        assert!(
            p.devices.sources.virtual_devices[0]
                .mute_states
                .mute_targets[MuteTarget::TargetA]
                .is_empty()
        );
        assert!(
            p.devices.sources.virtual_devices[0]
                .mute_states
                .mute_state
                .is_empty()
        );
        let orphan_mix = p.devices.targets.virtual_devices[1].mix;
        assert_ne!(
            orphan_mix, a,
            "the orphan must not hear another target's mix"
        );
        assert!(p.mix(orphan_mix).is_some());
        assert!(!p.sends.iter().any(|s| s.mix == orphan_mix));
        assert!(
            p.repair_matrix().unwrap().is_empty(),
            "repair is idempotent"
        );
    }

    #[test]
    fn an_orphan_at_full_capacity_is_refused_not_given_another_mix() {
        let (mut p, source, target) = profile();
        while p.mixes.len() < MAX_MIXES {
            let mix = p.create_mix(&format!("M{}", p.mixes.len())).unwrap();
            p.add_send(source, mix, 0.0).unwrap();
        }
        let first = p.target_mix(target).unwrap();
        p.add_send(source, first, 0.0).unwrap();
        p.devices.targets.virtual_devices[0].mix = Ulid::generate();
        let sends = p.sends.clone();
        assert!(p.repair_matrix().is_err());
        assert_eq!(p.sends, sends, "no mix was silenced");
    }

    #[test]
    fn a_profile_beyond_the_matrix_is_refused_by_repair() {
        let (mut p, _, _) = profile();
        while p.mixes.len() <= MAX_MIXES {
            p.mixes.push(Mix {
                id: Ulid::generate(),
                name: format!("M{}", p.mixes.len()),
            });
        }
        assert!(p.repair_matrix().is_err());
        let (mut p, _, _) = profile();
        while p.source_ids().len() <= MAX_SOURCES {
            let mut source = VirtualSourceDevice::default();
            source.description.id = Ulid::generate();
            p.devices.sources.virtual_devices.push(source);
        }
        assert!(p.repair_matrix().is_err());
    }

    #[test]
    fn a_mix_name_cannot_look_like_an_id() {
        let (mut p, _, _) = profile();
        let id = Ulid::generate().to_string();
        assert!(p.create_mix(&id).is_err());
        let mix = p.create_mix("Stream").unwrap();
        assert!(p.rename_mix(mix, &id).is_err());
    }

    #[test]
    fn repair_creates_a_mix_when_none_exists() {
        let (mut p, _, target) = profile();
        p.mixes.clear();
        p.repair_matrix().unwrap();
        assert_eq!(p.mixes.len(), 1);
        assert_eq!(p.target_mix(target), Some(p.mixes[0].id));
    }

    #[test]
    fn db_scale_is_silent_at_and_below_minus_90() {
        assert_eq!(db_to_gain(-90.0), 0.0);
        assert_eq!(db_to_gain(-200.0), 0.0);
        assert_eq!(db_to_gain(0.0), 1.0);
        assert!((db_to_gain(12.0) - 3.981_071_7).abs() < 1e-5);
        assert!(db_to_gain(-89.9) > 0.0);
    }

    #[test]
    fn a_mute_switch_silences_every_mix_or_says_that_it_does_not() {
        let mut p = Profile::base_settings();
        let source = p.devices.sources.virtual_devices[0].description.id;
        let states = |p: &mut Profile, pressed: &[MuteTarget], first: &[Ulid], second: &[Ulid]| {
            let states = &mut p.devices.sources.virtual_devices[0].mute_states;
            states.mute_state = pressed.iter().copied().collect();
            states.mute_targets[MuteTarget::TargetA] = first.iter().copied().collect();
            states.mute_targets[MuteTarget::TargetB] = second.iter().copied().collect();
        };
        let (a, b) = (MuteTarget::TargetA, MuteTarget::TargetB);
        let mix = p.mixes[0].id;
        let mut other = p.mixes[0].clone();
        other.id = Ulid::generate();
        p.mixes.push(other);

        states(&mut p, &[], &[], &[]);
        assert_eq!(p.button_mute(source), ButtonMute::None);
        assert_eq!(p.mute_switch(source), (vec![a], true));
        states(&mut p, &[b], &[], &[]);
        assert_eq!(p.button_mute(source), ButtonMute::EveryMix);
        assert_eq!(p.mute_switch(source), (vec![b], false));
        // The first button is limited to one mix: the second one mutes the rest.
        states(&mut p, &[a], &[mix], &[]);
        assert_eq!(p.button_mute(source), ButtonMute::SomeMixes);
        assert_eq!(p.mute_switch(source), (vec![b], true));
        // Both are: they cannot mute it everywhere, and are released together.
        states(&mut p, &[], &[mix], &[mix]);
        assert_eq!(p.mute_switch(source), (vec![a, b], true));
        states(&mut p, &[a, b], &[mix], &[mix]);
        assert_eq!(p.button_mute(source), ButtonMute::SomeMixes);
        assert_eq!(p.mute_switch(source), (vec![a, b], false));
    }
}
