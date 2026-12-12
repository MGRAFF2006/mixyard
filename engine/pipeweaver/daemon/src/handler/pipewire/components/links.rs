use crate::handler::pipewire::components::session::SessionGrants;
use crate::handler::pipewire::manager::PipewireManager;
use anyhow::{Result, bail};
use log::warn;
use pipeweaver_pipewire::{LinkPorts, oneshot};
use pipeweaver_pipewire::{LinkType, PipewireMessage};
use std::time::Duration;
use ulid::Ulid;

/// How long a link request waits for PipeWire to confirm or refuse it.
const LINK_ACK_TIMEOUT: Duration = Duration::from_secs(5);

/// So this trait is INCREDIBLY verbose, I could simply just use LinkType and have a single function
/// but from a readability perspective having incoming calls define exactly what they want to do
/// and managing that accordingly ensures clean and defined behaviour
#[allow(unused)]
#[rustfmt::skip]
pub(crate) trait LinkManagement {
    async fn link_create_type_to_type(&self, source: LinkType, target: LinkType) -> Result<()>;
    /// Like `link_create_type_to_type`, but fails when PipeWire refuses a port link.
    async fn link_create_type_to_type_checked(&self, source: LinkType, target: LinkType) -> Result<()>;

    async fn link_create_node_to_node(&self, source: Ulid, target: Ulid) -> Result<()>;
    async fn link_create_node_to_filter(&self, source: Ulid, target: Ulid) -> Result<()>;
    async fn link_create_node_to_unmanaged(&self, source: Ulid, target: u32) -> Result<()>;
    async fn link_create_node_to_unmanaged_ports(&self, source: Ulid, target: u32, ports: LinkPorts) -> Result<()>;

    async fn link_create_filter_to_node(&self, source: Ulid, target: Ulid) -> Result<()>;
    async fn link_create_filter_to_filter(&self, source: Ulid, target: Ulid) -> Result<()>;
    async fn link_create_filter_to_unmanaged(&self, source: Ulid, target: u32) -> Result<()>;
    async fn link_create_filter_to_unmanaged_ports(&self, source: Ulid, target: u32, ports: LinkPorts) -> Result<()>;

    async fn link_create_unmanaged_to_node(&self, source: u32, target: Ulid) -> Result<()>;
    async fn link_create_unmanaged_ports_to_node(&self, source: u32, ports: LinkPorts, target: Ulid) -> Result<()>;
    async fn link_create_unmanaged_to_filter(&self, source: u32, target: Ulid) -> Result<()>;
    async fn link_create_unmanaged_ports_to_filter(&self, source: u32, ports: LinkPorts, target: Ulid) -> Result<()>;
    async fn link_create_unmanaged_to_unmanaged(&self, source: u32, target: u32) -> Result<()>;
    async fn link_create_unmanaged_ports_to_unmanaged(&self, source: u32, ports: LinkPorts, target: u32) -> Result<()>;
    async fn link_create_unmanaged_ports_to_unmanaged_ports(&self, source: u32, source_ports: LinkPorts, target: u32, target_ports: LinkPorts) -> Result<()>;

    async fn link_remove_type_to_type(&self, source: LinkType, target: LinkType) -> Result<()>;

    async fn link_remove_node_to_node(&self, source: Ulid, target: Ulid) -> Result<()>;
    async fn link_remove_node_to_filter(&self, source: Ulid, target: Ulid) -> Result<()>;
    async fn link_remove_node_to_unmanaged(&self, source: Ulid, target: u32) -> Result<()>;
    async fn link_remove_node_to_unmanaged_ports(&self, source: Ulid, target: u32, ports: LinkPorts) -> Result<()>;

    async fn link_remove_filter_to_node(&self, source: Ulid, target: Ulid) -> Result<()>;
    async fn link_remove_filter_to_filter(&self, source: Ulid, target: Ulid) -> Result<()>;
    async fn link_remove_filter_to_unmanaged(&self, source: Ulid, target: u32) -> Result<()>;
    async fn link_remove_filter_to_unmanaged_ports(&self, source: Ulid, target: u32, ports: LinkPorts) -> Result<()>;

