//! The N-mix matrix in the daemon.
//!
//! One matrix filter renders every mix. Its wiring is fixed: the end of each
//! source's chain (node, pass-through or custom filters) feeds that source's
//! input pair, and each target's chain starts at its mix's output pair. Sends,
//! levels and mutes never touch links; they become a [`MatrixSpec`] that the
//! filter's callback applies with a 10 ms ramp. A mix that goes into another one
//! becomes sends of its sources too ([`Profile::effective_gains`]), so nesting
//! costs no time and the callback knows nothing of it.

use crate::handler::pipewire::components::filters::FilterManagement;
use crate::handler::pipewire::components::links::LinkManagement;
use crate::handler::pipewire::components::node::NodeManagement;
use crate::handler::pipewire::manager::PipewireManager;
use crate::{APP_ID, APP_NAME};
use anyhow::{Result, anyhow, bail};
use log::{debug, warn};
use pipeweaver_pipewire::{
    LinkType, MATRIX_MAX_MIXES, MATRIX_MAX_SOURCES, MatrixProperties, MatrixSend, MatrixShared,
    MatrixSlot, MatrixSpec, MatrixSyncRequest, PipewireMessage, oneshot,
};
use pipeweaver_profile::Profile;
use pipeweaver_shared::NodeType;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use ulid::Ulid;

/// How long PipeWire gets to bring up the matrix or its new ports.
const READY_TIMEOUT: Duration = Duration::from_secs(5);

/// How many cycles new links get before what they carry is heard.
const SETTLE_CYCLES: usize = 6;

/// Same curve as the per-node meters (audio_filters/internal/meter.rs).
const METER_POWER: f32 = 3.8;

pub(crate) struct MatrixState {
    pub(crate) id: Ulid,
    pub(crate) shared: Arc<MatrixShared>,
    pub(crate) ready: bool,

    /// Input pair of each attached source and output pair of each mix.
    pub(crate) sources: HashMap<Ulid, MatrixSlot>,
    pub(crate) mixes: HashMap<Ulid, MatrixSlot>,

    /// The link feeding each source's input pair, as created.
    source_links: HashMap<Ulid, LinkType>,
    /// The mix and link destination of each wired target, as created.
    target_links: HashMap<Ulid, (Ulid, LinkType)>,

    /// Every (source, mix) pair the matrix has a send for, while both exist.
    edges: HashSet<(MatrixSlot, MatrixSlot)>,

    /// Freed slots the callback may still render with their old sends. They
    /// are not reused until a sync has confirmed a core without them.
    retired_sources: HashSet<MatrixSlot>,
    retired_mixes: HashSet<MatrixSlot>,

    /// A source that is being removed: its sends are silent.
    pub(crate) faded_out: Option<Ulid>,
}

impl MatrixState {
    pub(crate) fn new() -> Self {
        Self {
            id: Ulid::generate(),
            shared: MatrixShared::new(),
            ready: false,
            sources: HashMap::new(),
            mixes: HashMap::new(),
            source_links: HashMap::new(),
            target_links: HashMap::new(),
            edges: HashSet::new(),
            retired_sources: HashSet::new(),
            retired_mixes: HashSet::new(),
            faded_out: None,
        }
    }

    /// Whether a target's output link from the matrix is in place.
    pub(crate) fn target_wired(&self, id: Ulid) -> bool {
        self.target_links.contains_key(&id)
    }

    /// The strips of `profile` that are not linked to the matrix.
    pub(crate) fn unwired(&self, profile: &Profile) -> Vec<Ulid> {
        let devices = &profile.devices;
        let sources = (devices
            .sources
            .physical_devices
            .iter()
            .map(|d| &d.description))
        .chain((devices.sources.virtual_devices.iter()).map(|d| &d.description))
        .map(|strip| strip.id)
        .filter(|id| !self.source_links.contains_key(id));
        let targets = (devices
            .targets
            .physical_devices
            .iter()
            .map(|d| &d.description))
        .chain((devices.targets.virtual_devices.iter()).map(|d| &d.description))
        .map(|strip| strip.id)
        .filter(|id| !self.target_links.contains_key(id));
        sources.chain(targets).collect()
    }

