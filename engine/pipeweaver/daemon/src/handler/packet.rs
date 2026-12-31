use anyhow::{Context, Result, anyhow};
use log::error;
use tokio::sync::mpsc::Sender;
use tokio::sync::oneshot;

use crate::handler::messaging::DaemonMessage;
pub(crate) use crate::handler::pipewire::components::session::device_cut_ahead;
use crate::handler::primary_worker::last_status;
pub(crate) use crate::handler::primary_worker::{by_last_name, takes_back};
use pipeweaver_ipc::commands::{APICommand, DaemonRequest, DaemonResponse, PWCommandResponse};
use pipeweaver_pipewire::DeviceCut;

pub type Messenger = Sender<DaemonMessage>;
type Response = Result<DaemonResponse>;

/// Mixyard: whether the worker answers this also while the audio engine is down: a device can be taken
/// back at any moment, and the user sees which there were.
pub(crate) fn needs_no_engine(request: &DaemonRequest) -> bool {
    match request {
        DaemonRequest::GetLastStatus => true,
        DaemonRequest::Pipewire(command) => takes_back(command),
        _ => false,
    }
}

/// This is pretty similar to the GoXLR Utility, as very little really needs to change here.
pub async fn handle_packet(request: DaemonRequest, sender: &Messenger) -> Response {
    // Ok, we just match the request, and send it off where it needs to go..
    let response = match request {
        DaemonRequest::Ping => Ok(DaemonResponse::Ok),
        DaemonRequest::GetStatus => {
            let (tx, rx) = oneshot::channel();

            sender
                .send(DaemonMessage::GetStatus(tx))
                .await
                .map_err(|e| anyhow!(e.to_string()))
                .context("Failed to send message to device manager")?;

            let result = rx.await.context("Error from device manager")?;
            Ok(DaemonResponse::Status(result))
        }
        DaemonRequest::GetLastStatus => Ok(DaemonResponse::Status(last_status())),
        DaemonRequest::Daemon(daemon_command) => {
            let (tx, rx) = oneshot::channel();
            sender
                .send(DaemonMessage::RunDaemon(daemon_command, tx))
                .await
                .map_err(|e| anyhow!(e.to_string()))
                .context("Failed to send message to device manager")?;

            // Mixyard: pass the worker's reply on (it refuses settings that have no effect).
            rx.await.context("Error from device manager")
        }
        DaemonRequest::Pipewire(command) => {
            // First, so that the cut takes the device that is meant.
            let command = by_last_name(command);
            let cut = device_cut_ahead(&command);
            let result = run_command(command, cut, sender, DaemonMessage::RunPipewire).await?;
            Ok(DaemonResponse::Pipewire(result))
        }
        DaemonRequest::PipewireAt(revision, command) => {
            let message = move |command, tx| DaemonMessage::RunPipewireAt(revision, command, tx);
            // Not cut ahead: it may turn out not to run.
            let result = run_command(command, None, sender, message).await?;
            Ok(match result {
                Some((revision, result)) => DaemonResponse::PipewireAt(revision, result),
                None => DaemonResponse::ProfileChanged,
            })
        }
    };

    match &response {
        Ok(
            DaemonResponse::Pipewire(PWCommandResponse::Err(e))
            | DaemonResponse::PipewireAt(_, PWCommandResponse::Err(e)),
        ) => {
            error!("Pipewire Command Failed: {}", e);
        }
        Err(e) => {
            error!("IPC Command Failed: {}", e);
        }
        _ => {}
    }

    response
}

/// Mixyard: hands a command to the worker and waits for its answer, in a task of its own, so that
/// a client that goes away does not end the `cut` before the command was handled.
async fn run_command<T: Send + 'static>(
    command: APICommand,
    cut: Option<DeviceCut>,
    sender: &Messenger,
    message: impl FnOnce(APICommand, oneshot::Sender<T>) -> DaemonMessage + Send + 'static,
) -> Result<T> {
    let sender = sender.clone();
    let result = tokio::spawn(async move {
        let _cut = cut;
        let (tx, rx) = oneshot::channel();
        sender
            .send(message(command, tx))
            .await
            .map_err(|e| anyhow!(e.to_string()))
            .context("Failed to send message to device manager")?;

        rx.await.context("Error from Device Manager")
    });
    result.await?
}
