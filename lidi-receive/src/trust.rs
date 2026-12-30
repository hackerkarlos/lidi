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

/// What is known of a session.
#[derive(PartialEq, Eq)]
enum Session {
    Proved,
    Ended,
}

/// The sessions whose sender was proved, on any port, to use this receiver's block size.
///
/// Those that have ended stay in it, at most one for each session id: a port that lags behind
/// can still decode a block of one, which must not count for a later sender with the same id.
#[derive(Default)]
pub struct Proved(dashmap::DashMap<protocol::SessionId, Session>);

impl Proved {
    /// Notes the proof for session `id`, unless that has ended.
    pub fn insert(&self, id: protocol::SessionId) {
        self.0.entry(id).or_insert(Session::Proved);
    }

    pub fn contains(&self, id: protocol::SessionId) -> bool {
        self.0
            .get(&id)
            .is_some_and(|session| *session == Session::Proved)
    }

    /// Ends session `previous`, as `new` takes its place, whose id can have been used before.
    pub fn change_session(&self, previous: protocol::SessionId, new: protocol::SessionId) {
        self.0.insert(previous, Session::Ended);
        self.0
            .remove_if(&new, |_, session| *session == Session::Ended);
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
        if receiver.proved.contains(id) {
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
        if receiver.proved.contains(id) {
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

#[cfg(test)]
mod tests {
    use super::*;

    const A: protocol::SessionId = 7;
    const B: protocol::SessionId = 8;
    const C: protocol::SessionId = 9;

    #[test]
    fn a_port_that_lags_behind_does_not_prove_a_later_session_with_the_same_id() {
        let proved = Proved::default();
        proved.insert(A);
        proved.change_session(A, B);
        proved.insert(A);
        assert!(!proved.contains(A));
        proved.change_session(B, A);
        assert!(!proved.contains(A));
        proved.insert(A);
        assert!(proved.contains(A));
    }

    #[test]
    fn a_port_two_sessions_behind_proves_nothing_either() {
        let proved = Proved::default();
        proved.change_session(A, B);
        proved.change_session(B, C);
        proved.insert(A);
        proved.change_session(C, A);
        assert!(!proved.contains(A));
    }

    /// A worker can decode the first blocks of a session before dispatch hears of it.
    #[test]
    fn a_proof_that_comes_before_the_change_of_session_is_kept() {
        let proved = Proved::default();
        proved.insert(B);
        proved.change_session(A, B);
        assert!(proved.contains(B));
    }
}
