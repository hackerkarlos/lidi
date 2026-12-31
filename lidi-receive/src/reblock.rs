//! Worker for grouping packets according to their block numbers to handle potential UDP packets
//! reordering

#[cfg(feature = "receive-mmsg")]
use crate::udp;
use crate::{ClientLifecycle, dispatch, throttle::Throttle, trust};
use lidi_protocol as protocol;
use std::{array, mem};

pub const WINDOW_WIDTH: u8 = u8::MAX / 2;

struct Block {
    ignore: bool,
    packets: Vec<raptorq::EncodingPacket>,
}

fn report_other_block_size<Lifecycle>(
    receiver: &crate::Receiver<Lifecycle>,
    id: u8,
    error: &protocol::Error,
) where
    Lifecycle: ClientLifecycle,
{
    if let Some(blocks) = Throttle::add(&receiver.other_block_size, 1) {
        log::error!(
            "block {id}: {error}; {blocks} such block(s) not delivered: the block size or mtu differs between lidi-send and lidi-receive, set the same values on both sides"
        );
    }
}

/// What became of a block sent to dispatch.
struct Outcome {
    decoded: bool,
    synchronization_lost: bool,
}

fn send_to_dispatch<Lifecycle>(
    receiver: &crate::Receiver<Lifecycle>,
    gate: &mut trust::Gate,
    session_id: protocol::SessionId,
    id: u8,
    blocks: &mut [Block],
    packet_vec_pool: &mut Vec<Vec<raptorq::EncodingPacket>>,
) -> Result<Outcome, crate::Error>
where
    Lifecycle: ClientLifecycle,
{
    blocks[id as usize].ignore = true;

    let capacity = blocks[id as usize].packets.capacity();
    let replacement = packet_vec_pool
        .pop()
        .unwrap_or_else(|| Vec::with_capacity(capacity));
    let mut packets = mem::replace(&mut blocks[id as usize].packets, replacement);

    let nb_packets = packets.len();

    log::debug!("received block {id} to decode ({nb_packets} packets)");

    #[cfg(feature = "prometheus")]
    #[allow(clippy::cast_precision_loss)]
    metrics::histogram!("lidi_receive_decode_with_n_packets").record(packets.len() as f64);

    if receiver.raptorq.proves_block_size(&packets) {
        receiver.proved.insert(session_id);
    }

    // `decode` empties `packets` without giving up its allocation, so it can be pushed back
    // onto the pool below for the next block to reuse.
    let decoded = receiver.raptorq.decode(id, &mut packets);
    packet_vec_pool.push(packets);

    let mut other_block_size = false;
    let decoded = match decoded {
        Ok(decoded) => decoded,
        Err(e) => {
            report_other_block_size(receiver, id, &e);
            other_block_size = true;
            None
        }
    };

    // A sender with another block size, or stray datagrams, can give a decoded block whose
    // header does not fit it: it is lost like one that fails to decode.
    let decoded = decoded.and_then(|block| {
        protocol::Block::deserialize(block)
            .inspect_err(|e| log::error!("block {id}: {e}"))
            .ok()
    });

    let is_decoded = decoded.is_some();

    match decoded {
        None => {
            #[cfg(feature = "prometheus")]
            metrics::counter!("lidi_receive_blocks_decode_failed").increment(1);

            log::error!("lost block {id} (failed to decode with {nb_packets} packets)");

            gate.send(
                receiver,
                session_id,
                dispatch::Message::LostBlock(session_id),
            )?;

            // What is still held can come from the same sender.
            if other_block_size {
                gate.lose(receiver, session_id, "the block size differs")?;
            }
        }
        Some(block) => {
            #[cfg(feature = "prometheus")]
            metrics::counter!("lidi_receive_blocks_decoded").increment(1);

            log::trace!("block {id} decoded ({} bytes)", block.serialized().len());

            gate.send(
                receiver,
                session_id,
                dispatch::Message::Block(session_id, block),
            )?;
        }
    }

    #[cfg(feature = "prometheus")]
    metrics::counter!("lidi_receive_blocks_reassembled").increment(1);

    log::trace!("reassembled block {id}");

    let opposite = id.wrapping_add(WINDOW_WIDTH) as usize;

    if blocks[opposite].ignore {
        blocks[opposite].ignore = false;

        if !blocks[opposite].packets.is_empty() {
            #[cfg(feature = "prometheus")]
            metrics::counter!("lidi_receive_blocks_lost").increment(1);
            log::error!("lost block {opposite} (too far)");
            log::warn!("synchronization lost received, propagating");
            gate.send(
                receiver,
                session_id,
                dispatch::Message::LostBlock(session_id),
            )?;
            return Ok(Outcome {
                decoded: is_decoded,
                synchronization_lost: true,
            });
        }
    }

    Ok(Outcome {
        decoded: is_decoded,
        synchronization_lost: false,
    })
}

