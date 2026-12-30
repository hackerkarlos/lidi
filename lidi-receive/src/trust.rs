//! Delivers the blocks of a session only once its sender is known to use this receiver's block
//! size.
//!
//! Blocks do not say how they were encoded, and one of another block size can decode to wrong
//! data. The numbering of its packets shows the difference, but those packets can be lost: so
//! nothing is delivered before packets have arrived that show the block size to be the same.
//! See [`protocol::RaptorQ::evidence`].

use crate::{ClientLifecycle, dispatch};
use lidi_protocol as protocol;
use std::mem;

/// How many messages wait for a session to be proved, for each port. Nearly every block proves
/// it: the loss of one of two packets is what prevents it.
const MAX_HELD: usize = 16;

/// What is known about a session.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Trust {
    /// Its sender uses this receiver's block size.
    Proved,
    /// It uses another one. This is final.
    Refused,
}

/// What the workers of all ports have found out about sessions. One without an entry has shown
/// nothing yet.
#[derive(Default)]
pub struct Sessions(dashmap::DashMap<protocol::SessionId, Trust>);

impl Sessions {
    fn get(&self, id: protocol::SessionId) -> Option<Trust> {
        self.0.get(&id).map(|trust| *trust)
    }

    /// A block of session `id` has shown this receiver's block size.
    pub fn prove(&self, id: protocol::SessionId) {
        // Never over a refusal.
        self.0.entry(id).or_insert(Trust::Proved);
    }

    /// A packet of session `id` has shown another block size.
    pub fn refuse(&self, id: protocol::SessionId) {
        if self.0.insert(id, Trust::Refused) != Some(Trust::Refused) {
            log::error!(
                "session {id:x} uses another block size or mtu: nothing of it is delivered any more, until lidi-send is restarted with the values of lidi-receive"
            );
        }
    }

    /// Forgets the sessions before `id`, whose numbers can come again.
    pub fn keep_only(&self, id: protocol::SessionId) {
        self.0.retain(|&other, _| other == id);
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
        match receiver.sessions.get(id) {
            Some(Trust::Proved) => {
                self.release(receiver)?;
                receiver.to_dispatch.send(message)?;
            }
            Some(Trust::Refused) => {
                self.held.push(message);
                self.lose(receiver, id, "it has another block size")?;
            }
            None => {
                if self.held.len() >= MAX_HELD {
                    self.lose(
                        receiver,
                        id,
                        "too many came before the block size was proved",
                    )?;
                }
                self.held.push(message);
            }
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
        if receiver.sessions.get(id) == Some(Trust::Proved) {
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

    fn lose<Lifecycle>(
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
