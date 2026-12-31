//! Unit tests only: an engine without PipeWire. A thread answers in its place, and writes down what
//! the engine did to real devices.

use crate::handler::pipewire::manager::{PipewireManager, PipewireManagerConfig};
use crate::handler::primary_worker::WorkerMessage;
use enum_map::EnumMap;
use pipeweaver_ipc::commands::PhysicalDevice;
use pipeweaver_pipewire::{
    DeviceLevel, DeviceNode, LinkType, MediaClass, PipewireInternalMessage as Message,
    PipewireRunner,
};
use pipeweaver_profile::{
    PhysicalDeviceDescriptor, PhysicalSourceDevice, PhysicalTargetDevice, Profile,
};
use pipeweaver_shared::{DeviceHardware, DeviceType};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::thread;
use tokio::sync::{broadcast, mpsc};
use ulid::Ulid;

/// How a device's volume and mute answer.
#[derive(Debug, Clone, Default)]
pub(crate) struct Controls {
    pub(crate) level: DeviceLevel,
    /// It takes no volume.
    pub(crate) deaf: bool,
    /// PipeWire never answers what its level is.
    pub(crate) mum: bool,
    pub(crate) refuses_links: bool,
}

pub(crate) struct Engine {
    pub(crate) manager: PipewireManager,
    devices: Arc<Mutex<HashMap<u32, Controls>>>,
    did: Arc<Mutex<Vec<String>>>,
    /// Keeps the channel open.
    _news: mpsc::Receiver<WorkerMessage>,
}

impl Engine {
    pub(crate) fn new() -> Self {
        let mut profile = Profile::default();
        profile.known_devices.machine = Some("here".into());
        let (worker_sender, news) = mpsc::channel(64);
        let mut manager = PipewireManager::new(PipewireManagerConfig {
            profile,
            command_receiver: mpsc::channel(1).1,
            worker_sender,
            meter_sender: broadcast::channel(1).0,
            ready_sender: None,
            owned_device_mutes: Default::default(),
        });
        let devices: Arc<Mutex<HashMap<u32, Controls>>> = Arc::default();
        let did: Arc<Mutex<Vec<String>>> = Arc::default();
        let (runner, messages) = PipewireRunner::detached();
        let (controls, log) = (devices.clone(), did.clone());
        thread::spawn(move || {
            for message in messages {
                answer(message, &mut controls.lock().unwrap(), &log);
            }
        });
        manager.pipewire = Some(runner);
        manager.clock_rate = Some(48000);
        manager.matrix.ready = true;
        Self {
            manager,
            devices,
            did,
            _news: news,
        }
    }

    /// A strip that lists the device of this name, or none.
    pub(crate) fn strip(&mut self, direction: DeviceType, device: Option<&str>) -> Ulid {
        let attached_devices: Vec<_> = (device.iter())
            .map(|name| PhysicalDeviceDescriptor {
                name: Some(name.to_string()),
                description: None,
            })
            .collect();
        let id = Ulid::generate();
        let devices = &mut self.manager.profile.devices;
        match direction {
            DeviceType::Source => {
                let mut strip = PhysicalSourceDevice {
                    attached_devices,
                    ..Default::default()
                };
                strip.description.id = id;
                devices.sources.physical_devices.push(strip);
            }
            DeviceType::Target => {
                let mut strip = PhysicalTargetDevice {
                    attached_devices,
                    ..Default::default()
                };
                strip.description.id = id;
                devices.targets.physical_devices.push(strip);
            }
        }
        id
    }

    /// The device appears. Its listing.
    pub(crate) fn plug(&mut self, node: DeviceNode, controls: Controls) -> Ulid {
        let id = Ulid::generate();
        let direction = match node.node_class {
            MediaClass::Source => DeviceType::Source,
            _ => DeviceType::Target,
        };
        self.manager.node_list[direction].push(PhysicalDevice {
            id,
            node_id: node.node_id,
            serial: node.serial,
            name: node.name.clone(),
            is_usable: true,
            ..Default::default()
        });
        self.devices.lock().unwrap().insert(node.node_id, controls);
        self.manager.device_nodes.insert(node.node_id, node);
        id
    }

