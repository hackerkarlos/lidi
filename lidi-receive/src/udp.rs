//! Worker that actually receives packets from the UDP diode link

use crate::{ClientLifecycle, reblock, socket, throttle::Throttle};
#[cfg(feature = "prometheus")]
use lidi_command_utils::fork_metrics;
use lidi_protocol as protocol;
#[cfg(feature = "receive-mmsg")]
use std::iter;
use std::{
    io,
    net::{self, ToSocketAddrs},
    sync,
};

// Counts datagrams that do not have this configuration's size, which are dropped, and warns
// about them at most once per second.
fn record_malformed(
    throttle: &sync::Mutex<Throttle>,
    count: u64,
    last_len: usize,
    expected: usize,
) {
    #[cfg(feature = "prometheus")]
    metrics::counter!("lidi_receive_packets_malformed").increment(count);

    if let Some(unreported) = Throttle::add(throttle, count) {
        log::warn!(
            "dropped {unreported} malformed datagram(s), the last one of {last_len} bytes instead of {expected}"
        );
    }
}

// How many drained batches are kept. Only a few are in use while reblock keeps up; those of a
// burst in which it did not are freed.
#[cfg(feature = "receive-mmsg")]
const MAX_RECYCLED: usize = 64;

// Pops a drained batch sent back by reblock, falling back to a fresh, empty `Vec` if none is
// available yet (e.g. at start-up), mirroring lidi-send's block_recycler.
#[cfg(feature = "receive-mmsg")]
fn take_recycled<Lifecycle>(receiver: &crate::Receiver<Lifecycle>) -> Vec<raptorq::EncodingPacket>
where
    Lifecycle: ClientLifecycle,
{
    // `Retry` means that another thread came first, not that none is left.
    iter::repeat_with(|| receiver.packet_vec_recycler.steal())
        .find(|stolen| !stolen.is_retry())
        .and_then(crossbeam_deque::Steal::success)
        .unwrap_or_default()
}

// Gives a drained batch back for the next one.
#[cfg(feature = "receive-mmsg")]
pub fn recycle<Lifecycle>(
    receiver: &crate::Receiver<Lifecycle>,
    packets: Vec<raptorq::EncodingPacket>,
) where
    Lifecycle: ClientLifecycle,
{
    if receiver.packet_vec_recycler.len() < MAX_RECYCLED {
        receiver.packet_vec_recycler.push(packets);
    }
}

// Updates `*session_id` and notifies reblock whenever a datagram's session id doesn't match the
// one currently tracked, which also covers the very first datagram. Every `u16`, 0 included, is
// a session id the sender can draw.
fn track_session(
    session_id: &mut Option<protocol::SessionId>,
    datagram_session_id: protocol::SessionId,
    to_reblock: &crossbeam_channel::Sender<reblock::Message>,
) -> Result<(), crate::Error> {
    if *session_id != Some(datagram_session_id) {
        let new = if session_id.is_some() { "new " } else { "" };
        *session_id = Some(datagram_session_id);
        log::debug!("{new}session is {datagram_session_id:x}");
        to_reblock.send(reblock::Message::NewSession(datagram_session_id))?;
    }
    Ok(())
}

// Parses the datagrams of an mmsg batch. All are assumed to be from the session of the first
// valid one, which is returned with their packets: those of another session are dropped, and so
// are the malformed ones. There is no session when no datagram is valid.
#[cfg(feature = "receive-mmsg")]
fn parse_batch<Lifecycle>(
    receiver: &crate::Receiver<Lifecycle>,
    udp: &socket::Receive,
    nb_msg: usize,
) -> (Option<protocol::SessionId>, Vec<raptorq::EncodingPacket>)
where
    Lifecycle: ClientLifecycle,
{
    let mut batch_session_id = None;
    let mut nb_malformed = 0;
    let mut malformed_len = 0;

    let mut packets = take_recycled(receiver);
    packets.extend((0..nb_msg).filter_map(|i| {
        let datagram = udp.datagram(i);
        let Some(datagram_session_id) = receiver.raptorq.datagram_session_id(datagram) else {
            nb_malformed += 1;
            malformed_len = datagram.len();
            return None;
        };
        // Checked before parsing, which copies the symbol.
        if datagram_session_id != *batch_session_id.get_or_insert(datagram_session_id) {
            return None;
        }
        receiver
            .raptorq
            .parse_datagram(datagram)
            .map(|(_, packet)| packet)
    }));

    if 0 < nb_malformed {
        record_malformed(
            &receiver.malformed,
            nb_malformed,
            malformed_len,
            receiver.raptorq.datagram_size(),
        );
    }

    (batch_session_id, packets)
}

