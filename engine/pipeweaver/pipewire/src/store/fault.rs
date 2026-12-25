//! Test only: built with the `fault-injection` feature, which no release build enables.
//!
//! Makes a link land on another device than the one Mixyard asked for, as PipeWire 1.0 does when
//! a requested port's id passed to another device before it handled the request (#163). The
//! Linux audio harness uses it to check that Mixyard destroys such a link (`endpoints.rs`).
//!
//! `MIXYARD_FAULT_LINK_LANDS_ON=<decoy>:<victim>`: each port link Mixyard asks for into the real
//! device whose `node.name` is `<decoy>` is requested from PipeWire with the same channel's input
//! port of `<victim>` instead. Mixyard's own records keep `<decoy>`.
//!
//! `MIXYARD_FAULT_LINK_STUCK=<device>`: PipeWire is never asked for a link into the real device of
//! that `node.name`, so it never answers and the caller waits for its timeout (#160).

use super::{ManagedLink, PortLocation, Store};
use crate::{Direction, LinkType};
use log::warn;
use strum::IntoEnumIterator;

pub(crate) const LINK_LANDS_ON: &str = "MIXYARD_FAULT_LINK_LANDS_ON";

const LINK_STUCK: &str = "MIXYARD_FAULT_LINK_STUCK";

impl Store {
    pub(crate) fn fault_stuck(&self, group: &ManagedLink) -> bool {
        let LinkType::UnmanagedNode(node, _) = group.destination else {
            return false;
        };
        let name = (self.unmanaged_device_nodes.get(&node)).and_then(|device| device.name.clone());
        let stuck = name.is_some() && name == std::env::var(LINK_STUCK).ok();
        if stuck {
            warn!("Fault injection: not asking PipeWire for the link into {name:?}");
        }
        stuck
    }

    pub(crate) fn fault_misdirect(&self, group: &mut ManagedLink) {
        let Ok(spec) = std::env::var(LINK_LANDS_ON) else {
            return;
        };
        let Some((decoy, victim)) = spec.split_once(':') else {
            warn!("Fault injection: {LINK_LANDS_ON} is not <decoy>:<victim>");
            return;
        };
        let LinkType::UnmanagedNode(node, _) = group.destination else {
            return;
        };
        let Some(device) = self.unmanaged_device_nodes.get(&node) else {
            return;
        };
        if device.name.as_deref() != Some(decoy) {
            return;
        }
        let Some((&victim_id, victim_node)) = (self.unmanaged_device_nodes.iter())
            .find(|(_, node)| node.name.as_deref() == Some(victim))
        else {
            warn!("Fault injection: no device {victim} to misdirect {decoy}'s links to");
            return;
        };
        for port in PortLocation::iter() {
            let Some(link) = group.links[port].as_mut() else {
                continue;
            };
            let channel = (link.destination_port.1.id())
                .and_then(|port| device.ports[Direction::In].get(&port))
                .map(|port| &port.channel);
            let victim_port = (victim_node.ports[Direction::In].iter())
                .find(|(_, port)| Some(&port.channel) == channel)
                .map(|(&id, _)| id);
            if let Some(victim_port) = victim_port {
                warn!(
                    "Fault injection: asking PipeWire for {victim}'s port {victim_port} instead of \
                     {decoy}'s port {}",
                    link.destination_port.1
                );
                link.misdirect = Some((victim_id, victim_port));
            }
        }
    }
}
