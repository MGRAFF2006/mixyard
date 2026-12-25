use anyhow::{Context, Result, anyhow};
use log::error;
use tokio::sync::mpsc::Sender;
use tokio::sync::oneshot;

use crate::handler::messaging::DaemonMessage;
pub(crate) use crate::handler::pipewire::components::session::device_cut_ahead;
use crate::handler::primary_worker::last_status;
use pipeweaver_ipc::commands::{DaemonRequest, DaemonResponse, PWCommandResponse};

pub type Messenger = Sender<DaemonMessage>;
type Response = Result<DaemonResponse>;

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
            // Mixyard: a task of its own, so that a client that goes away does not end the cut
            // before the command was handled.
            let cut = device_cut_ahead(&command);
            let sender = sender.clone();
            let result = tokio::spawn(async move {
                let _cut = cut;
                let (tx, rx) = oneshot::channel();
                sender
                    .send(DaemonMessage::RunPipewire(command, tx))
                    .await
                    .map_err(|e| anyhow!(e.to_string()))
                    .context("Failed to send message to device manager")?;

                rx.await.context("Error from Device Manager")
            });
            Ok(DaemonResponse::Pipewire(result.await??))
        }
    };

    match &response {
        Ok(DaemonResponse::Pipewire(PWCommandResponse::Err(e))) => {
            error!("Pipewire Command Failed: {}", e);
        }
        Err(e) => {
            error!("IPC Command Failed: {}", e);
        }
        _ => {}
    }

    response
}
