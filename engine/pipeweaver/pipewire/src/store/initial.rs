//! Mixyard (#193): when every device that existed as the engine connected has been reported.
//!
//! A device node is reported upstream only once its ports are complete and a settling delay
//! has passed (see the device sync in `manager.rs`), about a second after the engine
//! connects. Until then the daemon would list a device that is plugged in as missing, so it
//! waits for `PipewireReceiver::InitialDevicesReported` before it reports itself ready.

use super::Store;
use crate::PipewireReceiver;
use log::debug;
use std::collections::HashSet;

#[derive(Debug, Default)]
pub(crate) enum InitialDevices {
    /// PipeWire is still listing the objects that existed when the engine connected.
    #[default]
    Listing,
    /// The listing is complete; these device nodes are not reported yet.
    Pending(HashSet<u32>),
    /// Every device of the listing is reported (or gone), and upstream was told so.
    Reported,
}

impl Store {
    /// The `done` of this sync follows every global that existed when the engine connected.
    pub(crate) fn set_initial_sync(&mut self, seq: i32) {
        self.initial_sync_seq = Some(seq);
    }

    /// Whether `seq` is the initial sync's; if it is, the listing is complete.
    pub(crate) fn initial_sync_done(&mut self, seq: i32) -> bool {
        if self.initial_sync_seq != Some(seq) {
            return false;
        }
        self.initial_sync_seq = None;
        self.initial_listing_complete();
        true
    }

    /// PipeWire has listed every object that existed when the engine connected: wait for the
    /// device nodes among them that are not reported yet.
    pub(crate) fn initial_listing_complete(&mut self) {
        if !matches!(self.initial_devices, InitialDevices::Listing) {
            return;
        }
        let pending: HashSet<u32> = (self.unmanaged_device_nodes.iter())
            .filter(|(_, node)| !node.sent_upstream)
            .map(|(id, _)| *id)
            .collect();
        debug!(
            "Initial listing complete, waiting for devices: {:?}",
            pending
        );
        self.initial_devices = InitialDevices::Pending(pending);
        self.initial_devices_check();
    }

    /// The device node `id` was reported upstream or went away.
    pub(crate) fn initial_device_settled(&mut self, id: u32) {
        if let InitialDevices::Pending(pending) = &mut self.initial_devices {
            pending.remove(&id);
            self.initial_devices_check();
        }
    }

    /// The device node `id` was reported and is withdrawn again (its ports changed): while
    /// the start still waits for devices, it waits for this one to come back too.
    pub(crate) fn initial_device_unsettled(&mut self, id: u32) {
        if let InitialDevices::Pending(pending) = &mut self.initial_devices {
            pending.insert(id);
        }
    }

    /// Waits for no further device. Upstream still handles every one reported before this first.
    pub(crate) fn initial_devices_end(&mut self) {
        if !matches!(self.initial_devices, InitialDevices::Reported) {
            self.initial_devices = InitialDevices::Pending(HashSet::new());
            self.initial_devices_check();
        }
    }

    fn initial_devices_check(&mut self) {
        if let InitialDevices::Pending(pending) = &self.initial_devices
            && pending.is_empty()
        {
            debug!("Every device present at the start is reported");
            self.initial_devices = InitialDevices::Reported;
            let _ = self
                .callback_tx
                .send(PipewireReceiver::InitialDevicesReported);
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::registry::device_node::RegistryDeviceNode;
    use std::sync::mpsc;

    pub(in crate::store) fn node(sent_upstream: bool) -> RegistryDeviceNode {
        RegistryDeviceNode {
            object_serial: 1,
            parent_id: None,
            object_path: None,
            media_class: Some("Audio/Sink".into()),
            is_usable: false,
            clock_ready: false,
            is_synced: false,
            volume: 0,
            muted: false,
            nickname: None,
            description: None,
            name: Some("sink".into()),
            hardware: Default::default(),
            level: Default::default(),
            level_index: u32::MAX,
            _proxy: None,
            _listener: None,
            port_count: Default::default(),
            ports: Default::default(),
            sent_upstream,
        }
    }

    fn reported(rx: &mpsc::Receiver<PipewireReceiver>) -> usize {
        rx.try_iter()
            .filter(|m| *m == PipewireReceiver::InitialDevicesReported)
            .count()
    }

    #[test]
    fn devices_present_at_the_start_are_reported_before_the_engine_is_ready() {
        let (tx, rx) = mpsc::channel();
        let mut store = Store::new(tx);
        store.set_initial_sync(7);
        store.unmanaged_device_nodes.insert(40, node(false));
        store.unmanaged_device_nodes.insert(41, node(false));
        store.unmanaged_device_nodes.insert(42, node(true));

        // Another sync's done is not the end of the listing.
        assert!(!store.initial_sync_done(8));
        assert!(store.initial_sync_done(7));
        assert_eq!(reported(&rx), 0, "two devices are not reported yet");

        store.initial_device_settled(40);
        assert_eq!(reported(&rx), 0, "one device is not reported yet");
        // A device that goes away no longer holds the start up.
        store.initial_device_settled(41);
        assert_eq!(reported(&rx), 1);

        // Once only: later devices are reported as they come.
        store.initial_device_unsettled(40);
        store.initial_device_settled(40);
        store.initial_listing_complete();
        assert_eq!(reported(&rx), 0);
    }

    #[test]
    fn a_device_withdrawn_while_the_start_waits_is_waited_for_again() {
        let (tx, rx) = mpsc::channel();
        let mut store = Store::new(tx);
        store.set_initial_sync(5);
        store.unmanaged_device_nodes.insert(40, node(false));
        store.unmanaged_device_nodes.insert(41, node(false));
        assert!(store.initial_sync_done(5));

        store.initial_device_settled(40);
        // Its ports changed: the daemon drops it until it is reported again.
        store.initial_device_unsettled(40);
        store.initial_device_settled(41);
        assert_eq!(reported(&rx), 0, "the withdrawn device is not back yet");
        store.initial_device_settled(40);
        assert_eq!(reported(&rx), 1);
    }

    #[test]
    fn the_wait_for_a_device_that_never_completes_can_be_ended_once() {
        let (tx, rx) = mpsc::channel();
        let mut store = Store::new(tx);
        store.set_initial_sync(5);
        store.unmanaged_device_nodes.insert(40, node(false));
        assert!(store.initial_sync_done(5));
        store.initial_devices_end();
        assert_eq!(reported(&rx), 1);
        store.initial_devices_end();
        store.initial_device_settled(40);
        assert_eq!(reported(&rx), 0);
    }

    #[test]
    fn without_devices_to_wait_for_the_listing_reports_at_once() {
        let (tx, rx) = mpsc::channel();
        let mut store = Store::new(tx);
        store.set_initial_sync(3);
        // A device reported while PipeWire was still listing is not waited for.
        store.unmanaged_device_nodes.insert(50, node(true));
        assert!(store.initial_sync_done(3));
        assert_eq!(reported(&rx), 1);
        // A device reported before the listing completes does not report twice.
        store.initial_device_settled(50);
        assert_eq!(reported(&rx), 0);
    }
}
