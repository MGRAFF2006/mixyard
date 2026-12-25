//! Mixyard: checks the registry's link globals for Mixyard's own links against the port links
//! Mixyard asked for (`crate::endpoints`), and destroys a link that landed elsewhere (#163).
//!
//! A link global of Mixyard's is checked as soon as the registry announces it. PipeWire usually
//! announces it before it reports which request it was bound to, so that check compares it with
//! every request not bound yet. Once it is bound, each foreign-link pass (`FOREIGN_LINK_TICK`)
//! compares it with its own request. A global Mixyard has dropped the group of is not checked
//! again: dropping the group's proxies already destroys it.

use super::{ManagedLink, ManagedLinkMap, PortLocation, PortRef, Store};
use crate::LinkType;
use crate::endpoints::{ActualEnds, DeviceEnd, Wanted, WantedEnd, misdirected};
use crate::registry::link::RegistryLink;
use log::{debug, warn};
use pipewire::registry::RegistryRc;
use std::collections::HashSet;
use strum::IntoEnumIterator;

impl Store {
    /// A link global was announced: if Mixyard made it, keep its ends and check them at once.
    pub(crate) fn link_global_add(&mut self, id: u32, link: &RegistryLink, registry: &RegistryRc) {
        let own = self.own_clients();
        if !link.client_id.is_some_and(|client| own.contains(&client)) {
            return;
        }
        self.own_link_globals.insert(id, link.actual_ends());
        let candidates = self.wanted_for(id).unwrap_or_else(|unbound| unbound);
        self.own_link_check(id, &candidates, &own, registry);
    }

    /// Checks each link global of Mixyard's that is bound to one of its port links.
    pub(crate) fn own_links_check(&mut self, own: &HashSet<u32>, registry: &RegistryRc) {
        let ids: Vec<u32> = self.own_link_globals.keys().copied().collect();
        for id in ids {
            if let Ok(bound) = self.wanted_for(id) {
                self.own_link_check(id, &bound, own, registry);
            }
        }
    }

    fn own_link_check(
        &mut self,
        id: u32,
        candidates: &[Wanted],
        own: &HashSet<u32>,
        registry: &RegistryRc,
    ) {
        if self.foreign.destroyed.contains(&id) {
            return;
        }
        let Some(&actual) = self.own_link_globals.get(&id) else {
            return;
        };
        let is_mixyard = |node: u32| {
            (self.graph_nodes.get(&node))
                .and_then(|node| node.client)
                .is_some_and(|client| own.contains(&client))
        };
        let serial_of =
            |node: u32| (self.unmanaged_device_nodes.get(&node)).map(|device| device.object_serial);
        if !misdirected(candidates, &actual, is_mixyard, serial_of) {
            return;
        }
        if candidates.is_empty() {
            // Its group was dropped before PipeWire announced it, which destroys it too.
            debug!("Destroying link {id}, which Mixyard no longer wants");
        } else {
            warn!(
                "Destroying link {id}: it joins {actual:?}, which is not a port link Mixyard \
                 asked for (candidates {candidates:?})"
            );
        }
        registry.destroy_global(id);
        // Not destroyed twice, and left out of the foreign-link rules until PipeWire confirms.
        self.foreign.destroyed.insert(id);
    }

    /// The port link PipeWire bound to this id (`Ok`), or, while none is, every requested port
    /// link not bound yet (`Err`).
    fn wanted_for(&self, id: u32) -> Result<Vec<Wanted>, Vec<Wanted>> {
        // Each port link Mixyard requested, with the id PipeWire bound it to.
        let mut links: Vec<(&ManagedLink, &ManagedLinkMap, Option<u32>)> = vec![];
        for group in self.managed_links.values() {
            for port in PortLocation::iter() {
                if let Some(link) = &group.links[port] {
                    links.push((group, link, link.pw_id));
                }
            }
        }
        for pending in &self.pending_link_syncs {
            for port in PortLocation::iter() {
                if let Some(link) = &pending.group.links[port] {
                    let bound = pending.bound_ids.get(&link.internal_id).copied();
                    links.push((&pending.group, link, bound));
                }
            }
        }

        let bound: Vec<Wanted> = (links.iter())
            .filter(|(_, _, pw_id)| *pw_id == Some(id))
            .map(|(group, link, _)| wanted(group, link))
            .collect();
        if !bound.is_empty() {
            return Ok(bound);
        }
        Err((links.iter())
            // Requested (its proxy exists) and not bound yet.
            .filter(|(_, link, pw_id)| link._link.is_some() && pw_id.is_none())
            .map(|(group, link, _)| wanted(group, link))
            .collect())
    }

    /// A link global went away.
    pub(crate) fn own_link_global_remove(&mut self, id: u32) {
        self.own_link_globals.remove(&id);
    }
}

/// What a port link of `group` asked PipeWire for.
fn wanted(group: &ManagedLink, link: &ManagedLinkMap) -> Wanted {
    let end = |kind: &LinkType, (node, port): &(u32, PortRef)| WantedEnd {
        node: *node,
        device: matches!(kind, LinkType::UnmanagedNode(..)).then(|| DeviceEnd {
            port: port.id(),
            serial: (group.expected_serials.iter())
                .find(|(id, _)| id == node)
                .map(|(_, serial)| *serial),
        }),
    };
    Wanted {
        output: end(&group.source, &link.source_port),
        input: end(&group.destination, &link.destination_port),
    }
}

impl RegistryLink {
    pub(crate) fn actual_ends(&self) -> ActualEnds {
        ActualEnds {
            output_node: self.output_node,
            output_port: self.output_port,
            input_node: self.input_node,
            input_port: self.input_port,
        }
    }
}