    /// Free a source slot: its sends go, and the slot waits for a sync.
    fn free_source(&mut self, id: Ulid) {
        if let Some(slot) = self.sources.remove(&id) {
            self.edges.retain(|(source, _)| *source != slot);
            self.retired_sources.insert(slot);
        }
    }

    /// The lowest free source (or mix) slot, if any.
    fn free_slot(&self, source: bool) -> Option<MatrixSlot> {
        if source {
            free_slot(&self.sources, &self.retired_sources, MATRIX_MAX_SOURCES)
        } else {
            free_slot(&self.mixes, &self.retired_mixes, MATRIX_MAX_MIXES)
        }
    }

    fn has_retired(&self, source: bool) -> bool {
        if source {
            !self.retired_sources.is_empty()
        } else {
            !self.retired_mixes.is_empty()
        }
    }

    /// Free a mix slot: its sends go, and the slot waits for a sync.
    fn free_mix(&mut self, id: Ulid) {
        if let Some(slot) = self.mixes.remove(&id) {
            self.edges.retain(|(_, mix)| *mix != slot);
            self.retired_mixes.insert(slot);
        }
    }
}

/// The lowest slot neither in use nor retired.
fn free_slot(
    used: &HashMap<Ulid, MatrixSlot>,
    retired: &HashSet<MatrixSlot>,
    max: usize,
) -> Option<MatrixSlot> {
    (0..max as MatrixSlot).find(|slot| !retired.contains(slot) && !used.values().any(|s| s == slot))
}

/// Meter percentage of a linear peak, as the node meters report it.
///
/// Sends go up to +12 dB and there is no limiter, so a mix can peak above full scale.
/// Values above 100 report that (the UI shows a warning) instead of pinning at 100; every peak
/// above full scale reads at least 101, however small the over.
pub(crate) fn meter_percent(peak: f32) -> u8 {
    if !peak.is_finite() || peak <= 1e-9 {
        return 0;
    }
    let percent = (100.0 * peak.powf(1.0 / METER_POWER)).clamp(0.0, 255.0) as u8;
    if peak > 1.0 {
        percent.max(101)
    } else {
        percent
    }
}

pub(crate) trait MatrixManagement {
    /// Create the matrix filter and a slot for every mix. Call before any node.
    async fn matrix_create(&mut self) -> Result<()>;

    /// Give every profile mix an output pair and free those of deleted mixes.
    async fn matrix_sync_mixes(&mut self) -> Result<()>;

    async fn matrix_attach_source(&mut self, id: Ulid) -> Result<()>;
    /// Unlink a source; `free` also releases its slot (the source is gone).
    async fn matrix_detach_source(&mut self, id: Ulid, free: bool) -> Result<()>;
    /// Silence a source that is about to be removed, and wait until its sends have faded out. The
    /// profile keeps them until it is gone.
    async fn matrix_fade_out_source(&mut self, id: Ulid);
    /// Wait until new links in front of the matrix carry sound. PipeWire starts the two of a stereo
    /// pair in different cycles, and a filter's first cycles can hold what came before.
    async fn matrix_settle(&mut self);
    /// Relink a source after the end of its chain changed.
    async fn matrix_rewire_source(&mut self, id: Ulid) -> Result<()>;

    async fn matrix_attach_target(&mut self, id: Ulid) -> Result<()>;
    /// Whether a link from `source` to `target` is still part of the wiring.
    /// Only matrix outputs move at runtime; every other link is always wanted.
    fn matrix_link_wanted(&self, source: &LinkType, target: &LinkType) -> bool;
    /// Re-create a dropped link to or from the matrix, checked, retrying a
    /// refused one twice (after 200 and 400 ms) while the wiring still wants it.
    /// Gives up on the link once the retries are spent: the source or target
    /// no longer counts as wired.
    async fn matrix_link_repair(&mut self, source: LinkType, target: LinkType) -> Result<()>;
    /// Drop the record of a matrix link that is gone for good.
    fn matrix_forget_link(&mut self, source: &LinkType, target: &LinkType);
    async fn matrix_detach_target(&mut self, id: Ulid) -> Result<()>;

