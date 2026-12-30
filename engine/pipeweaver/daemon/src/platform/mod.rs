use crate::handler::packet::Messenger;
use crate::servers::http_server::PatchEvent;
use crate::stop::Stop;
use anyhow::Result;
use tokio::sync::{broadcast, watch};

pub(crate) mod linux;
pub(crate) mod tray;

pub fn spawn_runtime(stop: Stop) -> Result<impl Future<Output = Result<()>>> {
    linux::spawn_platform_runtime(stop)
}
pub async fn spawn_tray(
    stop: Stop,
    sender: Messenger,
    changes: broadcast::Receiver<PatchEvent>,
    alive: watch::Receiver<bool>,
) -> Result<()> {
    tray::spawn_tray(stop, sender, changes, alive).await
}
