//! The same server on one pair of streams: a client that starts OmniMem
//! itself and talks to it on stdin and stdout (`omnimem stdio`).
//!
//! One process serves one client, for as long as that client keeps the
//! streams open. There is no address, so there is nothing to authenticate:
//! whoever can start the process can already read the database file. The
//! tools, the instructions and the human gate are the HTTP server's, because
//! they are the same [`OmniMemServer`]; a client that can't be asked
//! (no elicitation) gets `awaiting_approval`, exactly as over `/mcp`. The
//! settings panel isn't here at all, so nothing a person alone may do is
//! reachable from these streams.
//!
//! Stdout carries the protocol and nothing else: whatever writes to it
//! besides this transport ends the session, since a client reads every line
//! as a message.

use std::sync::Arc;

use omnimem_engine::Engine;
use rmcp::ServiceExt;
use rmcp::service::QuitReason;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::sync::CancellationToken;

use crate::OmniMemServer;
use crate::http::ServerError;

/// Serve the client on this process's stdin and stdout until it closes them
/// or `shutdown` is cancelled.
pub async fn serve_stdio(
    engine: Arc<Engine>,
    shutdown: CancellationToken,
) -> Result<(), ServerError> {
    let (read, write) = rmcp::transport::stdio();
    serve_streams(engine, read, write, shutdown).await
}

/// [`serve_stdio`] on any pair of streams, which is how it is tested.
pub async fn serve_streams<R, W>(
    engine: Arc<Engine>,
    read: R,
    write: W,
    shutdown: CancellationToken,
) -> Result<(), ServerError>
where
    R: AsyncRead + Send + Unpin + 'static,
    W: AsyncWrite + Send + Unpin + 'static,
{
    let running = OmniMemServer::new(engine)
        .serve_with_ct((read, write), shutdown)
        .await
        .map_err(|e| ServerError::Session(e.to_string()))?;
    match running.waiting().await {
        Ok(QuitReason::JoinError(e)) | Err(e) => Err(ServerError::Session(e.to_string())),
        // Closed by the client, or cancelled here: both are how it ends.
        Ok(_) => Ok(()),
    }
}