    /// Send the profile's sends, levels and mutes to the matrix.
    async fn matrix_apply(&mut self) -> Result<()>;
    /// Wait until the matrix has rendered the current state, including one
    /// full ramp: every fade the last change started has ended.
    async fn matrix_wait_fade(&mut self) -> Result<()>;
    /// Mixyard: before an output that was silent is heard: ends the fades of sends that were removed
    /// or turned down just before (#184), and drops what the output's effects still hold of them,
    /// such as a delay's repeats. On an error the output must stay as it is.
    async fn output_opens(&mut self, target: Ulid) -> Result<()>;

    /// Peak meter of every mix since the last call.
    fn matrix_meters(&self) -> Vec<(Ulid, u8)>;
}

impl MatrixManagement for PipewireManager {
    async fn matrix_create(&mut self) -> Result<()> {
        let (ready_tx, ready_rx) = oneshot::channel();
        let props = MatrixProperties {
            matrix_id: self.matrix.id,
            name: format!("{}_matrix", APP_NAME.to_lowercase()),
            description: format!("{APP_NAME} Matrix"),
            app_id: APP_ID.to_string(),
            rate: self.clock_rate.unwrap_or(48000),
            shared: self.matrix.shared.clone(),
            ready_sender: Some(ready_tx),
        };
        self.pipewire()
            .send_message(PipewireMessage::CreateMatrix(props))?;
        tokio::time::timeout(READY_TIMEOUT, ready_rx)
            .await
            .map_err(|_| anyhow!("The matrix filter did not start"))??;
        self.matrix.ready = true;
        debug!("[Matrix] Ready");
        self.matrix_sync_mixes().await
    }

    async fn matrix_sync_mixes(&mut self) -> Result<()> {
        let mixes: Vec<Ulid> = self.profile.mixes.iter().map(|m| m.id).collect();
        let gone: Vec<Ulid> = (self.matrix.mixes.keys())
            .filter(|id| !mixes.contains(id))
            .copied()
            .collect();
        for id in gone {
            self.matrix.free_mix(id);
        }
        let mut added = vec![];
        let mut result = Ok(());
        for mix in mixes {
            if !self.matrix.mixes.contains_key(&mix) {
                match self.matrix_alloc(false).await {
                    Ok(slot) => {
                        self.matrix.mixes.insert(mix, slot);
                        added.push(mix);
                    }
                    Err(e) => {
                        result = Err(e);
                        break;
                    }
                }
            }
        }
        if result.is_ok() {
            result = self.matrix_sync(false).await;
        }
        if result.is_err() {
            // The new mixes stay without output; the caller undoes them.
            for mix in added {
                self.matrix.free_mix(mix);
            }
        }
        result
    }

    async fn matrix_attach_source(&mut self, id: Ulid) -> Result<()> {
        if self.matrix.source_links.contains_key(&id) {
            return Ok(());
        }
        let (slot, new) = match self.matrix.sources.get(&id) {
            Some(slot) => (*slot, false),
            None => {
                let slot = self.matrix_alloc(true).await?;
                self.matrix.sources.insert(id, slot);
                (slot, true)
            }
        };
        // Link only once the callback renders this slot as the profile has
        // it: a reused slot must not carry its previous owner's sends.
        let result = match self.matrix_sync(false).await {
            Ok(()) => self.source_chain_end(id),
            Err(e) => Err(e),
        };
        let end = match result {
            Ok(end) => end,
            Err(e) => {
                if new {
                    self.matrix.free_source(id);
                }
                return Err(e);
            }
        };
        let input = LinkType::Matrix(self.matrix.id, slot);
        if let Err(e) = self
            .link_create_type_to_type_checked(end.clone(), input.clone())
            .await
        {
            // Drop whatever half of the stereo pair PipeWire did create.
            let _ = self.link_remove_type_to_type(end, input).await;
            if new {
                self.matrix.free_source(id);
            }
            return Err(e);
        }
        self.matrix.source_links.insert(id, end);
        Ok(())
    }

    async fn matrix_detach_source(&mut self, id: Ulid, free: bool) -> Result<()> {
        if let Some(end) = self.matrix.source_links.remove(&id)
            && let Some(&slot) = self.matrix.sources.get(&id)
        {
            let input = LinkType::Matrix(self.matrix.id, slot);
            if let Err(e) = self.link_remove_type_to_type(end.clone(), input).await {
                // Still linked, as far as anyone knows.
                self.matrix.source_links.insert(id, end);
                return Err(e);
            }
        }
        if free {
            self.matrix.free_source(id);
        }
        Ok(())
    }

