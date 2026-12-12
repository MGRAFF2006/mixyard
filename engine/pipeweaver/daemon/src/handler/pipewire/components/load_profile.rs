use crate::handler::pipewire::components::filters::FilterManagement;
use crate::handler::pipewire::components::matrix::MatrixManagement;
use crate::handler::pipewire::components::node::NodeManagement;
use crate::handler::pipewire::components::volume::VolumeManager;
use crate::handler::pipewire::manager::PipewireManager;
use anyhow::{Result, anyhow};
use log::debug;
use pipeweaver_profile::DeviceDescription;
use pipeweaver_shared::{NodeType, OrderGroup};
use ulid::Ulid;

pub const MAX_NODE_NAME_LENGTH: usize = 20;

pub(crate) trait LoadProfile {
    async fn load_profile(&mut self) -> Result<()>;
    fn get_node_id_by_name(&self, name: &str) -> Option<Ulid>;
    fn is_valid_name(name: &str) -> bool;
}

impl LoadProfile for PipewireManager {
    async fn load_profile(&mut self) -> Result<()> {
        // The matrix first: every node is wired to it as it is created.
        self.matrix_create().await?;
        self.profile_create_nodes().await?;
        self.profile_load_volumes().await?;
        self.matrix_apply().await?;

        Ok(())
    }

    fn get_node_id_by_name(&self, name: &str) -> Option<Ulid> {
        for device in &self.profile.devices.sources.physical_devices {
            if device.description.name == name {
                return Some(device.description.id);
            }
        }

        for device in &self.profile.devices.sources.virtual_devices {
            if device.description.name == name {
                return Some(device.description.id);
            }
        }

        for device in &self.profile.devices.targets.physical_devices {
            if device.description.name == name {
                return Some(device.description.id);
            }
        }

        for device in &self.profile.devices.targets.virtual_devices {
            if device.description.name == name {
                return Some(device.description.id);
            }
        }

        // This name wasn't found, so return none
        None
    }

    fn is_valid_name(name: &str) -> bool {
        !name.is_empty()
            && name.len() <= MAX_NODE_NAME_LENGTH
            && name
                .chars()
                .all(|c| c.is_alphanumeric() || c == ' ' || c == '_' || c == '-')
    }
}

trait LoadProfileLocal {
    async fn profile_create_nodes(&mut self) -> Result<()>;
    async fn profile_create_node(
        &mut self,
        node_type: NodeType,
        desc: &DeviceDescription,
    ) -> Result<()>;
    async fn profile_load_volumes(&mut self) -> Result<()>;
    fn check_device_order_present(&mut self, dev: &DeviceDescription, source: bool) -> Result<()>;
    fn validate_name(description: &mut DeviceDescription, all_devices: &mut Vec<(Ulid, String)>);
    fn validate_device_order(&mut self, source: bool) -> Result<()>;
}

impl LoadProfileLocal for PipewireManager {
    async fn profile_create_nodes(&mut self) -> Result<()> {
        // Collect all device (id, name) pairs for uniqueness checking
        let mut all_devices: Vec<(Ulid, String)> = Vec::new();
        for device in &self.profile.devices.sources.physical_devices {
            all_devices.push((device.description.id, device.description.name.clone()));
        }
        for device in &self.profile.devices.sources.virtual_devices {
            all_devices.push((device.description.id, device.description.name.clone()));
        }
        for device in &self.profile.devices.targets.physical_devices {
            all_devices.push((device.description.id, device.description.name.clone()));
        }
        for device in &self.profile.devices.targets.virtual_devices {
            all_devices.push((device.description.id, device.description.name.clone()));
        }

        // Validate names for all devices
        for device in &mut self.profile.devices.sources.physical_devices {
            Self::validate_name(&mut device.description, &mut all_devices);
        }
        for device in &mut self.profile.devices.sources.virtual_devices {
            Self::validate_name(&mut device.description, &mut all_devices);
        }
        for device in &mut self.profile.devices.targets.physical_devices {
            Self::validate_name(&mut device.description, &mut all_devices);
        }
        for device in &mut self.profile.devices.targets.virtual_devices {
            Self::validate_name(&mut device.description, &mut all_devices);
        }

        // Second pass: create nodes and check device order
        let mut physical_sources = Vec::new();
        for device in &self.profile.devices.sources.physical_devices {
            physical_sources.push(device.description.clone());
        }
        for desc in &physical_sources {
            self.profile_create_node(NodeType::PhysicalSource, desc)
                .await?;
            self.check_device_order_present(desc, true)?;
        }

        let mut virtual_sources = Vec::new();
        for device in &self.profile.devices.sources.virtual_devices {
            virtual_sources.push(device.description.clone());
        }
        for desc in &virtual_sources {
            self.profile_create_node(NodeType::VirtualSource, desc)
                .await?;
            self.check_device_order_present(desc, true)?;
        }
        self.validate_device_order(true)?;

        let mut physical_targets = Vec::new();
        for device in &self.profile.devices.targets.physical_devices {
            physical_targets.push(device.description.clone());
        }
        for desc in &physical_targets {
            self.profile_create_node(NodeType::PhysicalTarget, desc)
                .await?;
            self.check_device_order_present(desc, false)?;
        }

        let mut virtual_targets = Vec::new();
        for device in &self.profile.devices.targets.virtual_devices {
            virtual_targets.push(device.description.clone());
        }
        for desc in &virtual_targets {
            self.profile_create_node(NodeType::VirtualTarget, desc)
                .await?;
            self.check_device_order_present(desc, false)?;
        }
        self.validate_device_order(false)?;

        Ok(())
    }

