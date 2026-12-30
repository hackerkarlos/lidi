//! Worker that writes decoded and reordered messages to client

use crate::{ClientLifecycle, places};
use lidi_command_utils::config;
#[cfg(feature = "prometheus")]
use lidi_command_utils::fork_metrics;
use lidi_protocol as protocol;

/// Returns whether the transfer arrived in full: `false` means that it was aborted.
pub fn start<Lifecycle>(
    receiver: &crate::Receiver<Lifecycle>,
    endpoint_id: protocol::EndpointId,
    endpoint: &config::Endpoint,
    client_id: protocol::ClientId,
    for_client: &crossbeam_channel::Receiver<places::QueuedBlock>,
) -> Result<bool, crate::Error>
where
    Lifecycle: ClientLifecycle,
{
    let endpoint_options = endpoint.options();

    log::info!(
        "client {client_id:x}: starting transfer to endpoint {endpoint_id} ({endpoint_options})"
    );

    // Before connecting, so that a consumer that is down gives an aborted transfer.
    #[cfg(feature = "prometheus")]
    let transfer = fork_metrics::Transfer::start(fork_metrics::RECEIVE);

    // Errors are logged here: the oneshot receiver ends the process in `end`.
    let log_error = |e: &crate::Error| log::error!("client {client_id:x}: {e}");

    let mut client = receiver
        .client_lifecycle
        .start(endpoint, client_id)
        .inspect_err(log_error)?;

    let result = forward(&mut *client, endpoint_options.flush, for_client).inspect_err(log_error);

    // Every way out of a transfer passes here. Unless it is complete, the client still resets
    // its connection when closed.
    if let Err(e) = receiver
        .client_lifecycle
        .end(client, matches!(result, Ok(true)))
    {
        log_error(&e);
    }

    #[cfg(feature = "prometheus")]
    transfer.end(matches!(result, Ok(true)));

    result
}

/// Writes the transfer to `client`. Returns whether it arrived in full: `false` means that
/// it was aborted.
fn forward(
    client: &mut dyn crate::Client,
    flush: bool,
    for_client: &crossbeam_channel::Receiver<places::QueuedBlock>,
) -> Result<bool, crate::Error> {
    // Before the first byte, so that no part of the transfer can end normally, even if this
    // process dies.
    client
        .reset_on_close(true)
        .map_err(|e| crate::Error::Internal(format!("failed to enable reset on close: {e}")))?;

    #[cfg(feature = "prometheus")]
    let bytes_total = fork_metrics::bytes_total(fork_metrics::RECEIVE);

    loop {
        let block = for_client.recv()?;

        let payload = block.payload();

        match block.block_type()? {
            protocol::BlockType::Data => {
                client.write_all(payload)?;
                #[cfg(feature = "prometheus")]
                bytes_total.increment(payload.len() as u64);
                if flush {
                    client.flush()?;
                }
            }
            protocol::BlockType::End => {
                client.write_all(payload)?;
                #[cfg(feature = "prometheus")]
                bytes_total.increment(payload.len() as u64);
                client.flush()?;
                // The transfer is complete in the kernel: from here on, the process dying must
                // not discard what is still queued there.
                client.reset_on_close(false).map_err(|e| {
                    crate::Error::Internal(format!("failed to disable reset on close: {e}"))
                })?;
                client.finish()?;
                return Ok(true);
            }
            protocol::BlockType::Abort => return Ok(false),
            protocol::BlockType::Start | protocol::BlockType::Heartbeat => (),
        }
    }
}