// Forcibly decodes every non-empty block still in the current window: called on a reset
// timeout, since no more packets are coming for this window.
fn flush_pending_blocks<Lifecycle>(
    receiver: &crate::Receiver<Lifecycle>,
    gate: &mut trust::Gate,
    session_id: protocol::SessionId,
    cur_id: &mut u8,
    min_nb_packets: usize,
    blocks: &mut [Block],
    packet_vec_pool: &mut Vec<Vec<raptorq::EncodingPacket>>,
) -> Result<(), crate::Error>
where
    Lifecycle: ClientLifecycle,
{
    let prev = cur_id.wrapping_sub(1);
    while *cur_id != prev {
        let nb_packets = blocks[*cur_id as usize].packets.len();
        if 0 < nb_packets {
            if nb_packets < min_nb_packets {
                log::warn!(
                    "block {cur_id} is incomplete ({nb_packets} packets) after reset timeout, forcibly send to decode"
                );
            }
            let outcome =
                send_to_dispatch(receiver, gate, session_id, *cur_id, blocks, packet_vec_pool)?;
            // One held by the gate is counted there, if it is not delivered in the end.
            if !outcome.decoded {
                #[cfg(feature = "prometheus")]
                metrics::counter!("lidi_receive_blocks_lost").increment(1);
            }
        }
        *cur_id = cur_id.wrapping_add(1);
    }
    Ok(())
}

// Resets the block window to start at `first_packet`'s block id, called after a reset timeout
// or a new session. Returns the new `cur_id`.
fn start_new_window(blocks: &mut [Block], first_packet: &raptorq::EncodingPacket) -> u8 {
    for block in &mut *blocks {
        block.ignore = true;
        block.packets.clear();
    }

    let cur_id = first_packet.payload_id().source_block_number();

    let mut id = cur_id;
    let last = id.wrapping_add(WINDOW_WIDTH);
    while id != last {
        blocks[id as usize].ignore = false;
        id = id.wrapping_add(1);
    }

    cur_id
}

pub enum Message {
    NewSession(protocol::SessionId),
    #[cfg(not(feature = "receive-mmsg"))]
    Packet(raptorq::EncodingPacket),
    #[cfg(feature = "receive-mmsg")]
    Packets(Vec<raptorq::EncodingPacket>),
}

