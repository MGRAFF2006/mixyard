use crate::{
    DeviceDescription, Devices, Mix, MuteState, MuteStates, Profile, SourceDevices, TargetDevices,
    VirtualSourceDevice, VirtualTargetDevice, Volumes,
};
use enum_map::enum_map;
use pipeweaver_shared::{Colour, DeviceType, OrderGroup};
use std::collections::{HashMap, HashSet};
use ulid::Ulid;

impl Profile {
    pub fn base_settings() -> Self {
        let system_id = Ulid::generate();
        let browser_id = Ulid::generate();
        let chat_mic_id = Ulid::generate();

        Self {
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
                            volumes: Volumes {
                                volume: enum_map! {
                                    Mix::A => 100,
                                    Mix::B => 100,
                                },
                                volumes_linked: Some(1.),
                            },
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
                            volumes: Volumes {
                                volume: enum_map! {
                                    Mix::A => 100,
                                    Mix::B => 100,
                                },
                                volumes_linked: Some(1.),
                            },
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
                        mix: Mix::A,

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
            routes: HashMap::new(),

            audio_node_quantum: None,
            application_mapping: enum_map! {
                DeviceType::Source => {
                    HashMap::from([
                        ("firefox".into(), HashMap::from([("Firefox".into(), browser_id)])),
                        ("chromium".into(), HashMap::from([("Chromium".into(), browser_id)])),
                        ("chrome".into(), HashMap::from([("Google Chrome".into(), browser_id)])),
                    ])
                },
                DeviceType::Target => {
                    Default::default()
                }
            },
        }
    }
}
