use crate::client::Client;
use crate::clients::ipc::IPCClient;
use crate::commands::{DaemonRequest, DaemonResponse, DaemonStatus};
use anyhow::{Context, Result, anyhow};

#[maybe_async::maybe_async(?Send)]
impl Client for IPCClient {
    async fn send(&mut self, request: &DaemonRequest) -> Result<DaemonResponse> {
        self.socket
            .send(request.clone())
            .await
            .context("Failed to send a command to the Mixyard daemon")?;

        // Mixyard: the daemon also pushes status patches on this socket, at any time; a
        // patch that arrives before the reply is not it. Replies come in request order.
        loop {
            let response = self
                .socket
                .read()
                .await
                .context("Failed to retrieve the command result from the Mixyard daemon")?
                .context("Failed to parse the command result from the Mixyard daemon")?;
            if !matches!(response, DaemonResponse::Patch(_)) {
                return Ok(response);
            }
        }
    }

    async fn get_status(&mut self) -> Result<DaemonStatus> {
        let status = self.send(&DaemonRequest::GetStatus).await?;
        match status {
            DaemonResponse::Status(status) => Ok(status),
            DaemonResponse::Err(error) => Err(anyhow!("{}", error)),
            _ => Err(anyhow!("Expected Status response, got {:?}", status)),
        }
    }
}
