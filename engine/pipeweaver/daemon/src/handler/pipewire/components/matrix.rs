//! The N-mix matrix in the daemon.
//!
//! One matrix filter renders every mix. Its wiring is fixed: the end of each
//! source's chain (node, pass-through or custom filters) feeds that source's
//! input pair, and each target's chain starts at its mix's output pair. Sends,
//! levels and mutes never touch links; they become a [`MatrixSpec`] that the
//! filter's callback applies with a 10 ms ramp.

use crate::handler::pipewire::components::links::LinkManagement;
use crate::handler::pipewire::components::node::NodeManagement;
use crate::handler::pipewire::manager::PipewireManager;
use crate::{APP_ID, APP_NAME};
use anyhow::{Result, anyhow, bail};
use log::{debug, warn};
use pipeweaver_pipewire::{
    LinkType, MATRIX_MAX_MIXES, MATRIX_MAX_SOURCES, MatrixProperties, MatrixSend, MatrixShared,
    MatrixSlot, MatrixSpec, PipewireMessage, oneshot,
};
use pipeweaver_shared::NodeType;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use ulid::Ulid;

/// How long PipeWire gets to bring up the matrix or its new ports.
const READY_TIMEOUT: Duration = Duration::from_secs(5);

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

    /// Port pairs the filter has (inputs, outputs). Never shrinks.
    ports: (u16, u16),

    /// Every (source, mix) pair the matrix has a send for, while both exist.
    edges: HashSet<(MatrixSlot, MatrixSlot)>,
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
            ports: (0, 0),
        }
    }
}

/// The lowest slot not in use.
fn free_slot(used: &HashMap<Ulid, MatrixSlot>, max: usize) -> Result<MatrixSlot> {
    (0..max as MatrixSlot)
        .find(|slot| !used.values().any(|s| s == slot))
        .ok_or_else(|| anyhow!("The matrix holds at most {max} of these"))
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
    /// Relink a source after the end of its chain changed.
    async fn matrix_rewire_source(&mut self, id: Ulid) -> Result<()>;

    async fn matrix_attach_target(&mut self, id: Ulid) -> Result<()>;
    /// Whether a link from `source` to `target` is still part of the wiring.
    /// Only matrix outputs move at runtime; every other link is always wanted.
    fn matrix_link_wanted(&self, source: &LinkType, target: &LinkType) -> bool;
    async fn matrix_detach_target(&mut self, id: Ulid) -> Result<()>;

    /// Send the profile's sends, levels and mutes to the matrix.
    async fn matrix_apply(&mut self) -> Result<()>;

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
        self.matrix.mixes.retain(|id, _| mixes.contains(id));
        for mix in mixes {
            if !self.matrix.mixes.contains_key(&mix) {
                let slot = free_slot(&self.matrix.mixes, MATRIX_MAX_MIXES)?;
                self.matrix.mixes.insert(mix, slot);
            }
        }
        self.matrix_ensure_ports().await
    }

    async fn matrix_attach_source(&mut self, id: Ulid) -> Result<()> {
        if self.matrix.source_links.contains_key(&id) {
            return Ok(());
        }
        let slot = match self.matrix.sources.get(&id) {
            Some(slot) => *slot,
            None => {
                let slot = free_slot(&self.matrix.sources, MATRIX_MAX_SOURCES)?;
                self.matrix.sources.insert(id, slot);
                slot
            }
        };
        self.matrix_ensure_ports().await?;
        let end = self.source_chain_end(id)?;
        self.link_create_type_to_type(end.clone(), LinkType::Matrix(self.matrix.id, slot))
            .await?;
        self.matrix.source_links.insert(id, end);
        Ok(())
    }

    async fn matrix_detach_source(&mut self, id: Ulid, free: bool) -> Result<()> {
        if let Some(end) = self.matrix.source_links.remove(&id)
            && let Some(&slot) = self.matrix.sources.get(&id)
        {
            self.link_remove_type_to_type(end, LinkType::Matrix(self.matrix.id, slot))
                .await?;
        }
        if free {
            self.matrix.sources.remove(&id);
        }
        Ok(())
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
        let LinkType::Matrix(_, slot) = source else {
            return true;
        };
        self.matrix
            .target_links
            .values()
            .any(|(mix, start)| start == target && self.matrix.mixes.get(mix) == Some(slot))
    }

    async fn matrix_detach_target(&mut self, id: Ulid) -> Result<()> {
        if let Some((mix, start)) = self.matrix.target_links.remove(&id)
            && let Some(&slot) = self.matrix.mixes.get(&mix)
        {
            self.link_remove_type_to_type(LinkType::Matrix(self.matrix.id, slot), start)
                .await?;
        }
        Ok(())
    }

    async fn matrix_apply(&mut self) -> Result<()> {
        if !self.matrix.ready {
            return Ok(());
        }
        let sources = &self.matrix.sources;
        let mixes = &self.matrix.mixes;
        let sends = self
            .profile
            .sends
            .iter()
            .filter_map(|send| {
                Some(MatrixSend {
                    source: *sources.get(&send.source)?,
                    mix: *mixes.get(&send.mix)?,
                    gain: self.profile.effective_send_gain(send),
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
        self.pipewire()
            .send_message(PipewireMessage::MatrixApply(self.matrix.id, spec))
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
    async fn matrix_ensure_ports(&mut self) -> Result<()>;
    fn source_chain_end(&self, id: Ulid) -> Result<LinkType>;
    fn target_chain_start(&self, id: Ulid) -> Result<LinkType>;
}

impl MatrixLocal for PipewireManager {
    async fn matrix_ensure_ports(&mut self) -> Result<()> {
        if !self.matrix.ready {
            bail!("The matrix is not running");
        }
        let need =
            |slots: &HashMap<Ulid, MatrixSlot>| slots.values().max().map_or(0, |&slot| slot + 1);
        let sources = need(&self.matrix.sources).max(self.matrix.ports.0);
        let mixes = need(&self.matrix.mixes).max(self.matrix.ports.1);
        if (sources, mixes) == self.matrix.ports {
            return Ok(());
        }
        let (done_tx, done_rx) = oneshot::channel();
        let message = PipewireMessage::MatrixPorts(self.matrix.id, sources, mixes, done_tx);
        self.pipewire().send_message(message)?;
        tokio::time::timeout(READY_TIMEOUT, done_rx)
            .await
            .map_err(|_| anyhow!("PipeWire did not confirm the matrix ports"))??;
        self.matrix.ports = (sources, mixes);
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
    fn slots_reuse_the_lowest_free_one() {
        let mut used = HashMap::new();
        assert_eq!(free_slot(&used, 4).unwrap(), 0);
        used.insert(Ulid::generate(), 0);
        let one = Ulid::generate();
        used.insert(one, 1);
        used.insert(Ulid::generate(), 2);
        used.remove(&one);
        assert_eq!(free_slot(&used, 4).unwrap(), 1);
        used.insert(Ulid::generate(), 1);
        used.insert(Ulid::generate(), 3);
        assert!(free_slot(&used, 4).is_err());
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
