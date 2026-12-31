//! Worker that gets a client socket and becomes a `crate::send::client` worker

use crate::client;
#[cfg(feature = "prometheus")]
use lidi_command_utils::fork_metrics;
use lidi_protocol as protocol;
use std::{collections, io::Read, sync, thread, time};

/// How long the client id of an ended transfer is not given to another one.
///
/// By then its last blocks must have left this process, which holds a few blocks per port, and
/// the receiver, which holds an incomplete block, and those behind it, until its link has been
/// idle for `reset_timeout` (2 seconds by default). A minute leaves a wide margin for both, and
/// all ids are only used up by more than 1000 transfers per second.
const QUARANTINE: time::Duration = time::Duration::from_secs(60);

/// How often a transfer that found no free client id looks again.
const RETRY_DELAY: time::Duration = time::Duration::from_millis(100);

/// Hands out client ids. The receiver tells the blocks of different transfers apart by them
/// alone, so none is used by two transfers at once, or soon after one another.
#[derive(Default)]
pub struct ClientIds {
    next: protocol::ClientId,
    /// The ids of running transfers and those in quarantine.
    reserved: collections::HashSet<protocol::ClientId>,
    /// Those in quarantine, with the time their transfer ended, oldest first.
    released: collections::VecDeque<(time::Instant, protocol::ClientId)>,
}

impl ClientIds {
    /// Reserves the next free id, if there is one.
    fn allocate(&mut self, now: time::Instant) -> Option<protocol::ClientId> {
        while let Some(&(at, id)) = self.released.front()
            && now.saturating_duration_since(at) >= QUARANTINE
        {
            self.released.pop_front();
            self.reserved.remove(&id);
        }

        for _ in 0..=protocol::ClientId::MAX {
            let id = self.next;
            self.next = self.next.wrapping_add(1);
            if self.reserved.insert(id) {
                return Some(id);
            }
        }
        None
    }

    /// Ends the use of `id` by its transfer, all of whose blocks are handed over.
    fn release(&mut self, id: protocol::ClientId, now: time::Instant) {
        self.released.push_back((now, id));
    }
}

fn lock(ids: &sync::Mutex<ClientIds>) -> sync::MutexGuard<'_, ClientIds> {
    // Nothing panics while the lock is held.
    ids.lock().unwrap_or_else(sync::PoisonError::into_inner)
}

/// Waits for a free id if there is none: the source is not read meanwhile.
fn new_client_id(ids: &sync::Mutex<ClientIds>) -> protocol::ClientId {
    let mut waiting = false;
    loop {
        // Not in the condition, where the lock would be held while sleeping.
        let id = lock(ids).allocate(time::Instant::now());
        if let Some(id) = id {
            return id;
        }
        if !waiting {
            log::warn!("every client id is in use or was until recently, a client has to wait");
            waiting = true;
        }
        thread::sleep(RETRY_DELAY);
    }
}

