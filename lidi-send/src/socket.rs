use lidi_command_utils::{config, socket};
use std::{io, net};
#[cfg(any(feature = "send-msg", feature = "send-mmsg"))]
use std::{mem, os::fd::AsRawFd, pin};

#[cfg(all(feature = "send-mmsg", not(target_os = "freebsd")))]
type SendMmsgLenType = u32;
#[cfg(all(feature = "send-mmsg", target_os = "freebsd"))]
type SendMmsgLenType = usize;

pub fn get_socket_send_buffer_size(socket: &net::UdpSocket) -> Result<i32, io::Error> {
    socket::get_send_buffer_size(socket)
}

pub fn set_socket_send_buffer_size(socket: &net::UdpSocket, size: i32) -> Result<(), io::Error> {
    socket::set_send_buffer_size(socket, size)
}

/// What became of a batch of datagrams.
pub struct Sent {
    /// Datagrams the kernel took.
    pub datagrams: usize,
    /// The last error, when not all of them were sent.
    pub error: Option<io::Error>,
}

impl Sent {
    // Counts the outcome of sending one datagram of `len` bytes.
    #[cfg(any(feature = "send-native", feature = "send-msg"))]
    fn count(&mut self, len: usize, result: Result<usize, io::Error>) {
        match result {
            Ok(sent) if sent == len => self.datagrams += 1,
            Ok(sent) => {
                self.error = Some(io::Error::other(format!("sent {sent} of {len} bytes")));
            }
            Err(e) => self.error = Some(e),
        }
    }
}

pub enum Send {
    #[cfg(feature = "send-native")]
    Native {
        socket: net::UdpSocket,
        dest: net::SocketAddr,
    },
    #[cfg(feature = "send-msg")]
    Msg {
        socket: net::UdpSocket,
        _dest: pin::Pin<Box<libc::sockaddr>>,
        msghdr: libc::msghdr,
        iovec: pin::Pin<Box<libc::iovec>>,
    },
    #[cfg(feature = "send-mmsg")]
    Mmsg {
        socket: net::UdpSocket,
        _dest: pin::Pin<Box<libc::sockaddr>>,
        mmsghdr: Vec<libc::mmsghdr>,
        iovecs: pin::Pin<Vec<libc::iovec>>,
    },
}

impl Send {
    pub fn new(
        socket: net::UdpSocket,
        dest: net::SocketAddr,
        mode: config::Mode,
    ) -> Result<Self, io::Error> {
        match mode {
            config::Mode::Native => {
                #[cfg(not(feature = "send-native"))]
                {
                    Err(io::Error::new(io::ErrorKind::Unsupported, "send-native"))
                }
                #[cfg(feature = "send-native")]
                {
                    Ok(Self::Native { socket, dest })
                }
            }
            config::Mode::Msg => {
                #[cfg(not(feature = "send-msg"))]
                {
                    Err(io::Error::new(io::ErrorKind::Unsupported, "send-msg"))
                }
                #[cfg(feature = "send-msg")]
                {
                    let (mut dest, dest_len) = socket::convert_address(dest)?;
                    let raw_dest = (&raw mut *dest).cast::<libc::sockaddr>();
                    let dest_len = u32::try_from(dest_len).map_err(|e| {
                        io::Error::new(io::ErrorKind::InvalidData, format!("dest_len: {e}"))
                    })?;

                    let iovec = unsafe { mem::zeroed::<libc::iovec>() };
                    let mut iovec = pin::Pin::new(Box::new(iovec));

                    let mut msghdr = unsafe { mem::zeroed::<libc::msghdr>() };

                    msghdr.msg_name = raw_dest.cast::<libc::c_void>();
                    msghdr.msg_namelen = dest_len;
                    msghdr.msg_iov = &raw mut *iovec;
                    msghdr.msg_iovlen = 1;

                    Ok(Self::Msg {
                        socket,
                        _dest: dest,
                        msghdr,
                        iovec,
                    })
                }
            }
            config::Mode::Mmsg => {
                #[cfg(not(feature = "send-mmsg"))]
                {
                    Err(io::Error::new(io::ErrorKind::Unsupported, "send-native"))
                }
                #[cfg(feature = "send-mmsg")]
                {
                    let (mut dest, dest_len) = socket::convert_address(dest)?;
                    let raw_dest = (&raw mut *dest).cast::<libc::sockaddr>();
                    let dest_len = u32::try_from(dest_len).map_err(|e| {
                        io::Error::new(io::ErrorKind::InvalidData, format!("dest_len: {e}"))
                    })?;

                    let iovecs = vec![
                        unsafe { mem::zeroed::<libc::iovec>() };
                        socket::MAX_MMSG_BATCH_SIZE as usize
                    ];
                    let mut iovecs = pin::Pin::new(iovecs);

                    let mut mmsghdr = vec![
                        unsafe { mem::zeroed::<libc::mmsghdr>() };
                        socket::MAX_MMSG_BATCH_SIZE as usize
                    ];

                    for i in 0..socket::MAX_MMSG_BATCH_SIZE as usize {
                        mmsghdr[i].msg_hdr.msg_name = raw_dest.cast::<libc::c_void>();
                        mmsghdr[i].msg_hdr.msg_namelen = dest_len;
                        mmsghdr[i].msg_hdr.msg_iov = &raw mut iovecs[i];
                        mmsghdr[i].msg_hdr.msg_iovlen = 1;
                    }

                    Ok(Self::Mmsg {
                        socket,
                        _dest: dest,
                        mmsghdr,
                        iovecs,
                    })
                }
            }
        }
    }