    async fn matrix_fade_out_source(&mut self, id: Ulid) {
        // One that is only heard through nested mixes has a send into the innermost.
        if !self.profile.sends.iter().any(|send| send.source == id) {
            return;
        }
        self.matrix.faded_out = Some(id);
        // The source is removed either way.
        if let Err(e) = self.matrix_sync(true).await {
            warn!("[Matrix] Removing source {id} without its fade: {e}");
        }
    }

    async fn matrix_settle(&mut self) {
        // Each of these takes at least one cycle of the graph.
        for _ in 0..SETTLE_CYCLES {
            if let Err(e) = self.matrix_sync(true).await {
                warn!("[Matrix] Not waiting for the new links: {e}");
                return;
            }
        }
    }

    async fn matrix_rewire_source(&mut self, id: Ulid) -> Result<()> {
        self.matrix_detach_source(id, false).await?;
        self.matrix_attach_source(id).await
    }

    async fn matrix_attach_target(&mut self, id: Ulid) -> Result<()> {
        if self.matrix.target_links.contains_key(&id) {
            return Ok(());
        }
        let mix = self
            .profile
            .target_mix(id)
            .ok_or_else(|| anyhow!("Target {id} has no mix"))?;
        let Some(&slot) = self.matrix.mixes.get(&mix) else {
            bail!("Mix {mix} has no matrix output");
        };
        let start = self.target_chain_start(id)?;
        // A reused mix slot must not play the previous mix's sends.
        self.matrix_sync(false).await?;
        let output = LinkType::Matrix(self.matrix.id, slot);
        if let Err(e) = self
            .link_create_type_to_type_checked(output.clone(), start.clone())
            .await
        {
            // Drop whatever half of the stereo pair PipeWire did create.
            let _ = self.link_remove_type_to_type(output, start).await;
            return Err(e);
        }
        self.matrix.target_links.insert(id, (mix, start));
        Ok(())
    }

    fn matrix_link_wanted(&self, source: &LinkType, target: &LinkType) -> bool {
        if let LinkType::Matrix(_, slot) = source {
            return self
                .matrix
                .target_links
                .values()
                .any(|(mix, start)| start == target && self.matrix.mixes.get(mix) == Some(slot));
        }
        if let LinkType::Matrix(_, slot) = target {
            return self
                .matrix
                .source_links
                .iter()
                .any(|(id, end)| end == source && self.matrix.sources.get(id) == Some(slot));
        }
        true
    }

    async fn matrix_link_repair(&mut self, source: LinkType, target: LinkType) -> Result<()> {
        // Up to 3 attempts, but none started after REPAIR_BUDGET: an attempt
        // PipeWire never answers takes the 5 s link timeout, and the manager
        // handles nothing else meanwhile.
        const REPAIR_BUDGET: Duration = Duration::from_secs(4);
        let started = tokio::time::Instant::now();
        let mut wait = Duration::from_millis(200);
        let mut attempt = 1;
        loop {
            let result = self
                .link_create_type_to_type_checked(source.clone(), target.clone())
                .await;
            let Err(e) = result else {
                return Ok(());
            };
            // Drop whatever half of the stereo pair PipeWire did create.
            let _ = self
                .link_remove_type_to_type(source.clone(), target.clone())
                .await;
            if attempt == 3 || started.elapsed() + wait >= REPAIR_BUDGET {
                // No longer wired: attaching the source or target again (a
                // rewire, or setting a target's mix) re-creates the link.
                self.matrix_forget_link(&source, &target);
                return Err(e);
            }
            warn!("[Matrix] Re-creating a dropped link failed ({e}); trying again");
            tokio::time::sleep(wait).await;
            if !self.matrix_link_wanted(&source, &target) {
                return Ok(());
            }
            wait *= 2;
            attempt += 1;
        }
    }