#[allow(clippy::too_many_lines)]
pub fn start<Lifecycle>(
    receiver: &crate::Receiver<Lifecycle>,
    for_reblock: &crossbeam_channel::Receiver<Message>,
) -> Result<(), crate::Error>
where
    Lifecycle: ClientLifecycle,
{
    let min_nb_packets = usize::try_from(receiver.raptorq.min_nb_packets())
        .map_err(|e| crate::Error::Internal(format!("min_nb_packets: {e}")))?;
    let nb_packets = usize::try_from(receiver.raptorq.nb_packets())
        .map_err(|e| crate::Error::Internal(format!("nb_packets: {e}")))?;

    let mut blocks: [_; u8::MAX as usize + 1] = array::from_fn(|_| Block {
        ignore: true,
        packets: Vec::with_capacity(nb_packets),
    });

    let mut session_id = 0;

    let mut gate = trust::Gate::default();

    let mut cur_id: u8 = 0;

    let mut reset = true;

    // Recycled across blocks: `send_to_dispatch` pops a drained `Vec` from here instead of
    // allocating, and pushes the one it just drained back once decoding is done.
    let mut packet_vec_pool: Vec<Vec<raptorq::EncodingPacket>> = Vec::new();

    loop {
        // Only mutated (via `drain`) when receive-mmsg is enabled, to reclaim the Vec below.
        #[cfg_attr(not(feature = "receive-mmsg"), allow(unused_mut))]
        let mut packets = match for_reblock.recv_timeout(receiver.config.reset_timeout) {
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                if !reset {
                    log::debug!("reset timeout reached, flushing");

                    reset = true;

                    flush_pending_blocks(
                        receiver,
                        &mut gate,
                        session_id,
                        &mut cur_id,
                        min_nb_packets,
                        &mut blocks,
                        &mut packet_vec_pool,
                    )?;
                }

                gate.flush(receiver, session_id)?;

                continue;
            }
            Err(e) => return Err(crate::Error::from(e)),
            Ok(message) => match message {
                Message::NewSession(new_session_id) => {
                    reset = true;

                    gate.flush(receiver, session_id)?;

                    session_id = new_session_id;

                    log::debug!("new session is {session_id:x}");

                    receiver
                        .to_dispatch
                        .send(dispatch::Message::NewSession(session_id))?;

                    continue;
                }
                #[cfg(not(feature = "receive-mmsg"))]
                Message::Packet(packet) => [packet],
                #[cfg(feature = "receive-mmsg")]
                Message::Packets(packets) => packets,
            },
        };

        if reset {
            reset = false;
            cur_id = start_new_window(&mut blocks, &packets[0]);
        }

        let mut fast_track = false;

        let block_id_for_fast_track = cur_id.wrapping_add(WINDOW_WIDTH);

        let mut distribute = |packet: raptorq::EncodingPacket| {
            let id = packet.payload_id().source_block_number();

            if id == block_id_for_fast_track {
                fast_track = true;
                blocks[id as usize].ignore = false;
            }

            if blocks[id as usize].ignore {
                #[cfg(feature = "prometheus")]
                metrics::counter!("lidi_receive_packets_ignored").increment(1);
            } else {
                blocks[id as usize].packets.push(packet);
            }
        };

        // Non-mmsg: `packets` is a stack array, consumed by value. Mmsg: `packets` is a `Vec`,
        // drained rather than consumed so the emptied allocation can be sent back to
        // `packet_vec_recycler` below for the udp worker to reuse. Either way `packet_iter`
        // yields owned `EncodingPacket`s, so the distribution loop itself is written once.
        #[cfg(not(feature = "receive-mmsg"))]
        let packet_iter = packets.into_iter();
        #[cfg(feature = "receive-mmsg")]
        #[allow(clippy::iter_with_drain)]
        let packet_iter = packets.drain(..);

        for packet in packet_iter {
            distribute(packet);
        }

        #[cfg(feature = "receive-mmsg")]
        udp::recycle(receiver, packets);

        if fast_track {
            log::warn!("probable network interrupt, fast track first block");
            let _ = send_to_dispatch(
                receiver,
                &mut gate,
                session_id,
                cur_id,
                &mut blocks,
                &mut packet_vec_pool,
            )?;
            cur_id = cur_id.wrapping_add(1);
        }

        while blocks[cur_id as usize].packets.len() >= min_nb_packets {
            reset = send_to_dispatch(
                receiver,
                &mut gate,
                session_id,
                cur_id,
                &mut blocks,
                &mut packet_vec_pool,
            )?
            .synchronization_lost;
            cur_id = cur_id.wrapping_add(1);
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use lidi_command_utils::config;
    use std::{collections::HashSet, thread, time};

    const SESSION: protocol::SessionId = 7;
    /// Symbol size at MTU 1500.
    const SYMBOL: u32 = 1464;
    /// Of a block.
    const HEADER: u32 = 11;
    const RESET_TIMEOUT: time::Duration = time::Duration::from_millis(50);

    pub struct NoClients;

    impl ClientLifecycle for NoClients {
        fn start(
            &self,
            _endpoint: &config::Endpoint,
            _client_id: protocol::ClientId,
        ) -> Result<Box<dyn crate::Client>, crate::Error> {
            Err(crate::Error::Internal(String::from("no clients")))
        }

        fn end(&self, _client: Box<dyn crate::Client>, _ok: bool) -> Result<(), crate::Error> {
            Ok(())
        }
    }

    fn raptorq(symbols: u32, repair: u8) -> protocol::RaptorQ {
        protocol::RaptorQ::new(1500, symbols * SYMBOL, repair).unwrap_or_else(|e| panic!("{e}"))
    }

    fn receiver(symbols: u32) -> crate::Receiver<NoClients> {
        let config = config::ReceiveConfig::default();
        let mut receiver = crate::Receiver::new(&config, raptorq(symbols, 0), NoClients)
            .unwrap_or_else(|e| panic!("{e}"));
        receiver.config.reset_timeout = RESET_TIMEOUT;
        receiver
    }

    /// Block `id` of a sender whose blocks have `symbols` symbols, without the packets whose
    /// symbol ids `lost` tells, and the payload it carries: `size` bytes, or what fits in it.
    fn sized_block(
        size: u32,
        symbols: u32,
        repair: u8,
        id: u8,
        mut lost: impl FnMut(u32) -> bool,
    ) -> (Vec<raptorq::EncodingPacket>, Vec<u8>) {
        let raptorq = raptorq(symbols, repair);
        let payload = (0..size.min(symbols * SYMBOL - HEADER))
            .map(|i| u8::try_from((i * 31 + u32::from(id)) % 251).unwrap())
            .collect::<Vec<_>>();
        let block = protocol::Block::new(
            None,
            protocol::BlockType::Data,
            &raptorq,
            1,
            u32::from(id),
            Some(&payload),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        // As a recycled block would: what follows the payload is not zero.
        let mut data = block.serialized().to_vec();
        for (i, byte) in data
            .iter_mut()
            .enumerate()
            .skip(payload.len() + HEADER as usize)
        {
            *byte = u8::try_from(i * 7 % 253).unwrap();
        }
        let mut packets = raptorq.encode(id, &data);
        packets.retain(|packet| !lost(packet.payload_id().encoding_symbol_id()));
        (packets, payload)
    }

    fn block(
        symbols: u32,
        repair: u8,
        id: u8,
        lost: impl FnMut(u32) -> bool,
    ) -> (Vec<raptorq::EncodingPacket>, Vec<u8>) {
        sized_block(10_000, symbols, repair, id, lost)
    }

    fn message(packets: Vec<raptorq::EncodingPacket>) -> Vec<Message> {
        #[cfg(feature = "receive-mmsg")]
        return if packets.is_empty() {
            Vec::new()
        } else {
            vec![Message::Packets(packets)]
        };
        #[cfg(not(feature = "receive-mmsg"))]
        packets.into_iter().map(Message::Packet).collect()
    }

    /// What dispatch gets.
    #[derive(Debug, PartialEq, Eq)]
    enum Got {
        Session(protocol::SessionId),
        Lost(protocol::SessionId),
        Payload(protocol::SessionId, Vec<u8>),
    }

    fn got(receiver: &crate::Receiver<NoClients>) -> Vec<Got> {
        receiver
            .for_dispatch
            .try_iter()
            .map(|message| match message {
                dispatch::Message::NewSession(session) => Got::Session(session),
                dispatch::Message::LostBlock(session) => Got::Lost(session),
                dispatch::Message::Block(session, block) => {
                    Got::Payload(session, block.payload().to_vec())
                }
            })
            .collect()
    }

    /// Runs the worker over the packets of each block in turn, and then, if `idle`, for longer
    /// than the reset timeout. Returns what dispatch gets after the new session.
    fn run(
        receiver: &crate::Receiver<NoClients>,
        blocks: Vec<Vec<raptorq::EncodingPacket>>,
        idle: bool,
    ) -> Vec<Got> {
        let (to_reblock, for_reblock) = crossbeam_channel::unbounded();
        to_reblock.send(Message::NewSession(SESSION)).unwrap();
        for message in blocks.into_iter().flat_map(message) {
            to_reblock.send(message).unwrap();
        }
        thread::scope(|scope| {
            // Ends with an error once there is nothing more to receive.
            let worker = scope.spawn(|| start(receiver, &for_reblock));
            if idle {
                thread::sleep(4 * RESET_TIMEOUT);
            }
            drop(to_reblock);
            assert!(worker.join().unwrap().is_err());
        });
        let mut got = got(receiver);
        assert_eq!(got.remove(0), Got::Session(SESSION));
        got
    }

    /// Numbers below the given one, the same in every run (xorshift).
    fn random() -> impl FnMut(u64) -> u64 {
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        move |below| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % below
        }
    }

    const fn none(_: u32) -> bool {
        false
    }

    #[test]
    fn mismatch_whose_proof_is_lost_is_not_delivered() {
        // The receiver's and the sender's number of symbols, and the source symbol, next to
        // number 3, whose loss hides the difference.
        for (k, t, hides) in [
            (13, 14, 13),
            (13, 12, 12 + SYMBOL),
            (14, 13, 13 + SYMBOL),
            (27, 26, 26 + SYMBOL),
        ] {
            let receiver = receiver(k);
            let blocks = (0..3)
                .map(|id| block(t, 30, id, |s| s == 3 || s == hides).0)
                .collect();
            let got = run(&receiver, blocks, true);
            assert!(
                !got.is_empty(),
                "K {k}, sender {t}: nothing reported as lost"
            );
            assert!(
                got.iter().all(|got| *got == Got::Lost(SESSION)),
                "K {k}, sender {t}: {got:?}"
            );
        }
    }

    #[test]
    fn blocks_before_the_proof_are_delivered_with_it_in_order() {
        let k = 13;
        // Each loses one of the two symbols that prove the block size.
        let (first, payload_0) = block(k, 30, 0, |s| s == k - 1);
        let (second, payload_1) = block(k, 30, 1, |s| s == k + SYMBOL);
        let (clean, payload_2) = block(k, 30, 2, none);
        let (lossy, payload_3) = block(k, 30, 3, |s| s == 3 || s == k - 1);
        let receiver = receiver(k);
        assert_eq!(
            run(&receiver, vec![first, second, clean, lossy], false),
            [payload_0, payload_1, payload_2, payload_3]
                .map(|payload| Got::Payload(SESSION, payload))
        );
    }

    #[test]
    fn blocks_without_a_proof_are_lost_when_the_link_goes_idle() {
        let k = 13;
        let (packets, _) = block(k, 30, 0, |s| s == k - 1);
        assert_eq!(run(&receiver(k), vec![packets], true), [Got::Lost(SESSION)]);
    }

    #[test]
    fn a_lost_block_keeps_its_place_among_those_held() {
        let k = 13;
        let (first, a) = block(k, 30, 0, |s| s == k - 1);
        // Cannot be decoded.
        let (lost, _) = block(k, 0, 1, |s| s < 4);
        let blocks = [first, lost]
            .into_iter()
            .chain((2..=WINDOW_WIDTH + 1).map(|id| block(k, 0, id, none).0))
            .collect();
        let got = run(&receiver(k), blocks, false);
        assert_eq!(got[0], Got::Payload(SESSION, a));
        assert_eq!(got[1], Got::Lost(SESSION));
        assert!(matches!(got[2], Got::Payload(..)));
    }

    #[test]
    fn the_smallest_blocks_are_proved_too() {
        for k in 1..5 {
            let (packets, payload) = block(k, 0, 0, none);
            assert_eq!(
                run(&receiver(k), vec![packets], false),
                [Got::Payload(SESSION, payload)],
                "{k}"
            );
        }
    }

    /// A packet that no sender with blocks of `k` symbols sends for block `id`.
    fn foreign_packet(k: u32, id: u8) -> raptorq::EncodingPacket {
        raptorq::EncodingPacket::new(raptorq::PayloadId::new(id, k), vec![0; SYMBOL as usize])
    }

    #[test]
    fn a_foreign_packet_in_a_proved_session_costs_its_own_block_only() {
        let k = 13;
        let (clean, payload_0) = block(k, 30, 0, none);
        // For a block already handled: it is discarded, and shows nothing.
        let (mut next, payload_1) = block(k, 30, 1, none);
        next.push(foreign_packet(k, 0));
        let (mut hit, _) = block(k, 30, 2, none);
        hit.insert(0, foreign_packet(k, 2));
        let (lossy, payload_3) = block(k, 30, 3, |s| s == k - 1);
        assert_eq!(
            run(&receiver(k), vec![clean, next, hit, lossy], false),
            [
                Got::Payload(SESSION, payload_0),
                Got::Payload(SESSION, payload_1),
                Got::Lost(SESSION),
                Got::Payload(SESSION, payload_3)
            ]
        );
    }

    #[test]
    fn a_foreign_packet_in_an_unproved_session_costs_the_blocks_held_so_far() {
        let k = 13;
        let (held, _) = block(k, 30, 0, |s| s == k - 1);
        // It would prove the block size without the foreign packet, which comes last.
        let (mut hit, _) = block(k, 30, 1, none);
        hit.truncate(k as usize + 1);
        hit.push(foreign_packet(k, 1));
        let (lossy, payload_2) = block(k, 30, 2, |s| s == k - 1);
        let (clean, payload_3) = block(k, 30, 3, none);
        assert_eq!(
            run(&receiver(k), vec![held, hit, lossy, clean], false),
            [
                Got::Lost(SESSION),
                Got::Payload(SESSION, payload_2),
                Got::Payload(SESSION, payload_3)
            ]
        );
    }

    /// Longer runs of senders with another block size, some packets of which show it.
    #[test]
    fn another_block_size_is_never_delivered_in_a_long_run() {
        let mut random = random();
        for (k, t) in [(13, 14), (14, 13), (13, 26), (26, 13), (2, 1), (1, 2)] {
            let blocks = (0..200)
                .map(|id| {
                    let kept = 60 + random(40);
                    block(t, 60, id, |_| random(100) >= kept).0
                })
                .collect();
            let got = run(&receiver(k), blocks, true);
            assert!(got.contains(&Got::Lost(SESSION)), "K {k}, sender {t}");
            assert!(
                got.iter().all(|got| *got == Got::Lost(SESSION)),
                "delivered: K {k}, sender {t}"
            );
        }
    }

    #[test]
    fn blocks_held_are_few_and_the_loss_of_too_many_does_not_stop_later_ones() {
        let k = 13;
        let count = 20;
        let unproved = (0..count).map(|id| block(k, 30, id, |s| s == k - 1));
        let (clean, last) = block(k, 30, count, none);
        let (packets, mut payloads): (Vec<_>, Vec<_>) = unproved.unzip();
        payloads.push(last);
        let got = run(
            &receiver(k),
            packets.into_iter().chain([clean]).collect(),
            false,
        );
        // The first 16 are lost together, the others wait for the proof.
        assert_eq!(got[0], Got::Lost(SESSION));
        let kept = payloads.split_off(16);
        assert_eq!(
            got[1..],
            kept.into_iter()
                .map(|payload| Got::Payload(SESSION, payload))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn blocks_held_are_lost_when_the_session_changes() {
        let k = 13;
        let receiver = receiver(k);
        let (to_reblock, for_reblock) = crossbeam_channel::unbounded();
        let send = |session, packets| {
            to_reblock.send(Message::NewSession(session)).unwrap();
            for message in message(packets) {
                to_reblock.send(message).unwrap();
            }
        };
        send(SESSION, block(k, 30, 0, |s| s == k - 1).0);
        let (clean, payload) = block(k, 30, 9, none);
        send(SESSION + 1, clean);
        drop(to_reblock);
        assert!(start(&receiver, &for_reblock).is_err());
        assert_eq!(
            got(&receiver),
            [
                Got::Session(SESSION),
                Got::Lost(SESSION),
                Got::Session(SESSION + 1),
                Got::Payload(SESSION + 1, payload)
            ]
        );
    }

    /// Two ports: what one of them learns about the session holds for the other.
    #[test]
    fn a_proof_on_one_port_delivers_what_another_port_holds() {
        let k = 13;
        let receiver = receiver(k);
        let (clean, a) = block(k, 30, 0, none);
        assert_eq!(
            run(&receiver, vec![clean], false),
            [Got::Payload(SESSION, a)]
        );
        let (lossy, b) = block(k, 30, 0, |s| s == k - 1);
        assert_eq!(
            run(&receiver, vec![lossy], false),
            [Got::Payload(SESSION, b)]
        );
    }

    /// Any two block sizes, with random loss that often takes every packet that shows the
    /// difference: never wrong data, and with the same size and one clean block all of it.
    #[test]
    fn no_pair_of_block_sizes_gives_wrong_data() {
        let mut random = random();
        let mut delivered = 0;
        for k in 1..=24 {
            for t in 1..=24 {
                let receiver = receiver(k);
                let hide = random(4) != 0;
                // Fits in a block of either, so that the receiver finds it valid.
                let size = k.min(t) * SYMBOL - HEADER;
                let mut sent = Vec::new();
                let mut blocks = Vec::new();
                for id in 0..4 {
                    let gap = k..k + SYMBOL;
                    let lost = (0..random(4))
                        .map(|_| u32::try_from(random(u64::from(t) + 6)).unwrap())
                        // Past the source symbols, one of the repair symbols.
                        .map(|s| if s < t { s } else { s + SYMBOL })
                        .collect::<HashSet<_>>();
                    let clean = id == 3;
                    let (packets, payload) = sized_block(size, t, 40, id, |s| {
                        (hide && gap.contains(&s)) || (!clean && lost.contains(&s))
                    });
                    blocks.push(packets);
                    sent.push(Got::Payload(SESSION, payload));
                }
                let got = run(&receiver, blocks, false);
                for got in &got {
                    if matches!(got, Got::Payload(..)) {
                        assert!(
                            sent.contains(got),
                            "wrong data: K {k}, sender {t}, hidden {hide}"
                        );
                        delivered += 1;
                    }
                }
            }
        }
        // The healthy pairs show that the test is not empty.
        assert!(delivered >= 24, "{delivered}");
    }
}