    /// Mixyard: a node that cannot be created or wired to the matrix fails
    /// the load, and the engine restarts, rather than run with a silent
    /// channel. (The profile fits the matrix: repair_matrix refuses one that
    /// does not before the engine starts.)
    async fn profile_create_node(
        &mut self,
        node_type: NodeType,
        desc: &DeviceDescription,
    ) -> Result<()> {
        self.channel_load_filters(desc.id).await?;
        self.node_create(node_type, desc)
            .await
            .map_err(|e| anyhow!("Unable to create {}: {e}", desc.name))
    }

    async fn profile_load_volumes(&mut self) -> Result<()> {
        self.volumes_load().await
    }

    fn check_device_order_present(&mut self, dev: &DeviceDescription, source: bool) -> Result<()> {
        let order_list = if source {
            &mut self.profile.devices.sources.device_order
        } else {
            &mut self.profile.devices.targets.device_order
        };

        if !order_list.iter().any(|(_, v)| v.contains(&dev.id)) {
            debug!("Device Not Found in Order List, adding to Default List");
            order_list[OrderGroup::default()].push(dev.id);
        }

        Ok(())
    }

    fn validate_name(description: &mut DeviceDescription, all_devices: &mut Vec<(Ulid, String)>) {
        // Before we do anything, check whether this name is valid, and if not, immediately
        // sanitise it
        if !Self::is_valid_name(&description.name) {
            let sanitized: String = description
                .name
                .chars()
                .filter(|c| c.is_alphanumeric() || *c == ' ' || *c == '_' || *c == '-')
                .take(MAX_NODE_NAME_LENGTH)
                .collect();

            description.name = if sanitized.is_empty() {
                "UNNAMED".to_string()
            } else {
                sanitized
            };
        }

        let id = description.id;
        let base_name = description.name.clone();
        let mut count = 0;
        loop {
            let name = &description.name;
            let mut found_duplicate = false;
            for (other_id, other_name) in all_devices.iter() {
                if *other_id != id && other_name == name {
                    found_duplicate = true;
                    break;
                }
            }
            if found_duplicate {
                count += 1;
                description.name = format!("{}_{}", base_name, count);
                // Update the name in all_devices for this id
                for (other_id, other_name) in all_devices.iter_mut() {
                    if *other_id == id {
                        *other_name = description.name.clone();
                    }
                }
            } else {
                // Update the name in all_devices for this id (in case it changed)
                for (other_id, other_name) in all_devices.iter_mut() {
                    if *other_id == id {
                        *other_name = description.name.clone();
                    }
                }
                break;
            }
        }
        // When we get here, we should be unique.
    }

    fn validate_device_order(&mut self, source: bool) -> Result<()> {
        // We're looking for devices which may be present in the order, but don't exist
        let mut known_ids = vec![];
        let device_order = if source {
            for device in &self.profile.devices.sources.physical_devices {
                known_ids.push(device.description.id);
            }
            for device in &self.profile.devices.sources.virtual_devices {
                known_ids.push(device.description.id);
            }
            &mut self.profile.devices.sources.device_order
        } else {
            for device in &self.profile.devices.targets.physical_devices {
                known_ids.push(device.description.id);
            }
            for device in &self.profile.devices.targets.virtual_devices {
                known_ids.push(device.description.id);
            }
            &mut self.profile.devices.targets.device_order
        };

        // We'll use a .retain on each element of the order to clean up
        for vec in device_order.values_mut() {
            vec.retain(|id| known_ids.contains(id));
        }
        Ok(())
    }
}