    fn matrix_forget_link(&mut self, source: &LinkType, target: &LinkType) {
        let matrix = &mut self.matrix;
        if let LinkType::Matrix(_, slot) = source {
            let mixes = &matrix.mixes;
            matrix
                .target_links
                .retain(|_, (mix, start)| !(start == target && mixes.get(mix) == Some(slot)));
        }
        if let LinkType::Matrix(_, slot) = target {
            let sources = &matrix.sources;
            matrix
                .source_links
                .retain(|id, end| !(end == source && sources.get(id) == Some(slot)));
        }
    }

    async fn matrix_detach_target(&mut self, id: Ulid) -> Result<()> {
        if let Some((mix, start)) = self.matrix.target_links.remove(&id)
            && let Some(&slot) = self.matrix.mixes.get(&mix)
        {
            let output = LinkType::Matrix(self.matrix.id, slot);
            if let Err(e) = self.link_remove_type_to_type(output, start.clone()).await {
                // Still linked, as far as anyone knows.
                self.matrix.target_links.insert(id, (mix, start));
                return Err(e);
            }
        }
        Ok(())
    }

    async fn matrix_apply(&mut self) -> Result<()> {
        if !self.matrix.ready {
            return Ok(());
        }
        let spec = self.matrix_spec();
        self.pipewire()
            .send_message(PipewireMessage::MatrixApply(self.matrix.id, spec))
    }

    async fn matrix_wait_fade(&mut self) -> Result<()> {
        self.matrix_sync(true).await
    }

    async fn output_opens(&mut self, target: Ulid) -> Result<()> {
        self.matrix_wait_fade().await?;
        self.effects_flush(target);
        Ok(())
    }

    fn matrix_meters(&self) -> Vec<(Ulid, u8)> {
        self.matrix
            .mixes
            .iter()
            .map(|(&mix, &slot)| (mix, meter_percent(self.matrix.shared.take_peak(slot))))
            .collect()
    }
}

trait MatrixLocal {
    /// The profile's matrix over the attached sources and every mix.
    fn matrix_spec(&mut self) -> MatrixSpec;
    /// A free source (or mix) slot; when only retired ones are left, sync
    /// first so that they can be reused.
    async fn matrix_alloc(&mut self, source: bool) -> Result<MatrixSlot>;
    /// Send the profile's matrix and wait until the callback renders it (`fade`: and one ramp after that). Retired slots
    /// are free again afterwards.
    async fn matrix_sync(&mut self, fade: bool) -> Result<()>;
    fn source_chain_end(&self, id: Ulid) -> Result<LinkType>;
    fn target_chain_start(&self, id: Ulid) -> Result<LinkType>;
}

impl MatrixLocal for PipewireManager {
    fn matrix_spec(&mut self) -> MatrixSpec {
        let sources = &self.matrix.sources;
        let mixes = &self.matrix.mixes;
        // Mixyard: also what reaches a mix through another mix.
        let sends = (self.profile.effective_gains().into_iter())
            .filter(|((source, _), _)| self.matrix.faded_out != Some(*source))
            .filter_map(|((source, mix), gain)| {
                Some(MatrixSend {
                    source: *sources.get(&source)?,
                    mix: *mixes.get(&mix)?,
                    gain,
                })
            })
            .collect();
        let mut spec = MatrixSpec {
            sources: sources.values().copied().collect(),
            mixes: mixes.values().copied().collect(),
            sends,
        };
        // Keep a removed send in the matrix at zero gain while its source and
        // mix exist: removing it is then a ramped gain change, like a mute,
        // instead of a new core without it, which would cut it off.
        self.matrix
            .edges
            .retain(|(source, mix)| spec.sources.contains(source) && spec.mixes.contains(mix));
        for &(source, mix) in &self.matrix.edges {
            if !spec
                .sends
                .iter()
                .any(|send| send.source == source && send.mix == mix)
            {
                spec.sends.push(MatrixSend {
                    source,
                    mix,
                    gain: 0.0,
                });
            }
        }
        self.matrix
            .edges
            .extend(spec.sends.iter().map(|send| (send.source, send.mix)));
        spec
    }

    async fn matrix_alloc(&mut self, source: bool) -> Result<MatrixSlot> {
        if self.matrix.free_slot(source).is_none() && self.matrix.has_retired(source) {
            self.matrix_sync(false).await?;
        }
        self.matrix.free_slot(source).ok_or_else(|| {
            if source {
                anyhow!("The matrix holds at most {MATRIX_MAX_SOURCES} sources")
            } else {
                anyhow!("The matrix holds at most {MATRIX_MAX_MIXES} mixes")
            }
        })
    }

