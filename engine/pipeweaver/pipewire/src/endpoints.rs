//! Mixyard: whether one of Mixyard's own links joins the ports Mixyard asked for (#163).
//!
//! Mixyard asks PipeWire's link factory for each port link by node and port id, and the factory
//! resolves the port only when it handles the request: PipeWire 1.0 looks the number up as a
//! global id on any node. If a requested port of an armed device went away and another device's
//! port took over its id in between, the link lands on that other device. So each link global
//! Mixyard created is checked against what Mixyard asked for, using the ends the registry
//! reports for it (`link.output.*`, `link.input.*`):
//!
//! - Both ends must be the nodes Mixyard asked for.
//! - An end at a real device must also be the port Mixyard asked for, on the node that still has
//!   the `object.serial` the device had when the daemon checked its consent or arming.
//! - An end at one of Mixyard's own nodes is compared by node only: Mixyard names a filter's port
//!   by a node-local id, while the registry reports the port's global id.
//!
//! A link of Mixyard's that touches a node outside Mixyard and joins none of the port links it
//! may be is destroyed (see `store/endpoints.rs`). So is one between two of Mixyard's own nodes
//! when all it may be is a link to a real device; the others are left to the matrix's own checks.

/// One end of a port link Mixyard asked for.
#[derive(Debug, Copy, Clone, PartialEq)]
pub(crate) struct WantedEnd {
    /// The node id Mixyard asked for.
    pub(crate) node: u32,
    /// Set when the node is a real device.
    pub(crate) device: Option<DeviceEnd>,
}

/// What a real device's end of a port link must also match. A `None` never matches: an end
/// whose port or serial Mixyard does not know cannot be verified.
#[derive(Debug, Copy, Clone, PartialEq)]
pub(crate) struct DeviceEnd {
    /// The port's global id.
    pub(crate) port: Option<u32>,
    /// The device's `object.serial` when its grant was checked.
    pub(crate) serial: Option<u32>,
}

/// A port link Mixyard asked for.
#[derive(Debug, Copy, Clone, PartialEq)]
pub(crate) struct Wanted {
    pub(crate) output: WantedEnd,
    pub(crate) input: WantedEnd,
}

/// The ends of a link global, as the registry reports them.
#[derive(Debug, Copy, Clone, PartialEq)]
pub(crate) struct ActualEnds {
    pub(crate) output_node: u32,
    pub(crate) output_port: u32,
    pub(crate) input_node: u32,
    pub(crate) input_port: u32,
}

/// Whether a link with these ends is the port link Mixyard asked for in `wanted`. `serial_of`
/// gives a real device node's current `object.serial`, `None` once it is gone.
pub(crate) fn joins(
    wanted: &Wanted,
    actual: &ActualEnds,
    serial_of: &impl Fn(u32) -> Option<u32>,
) -> bool {
    let end = |want: &WantedEnd, node: u32, port: u32| {
        node == want.node
            && want.device.is_none_or(|device| {
                device.port == Some(port)
                    && device.serial.is_some()
                    && serial_of(node) == device.serial
            })
    };
    end(&wanted.output, actual.output_node, actual.output_port)
        && end(&wanted.input, actual.input_node, actual.input_port)
}

