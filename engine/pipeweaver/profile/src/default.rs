use crate::{
    DeviceDescription, Devices, Mix, MuteState, MuteStates, PROFILE_VERSION, Profile,
    SourceDevices, TargetDevices, VirtualSourceDevice, VirtualTargetDevice,
};
use enum_map::enum_map;
use pipeweaver_shared::{Colour, DeviceType, OrderGroup};
use std::collections::HashSet;
use ulid::Ulid;

impl Profile {
    pub fn base_settings() -> Self {
        let system_id = Ulid::generate();
        let browser_id = Ulid::generate();
        let chat_mic_id = Ulid::generate();
        let chat_mic_mix = Ulid::generate();

        Self {
            version: PROFILE_VERSION,
            devices: Devices {
                sources: SourceDevices {
                    // Mixyard: no physical devices by default. Real microphones and outputs are
                    // only used after the user explicitly creates and attaches them.
                    physical_devices: vec![],
                    virtual_devices: vec![
                        VirtualSourceDevice {
                            description: DeviceDescription {
                                id: system_id,
                                name: "System".to_string(),
                                colour: Colour {
                                    red: 153,
                                    green: 98,
                                    blue: 30,
                                },
                            },
                            mute_states: MuteStates {
                                mute_state: HashSet::new(),
                                mute_targets: Default::default(),
                            },
                            volume: 100,
                            muted: false,
                            filters: vec![],
                        },
                        VirtualSourceDevice {
                            description: DeviceDescription {
                                id: browser_id,
                                name: "Browser".to_string(),
                                colour: Colour {
                                    red: 211,
                                    green: 139,
                                    blue: 93,
                                },
                            },
                            mute_states: MuteStates {
                                mute_state: HashSet::new(),
                                mute_targets: Default::default(),
                            },
                            volume: 100,
                            muted: false,
                            filters: vec![],
                        },
                    ],
                    device_order: enum_map! {
                        OrderGroup::Default => vec![
                            system_id,
                            browser_id,
                        ],
                        OrderGroup::Hidden => vec![],
                        OrderGroup::Pinned => vec![],
                    },
                },
                targets: TargetDevices {
                    physical_devices: vec![],
                    virtual_devices: vec![VirtualTargetDevice {
                        description: DeviceDescription {
                            id: chat_mic_id,
                            name: "Chat Mic".to_string(),
                            colour: Colour {
                                red: 11,
                                green: 37,
                                blue: 69,
                            },
                        },
                        mute_state: MuteState::Unmuted,
                        volume: 100,
                        mix: chat_mic_mix,

                        filters: vec![],
                        attached_devices: Default::default(),
                        attached_port_maps: vec![],
                    }],

                    device_order: enum_map! {
                        OrderGroup::Default => vec![
                            chat_mic_id,
                        ],
                        OrderGroup::Hidden => vec![],
                        OrderGroup::Pinned => vec![],
                    },
                },
                physical_device_port_maps: Default::default(),
            },
            // Upstream routed the microphone to Chat Mic and System/Browser to Headphones.
            // Mixyard starts with one empty mix for Chat Mic: nothing is heard until
            // the user adds a send.
            mixes: vec![Mix {
                id: chat_mic_mix,
                name: "Chat Mic".to_string(),
            }],
            sends: vec![],

            audio_node_quantum: None,
            // Upstream pre-assigned Firefox, Chromium and Chrome to Browser, which moves those
            // streams by writing their target into the `default` metadata as soon as they
            // appear. Mixyard starts with no assignments and does not move applications yet
            // (ALLOW_APPLICATION_ROUTING in the daemon).
            application_mapping: enum_map! {
                DeviceType::Source => Default::default(),
                DeviceType::Target => Default::default(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::Profile;

    #[test]
    fn first_start_touches_nothing_outside_mixyard() {
        let profile = Profile::base_settings();
        let devices = &profile.devices;
        assert!(devices.sources.physical_devices.is_empty());
        assert!(devices.targets.physical_devices.is_empty());
        assert!(profile.sends.is_empty());
        assert_eq!(profile.mixes.len(), 1);
        let target = &devices.targets.virtual_devices[0];
        assert_eq!(
            profile.target_mix(target.description.id),
            Some(profile.mixes[0].id)
        );
        for mapping in profile.application_mapping.values() {
            assert!(mapping.is_empty(), "{mapping:?}");
        }
    }
}