    async fn link_remove_unmanaged_to_node(&self, source: u32, target: Ulid) -> Result<()>;
    async fn link_remove_unmanaged_ports_to_node(&self, source: u32, ports: LinkPorts, target: Ulid) -> Result<()>;
    async fn link_remove_unmanaged_to_filter(&self, source: u32, target: Ulid) -> Result<()>;
    async fn link_remove_unmanaged_ports_to_filter(&self, source: u32, ports: LinkPorts, target: Ulid) -> Result<()>;
    async fn link_remove_unmanaged_to_unmanaged(&self, source: u32, target: u32) -> Result<()>;
    async fn link_remove_unmanaged_ports_to_unmanaged(&self, source: u32, ports: LinkPorts, target: u32) -> Result<()>;
    async fn link_remove_unmanaged_ports_to_unmanaged_ports(&self, source: u32, source_ports: LinkPorts, target: u32, target_ports: LinkPorts) -> Result<()>;
}

impl LinkManagement for PipewireManager {
    async fn link_create_type_to_type(&self, source: LinkType, target: LinkType) -> Result<()> {
        self.create_link(source, target).await
    }
    async fn link_create_type_to_type_checked(
        &self,
        source: LinkType,
        target: LinkType,
    ) -> Result<()> {
        if !self
            .create_link_acked(source.clone(), target.clone())
            .await?
        {
            bail!("PipeWire refused the link from {source:?} to {target:?}");
        }
        Ok(())
    }
    async fn link_create_node_to_node(&self, source: Ulid, target: Ulid) -> Result<()> {
        self.create_link(LinkType::Node(source), LinkType::Node(target))
            .await
    }
    async fn link_create_node_to_filter(&self, source: Ulid, target: Ulid) -> Result<()> {
        self.create_link(LinkType::Node(source), LinkType::Filter(target))
            .await
    }
    async fn link_create_node_to_unmanaged(&self, source: Ulid, target: u32) -> Result<()> {
        self.create_link(
            LinkType::Node(source),
            LinkType::UnmanagedNode(target, None),
        )
        .await
    }

    async fn link_create_node_to_unmanaged_ports(
        &self,
        source: Ulid,
        target: u32,
        ports: LinkPorts,
    ) -> Result<()> {
        self.create_link(
            LinkType::Node(source),
            LinkType::UnmanagedNode(target, Some(ports)),
        )
        .await
    }

    async fn link_create_filter_to_node(&self, source: Ulid, target: Ulid) -> Result<()> {
        self.create_link(LinkType::Filter(source), LinkType::Node(target))
            .await
    }
    async fn link_create_filter_to_filter(&self, source: Ulid, target: Ulid) -> Result<()> {
        self.create_link(LinkType::Filter(source), LinkType::Filter(target))
            .await
    }
    async fn link_create_filter_to_unmanaged(&self, source: Ulid, target: u32) -> Result<()> {
        self.create_link(
            LinkType::Filter(source),
            LinkType::UnmanagedNode(target, None),
        )
        .await
    }

    async fn link_create_filter_to_unmanaged_ports(
        &self,
        source: Ulid,
        target: u32,
        ports: LinkPorts,
    ) -> Result<()> {
        self.create_link(
            LinkType::Filter(source),
            LinkType::UnmanagedNode(target, Some(ports)),
        )
        .await
    }

    async fn link_create_unmanaged_to_node(&self, source: u32, target: Ulid) -> Result<()> {
        self.create_link(
            LinkType::UnmanagedNode(source, None),
            LinkType::Node(target),
        )
        .await
    }

    async fn link_create_unmanaged_ports_to_node(
        &self,
        source: u32,
        ports: LinkPorts,
        target: Ulid,
    ) -> Result<()> {
        self.create_link(
            LinkType::UnmanagedNode(source, Some(ports)),
            LinkType::Node(target),
        )
        .await
    }

    async fn link_create_unmanaged_to_filter(&self, source: u32, target: Ulid) -> Result<()> {
        self.create_link(
            LinkType::UnmanagedNode(source, None),
            LinkType::Filter(target),
        )
        .await
    }

