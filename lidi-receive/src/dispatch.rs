//! Worker that manages active transfers queue and dispatch incoming [`crate::protocol`]
//! blocks to clients

use crate::{ActiveTransfer, ClientLifecycle, Transfer, pending, places};
#[cfg(feature = "prometheus")]
use lidi_command_utils::fork_metrics;
use lidi_protocol as protocol;
use std::{fmt, thread, time};

const WINDOW_WIDTH: protocol::ClientId = protocol::ClientId::MAX / 2;

pub enum Message {
    NewSession(protocol::SessionId),
    LostBlock(protocol::SessionId),
    Block(protocol::SessionId, protocol::Block),
}

/// Counts a transfer that is given up before its start arrived: no worker will.
#[cfg_attr(not(feature = "prometheus"), allow(clippy::missing_const_for_fn))]
fn count_aborted() {
    #[cfg(feature = "prometheus")]
    drop(fork_metrics::Transfer::start(fork_metrics::RECEIVE));
}

/// Why a block was not queued.
enum QueueError {
    NoPlace(usize),
    Channel(crossbeam_channel::TrySendError<places::QueuedBlock>),
}

impl fmt::Display for QueueError {
    fn fmt(&self, fmt: &mut fmt::Formatter<'_>) -> Result<(), fmt::Error> {
        match self {
            Self::NoPlace(limit) => {
                write!(fmt, "{limit} blocks (max_queued_blocks) are waiting")
            }
            Self::Channel(e) => write!(fmt, "{e}"),
        }
    }
}

/// Gives `block` a place among those that wait for the clients. Without a free one, `force` takes one
/// all the same.
fn with_place(
    places: &places::Places,
    block: protocol::Block,
    force: bool,
) -> Result<places::QueuedBlock, QueueError> {
    let place = if force {
        places.take()
    } else {
        places
            .try_take()
            .ok_or_else(|| QueueError::NoPlace(places.limit()))?
    };
    Ok(places::QueuedBlock::new(block, place))
}

fn new_queue(size: usize) -> pending::Queue {
    if 0 < size {
        crossbeam_channel::bounded(size)
    } else {
        crossbeam_channel::unbounded()
    }
}

