//! Mixyard: what happens to links that another program made to Mixyard's nodes.
//!
//! A link is *foreign* when a PipeWire client other than the Mixyard daemon created it. Only
//! foreign links that touch a Mixyard node (a virtual input or output, a filter, a capture
//! bridge or the matrix) are considered:
//!
//! - A foreign link that closes a feedback loop is removed. It closes a loop when its input
//!   node reaches its output node again through the graph's links, counting every node as
//!   passing audio from any of its inputs to any of its outputs. Links are taken newest first
//!   (by object serial), and a link already removed no longer counts, so of several foreign
//!   links in one loop only the newest goes.
//! - An application's playback stream into a Mixyard input, and a Mixyard input or output into
//!   an application's recording stream, are how applications use Mixyard: never reported.
//! - Every other foreign link stays and is reported, with the reason in [`ForeignLinkKind`].
//!
//! The rules see links between nodes only. Audio that an application or a loopback module
//! carries from one of its nodes to another is invisible to them.

use pipeweaver_shared::ForeignLinkKind;
use std::collections::{HashMap, HashSet, VecDeque};

/// What a node in the graph is, as far as the rules care.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub(crate) enum NodeRole {
    /// A Mixyard virtual input: a sink that applications play into.
    MixyardInput,
    /// A Mixyard virtual output: a source that applications record.
    MixyardOutput,
    /// A Mixyard filter, capture bridge or the matrix.
    MixyardInternal,
    /// A sink that is not Mixyard's (a device or another program's virtual sink).
    Sink,
    /// A source that is not Mixyard's.
    Source,
    /// An application's playback stream.
    PlaybackStream,
    /// An application's recording stream.
    CaptureStream,
    /// Anything else, or a node nothing is known about.
    Other,
}

impl NodeRole {
    fn is_mixyard(self) -> bool {
        matches!(
            self,
            NodeRole::MixyardInput | NodeRole::MixyardOutput | NodeRole::MixyardInternal
        )
    }
}

