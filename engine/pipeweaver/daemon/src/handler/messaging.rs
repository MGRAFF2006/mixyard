use tokio::sync::oneshot;

use pipeweaver_ipc::commands::{
    APICommand, DaemonCommand, DaemonResponse, DaemonStatus, PWCommandResponse,
};

pub enum DaemonMessage {
    GetStatus(oneshot::Sender<DaemonStatus>),
    RunDaemon(DaemonCommand, oneshot::Sender<DaemonResponse>),
    RunPipewire(APICommand, oneshot::Sender<PWCommandResponse>),
    /// Mixyard: runs only while the profile has this revision. The answer is the revision after
    /// it, or nothing if the profile has changed.
    RunPipewireAt(
        u64,
        APICommand,
        oneshot::Sender<Option<(u64, PWCommandResponse)>>,
    ),
}
