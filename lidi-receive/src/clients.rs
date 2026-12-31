//! Worker that acquires multiplex access and then becomes a `crate::receive::client` worker

use crate::{ActiveTransfer, ClientLifecycle, client, client_reorder};
#[cfg(feature = "prometheus")]
use lidi_command_utils::fork_metrics;
use lidi_protocol as protocol;
use std::thread;

pub fn start<Lifecycle>(
    receiver: &crate::Receiver<Lifecycle>,
    thread_number: u32,
) -> Result<(), crate::Error>
where
    Lifecycle: ClientLifecycle,
{
    loop {
        let crate::Transfer {
            endpoint_id,
            client_id,
            number: transfer_number,
            recvq,
            stop,
            place: _place,
        } = receiver.for_clients.recv()?;

        // Else blocks would still be queued for a transfer that has ended.
        if let Some(mut transfer) = receiver.active_transfers.get_mut(&client_id)
            && transfer.number == transfer_number
        {
            transfer.waiting = None;
        }

        let Some(endpoint) = receiver.config.to.get(usize::from(endpoint_id.value())) else {
            log::error!("{}", protocol::Error::InvalidEndpoint(endpoint_id,));
            // A configuration error that must show: a transfer started and aborted.
            #[cfg(feature = "prometheus")]
            drop(fork_metrics::Transfer::start(fork_metrics::RECEIVE));
            continue;
        };

        let mut failed = false;

        thread::scope(|scope| {
            let (to_client, for_client) = if 0 < receiver.block_places.limit() {
                // What waits here cannot be freed while the client is stalled.
                crossbeam_channel::bounded(1)
            } else {
                recvq
                    .capacity()
                    .map_or_else(crossbeam_channel::unbounded, crossbeam_channel::bounded)
            };

            thread::Builder::new()
                .name(format!("reorder_{thread_number}"))
                .spawn_scoped(scope, move || {
                    if let Err(e) = client_reorder::start(
                        receiver,
                        thread_number,
                        client_id,
                        &recvq,
                        &to_client,
                        &stop,
                        endpoint.options().hash,
                    ) {
                        log::error!("client {client_id:x} reorder error: {e}");
                    }

                    let _ = recvq;
                    let _ = to_client;
                })
                .unwrap();

            // `client::start` logs its errors. An abort can overtake blocks of its transfer on
            // another port: like those of a failed one, they must not wait for a start.
            if !matches!(
                client::start(receiver, endpoint_id, endpoint, client_id, &for_client),
                Ok(true)
            ) {
                failed = true;
            }

            let _ = for_client;
        });

        release(
            &receiver.active_transfers,
            &receiver.failed_transfers,
            client_id,
            transfer_number,
            failed,
        );

        thread::yield_now();
    }
}

/// Ends transfer `number` of `client_id`, if the client id still is that transfer's: the
/// dispatcher may have given it up, and another one may have taken the id since.
fn release(
    active: &dashmap::DashMap<protocol::ClientId, ActiveTransfer>,
    failed: &dashmap::DashSet<protocol::ClientId>,
    client_id: protocol::ClientId,
    number: u64,
    has_failed: bool,
) {
    // The entry stays locked until it is removed, so that the dispatcher cannot replace it
    // in between. Lock order: active, then failed.
    let dashmap::Entry::Occupied(transfer) = active.entry(client_id) else {
        return;
    };
    if transfer.get().number != number {
        return;
    }
    if has_failed {
        failed.insert(client_id);
    }
    transfer.remove();
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLIENT: protocol::ClientId = 0;

    /// `release` of transfer 1, when the entry is that of transfer `active_number`, if any.
    /// Returns the number left in the entry and whether the client id is marked failed.
    fn after_release(active_number: Option<u64>, has_failed: bool) -> (Option<u64>, bool) {
        let active = dashmap::DashMap::new();
        let failed = dashmap::DashSet::new();
        if let Some(number) = active_number {
            let (sendq, _) = crossbeam_channel::unbounded();
            let (stop, _) = crossbeam_channel::bounded(1);
            active.insert(
                CLIENT,
                ActiveTransfer {
                    number,
                    sendq,
                    ended: false,
                    waiting: None,
                    stop,
                },
            );
        }

        release(&active, &failed, CLIENT, 1, has_failed);

        let left = active.get(&CLIENT).map(|transfer| transfer.number);
        (left, failed.contains(&CLIENT))
    }

    #[test]
    fn own_transfer_that_succeeded_is_removed() {
        assert_eq!(after_release(Some(1), false), (None, false));
    }

    #[test]
    fn own_transfer_that_failed_is_removed_and_marked() {
        assert_eq!(after_release(Some(1), true), (None, true));
    }

    #[test]
    fn later_transfer_with_the_same_client_id_is_left_alone() {
        assert_eq!(after_release(Some(2), false), (Some(2), false));
        assert_eq!(after_release(Some(2), true), (Some(2), false));
    }

    #[test]
    fn transfer_that_the_dispatcher_removed_is_not_marked() {
        assert_eq!(after_release(None, true), (None, false));
    }
}
