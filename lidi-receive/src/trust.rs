//! Delivers the blocks of a session only once its sender is known to use this receiver's block
//! size.
//!
//! Blocks do not say how they were encoded, and one of another block size can decode to wrong
//! data. The numbering of its packets shows the difference, but those packets can be lost: so
//! nothing is delivered before one block has proved the block size to be the same. See
//! [`protocol::RaptorQ::proves_block_size`].

use crate::{ClientLifecycle, dispatch};
use lidi_protocol as protocol;
use std::mem;

/// How many messages wait for a session to be proved, for each port. Nearly every block proves
/// it: the loss of one of two packets is what prevents it.
const MAX_HELD: usize = 16;

/// The sessions whose sender was proved, on any port, to use this receiver's block size.
#[derive(Default)]
pub struct Proved(dashmap::DashSet<protocol::SessionId>);

impl Proved {
    pub fn insert(&self, id: protocol::SessionId) {
        self.0.insert(id);
    }

    /// Forgets the sessions before `id`, whose numbers can come again.
    pub fn keep_only(&self, id: protocol::SessionId) {
        self.0.retain(|&other| other == id);
    }
}

/// The messages of one port's worker to dispatch, on hold until their session is proved.
#[derive(Default)]
pub struct Gate {
    // In order: a lost block among them ends the transfers begun before it, not later ones.
    held: Vec<dispatch::Message>,
}

impl Gate {
    /// Passes `message` of session `id` on to dispatch, after those held, or holds it too.
    pub fn send<Lifecycle>(
        &mut self,
        receiver: &crate::Receiver<Lifecycle>,
        id: protocol::SessionId,
        message: dispatch::Message,
    ) -> Result<(), crate::Error>
    where
        Lifecycle: ClientLifecycle,
    {
        if receiver.proved.0.contains(&id) {
            self.release(receiver)?;
            receiver.to_dispatch.send(message)?;
        } else {
            if self.held.len() >= MAX_HELD {
                self.lose(
                    receiver,
                    id,
                    "too many came before the block size was proved",
                )?;
            }
            self.held.push(message);
        }
        Ok(())
    }

    /// Ends the wait of what is held, as nothing more comes for now, or ever, of session `id`.
    pub fn flush<Lifecycle>(
        &mut self,
        receiver: &crate::Receiver<Lifecycle>,
        id: protocol::SessionId,
    ) -> Result<(), crate::Error>
    where
        Lifecycle: ClientLifecycle,
    {
        if receiver.proved.0.contains(&id) {
            return self.release(receiver);
        }
        self.lose(receiver, id, "no block proved the block size")
    }

    fn release<Lifecycle>(
        &mut self,
        receiver: &crate::Receiver<Lifecycle>,
    ) -> Result<(), crate::Error>
    where
        Lifecycle: ClientLifecycle,
    {
        for message in self.held.drain(..) {
            receiver.to_dispatch.send(message)?;
        }
        Ok(())
    }

    /// Gives up what is held. That is nothing once a message was sent of a proved session.
    pub fn lose<Lifecycle>(
        &mut self,
        receiver: &crate::Receiver<Lifecycle>,
        id: protocol::SessionId,
        reason: &str,
    ) -> Result<(), crate::Error>
    where
        Lifecycle: ClientLifecycle,
    {
        if self.held.is_empty() {
            return Ok(());
        }
        // The others are blocks already counted as lost.
        let blocks = mem::take(&mut self.held)
            .iter()
            .filter(|message| matches!(message, dispatch::Message::Block(..)))
            .count();
        if 0 < blocks {
            #[cfg(feature = "prometheus")]
            metrics::counter!("lidi_receive_blocks_lost").increment(blocks as u64);
            log::error!("lost {blocks} block(s) of session {id:x}: {reason}");
        }
        receiver
            .to_dispatch
            .send(dispatch::Message::LostBlock(id))?;
        Ok(())
    }
}