#[allow(clippy::too_many_lines)]
pub fn start<Lifecycle>(receiver: &crate::Receiver<Lifecycle>) -> Result<(), crate::Error>
where
    Lifecycle: ClientLifecycle,
{
    #[cfg(feature = "heartbeat")]
    let mut last_heartbeat = time::Instant::now();
    #[cfg(feature = "heartbeat")]
    let heartbeat_check = receiver.config.heartbeat.map(|hb| {
        // Add 25% time between each heartbeat checks to let some time
        // for the heartbeat block to arrive
        hb.mul_f32(1.25)
    });
    #[cfg(feature = "heartbeat")]
    let mut heartbeat_due = heartbeat_check.map(|check| time::Instant::now() + check);

    let mut session_id = 0;

    let mut pending_start = pending::PendingStarts::new(receiver.config.abort_timeout);

    let mut transfer_number: u64 = 0;

    loop {
        give_up_expired(receiver, &mut pending_start);

        let due = pending_start.due();
        #[cfg(feature = "heartbeat")]
        let due = due.into_iter().chain(heartbeat_due).min();

        let message = match due {
            None => receiver.for_dispatch.recv()?,
            Some(due) => match receiver.for_dispatch.recv_deadline(due) {
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                    #[cfg(feature = "heartbeat")]
                    if heartbeat_due.is_some_and(|due| due <= time::Instant::now()) {
                        let hb = receiver.config.heartbeat.as_ref().unwrap();
                        if last_heartbeat.elapsed() > *hb {
                            #[cfg(feature = "prometheus")]
                            metrics::counter!("lidi_receive_heartbeat_missed").increment(1);
                            log::warn!(
                                "no heartbeat block received for {} second(s)",
                                hb.as_secs()
                            );
                        }
                        heartbeat_due = heartbeat_check.map(|check| time::Instant::now() + check);
                    }
                    continue;
                }
                message => message?,
            },
        };
        #[cfg(feature = "heartbeat")]
        {
            heartbeat_due = heartbeat_check.map(|check| time::Instant::now() + check);
        }

        let block = match message {
            // Another port still gave up blocks of the session before: no transfer of this one
            // is concerned.
            Message::LostBlock(lost_session_id) if lost_session_id != session_id => {
                log::debug!("ignoring lost block of another session");
                continue;
            }
            Message::LostBlock(_) => {
                for client_id in pending_start.clear() {
                    log::error!("client {client_id:x}: lost a block while waiting for its start");
                    receiver.failed_transfers.insert(client_id);
                    count_aborted();
                }

                let actives = receiver.active_transfers.clone();
                for (client_id, transfer) in actives {
                    // One that has arrived in full can still finish.
                    if !transfer.ended {
                        transfer.free_blocks(&receiver.block_places);
                    }
                    receiver.failed_transfers.insert(client_id);

                    let block = protocol::Block::new(
                        None,
                        protocol::BlockType::Abort,
                        &receiver.raptorq,
                        client_id,
                        0,
                        None,
                    )?;

                    let block = places::QueuedBlock::new(block, receiver.block_places.take());
                    if let Err(e) = transfer.sendq.try_send(block) {
                        #[cfg(feature = "prometheus")]
                        metrics::counter!("lidi_receive_client_queue_full").increment(1);
                        log::error!("failed to send payload to client {client_id:x}: {e}");
                    }
                }
                receiver.active_transfers.clear();

                continue;
            }
            Message::NewSession(new_session_id) => {
                if new_session_id != session_id {
                    receiver.proved.change_session(session_id, new_session_id);
                    session_id = new_session_id;

                    log::info!("new session is {new_session_id:x}");

                    for client_id in pending_start.clear() {
                        log::error!(
                            "client {client_id:x}: its start did not arrive in its session"
                        );
                        count_aborted();
                    }

                    let actives = receiver.active_transfers.clone();
                    for (client_id, transfer) in actives {
                        // One that has arrived in full can still finish.
                        if !transfer.ended {
                            transfer.free_blocks(&receiver.block_places);
                        }
                        let block = protocol::Block::new(
                            None,
                            protocol::BlockType::Abort,
                            &receiver.raptorq,
                            client_id,
                            0,
                            None,
                        )?;

                        let block = places::QueuedBlock::new(block, receiver.block_places.take());
                        if let Err(e) = transfer.sendq.try_send(block) {
                            #[cfg(feature = "prometheus")]
                            metrics::counter!("lidi_receive_client_queue_full").increment(1);
                            log::error!("failed to send payload to client {client_id:x}: {e}");
                        }
                    }
                    receiver.active_transfers.clear();

                    receiver.failed_transfers.clear();
                }

                continue;
            }
            Message::Block(block_session_id, block) => {
                if block_session_id == session_id {
                    block
                } else {
                    log::debug!("ignoring block from old session");
                    continue;
                }
            }
        };

        log::trace!("received {block}");

        let block_type = match block.block_type() {
            Err(e) => {
                log::error!("block of UNKNOWN type received ({e}), dropping it");
                continue;
            }
            Ok(mt) => mt,
        };

        let client_id = block.client_id();

        // A heartbeat block carries the client number 0, like the first transfer.
        if !matches!(block_type, protocol::BlockType::Heartbeat)
            && receiver.failed_transfers.contains(&client_id)
        {
            log::trace!("ignoring packet for failed client {client_id:x}");
            continue;
        }

        match block_type {
            protocol::BlockType::Heartbeat => {
                #[cfg(feature = "heartbeat")]
                {
                    log::debug!("heartbeat received");
                    last_heartbeat = time::Instant::now();
                    #[cfg(feature = "prometheus")]
                    fork_metrics::heartbeat_seen(fork_metrics::RECEIVE);
                }
            }

            protocol::BlockType::Start => {
                let payload = block.payload();

                match protocol::EndpointId::deserialize(payload) {
                    None => {
                        log::error!("client {client_id:x} for invalid endpoint");
                        receiver.failed_transfers.insert(client_id);
                        if pending_start.take(client_id).is_some() {
                            count_aborted();
                        }
                    }
                    Some(endpoint_id) => {
                        let ((client_sendq, client_recvq), ended) =
                            pending_start.take(client_id).map_or_else(
                                || (new_queue(receiver.config.client_queue_size), false),
                                |pending| (pending.queue, pending.ended),
                            );

                        let Some(place) = receiver.transfer_places.try_take() else {
                            log::error!(
                                "client {client_id:x}: rejected, {} transfers are running or waiting (max_clients and clients_queue_size)",
                                receiver.transfer_places.limit()
                            );
                            // One still active has lost its client id to this one.
                            receiver.active_transfers.remove(&client_id);
                            forget_failed(receiver, client_id);
                            receiver.failed_transfers.insert(client_id);
                            count_aborted();
                            continue;
                        };

                        transfer_number += 1;
                        let (stop, stopped) = crossbeam_channel::bounded(1);
                        let transfer = ActiveTransfer {
                            number: transfer_number,
                            sendq: client_sendq,
                            ended,
                            waiting: (0 < receiver.block_places.limit())
                                .then(|| client_recvq.clone()),
                            stop,
                        };
                        // The client ids have come round to one still active, such as one
                        // that lost its end. Dropping its queue fails it, unless all of it
                        // has already arrived: then it can still finish normally.
                        if receiver
                            .active_transfers
                            .insert(client_id, transfer)
                            .is_some()
                        {
                            log::warn!(
                                "client {client_id:x}: new transfer, the one still active fails unless all of it has arrived"
                            );
                        }

                        receiver.to_clients.send(Transfer {
                            endpoint_id,
                            client_id,
                            number: transfer_number,
                            recvq: client_recvq,
                            stop: stopped,
                            place,
                        })?;

                        forget_failed(receiver, client_id);
                    }
                }
            }

            protocol::BlockType::Data | protocol::BlockType::Abort | protocol::BlockType::End => {
                match receiver.active_transfers.entry(client_id) {
                    dashmap::Entry::Occupied(mut oe) => {
                        oe.get_mut().ended |= matches!(block_type, protocol::BlockType::End);
                        // An abort ends the transfer, so it must arrive.
                        let is_abort = matches!(block_type, protocol::BlockType::Abort);
                        if is_abort {
                            oe.get().free_blocks(&receiver.block_places);
                        }
                        let block = with_place(&receiver.block_places, block, is_abort);
                        if let Err(e) = block.and_then(|block| {
                            oe.get().sendq.try_send(block).map_err(QueueError::Channel)
                        }) {
                            #[cfg(feature = "prometheus")]
                            metrics::counter!("lidi_receive_client_queue_full").increment(1);
                            log::error!("failed to send block to client {client_id:x}: {e}");
                            oe.remove().free_blocks(&receiver.block_places);
                            receiver.failed_transfers.insert(client_id);
                        }
                    }
                    dashmap::Entry::Vacant(_) => {
                        let block = with_place(&receiver.block_places, block, false);
                        if let Err(e) = block.and_then(|block| {
                            pending_start
                                .add(block, || new_queue(receiver.config.client_queue_size))
                                .map_err(QueueError::Channel)
                        }) {
                            pending_start.take(client_id);
                            #[cfg(feature = "prometheus")]
                            metrics::counter!("lidi_receive_client_queue_full").increment(1);
                            log::error!("failed to send block to client {client_id:x}: {e}");
                            receiver.failed_transfers.insert(client_id);
                            count_aborted();
                        }
                    }
                }
            }
        }

        thread::yield_now();
    }
}

/// Gives up the transfers whose start has not arrived for `abort_timeout`.
fn give_up_expired<Lifecycle>(
    receiver: &crate::Receiver<Lifecycle>,
    pending_start: &mut pending::PendingStarts,
) where
    Lifecycle: ClientLifecycle,
{
    let Some(limit) = receiver.config.abort_timeout else {
        return;
    };
    for client_id in pending_start.expire(time::Instant::now()) {
        log::error!(
            "client {client_id:x}: its start did not arrive within {} seconds",
            limit.as_secs()
        );
        // What still comes of it is not another transfer.
        receiver.failed_transfers.insert(client_id);
        count_aborted();
    }
}

/// Forgets the failures of the client ids from `client_id` on, which come next.
fn forget_failed<Lifecycle>(receiver: &crate::Receiver<Lifecycle>, client_id: protocol::ClientId)
where
    Lifecycle: ClientLifecycle,
{
    let mut id = client_id;
    let last = id.wrapping_add(WINDOW_WIDTH);
    while id != last {
        receiver.failed_transfers.remove(&id);
        id = id.wrapping_add(1);
    }
}
