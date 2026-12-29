//! Worker that actually receives packets from the UDP diode link

use crate::{ClientLifecycle, reblock, socket};
use lidi_protocol as protocol;
use std::{
    io,
    net::{self, ToSocketAddrs},
    sync, time,
};

// Counts datagrams that do not have this configuration's size, which are dropped, and warns
// about them at most once per second. Only those datagrams take the lock.
#[derive(Default)]
pub struct Malformed {
    unreported: u64,
    last_warning: Option<time::Instant>,
}

impl Malformed {
    const WARNING_INTERVAL: time::Duration = time::Duration::from_secs(1);

    fn record(malformed: &sync::Mutex<Self>, count: u64, last_len: usize, expected: usize) {
        #[cfg(feature = "prometheus")]
        metrics::counter!("lidi_receive_packets_malformed").increment(count);

        // Nothing can panic while the lock is held, and the counts stay usable if it did.
        let mut malformed = malformed
            .lock()
            .unwrap_or_else(sync::PoisonError::into_inner);
        malformed.unreported += count;
        if malformed
            .last_warning
            .is_none_or(|at| at.elapsed() >= Self::WARNING_INTERVAL)
        {
            log::warn!(
                "dropped {} malformed datagram(s), the last one of {last_len} bytes instead of {expected}",
                malformed.unreported
            );
            malformed.unreported = 0;
            malformed.last_warning = Some(time::Instant::now());
        }
    }
}

// Pops a drained batch sent back by reblock, falling back to a fresh, empty `Vec` if none is
// available yet (e.g. at start-up), mirroring lidi-send's block_recycler.
#[cfg(feature = "receive-mmsg")]
fn take_recycled<Lifecycle>(receiver: &crate::Receiver<Lifecycle>) -> Vec<raptorq::EncodingPacket>
where
    Lifecycle: ClientLifecycle,
{
    receiver
        .packet_vec_recycler
        .steal()
        .success()
        .unwrap_or_default()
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
        let Some((datagram_session_id, packet)) = receiver.raptorq.parse_datagram(datagram) else {
            nb_malformed += 1;
            malformed_len = datagram.len();
            return None;
        };
        (datagram_session_id == *batch_session_id.get_or_insert(datagram_session_id))
            .then_some(packet)
    }));

    if 0 < nb_malformed {
        Malformed::record(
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

    let mut udp = socket::Receive::new(socket, receiver.config.mtu, receiver.config.mode)?;

    loop {
        match udp.recv()? {
            #[cfg(any(feature = "receive-native", feature = "receive-msg"))]
            socket::ReceiveDatagrams::Single(datagram) => {
                #[cfg(feature = "prometheus")]
                metrics::counter!("lidi_receive_udp_packets").increment(1);

                let Some((datagram_session_id, packet)) = receiver.raptorq.parse_datagram(datagram)
                else {
                    Malformed::record(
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

                let (batch_session_id, packets) = parse_batch(receiver, &udp, nb_msg);

                // Reblock expects at least one packet in a batch.
                let Some(batch_session_id) = batch_session_id else {
                    receiver.packet_vec_recycler.push(packets);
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
}