pub fn start<Lifecycle>(
    receiver: &crate::Receiver<Lifecycle>,
    port: u16,
    to_reblock: &crossbeam_channel::Sender<reblock::Message>,
) -> Result<(), crate::Error>
where
    Lifecycle: ClientLifecycle,
{
    let addresses = (receiver.config.from.as_str(), 0)
        .to_socket_addrs()
        .map_err(|e| {
            io::Error::new(
                io::ErrorKind::AddrNotAvailable,
                format!("bad IP or hostname {:?}: {e}", receiver.config.from),
            )
        })?
        .filter(net::SocketAddr::is_ipv4)
        .collect::<Vec<_>>();
    let address = if addresses.len() == 1 {
        addresses[0].ip()
    } else {
        return Err(crate::Error::Io(io::Error::new(
            io::ErrorKind::AddrNotAvailable,
            format!("hostname matches several addresses for UDP source: {addresses:?}"),
        )));
    };

    log::info!(
        "listening for UDP packets at {}:{} with MTU {}",
        address,
        port,
        receiver.config.mtu,
    );

    let socket = net::UdpSocket::bind((address, port))?;
    socket.set_nonblocking(false)?;

    let buffer_size = u32::from(super::reblock::WINDOW_WIDTH)
        * receiver.raptorq.nb_packets()
        * u32::from(receiver.config.mtu);
    let buffer_size = i32::try_from(buffer_size)
        .map_err(|e| crate::Error::Internal(format!("nb_packets: {e}")))?;

    if let Err(e) = socket::set_socket_recv_buffer_size(&socket, buffer_size) {
        log::warn!("failed to set socket recv buffer size: {e}");
    }
    let sock_buffer_size = socket::get_socket_recv_buffer_size(&socket)?;
    log::info!("UDP socket receive buffer size set to {sock_buffer_size}");

    if sock_buffer_size < buffer_size {
        log::warn!(
            "UDP socket recv buffer may be too small ({sock_buffer_size} < {buffer_size}) to achieve optimal performances"
        );
        log::warn!("Please review the kernel parameters using sysctl");
    }

    let mut session_id = None;

    #[cfg(feature = "prometheus")]
    let packets_total = fork_metrics::packets_total(fork_metrics::RECEIVE);

    let mut udp = socket::Receive::new(socket, receiver.config.mtu, receiver.config.mode)?;

    loop {
        match udp.recv()? {
            #[cfg(any(feature = "receive-native", feature = "receive-msg"))]
            socket::ReceiveDatagrams::Single(datagram) => {
                #[cfg(feature = "prometheus")]
                metrics::counter!("lidi_receive_udp_packets").increment(1);
                #[cfg(feature = "prometheus")]
                packets_total.increment(1);

                let Some((datagram_session_id, packet)) = receiver.raptorq.parse_datagram(datagram)
                else {
                    record_malformed(
                        &receiver.malformed,
                        1,
                        datagram.len(),
                        receiver.raptorq.datagram_size(),
                    );
                    continue;
                };

                track_session(&mut session_id, datagram_session_id, to_reblock)?;

                #[cfg(not(feature = "receive-mmsg"))]
                to_reblock.send(reblock::Message::Packet(packet))?;
                #[cfg(feature = "receive-mmsg")]
                {
                    let mut packets = take_recycled(receiver);
                    packets.push(packet);
                    to_reblock.send(reblock::Message::Packets(packets))?;
                }
            }
            #[cfg(feature = "receive-mmsg")]
            socket::ReceiveDatagrams::Multiple(nb_msg, _) => {
                #[cfg(feature = "prometheus")]
                metrics::counter!("lidi_receive_udp_packets").increment(nb_msg as u64);
                #[cfg(feature = "prometheus")]
                packets_total.increment(nb_msg as u64);

                let (batch_session_id, packets) = parse_batch(receiver, &udp, nb_msg);

                // Reblock expects at least one packet in a batch.
                let Some(batch_session_id) = batch_session_id else {
                    recycle(receiver, packets);
                    continue;
                };

                track_session(&mut session_id, batch_session_id, to_reblock)?;

                log::trace!(
                    "UDP recv: sending {} packets to reblock queue",
                    packets.len()
                );
                to_reblock.send(reblock::Message::Packets(packets))?;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "receive-mmsg")]
    use crate::reblock::tests::NoClients;
    #[cfg(feature = "receive-mmsg")]
    use lidi_command_utils::config;
    #[cfg(feature = "receive-mmsg")]
    use std::thread;

    // The sessions reblock is told about when datagrams of `sessions` arrive one by one.
    fn new_sessions(sessions: &[protocol::SessionId]) -> Vec<protocol::SessionId> {
        let (to_reblock, for_reblock) = crossbeam_channel::unbounded();
        let mut session_id = None;
        for &datagram_session_id in sessions {
            let tracked = track_session(&mut session_id, datagram_session_id, &to_reblock);
            assert!(tracked.is_ok());
        }
        for_reblock
            .try_iter()
            .filter_map(|message| {
                let reblock::Message::NewSession(session_id) = message else {
                    return None;
                };
                Some(session_id)
            })
            .collect()
    }

    #[test]
    fn session_0_is_announced_once() {
        assert_eq!(new_sessions(&[0, 0, 0]), [0]);
    }

    #[test]
    fn every_change_of_session_is_announced() {
        assert_eq!(new_sessions(&[7, 7, 0, 0, 7]), [7, 0, 7]);
    }

    #[cfg(feature = "receive-mmsg")]
    fn receiver() -> crate::Receiver<NoClients> {
        let raptorq = protocol::RaptorQ::new(1500, 20_000, 0).unwrap_or_else(|e| panic!("{e}"));
        crate::Receiver::new(&config::ReceiveConfig::default(), raptorq, NoClients)
            .unwrap_or_else(|e| panic!("{e}"))
    }

    /// Else the memory of the largest burst is never given back.
    #[cfg(feature = "receive-mmsg")]
    #[test]
    fn few_vecs_are_kept_after_a_burst() {
        let receiver = receiver();
        for _ in 0..10 * MAX_RECYCLED {
            recycle(&receiver, Vec::with_capacity(1));
        }
        assert_eq!(receiver.packet_vec_recycler.len(), MAX_RECYCLED);
        assert_eq!(take_recycled(&receiver).capacity(), 1);
    }

    /// See the same test of lidi-send. Several ports share the pool.
    #[cfg(feature = "receive-mmsg")]
    #[test]
    fn a_free_vec_is_found_however_many_threads_take_one() {
        const THREADS: usize = 4;
        let receiver = receiver();
        for _ in 0..THREADS {
            receiver.packet_vec_recycler.push(Vec::with_capacity(1));
        }

        let missed = thread::scope(|scope| {
            let threads = (0..THREADS).map(|_| {
                scope.spawn(|| {
                    let mut missed = 0;
                    for _ in 0..100_000 {
                        let packets = take_recycled(&receiver);
                        missed += u32::from(packets.capacity() == 0);
                        receiver.packet_vec_recycler.push(packets);
                    }
                    missed
                })
            });
            let threads = threads.collect::<Vec<_>>();
            threads.into_iter().map(|t| t.join().unwrap()).sum::<u32>()
        });

        assert_eq!(missed, 0);
    }
}