    async fn matrix_sync(&mut self, fade: bool) -> Result<()> {
        if !self.matrix.ready {
            bail!("The matrix is not running");
        }
        let spec = self.matrix_spec();
        let (done_tx, done_rx) = oneshot::channel();
        let request = MatrixSyncRequest { spec, fade };
        self.pipewire().send_message(PipewireMessage::MatrixSync(
            self.matrix.id,
            request,
            done_tx,
        ))?;
        tokio::time::timeout(READY_TIMEOUT, done_rx)
            .await
            .map_err(|_| anyhow!("The matrix did not confirm the change in time"))?
            .map_err(|_| anyhow!("The matrix went away"))?;
        // The callback renders a core without the retired slots now.
        self.matrix.retired_sources.clear();
        self.matrix.retired_mixes.clear();
        Ok(())
    }

    fn source_chain_end(&self, id: Ulid) -> Result<LinkType> {
        let filter_end = self.source_filter_end.get(&id).copied();
        match self.get_node_type(id) {
            Some(NodeType::PhysicalSource) => Ok(LinkType::Filter(filter_end.unwrap_or(id))),
            Some(NodeType::VirtualSource) => {
                Ok(filter_end.map_or(LinkType::Node(id), LinkType::Filter))
            }
            _ => {
                warn!("[Matrix] {id} is not a source");
                bail!("Not a source")
            }
        }
    }

    fn target_chain_start(&self, id: Ulid) -> Result<LinkType> {
        let filter_start = self.target_filter_start.get(&id).copied();
        match self.get_node_type(id) {
            Some(NodeType::PhysicalTarget) => Ok(LinkType::Filter(filter_start.unwrap_or(id))),
            Some(NodeType::VirtualTarget) => {
                Ok(filter_start.map_or(LinkType::Node(id), LinkType::Filter))
            }
            _ => bail!("Not a target"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_reuse_the_lowest_free_one_once_not_retired() {
        let mut used = HashMap::new();
        let mut retired = HashSet::new();
        assert_eq!(free_slot(&used, &retired, 4), Some(0));
        used.insert(Ulid::generate(), 0);
        let one = Ulid::generate();
        used.insert(one, 1);
        used.insert(Ulid::generate(), 2);
        used.remove(&one);
        retired.insert(1);
        assert_eq!(free_slot(&used, &retired, 4), Some(3), "1 is retired");
        retired.clear();
        assert_eq!(free_slot(&used, &retired, 4), Some(1));
        used.insert(Ulid::generate(), 1);
        used.insert(Ulid::generate(), 3);
        assert_eq!(free_slot(&used, &retired, 4), None);
    }

    #[test]
    fn a_freed_slot_drops_its_sends_and_is_retired() {
        let mut state = MatrixState::new();
        let (a, b, m) = (Ulid::generate(), Ulid::generate(), Ulid::generate());
        state.sources.insert(a, 0);
        state.sources.insert(b, 1);
        state.mixes.insert(m, 0);
        state.edges.extend([(0, 0), (1, 0)]);
        state.free_source(a);
        assert_eq!(state.edges, HashSet::from([(1, 0)]));
        assert!(state.retired_sources.contains(&0));
        state.free_mix(m);
        assert!(state.edges.is_empty());
        assert!(state.retired_mixes.contains(&0));
    }

    #[test]
    fn meters_use_the_node_meter_curve() {
        assert_eq!(meter_percent(0.0), 0);
        assert_eq!(meter_percent(f32::NAN), 0);
        assert_eq!(meter_percent(1.0), 100);
        assert_eq!(meter_percent(1.0001), 101, "a small over still warns");
        assert_eq!(meter_percent(1.02), 101);
        assert!(
            meter_percent(1.05) > 100,
            "a peak over full scale must show as a warning"
        );
        assert_eq!(meter_percent(4.0), (100.0 * 4.0f32.powf(1.0 / 3.8)) as u8);
        assert_eq!(meter_percent(1e6), 255);
        assert_eq!(meter_percent(0.5), (100.0 * 0.5f32.powf(1.0 / 3.8)) as u8);
    }
}
