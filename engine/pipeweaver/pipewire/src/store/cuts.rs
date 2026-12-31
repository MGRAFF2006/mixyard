//! Mixyard: devices whose links go at once, ahead of the daemon's command queue (#160, #164).
//!
//! The daemon handles one command at a time, and one that waits for PipeWire can hold a revoke or
//! a disarm up for seconds. So the client's request cuts the device off here first: its links go,
//! and no new ones are made until the queued command has withdrawn the grant and ends the cut.

use super::Store;
use crate::{CutDevice, CutSide, LinkType};
use log::info;

impl Store {
    pub(crate) fn device_cut(&mut self, cut: u64, device: CutDevice, side: CutSide) {
        // By its serial, as PipeWire reuses ids.
        let device = match device {
            CutDevice::Node(node) => match self.unmanaged_device_nodes.get(&node) {
                Some(node) => CutDevice::Node(node.object_serial),
                None => return,
            },
            named => named,
        };
        info!("Cutting off {device:?} ({side:?})");
        self.device_cuts.insert(cut, (device, side));
        let nodes: Vec<u32> = (self.unmanaged_device_nodes.keys().copied())
            .filter(|&node| self.node_is_cut(node, side))
            .collect();
        self.managed_links_remove_where(|source, destination| {
            let end = match side {
                CutSide::Capture => source,
                CutSide::Playback => destination,
            };
            matches!(end, LinkType::UnmanagedNode(id, _) if nodes.contains(id))
        });
    }

    fn node_is_cut(&self, node: u32, side: CutSide) -> bool {
        let Some(node) = self.unmanaged_device_nodes.get(&node) else {
            return false;
        };
        self.device_cuts.values().any(|(device, cut)| {
            *cut == side
                && match device {
                    CutDevice::Node(serial) => *serial == node.object_serial,
                    CutDevice::Named(name) => Some(name) == node.name.as_ref(),
                }
        })
    }

    pub(crate) fn device_cut_end(&mut self, cut: u64) {
        self.device_cuts.remove(&cut);
    }

    /// Whether a link between these ends uses a device that is cut off.
    pub(crate) fn link_is_cut(&self, source: &LinkType, destination: &LinkType) -> bool {
        let cut = |end: &LinkType, side: CutSide| matches!(end, LinkType::UnmanagedNode(node, _) if self.node_is_cut(*node, side));
        cut(source, CutSide::Capture) || cut(destination, CutSide::Playback)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::initial::tests::node;

    #[test]
    fn a_name_that_is_cut_off_is_so_under_every_id_and_nothing_else_is() {
        let mut store = Store::new(std::sync::mpsc::channel().0);
        let named = |name: &str| {
            let mut node = node(true);
            node.name = Some(name.into());
            node
        };
        store.unmanaged_device_nodes.insert(40, named("mic"));
        store.device_cut(1, CutDevice::Named("mic".into()), CutSide::Capture);
        let cut = |store: &Store, id| {
            let end = LinkType::UnmanagedNode(id, None);
            let strip = LinkType::Filter(ulid::Ulid::nil());
            store.link_is_cut(&end, &strip)
        };
        assert!(cut(&store, 40));
        // It comes back under another id, and another device gets the old one.
        store.unmanaged_device_nodes.insert(40, named("other"));
        store.unmanaged_device_nodes.insert(41, named("mic"));
        assert!(!cut(&store, 40) && cut(&store, 41));
        store.device_cut_end(1);
        assert!(!cut(&store, 41));
    }
}