    /// Tries every datagram and leaves out those that cannot be sent: on a one-way link the
    /// repair packets can make up for one lost datagram, not for the rest of a block.
    ///
    /// Each is tried once, except with `sendmmsg` after a short count: Linux then reports only
    /// how many went, and the error only on the next call, which starts with the datagram that
    /// stopped the first one, and which may well succeed. [`Sent`] tells how many datagrams went
    /// in the end, and the last error if that is not all of them.
    pub fn send(&mut self, datagrams: &mut [&mut [u8]]) -> Sent {
        let mut sent = Sent {
            datagrams: 0,
            error: None,
        };

        match self {
            #[cfg(feature = "send-native")]
            Self::Native { socket, dest } => {
                for datagram in datagrams {
                    let result = socket.send_to(datagram, *dest);
                    sent.count(datagram.len(), result);
                }
            }
            #[cfg(feature = "send-msg")]
            Self::Msg {
                socket,
                msghdr,
                iovec,
                ..
            } => {
                for datagram in datagrams {
                    let len = datagram.len();

                    iovec.iov_base = datagram.as_mut_ptr().cast();
                    iovec.iov_len = len;

                    let result = unsafe { libc::sendmsg(socket.as_raw_fd(), msghdr, 0) };
                    // Negative on failure, and then `errno` says why.
                    let result = usize::try_from(result).map_err(|_| io::Error::last_os_error());
                    sent.count(len, result);
                }
            }
            #[cfg(feature = "send-mmsg")]
            Self::Mmsg {
                socket,
                mmsghdr,
                iovecs,
                ..
            } => {
                for datagrams in datagrams.chunks_mut(socket::MAX_MMSG_BATCH_SIZE as usize) {
                    let to_send = datagrams.len();

                    for (i, datagram) in datagrams.iter_mut().enumerate() {
                        iovecs[i].iov_base = datagram.as_mut_ptr().cast::<libc::c_void>();
                        iovecs[i].iov_len = datagram.len();
                    }

                    // `sendmmsg` stops at a datagram that fails. It reports how many went before
                    // it, or, when it was the first, the error: then only that one is left out.
                    let mut done = 0;
                    while done < to_send {
                        let left = &mut mmsghdr[done..to_send];
                        // At most `MAX_MMSG_BATCH_SIZE`, which fits every length type.
                        #[allow(clippy::cast_possible_truncation)]
                        let result = unsafe {
                            libc::sendmmsg(
                                socket.as_raw_fd(),
                                left.as_mut_ptr(),
                                left.len() as SendMmsgLenType,
                                0,
                            ) as isize
                        };

                        match usize::try_from(result) {
                            Ok(accepted) if 0 < accepted => {
                                sent.datagrams += accepted;
                                done += accepted;
                            }
                            _ => {
                                sent.error = Some(io::Error::last_os_error());
                                done += 1;
                            }
                        }
                    }
                }
            }
        }

        sent
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time;

    // One byte more than the largest UDP payload over IPv4: sending it fails with `EMSGSIZE`.
    const TOO_LARGE: usize = 65_508;

    fn payload(index: usize, too_large: bool) -> Vec<u8> {
        let mut payload = vec![0; if too_large { TOO_LARGE } else { 64 }];
        payload[..size_of::<usize>()].copy_from_slice(&index.to_le_bytes());
        payload
    }

    // Sends `count` numbered datagrams over the loopback, those listed in `failing` too large
    // to be sent, and checks that all the others arrive and are counted.
    fn check(mode: config::Mode, count: usize, failing: &[usize]) {
        let receiver = net::UdpSocket::bind("127.0.0.1:0").unwrap();
        receiver
            .set_read_timeout(Some(time::Duration::from_millis(500)))
            .unwrap();
        let socket = net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut udp = Send::new(socket, receiver.local_addr().unwrap(), mode).unwrap();

        let mut payloads = (0..count)
            .map(|i| payload(i, failing.contains(&i)))
            .collect::<Vec<_>>();
        let mut datagrams = payloads
            .iter_mut()
            .map(Vec::as_mut_slice)
            .collect::<Vec<_>>();

        let sent = udp.send(&mut datagrams);

        let expected = (0..count)
            .filter(|i| !failing.contains(i))
            .collect::<Vec<_>>();
        let mut buffer = [0; 128];
        let mut arrived = Vec::new();
        while let Ok(length) = receiver.recv(&mut buffer) {
            assert_eq!(length, 64);
            let mut index = [0; size_of::<usize>()];
            index.copy_from_slice(&buffer[..size_of::<usize>()]);
            arrived.push(usize::from_le_bytes(index));
        }
        let case = format!("{mode}: {} of {count} datagrams failing", failing.len());
        assert_eq!(arrived, expected, "{case}");
        assert_eq!(sent.datagrams, expected.len(), "{case}");
        assert_eq!(
            sent.error.and_then(|e| e.raw_os_error()),
            (!failing.is_empty()).then_some(libc::EMSGSIZE),
            "{case}"
        );
    }

    fn check_mode(mode: config::Mode) {
        check(mode, 8, &[]);
        check(mode, 8, &[3]);
        check(mode, 8, &[0, 7]);
        check(mode, 8, &[2, 3, 4]);
        check(mode, 3, &[0, 1, 2]);
    }

    #[cfg(feature = "send-native")]
    #[test]
    fn native_sends_every_datagram_that_can_be_sent() {
        check_mode(config::Mode::Native);
    }

    #[cfg(feature = "send-msg")]
    #[test]
    fn msg_sends_every_datagram_that_can_be_sent() {
        check_mode(config::Mode::Msg);
    }

    #[cfg(feature = "send-mmsg")]
    #[test]
    fn mmsg_sends_every_datagram_that_can_be_sent() {
        check_mode(config::Mode::Mmsg);
    }

    // More datagrams than one `sendmmsg` call takes: few can be sent, so that none is lost
    // in the receiver's buffer, among them those on both sides of the first call's end.
    #[cfg(feature = "send-mmsg")]
    #[test]
    fn mmsg_carries_on_into_the_next_batch() {
        let batch = socket::MAX_MMSG_BATCH_SIZE as usize;
        let count = batch + 8;
        let sendable = [0, batch - 2, batch, count - 1];
        let failing = (0..count)
            .filter(|i| !sendable.contains(i))
            .collect::<Vec<_>>();
        check(config::Mode::Mmsg, count, &failing);
    }
}
