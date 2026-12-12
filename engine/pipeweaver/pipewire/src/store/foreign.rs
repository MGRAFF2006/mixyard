//! Mixyard: applies the foreign-link rules (`crate::foreign`) to the graph the store knows,
//! removes links that close a feedback loop and reports the rest to the daemon.

use super::Store;
use crate::PipewireReceiver;
use crate::foreign::{GraphLink, NodeRole, evaluate};
use log::{debug, warn};
use pipeweaver_shared::{
    FOREIGN_LINKS_REMEMBERED, ForeignLink, ForeignLinkKind, ForeignLinkReport,
};
use pipewire::registry::RegistryRc;
use std::collections::{HashMap, HashSet};
use strum::IntoEnumIterator;

use super::PortLocation;

/// A node of the graph as its registry global describes it.
pub(crate) struct GraphNode {
    pub(super) client: Option<u32>,
    media_class: Option<String>,
    name: Option<String>,
}

#[derive(Default)]
pub(crate) struct ForeignLinkState {
    /// Something in the graph changed since the last check.
    dirty: bool,
    report: ForeignLinkReport,
    /// Links removed whose removal PipeWire has not confirmed yet: foreign links that closed a
    /// loop, and Mixyard's own links that joined the wrong ends (`endpoints.rs`).
    pub(super) destroyed: HashSet<u32>,
}

impl Store {
    pub(crate) fn graph_node_add(
        &mut self,
        id: u32,
        client: Option<u32>,
        media_class: Option<String>,
        name: Option<String>,
    ) {
        let node = GraphNode {
            client,
            media_class,
            name,
        };
        self.graph_nodes.insert(id, node);
    }

    /// Something with this id went away.
    pub(crate) fn graph_object_remove(&mut self, id: u32) {
        self.graph_nodes.remove(&id);
        self.own_link_global_remove(id);
        self.foreign.destroyed.remove(&id);
        self.foreign.dirty = true;
    }

    pub(crate) fn foreign_links_dirty(&mut self) {
        self.foreign.dirty = true;
    }

    /// The PipeWire clients that are this process: the ones that own a node Mixyard created.
    pub(super) fn own_clients(&self) -> HashSet<u32> {
        let ours = (self.managed_nodes.values().filter_map(|node| node.pw_id))
            .chain(self.managed_filters.values().filter_map(|f| f.pw_id))
            .chain(self.matrix.as_ref().and_then(|m| m.pw_id));
        ours.filter_map(|id| self.graph_nodes.get(&id)?.client)
            .collect()
    }

    fn graph_roles(&self, own: &HashSet<u32>) -> HashMap<u32, NodeRole> {
        let role = |node: &GraphNode| {
            let class = node.media_class.as_deref().unwrap_or("");
            let ours = node.client.is_some_and(|client| own.contains(&client));
            if ours {
                if class.starts_with("Audio/Sink") {
                    NodeRole::MixyardInput
                } else if class.starts_with("Audio/Source") {
                    NodeRole::MixyardOutput
                } else {
                    NodeRole::MixyardInternal
                }
            } else if class.starts_with("Audio/Sink") || class.starts_with("Audio/Duplex") {
                NodeRole::Sink
            } else if class.starts_with("Audio/Source") {
                NodeRole::Source
            } else if class.starts_with("Stream/Output") {
                NodeRole::PlaybackStream
            } else if class.starts_with("Stream/Input") {
                NodeRole::CaptureStream
            } else {
                NodeRole::Other
            }
        };
        (self.graph_nodes.iter())
            .map(|(id, node)| (*id, role(node)))
            .collect()
    }

    fn graph_links(&self, own: &HashSet<u32>) -> Vec<GraphLink> {
        let mut links: Vec<GraphLink> = (self.unmanaged_links.iter())
            .map(|(id, link)| GraphLink {
                id: *id,
                serial: link.object_serial,
                from: link.output_node,
                to: link.input_node,
                foreign: !link.client_id.is_some_and(|client| own.contains(&client)),
            })
            .collect();
        // Links Mixyard made. Of a group still being created only the port links PipeWire has
        // made count: one it may yet refuse must not make a foreign link look like a loop, but
        // one already carrying audio closes a loop as much as a finished group does.
        for group in self.managed_links.values() {
            for port in PortLocation::iter() {
                if let Some(link) = &group.links[port] {
                    links.push(GraphLink {
                        id: link.pw_id.unwrap_or(u32::MAX),
                        serial: 0,
                        from: link.source_port.0,
                        to: link.destination_port.0,
                        foreign: false,
                    });
                }
            }
        }
        for pending in &self.pending_link_syncs {
            for port in PortLocation::iter() {
                if let Some(link) = &pending.group.links[port]
                    && let Some(&pw_id) = pending.bound_ids.get(&link.internal_id)
                {
                    links.push(GraphLink {
                        id: pw_id,
                        serial: 0,
                        from: link.source_port.0,
                        to: link.destination_port.0,
                        foreign: false,
                    });
                }
            }
        }
        links
    }

    /// Runs the foreign-link rules if the graph changed: removes links that close a feedback
    /// loop and sends the daemon a new report when it changed.
    pub(crate) fn foreign_links_police(&mut self, registry: &RegistryRc) {
        if !self.foreign.dirty {
            return;
        }
        let own = self.own_clients();
        if own.is_empty() {
            // Until one of Mixyard's own nodes is known, nothing can be told apart.
            return;
        }
        self.foreign.dirty = false;

        // Mixyard's own links first, so one destroyed for joining the wrong ends (#163) does not
        // count for the loop rule either.
        self.own_links_check(&own, registry);

        let roles = self.graph_roles(&own);
        let mut links = self.graph_links(&own);
        // A link already removed stays in the graph until PipeWire confirms it went.
        links.retain(|link| !self.foreign.destroyed.contains(&link.id));
        let verdict = evaluate(&roles, &links);
        let by_id: HashMap<u32, &GraphLink> = links.iter().map(|link| (link.id, link)).collect();
        let describe = |id: u32, kind: ForeignLinkKind| -> Option<ForeignLink> {
            let link = by_id.get(&id)?;
            let name = |node: u32| self.graph_nodes.get(&node).and_then(|n| n.name.clone());
            Some(ForeignLink {
                link_id: id,
                kind,
                from_node: link.from,
                from_name: name(link.from),
                to_node: link.to,
                to_name: name(link.to),
            })
        };

        let mut report = ForeignLinkReport {
            links: vec![],
            removed: self.foreign.report.removed.clone(),
            removed_total: self.foreign.report.removed_total,
        };
        for id in verdict.remove {
            let Some(link) = describe(id, ForeignLinkKind::Loop) else {
                continue;
            };
            warn!(
                "Removing link {} from {:?} to {:?}: it closes a feedback loop through Mixyard",
                id, link.from_name, link.to_name
            );
            registry.destroy_global(id);
            self.foreign.destroyed.insert(id);
            report.removed.push(link);
            report.removed_total = report.removed_total.saturating_add(1);
        }
        for (id, kind) in verdict.report {
            if kind != ForeignLinkKind::Loop
                && let Some(link) = describe(id, kind)
            {
                report.links.push(link);
            }
        }
        let excess = report
            .removed
            .len()
            .saturating_sub(FOREIGN_LINKS_REMEMBERED);
        report.removed.drain(..excess);

        if report != self.foreign.report {
            debug!("Foreign links: {:?}", report);
            self.foreign.report = report.clone();
            let _ = self
                .callback_tx
                .send(PipewireReceiver::ForeignLinks(report));
        }
    }
}
