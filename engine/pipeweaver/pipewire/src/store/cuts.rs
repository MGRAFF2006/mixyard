//! Mixyard: devices whose links go at once, ahead of the daemon's command queue (#160, #164).
//!
//! The daemon handles one command at a time, and one that waits for PipeWire can hold a revoke or
//! a disarm up for seconds. So the client's request cuts the device off here first: its links go,
//! and no new ones are made until the queued command has withdrawn the grant and ends the cut.

use super::Store;
use crate::{CutSide, LinkType};
use log::info;

impl Store {
    pub(crate) fn device_cut(&mut self, cut: u64, node: u32, side: CutSide) {
        let Some(device) = self.unmanaged_device_nodes.get(&node) else {
            return;
        };
        info!("Cutting off device {node} ({side:?})");
        self.device_cuts.insert(cut, (device.object_serial, side));
        self.managed_links_remove_where(|source, destination| match side {
            CutSide::Capture => matches!(source, LinkType::UnmanagedNode(id, _) if *id == node),
            CutSide::Playback => {
                matches!(destination, LinkType::UnmanagedNode(id, _) if *id == node)
            }
        });
    }

    pub(crate) fn device_cut_end(&mut self, cut: u64) {
        self.device_cuts.remove(&cut);
    }

    /// Whether a link between these ends uses a device that is cut off.
    pub(crate) fn link_is_cut(&self, source: &LinkType, destination: &LinkType) -> bool {
        let cut = |end: &LinkType, side: CutSide| {
            let LinkType::UnmanagedNode(node, _) = end else {
                return false;
            };
            (self.unmanaged_device_nodes.get(node)).is_some_and(|device| {
                (self.device_cuts.values()).any(|cut| *cut == (device.object_serial, side))
            })
        };
        cut(source, CutSide::Capture) || cut(destination, CutSide::Playback)
    }
}