/// One port link of the graph, reduced to the nodes it joins.
#[derive(Debug, Copy, Clone)]
pub(crate) struct GraphLink {
    pub(crate) id: u32,
    /// Orders foreign links newest first; never reused within a PipeWire session.
    pub(crate) serial: u32,
    pub(crate) from: u32,
    pub(crate) to: u32,
    pub(crate) foreign: bool,
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Verdict {
    /// Foreign links to remove: each closes a feedback loop.
    pub(crate) remove: Vec<u32>,
    /// Foreign links to report, by id: the removed ones as `Loop`, the kept ones by kind.
    pub(crate) report: Vec<(u32, ForeignLinkKind)>,
}

pub(crate) fn evaluate(roles: &HashMap<u32, NodeRole>, links: &[GraphLink]) -> Verdict {
    let role = |node: u32| roles.get(&node).copied().unwrap_or(NodeRole::Other);
    let mut candidates: Vec<&GraphLink> = links
        .iter()
        .filter(|link| link.foreign && (role(link.from).is_mixyard() || role(link.to).is_mixyard()))
        .collect();
    candidates.sort_by(|a, b| b.serial.cmp(&a.serial).then(b.id.cmp(&a.id)));

    let mut removed: HashSet<u32> = HashSet::new();
    for link in &candidates {
        if reaches(links, &removed, link.to, link.from) {
            removed.insert(link.id);
        }
    }

    let mut verdict = Verdict::default();
    for link in candidates {
        if removed.contains(&link.id) {
            verdict.remove.push(link.id);
            verdict.report.push((link.id, ForeignLinkKind::Loop));
        } else if let Some(kind) = classify(role(link.from), role(link.to)) {
            verdict.report.push((link.id, kind));
        }
    }
    verdict.remove.sort_unstable();
    verdict.report.sort_unstable_by_key(|(id, _)| *id);
    verdict
}

/// Why a foreign link that is not part of a loop is reported; `None` for the ways
/// applications use Mixyard.
fn classify(from: NodeRole, to: NodeRole) -> Option<ForeignLinkKind> {
    use NodeRole::*;
    match (from, to) {
        (PlaybackStream, MixyardInput) => None,
        (MixyardInput | MixyardOutput, CaptureStream) => None,
        (MixyardInternal, _) | (_, MixyardInternal) => Some(ForeignLinkKind::Internal),
        (MixyardInput | MixyardOutput, Sink) => Some(ForeignLinkKind::IntoSink),
        (Source, MixyardInput | MixyardOutput) => Some(ForeignLinkKind::FromSource),
        _ => Some(ForeignLinkKind::Other),
    }
}

/// Whether `goal` can be reached from `start` over links not in `removed` (a node reaches
/// itself).
fn reaches(links: &[GraphLink], removed: &HashSet<u32>, start: u32, goal: u32) -> bool {
    let mut next: HashMap<u32, Vec<u32>> = HashMap::new();
    for link in links.iter().filter(|link| !removed.contains(&link.id)) {
        next.entry(link.from).or_default().push(link.to);
    }
    let mut seen = HashSet::from([start]);
    let mut queue = VecDeque::from([start]);
    while let Some(node) = queue.pop_front() {
        if node == goal {
            return true;
        }
        for &to in next.get(&node).into_iter().flatten() {
            if seen.insert(to) {
                queue.push_back(to);
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use NodeRole::*;

    // A graph like the daemon's: app -> Music (input) -> matrix -> Stream (output) -> recorder,
    // a microphone captured through a bridge, and Speakers' filter playing into a real sink.
    const APP: u32 = 10;
    const MUSIC: u32 = 20;
    const MATRIX: u32 = 30;
    const STREAM: u32 = 40;
    const RECORDER: u32 = 50;
    const MIC: u32 = 60;
    const BRIDGE: u32 = 70;
    const SPEAKERS: u32 = 80;
    const HW_SINK: u32 = 90;
    const OTHER_SINK: u32 = 100;

    fn roles() -> HashMap<u32, NodeRole> {
        HashMap::from([
            (APP, PlaybackStream),
            (MUSIC, MixyardInput),
            (MATRIX, MixyardInternal),
            (STREAM, MixyardOutput),
            (RECORDER, CaptureStream),
            (MIC, Source),
            (BRIDGE, MixyardInternal),
            (SPEAKERS, MixyardInternal),
            (HW_SINK, Sink),
            (OTHER_SINK, Sink),
        ])
    }

    fn ours(id: u32, from: u32, to: u32) -> GraphLink {
        GraphLink {
            id,
            serial: id,
            from,
            to,
            foreign: false,
        }
    }

    fn theirs(id: u32, from: u32, to: u32) -> GraphLink {
        GraphLink {
            foreign: true,
            ..ours(id, from, to)
        }
    }

    fn mixyard_links() -> Vec<GraphLink> {
        vec![
            ours(1, MUSIC, MATRIX),
            ours(2, MATRIX, STREAM),
            ours(3, MIC, BRIDGE),
            ours(4, BRIDGE, MATRIX),
            ours(5, MATRIX, SPEAKERS),
            ours(6, SPEAKERS, HW_SINK),
        ]
    }

    #[test]
    fn applications_using_mixyard_are_neither_removed_nor_reported() {
        let mut links = mixyard_links();
        // WirePlumber links the player into Music and the recorder to Stream.
        links.push(theirs(200, APP, MUSIC));
        links.push(theirs(201, STREAM, RECORDER));
        // Recording a Mixyard input's monitor is the same.
        links.push(theirs(202, MUSIC, RECORDER));
        assert_eq!(evaluate(&roles(), &links), Verdict::default());
    }

    #[test]
    fn a_mixyard_output_fed_back_into_its_input_is_removed() {
        let mut links = mixyard_links();
        links.push(theirs(200, STREAM, MUSIC));
        let verdict = evaluate(&roles(), &links);
        assert_eq!(verdict.remove, vec![200]);
        assert_eq!(verdict.report, vec![(200, ForeignLinkKind::Loop)]);
    }

    #[test]
    fn a_node_linked_to_itself_is_a_loop() {
        let mut links = mixyard_links();
        links.push(theirs(200, MUSIC, MUSIC));
        assert_eq!(evaluate(&roles(), &links).remove, vec![200]);
    }

    #[test]
    fn a_loop_through_a_real_sink_is_removed() {
        // The armed sink's monitor fed into Music: Music -> matrix -> Speakers -> sink -> Music.
        let mut links = mixyard_links();
        links.push(theirs(200, HW_SINK, MUSIC));
        assert_eq!(evaluate(&roles(), &links).remove, vec![200]);
    }

    #[test]
    fn of_two_foreign_links_in_one_loop_only_the_newest_goes() {
        // Stream -> other sink (older), other sink -> Music (newer): one loop.
        let mut links = mixyard_links();
        links.push(GraphLink {
            serial: 500,
            ..theirs(300, STREAM, OTHER_SINK)
        });
        links.push(GraphLink {
            serial: 600,
            ..theirs(200, OTHER_SINK, MUSIC)
        });
        let verdict = evaluate(&roles(), &links);
        assert_eq!(verdict.remove, vec![200], "the newer link closes the loop");
        assert_eq!(
            verdict.report,
            vec![
                (200, ForeignLinkKind::Loop),
                (300, ForeignLinkKind::IntoSink)
            ]
        );
    }

    #[test]
    fn a_loop_without_a_mixyard_node_on_the_foreign_link_is_not_touched() {
        // Two foreign links between other nodes form a loop: not Mixyard's business.
        let mut links = mixyard_links();
        links.push(theirs(200, HW_SINK, OTHER_SINK));
        links.push(theirs(201, OTHER_SINK, HW_SINK));
        assert_eq!(evaluate(&roles(), &links), Verdict::default());
    }

    #[test]
    fn deliberate_links_without_a_loop_stay_and_are_reported() {
        let mut links = mixyard_links();
        links.push(theirs(200, STREAM, OTHER_SINK)); // a mix played outside arming
        links.push(theirs(201, MIC, MUSIC)); // a microphone outside consent
        links.push(theirs(202, APP, MATRIX)); // into Mixyard's internals
        links.push(theirs(203, MUSIC, OTHER_SINK)); // an input's monitor to a sink
        links.push(theirs(204, APP, STREAM)); // an application into a virtual output
        let verdict = evaluate(&roles(), &links);
        assert!(verdict.remove.is_empty());
        assert_eq!(
            verdict.report,
            vec![
                (200, ForeignLinkKind::IntoSink),
                (201, ForeignLinkKind::FromSource),
                (202, ForeignLinkKind::Internal),
                (203, ForeignLinkKind::IntoSink),
                (204, ForeignLinkKind::Other),
            ]
        );
    }

    #[test]
    fn mixyard_links_are_never_reported() {
        // Even a loop made only of Mixyard's own links is not a foreign link.
        let mut links = mixyard_links();
        links.push(ours(7, STREAM, MUSIC));
        assert_eq!(evaluate(&roles(), &links), Verdict::default());
    }

    #[test]
    fn an_unknown_node_counts_as_other() {
        let mut links = mixyard_links();
        links.push(theirs(200, 999, MUSIC));
        assert_eq!(
            evaluate(&roles(), &links).report,
            vec![(200, ForeignLinkKind::Other)]
        );
    }
}