pub fn start<C>(sender: &crate::Sender<C>) -> Result<(), crate::Error>
where
    C: Read + Send,
{
    loop {
        let Some((endpoint_id, endpoint_options, client)) = sender.for_server.recv()? else {
            for _ in 0..sender.config.ports.len() {
                sender.to_encode.send(None)?;
            }
            return Ok(());
        };

        let client_id = new_client_id(&sender.client_ids);

        #[cfg(feature = "prometheus")]
        let transfer = fork_metrics::Transfer::start(fork_metrics::SEND);

        let client_res = client::start(sender, endpoint_id, endpoint_options, client_id, client);

        // Finished once the End block is handed over, before it is on the wire.
        #[cfg(feature = "prometheus")]
        transfer.end(client_res.is_ok());

        if let Err(e) = client_res {
            log::error!("client {client_id:x}: error: {e}");

            if let Err(e) = sender.to_encode.send(Some(protocol::Block::new(
                sender.recycled_block(),
                protocol::BlockType::Abort,
                &sender.raptorq,
                client_id,
                0,
                None,
            )?)) {
                log::error!("client {client_id:x}: failed to abort : {e}");
            }
        }

        lock(&sender.client_ids).release(client_id, time::Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: time::Duration = time::Duration::from_secs(1);

    #[test]
    fn ids_are_handed_out_in_order() {
        let mut ids = ClientIds::default();
        let now = time::Instant::now();
        assert_eq!(
            [0; 3].map(|_| ids.allocate(now)),
            [Some(0), Some(1), Some(2)]
        );
    }

    #[test]
    fn id_of_a_running_transfer_is_skipped_however_long_it_runs() {
        let mut ids = ClientIds::default();
        let now = time::Instant::now();
        assert_eq!(ids.allocate(now), Some(0));
        ids.next = protocol::ClientId::MAX;
        assert_eq!(
            ids.allocate(now + 1000 * QUARANTINE),
            Some(protocol::ClientId::MAX)
        );
        assert_eq!(ids.allocate(now + 1000 * QUARANTINE), Some(1));
    }

    #[test]
    fn id_of_an_ended_transfer_comes_back_after_the_quarantine() {
        let mut ids = ClientIds::default();
        let now = time::Instant::now();
        assert_eq!(ids.allocate(now), Some(0));
        ids.release(0, now);
        ids.next = 0;
        let almost = now + QUARANTINE.saturating_sub(SECOND);
        assert_eq!(ids.allocate(almost), Some(1));
        ids.next = 0;
        assert_eq!(ids.allocate(now + QUARANTINE), Some(0));
    }

    #[test]
    fn no_id_is_reused_when_all_are_taken() {
        let mut ids = ClientIds::default();
        let now = time::Instant::now();
        let all = (0..=protocol::ClientId::MAX)
            .filter_map(|_| ids.allocate(now))
            .collect::<collections::HashSet<_>>();
        assert_eq!(all.len(), 1 << 16);
        assert_eq!(ids.allocate(now), None);
        ids.release(7, now);
        assert_eq!(ids.allocate(now), None);
        assert_eq!(ids.allocate(now + QUARANTINE), Some(7));
    }

    /// Two sources at once, with the counter come round to the id of the first.
    #[cfg(unix)]
    #[test]
    fn two_live_sources_never_send_with_the_same_id() {
        use lidi_command_utils::config;
        use std::{io::Write, os::unix::net::UnixStream};

        let raptorq = protocol::RaptorQ::new(1500, 20_000, 0).unwrap_or_else(|e| panic!("{e}"));
        let sender = crate::Sender::new(&config::SendConfig::default(), raptorq)
            .unwrap_or_else(|e| panic!("{e}"));
        let options = config::EndpointOptions {
            flush: true,
            hash: false,
        };
        let next_block = || {
            let block = sender.for_encode.recv_timeout(5 * SECOND).unwrap().unwrap();
            (block.client_id(), block.payload().to_vec())
        };
        let connect = || {
            let (source, client) = UnixStream::pair().unwrap();
            let endpoint = protocol::EndpointId::new(0);
            assert!(sender.new_client(endpoint, options, client).is_ok());
            source
        };

        // Checked once the workers have stopped, which a failure in between would prevent.
        let blocks = thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| assert!(start(&sender).is_ok()));
            }

            let mut long_lived = connect();
            let mut blocks = vec![next_block()];
            sender.client_ids.lock().unwrap().next = blocks[0].0;

            let other = connect();
            blocks.push(next_block());
            long_lived.write_all(b"old").unwrap();
            blocks.push(next_block());
            drop(other);
            blocks.push(next_block());
            drop(long_lived);
            blocks.push(next_block());

            for _ in 0..2 {
                assert!(sender.stop().is_ok());
                assert!(
                    sender
                        .for_encode
                        .recv_timeout(5 * SECOND)
                        .unwrap()
                        .is_none()
                );
            }
            blocks
        });

        let [old, new, data, new_end, old_end] = blocks.try_into().unwrap();
        assert_ne!(old.0, new.0);
        assert_eq!(data, (old.0, b"old".to_vec()));
        assert_eq!(new_end, (new.0, Vec::new()));
        assert_eq!(old_end, (old.0, Vec::new()));
    }
}