    async fn link_create_unmanaged_ports_to_filter(
        &self,
        source: u32,
        ports: LinkPorts,
        target: Ulid,
    ) -> Result<()> {
        self.create_link(
            LinkType::UnmanagedNode(source, Some(ports)),
            LinkType::Filter(target),
        )
        .await
    }

    async fn link_create_unmanaged_to_unmanaged(&self, source: u32, target: u32) -> Result<()> {
        self.create_link(
            LinkType::UnmanagedNode(source, None),
            LinkType::UnmanagedNode(target, None),
        )
        .await
    }

    async fn link_create_unmanaged_ports_to_unmanaged(
        &self,
        source: u32,
        ports: LinkPorts,
        target: u32,
    ) -> Result<()> {
        self.create_link(
            LinkType::UnmanagedNode(source, Some(ports)),
            LinkType::UnmanagedNode(target, None),
        )
        .await
    }

    async fn link_create_unmanaged_ports_to_unmanaged_ports(
        &self,
        source: u32,
        source_ports: LinkPorts,
        target: u32,
        target_ports: LinkPorts,
    ) -> Result<()> {
        self.create_link(
            LinkType::UnmanagedNode(source, Some(source_ports)),
            LinkType::UnmanagedNode(target, Some(target_ports)),
        )
        .await
    }

    async fn link_remove_type_to_type(&self, source: LinkType, target: LinkType) -> Result<()> {
        self.remove_link(source, target).await
    }
    async fn link_remove_node_to_node(&self, source: Ulid, target: Ulid) -> Result<()> {
        self.remove_link(LinkType::Node(source), LinkType::Node(target))
            .await
    }
    async fn link_remove_node_to_filter(&self, source: Ulid, target: Ulid) -> Result<()> {
        self.remove_link(LinkType::Node(source), LinkType::Filter(target))
            .await
    }
    async fn link_remove_node_to_unmanaged(&self, source: Ulid, target: u32) -> Result<()> {
        self.remove_link(
            LinkType::Node(source),
            LinkType::UnmanagedNode(target, None),
        )
        .await
    }

    async fn link_remove_node_to_unmanaged_ports(
        &self,
        source: Ulid,
        target: u32,
        ports: LinkPorts,
    ) -> Result<()> {
        self.remove_link(
            LinkType::Node(source),
            LinkType::UnmanagedNode(target, Some(ports)),
        )
        .await
    }

    async fn link_remove_filter_to_node(&self, source: Ulid, target: Ulid) -> Result<()> {
        self.remove_link(LinkType::Filter(source), LinkType::Node(target))
            .await
    }
    async fn link_remove_filter_to_filter(&self, source: Ulid, target: Ulid) -> Result<()> {
        self.remove_link(LinkType::Filter(source), LinkType::Filter(target))
            .await
    }
    async fn link_remove_filter_to_unmanaged(&self, source: Ulid, target: u32) -> Result<()> {
        self.remove_link(
            LinkType::Filter(source),
            LinkType::UnmanagedNode(target, None),
        )
        .await
    }

    async fn link_remove_filter_to_unmanaged_ports(
        &self,
        source: Ulid,
        target: u32,
        ports: LinkPorts,
    ) -> Result<()> {
        self.remove_link(
            LinkType::Filter(source),
            LinkType::UnmanagedNode(target, Some(ports)),
        )
        .await
    }

    async fn link_remove_unmanaged_to_node(&self, source: u32, target: Ulid) -> Result<()> {
        self.remove_link(
            LinkType::UnmanagedNode(source, None),
            LinkType::Node(target),
        )
        .await
    }

    async fn link_remove_unmanaged_ports_to_node(
        &self,
        source: u32,
        ports: LinkPorts,
        target: Ulid,
    ) -> Result<()> {
        self.remove_link(
            LinkType::UnmanagedNode(source, Some(ports)),
            LinkType::Node(target),
        )
        .await
    }