/// Whether a link global of Mixyard's with these ends must be destroyed: it touches a node that
/// is not Mixyard's, or was meant to, and it is none of `candidates`. The candidates are the port links it may
/// be: the one PipeWire reported bound to this id, or, while no port link is known to be bound
/// to it, every port link Mixyard requested and PipeWire has not bound yet.
pub(crate) fn misdirected(
    candidates: &[Wanted],
    actual: &ActualEnds,
    is_mixyard: impl Fn(u32) -> bool,
    serial_of: impl Fn(u32) -> Option<u32>,
) -> bool {
    let outside = !is_mixyard(actual.output_node) || !is_mixyard(actual.input_node);
    // Else it may be a link between Mixyard's nodes that is not bound yet.
    let meant_outside = !candidates.is_empty()
        && (candidates.iter())
            .all(|wanted| wanted.output.device.is_some() || wanted.input.device.is_some());
    (outside || meant_outside)
        && !candidates
            .iter()
            .any(|wanted| joins(wanted, actual, &serial_of))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    // A physical target strip's filter playing into an armed sink A, a bridge capturing an
    // input M, and a sink B that is not armed. Port ids are global ids, except the filter's.
    const FILTER: u32 = 70;
    const FILTER_OUT_LOCAL: u32 = 0;
    const FILTER_OUT_GLOBAL: u32 = 171;
    const BRIDGE: u32 = 72;
    const MATRIX: u32 = 30;
    const SINK_A: u32 = 90;
    const SINK_A_FL: u32 = 190;
    const SINK_B: u32 = 91;
    const SINK_B_FL: u32 = 191;
    const MIC: u32 = 60;
    const MIC_FL: u32 = 160;
    const OTHER_MIC: u32 = 61;

    const SERIAL_A: u32 = 1000;
    const SERIAL_MIC: u32 = 2000;

    fn mixyard(node: u32) -> bool {
        [FILTER, BRIDGE, MATRIX].contains(&node)
    }

    fn serials() -> HashMap<u32, u32> {
        HashMap::from([
            (SINK_A, SERIAL_A),
            (SINK_B, 1001),
            (MIC, SERIAL_MIC),
            (OTHER_MIC, 2001),
        ])
    }

    fn mixyard_end(node: u32) -> WantedEnd {
        WantedEnd { node, device: None }
    }

    fn device_end(node: u32, port: u32, serial: u32) -> WantedEnd {
        WantedEnd {
            node,
            device: Some(DeviceEnd {
                port: Some(port),
                serial: Some(serial),
            }),
        }
    }

    /// The filter's left output into sink A's left input, A armed at serial `SERIAL_A`.
    fn playback() -> Wanted {
        Wanted {
            output: mixyard_end(FILTER),
            input: device_end(SINK_A, SINK_A_FL, SERIAL_A),
        }
    }

    /// The input's left port into the bridge, with consent at serial `SERIAL_MIC`.
    fn capture() -> Wanted {
        Wanted {
            output: device_end(MIC, MIC_FL, SERIAL_MIC),
            input: mixyard_end(BRIDGE),
        }
    }

    fn ends(output_node: u32, output_port: u32, input_node: u32, input_port: u32) -> ActualEnds {
        ActualEnds {
            output_node,
            output_port,
            input_node,
            input_port,
        }
    }

    fn removed_with(candidates: &[Wanted], actual: ActualEnds, serials: HashMap<u32, u32>) -> bool {
        misdirected(candidates, &actual, mixyard, |node| {
            serials.get(&node).copied()
        })
    }

    fn removed(candidates: &[Wanted], actual: ActualEnds) -> bool {
        removed_with(candidates, actual, serials())
    }

    #[test]
    fn a_link_to_the_armed_port_it_asked_for_stays() {
        let actual = ends(FILTER, FILTER_OUT_GLOBAL, SINK_A, SINK_A_FL);
        assert!(!removed(&[playback()], actual));
    }

    #[test]
    fn a_link_from_the_consented_port_it_asked_for_stays() {
        let actual = ends(MIC, MIC_FL, BRIDGE, 500);
        assert!(!removed(&[capture()], actual));
    }

    #[test]
    fn a_mixyard_end_is_compared_by_node_not_by_its_local_port_id() {
        // Mixyard asked for the filter's port by local id 0; the registry reports 171.
        assert_ne!(FILTER_OUT_LOCAL, FILTER_OUT_GLOBAL);
        let actual = ends(FILTER, FILTER_OUT_GLOBAL, SINK_A, SINK_A_FL);
        assert!(!removed(&[playback()], actual));
        let elsewhere = ends(BRIDGE, FILTER_OUT_GLOBAL, SINK_A, SINK_A_FL);
        assert!(
            removed(&[playback()], elsewhere),
            "another Mixyard node as the source"
        );
    }

    #[test]
    fn a_link_that_landed_on_another_sink_is_removed() {
        // #163, first window: A's port id passed to sink B before PipeWire handled the request.
        let actual = ends(FILTER, FILTER_OUT_GLOBAL, SINK_B, SINK_A_FL);
        assert!(removed(&[playback()], actual));
        // Also when B's port has its own id (PipeWire 1.4 resolves on the named node first).
        let actual = ends(FILTER, FILTER_OUT_GLOBAL, SINK_B, SINK_B_FL);
        assert!(removed(&[playback()], actual));
    }

    #[test]
    fn a_link_from_another_input_is_removed() {
        let actual = ends(OTHER_MIC, MIC_FL, BRIDGE, 500);
        assert!(removed(&[capture()], actual));
    }

    #[test]
    fn a_link_to_a_replaced_device_is_removed() {
        // #163, second window: A went away and a new node took its id (and port id).
        let mut serials = serials();
        serials.insert(SINK_A, 1002);
        let actual = ends(FILTER, FILTER_OUT_GLOBAL, SINK_A, SINK_A_FL);
        assert!(removed_with(&[playback()], actual, serials.clone()));
        // Or the device is gone altogether.
        serials.remove(&SINK_A);
        assert!(removed_with(&[playback()], actual, serials));
    }

    #[test]
    fn a_link_to_another_port_of_the_same_device_is_removed() {
        let actual = ends(FILTER, FILTER_OUT_GLOBAL, SINK_A, SINK_A_FL + 1);
        assert!(removed(&[playback()], actual));
    }

    #[test]
    fn a_device_end_without_a_known_port_or_serial_never_verifies() {
        let actual = ends(FILTER, FILTER_OUT_GLOBAL, SINK_A, SINK_A_FL);
        for device in [
            DeviceEnd {
                port: None,
                serial: Some(SERIAL_A),
            },
            DeviceEnd {
                port: Some(SINK_A_FL),
                serial: None,
            },
        ] {
            let wanted = Wanted {
                input: WantedEnd {
                    node: SINK_A,
                    device: Some(device),
                },
                ..playback()
            };
            assert!(removed(&[wanted], actual), "{device:?}");
        }
    }

    #[test]
    fn before_its_id_is_known_a_link_may_be_any_unbound_request() {
        // Two groups being created: the link global arrives before PipeWire said which request
        // it belongs to. It stays if it is either; a link that is neither goes.
        let candidates = [playback(), capture()];
        assert!(!removed(&candidates, ends(MIC, MIC_FL, BRIDGE, 500)));
        assert!(!removed(&candidates, ends(FILTER, 171, SINK_A, SINK_A_FL)));
        assert!(removed(&candidates, ends(FILTER, 171, SINK_B, SINK_A_FL)));
    }

    #[test]
    fn an_unrequested_link_to_a_device_is_removed() {
        // No port link of Mixyard's is waiting for it, yet it carries Mixyard's audio outside.
        assert!(removed(&[], ends(FILTER, 171, SINK_B, SINK_B_FL)));
    }

    #[test]
    fn a_device_link_that_landed_on_a_mixyard_node_is_removed() {
        // The sink's freed port id passed to a strip's new node: the mix would reach whatever
        // records that strip.
        let actual = ends(FILTER, FILTER_OUT_GLOBAL, MATRIX, SINK_A_FL);
        assert!(removed(&[playback()], actual));
        assert!(removed(&[playback(), capture()], actual));
        // It may be this link between Mixyard's nodes, which PipeWire has not bound yet.
        let inside = Wanted {
            output: mixyard_end(FILTER),
            input: mixyard_end(MATRIX),
        };
        assert!(!removed(&[playback(), inside], actual));
    }

    #[test]
    fn links_between_mixyard_nodes_are_not_checked() {
        // The matrix into a strip filter: no candidate, still not this rule's business.
        assert!(!removed(&[], ends(MATRIX, 300, FILTER, 301)));
    }
}