    pub(crate) fn unplug(&mut self, node_id: u32) {
        let node = self.manager.device_nodes.remove(&node_id).unwrap();
        self.manager.grants.forget(node.serial);
        for list in self.manager.node_list.values_mut() {
            list.retain(|device| device.node_id != node_id);
        }
        for outputs in self.manager.physical_target.values_mut() {
            outputs.retain(|id| *id != node_id);
        }
        self.manager.bridged_filters.remove(&node_id);
        for inputs in self.manager.physical_source.values_mut() {
            inputs.retain(|id| *id != node_id);
        }
    }

    /// What was done to devices since the last call.
    pub(crate) fn did(&self) -> Vec<String> {
        std::mem::take(&mut *self.did.lock().unwrap())
    }
}

pub(crate) fn device(
    node_id: u32,
    name: &str,
    node_class: MediaClass,
    hardware: DeviceHardware,
) -> DeviceNode {
    DeviceNode {
        node_id,
        serial: node_id + 1000,
        node_class,
        is_usable: true,
        name: Some(name.into()),
        nickname: None,
        description: Some(format!("The {name}")),
        hardware,
        volume: 100,
        muted: false,
        ports: EnumMap::default(),
    }
}

pub(crate) fn bluetooth(address: &str) -> DeviceHardware {
    DeviceHardware {
        bluetooth_address: Some(address.into()),
        ..Default::default()
    }
}

/// A USB device at a port.
pub(crate) fn usb(port: &str, serial: Option<&str>) -> DeviceHardware {
    DeviceHardware {
        sysfs_path: Some(format!(
            "/devices/pci0000:00/usb1/1-{port}/1-{port}:1.0/sound/card1"
        )),
        vendor_id: Some("0x0d8c".into()),
        product_id: Some("0x0014".into()),
        serial: Some("C-Media_USB_Audio".into()),
        usb_serial: serial.map(Into::into),
        ..Default::default()
    }
}

fn answer(message: Message, devices: &mut HashMap<u32, Controls>, log: &Mutex<Vec<String>>) {
    let did = |what: String| log.lock().unwrap().push(what);
    match message {
        Message::GetDeviceLevel(id, answer) if devices.get(&id).is_some_and(|d| d.mum) => {
            std::mem::forget(answer);
        }
        Message::GetDeviceLevel(id, answer) => {
            let level = devices.get(&id).map(|device| device.level);
            let _ = answer.send(level.ok_or_else(|| anyhow::anyhow!("the device has gone")));
        }
        Message::SetDeviceVolume(id, volume, answer) => {
            did(format!("volume {id} {volume}"));
            if let Some(device) = devices.get_mut(&id).filter(|device| !device.deaf) {
                device.level.volume = Some(volume);
            }
            let _ = answer.send(Ok(()));
        }
        Message::SetDeviceMute(id, muted, answer) => {
            did(format!("mute {id} {muted}"));
            if let Some(device) = devices.get_mut(&id) {
                device.level.muted = Some(muted);
            }
            let _ = answer.send(Ok(()));
        }
        Message::CreateDeviceLink(from, to, _, made, answer) => {
            let node = [from, to].into_iter().find_map(|end| match end {
                LinkType::UnmanagedNode(id, _) => Some(id),
                _ => None,
            });
            let refuses = (node.and_then(|id| devices.get(&id))).is_some_and(|d| d.refuses_links);
            if let Some(id) = node {
                did(format!("link {id}"));
            }
            let _ = made.send(!refuses);
            let _ = answer.send(Ok(()));
        }
        Message::CreateFilterNode(filter, answer) => {
            if let Some(ready) = filter.ready_sender {
                let _ = ready.send(());
            }
            let _ = answer.send(Ok(()));
        }
        Message::MatrixSync(_, _, done, answer) => {
            let _ = done.send(());
            let _ = answer.send(Ok(()));
        }
        Message::SetFilterValue(_, _, value, answer) => {
            did(format!("strip {value:?}"));
            let _ = answer.send(Ok(String::new()));
        }
        Message::MarkDevice(_, answer)
        | Message::MatrixApply(_, _, answer)
        | Message::RemoveFilterNode(_, answer)
        | Message::RemoveDeviceLink(_, _, answer) => {
            let _ = answer.send(Ok(()));
        }
        _ => panic!("the test engine has no answer to this"),
    }
}