    async fn link_remove_unmanaged_to_filter(&self, source: u32, target: Ulid) -> Result<()> {
        self.remove_link(
            LinkType::UnmanagedNode(source, None),
            LinkType::Filter(target),
        )
        .await
    }

    async fn link_remove_unmanaged_ports_to_filter(
        &self,
        source: u32,
        ports: LinkPorts,
        target: Ulid,
    ) -> Result<()> {
        self.remove_link(
            LinkType::UnmanagedNode(source, Some(ports)),
            LinkType::Filter(target),
        )
        .await
    }

    async fn link_remove_unmanaged_to_unmanaged(&self, source: u32, target: u32) -> Result<()> {
        self.remove_link(
            LinkType::UnmanagedNode(source, None),
            LinkType::UnmanagedNode(target, None),
        )
        .await
    }

    async fn link_remove_unmanaged_ports_to_unmanaged(
        &self,
        source: u32,
        ports: LinkPorts,
        target: u32,
    ) -> Result<()> {
        self.remove_link(
            LinkType::UnmanagedNode(source, Some(ports)),
            LinkType::UnmanagedNode(target, None),
        )
        .await
    }

    async fn link_remove_unmanaged_ports_to_unmanaged_ports(
        &self,
        source: u32,
        source_ports: LinkPorts,
        target: u32,
        target_ports: LinkPorts,
    ) -> Result<()> {
        self.remove_link(
            LinkType::UnmanagedNode(source, Some(source_ports)),
            LinkType::UnmanagedNode(target, Some(target_ports)),
        )
        .await
    }
}

trait LinkManagementLocal {
    async fn create_link(&self, source: LinkType, target: LinkType) -> Result<()>;
    /// Whether PipeWire created every port link.
    async fn create_link_acked(&self, source: LinkType, target: LinkType) -> Result<bool>;
    async fn remove_link(&self, source: LinkType, target: LinkType) -> Result<()>;
}

impl LinkManagementLocal for PipewireManager {
    async fn create_link(&self, source: LinkType, target: LinkType) -> Result<()> {
        // Upstream callers carry on when a port link fails (PipeWire reports
        // an existing link as an error too); the drop handler retries.
        if !self
            .create_link_acked(source.clone(), target.clone())
            .await?
        {
            warn!("PipeWire refused a port link from {source:?} to {target:?}");
        }
        Ok(())
    }

    async fn create_link_acked(&self, source: LinkType, target: LinkType) -> Result<bool> {
        // Mixyard: no link from a real input without consent, nor into a real output that is
        // not armed, whoever asks (session.rs); this also covers link recovery.
        let refused = matches!(source, LinkType::UnmanagedNode(node, _) if !self.capture_allowed(node))
            || matches!(target, LinkType::UnmanagedNode(node, _) if !self.playback_allowed(node));
        if refused {
            warn!(
                "Not linking {source:?} to {target:?}: the device has no consent or is not armed"
            );
            return Ok(false);
        }

        // The serial each real device had when its grant was checked, so PipeWire refuses the
        // link if the id has been reused for another device since.
        let serials = [&source, &target]
            .into_iter()
            .filter_map(|link| match link {
                LinkType::UnmanagedNode(node, _) => self
                    .device_nodes
                    .get(node)
                    .map(|device| (*node, device.serial)),
                _ => None,
            })
            .collect();

        let (send, recv) = oneshot::channel();
        let message =
            PipewireMessage::CreateDeviceLink(source.clone(), target.clone(), serials, send);
        self.pipewire().send_message(message)?;
        // PipeWire may never answer (a port that went away mid-request): count
        // that as a failed link rather than hold the command loop.
        match tokio::time::timeout(LINK_ACK_TIMEOUT, recv).await {
            Ok(acked) => Ok(acked?),
            Err(_) => {
                warn!("No answer from PipeWire for a link from {source:?} to {target:?}");
                Ok(false)
            }
        }
    }

    async fn remove_link(&self, source: LinkType, target: LinkType) -> Result<()> {
        let message = PipewireMessage::RemoveDeviceLink(source, target);
        self.pipewire().send_message(message)
    }
}
