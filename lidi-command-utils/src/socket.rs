use std::{io, mem, net, time};
#[cfg(unix)]
use std::{os::unix::net::UnixStream, path, pin, ptr};

#[cfg(not(target_os = "freebsd"))]
type TypeConstMmsgBatchSize = u32;
#[cfg(target_os = "freebsd")]
type TypeConstMmsgBatchSize = usize;

pub const MAX_MMSG_BATCH_SIZE: TypeConstMmsgBatchSize = 1024;

#[cfg(unix)]
pub fn convert_address(
    dest: net::SocketAddr,
) -> Result<(pin::Pin<Box<libc::sockaddr>>, usize), io::Error> {
    let (dest, dest_len) = match dest {
        net::SocketAddr::V4(addr4) => {
            let addr = libc::sockaddr_in {
                sin_family: libc::sa_family_t::try_from(libc::AF_INET).map_err(|e| {
                    io::Error::new(io::ErrorKind::InvalidData, format!("libc::AF_INET: {e}"))
                })?,
                sin_addr: libc::in_addr {
                    s_addr: u32::from_le_bytes(addr4.ip().octets()),
                },
                sin_port: addr4.port().to_be(),
                sin_zero: [0; 8],
                #[cfg(target_os = "freebsd")]
                sin_len: 0,
            };
            let addr = Box::new(addr);
            (
                unsafe {
                    mem::transmute::<
                        std::boxed::Box<libc::sockaddr_in>,
                        std::boxed::Box<libc::sockaddr>,
                    >(addr)
                },
                mem::size_of::<libc::sockaddr_in>(),
            )
        }
        net::SocketAddr::V6(addr6) => {
            let addr = libc::sockaddr_in6 {
                sin6_family: libc::sa_family_t::try_from(libc::AF_INET6).map_err(|e| {
                    io::Error::new(io::ErrorKind::InvalidData, format!("libc::AF_INET6: {e}"))
                })?,
                sin6_port: addr6.port().to_be(),
                sin6_flowinfo: addr6.flowinfo(),
                sin6_addr: libc::in6_addr {
                    s6_addr: addr6.ip().octets(),
                },
                sin6_scope_id: addr6.scope_id(),
                #[cfg(target_os = "freebsd")]
                sin6_len: 0,
            };
            let addr = Box::new(addr);
            (
                unsafe {
                    mem::transmute::<
                        std::boxed::Box<libc::sockaddr_in6>,
                        std::boxed::Box<libc::sockaddr>,
                    >(addr)
                },
                mem::size_of::<libc::sockaddr_in6>(),
            )
        }
    };

    Ok((pin::Pin::new(dest), dest_len))
}

// Windows' `SOL_SOCKET`/`SO_SNDBUF`/`SO_RCVBUF` and `WSAGetLastError` aren't exposed by the
// `libc` crate for this target (only the `getsockopt`/`setsockopt` prototypes are), so they're
// declared here instead of pulling in a socket-abstraction crate for four constants and one
// error accessor.
#[cfg(windows)]
mod windows_sys {
    pub const SOL_SOCKET: i32 = 0xffff;
    pub const SO_SNDBUF: i32 = 0x1001;
    pub const SO_RCVBUF: i32 = 0x1002;

    unsafe extern "system" {
        #[link_name = "WSAGetLastError"]
        pub fn wsa_get_last_error() -> i32;
    }
}

#[cfg(unix)]
use libc::{SO_RCVBUF, SO_SNDBUF};
#[cfg(windows)]
use windows_sys::{SO_RCVBUF, SO_SNDBUF};

#[cfg(unix)]
fn raw_socket(socket: &net::UdpSocket) -> libc::c_int {
    use std::os::fd::AsRawFd;
    socket.as_raw_fd()
}

#[cfg(windows)]
fn raw_socket(socket: &net::UdpSocket) -> libc::SOCKET {
    use std::os::windows::io::AsRawSocket;
    socket.as_raw_socket() as libc::SOCKET
}

#[cfg(all(unix, not(target_os = "freebsd")))]
fn last_errno() -> i32 {
    unsafe { *libc::__errno_location() }
}
#[cfg(target_os = "freebsd")]
fn last_errno() -> i32 {
    unsafe { *libc::__error() }
}

fn getsockopt_buffer_size(
    socket: &net::UdpSocket,
    option_name: libc::c_int,
) -> Result<i32, io::Error> {
    let fd = raw_socket(socket);
    let mut sz = 0i32;

    #[cfg(unix)]
    let res = unsafe {
        let mut len = libc::socklen_t::try_from(mem::size_of::<libc::c_int>())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("len: {e}")))?;
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            option_name,
            ptr::addr_of_mut!(sz).cast::<libc::c_void>(),
            &raw mut len,
        )
    };
    #[cfg(windows)]
    let res = unsafe {
        let mut len = libc::c_int::try_from(mem::size_of::<libc::c_int>())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("len: {e}")))?;
        libc::getsockopt(
            fd,
            windows_sys::SOL_SOCKET,
            option_name,
            (&raw mut sz).cast::<libc::c_char>(),
            &raw mut len,
        )
    };

    if res == 0 {
        Ok(sz)
    } else {
        #[cfg(unix)]
        let code = last_errno();
        #[cfg(windows)]
        let code = unsafe { windows_sys::wsa_get_last_error() };
        Err(io::Error::other(format!(
            "getsockopt returned {res}, error code == {code}",
        )))
    }
}

fn setsockopt_buffer_size(
    socket: &net::UdpSocket,
    size: i32,
    option_name: libc::c_int,
) -> Result<(), io::Error> {
    let fd = raw_socket(socket);

    #[cfg(unix)]
    let res = unsafe {
        let len = libc::socklen_t::try_from(mem::size_of::<libc::c_int>())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("len: {e}")))?;
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            option_name,
            ptr::addr_of!(size).cast::<libc::c_void>(),
            len,
        )
    };
    #[cfg(windows)]
    let res = unsafe {
        let len = libc::c_int::try_from(mem::size_of::<libc::c_int>())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("len: {e}")))?;
        libc::setsockopt(
            fd,
            windows_sys::SOL_SOCKET,
            option_name,
            (&raw const size).cast::<libc::c_char>(),
            len,
        )
    };

    if res == 0 {
        Ok(())
    } else {
        #[cfg(unix)]
        let code = last_errno();
        #[cfg(windows)]
        let code = unsafe { windows_sys::wsa_get_last_error() };
        Err(io::Error::other(format!(
            "setsockopt returned {res}, error code == {code}",
        )))
    }
}

/// Reads the socket's send buffer size (`SO_SNDBUF`).
///
/// # Errors
///
/// Will return `Err` if the underlying `getsockopt` call fails.
pub fn get_send_buffer_size(socket: &net::UdpSocket) -> Result<i32, io::Error> {
    getsockopt_buffer_size(socket, SO_SNDBUF)
}

/// Sets the socket's send buffer size (`SO_SNDBUF`).
///
/// # Errors
///
/// Will return `Err` if the underlying `setsockopt` call fails.
pub fn set_send_buffer_size(socket: &net::UdpSocket, size: i32) -> Result<(), io::Error> {
    setsockopt_buffer_size(socket, size, SO_SNDBUF)
}

/// Reads the socket's receive buffer size (`SO_RCVBUF`).
///
/// # Errors
///
/// Will return `Err` if the underlying `getsockopt` call fails.
pub fn get_recv_buffer_size(socket: &net::UdpSocket) -> Result<i32, io::Error> {
    getsockopt_buffer_size(socket, SO_RCVBUF)
}

/// Sets the socket's receive buffer size (`SO_RCVBUF`).
///
/// # Errors
///
/// Will return `Err` if the underlying `setsockopt` call fails.
pub fn set_recv_buffer_size(socket: &net::UdpSocket, size: i32) -> Result<(), io::Error> {
    setsockopt_buffer_size(socket, size, SO_RCVBUF)
}

/// Chooses how closing `socket` ends the connection, also when the process dies.
///
/// With a reset when `enabled`, so that the peer cannot take what it received for the whole
/// stream, else normally (the default).
///
/// # Errors
///
/// Will return `Err` if the underlying `setsockopt` call fails.
#[cfg(unix)]
pub fn set_reset_on_close(socket: &net::TcpStream, enabled: bool) -> Result<(), io::Error> {
    use std::os::fd::AsRawFd;

    // std's `set_linger` is unstable. A linger time of zero is what makes `close` reset.
    let linger = libc::linger {
        l_onoff: libc::c_int::from(enabled),
        l_linger: 0,
    };
    let len = libc::socklen_t::try_from(mem::size_of::<libc::linger>())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("len: {e}")))?;
    // SAFETY: the descriptor is open for as long as `socket` is borrowed, and the pointer and
    // length describe `linger`, which `setsockopt` only reads.
    let res = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_LINGER,
            ptr::addr_of!(linger).cast::<libc::c_void>(),
            len,
        )
    };

    if res == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Does nothing on platforms other than Unix.
#[cfg(not(unix))]
pub const fn set_reset_on_close(_socket: &net::TcpStream, _enabled: bool) -> Result<(), io::Error> {
    Ok(())
}

/// Reads and discards what `socket` has already received.
///
/// Does not wait for more, and leaves the socket non-blocking. To be used before closing:
/// closing a socket with unread data resets the connection, which discards what the peer has
/// not read yet.
///
/// Stops after 1 MiB, so that a peer which keeps sending cannot hold the caller.
///
/// # Errors
///
/// Will return `Err` if the socket cannot be made non-blocking or read.
pub fn discard_received(mut socket: &net::TcpStream) -> Result<(), io::Error> {
    socket.set_nonblocking(true)?;

    let mut buffer = [0; 4096];
    let mut left: usize = 1 << 20;
    while left > 0 {
        match io::Read::read(&mut socket, &mut buffer) {
            Ok(0) => break,
            Ok(read) => left = left.saturating_sub(read),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => (),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn not_accepted(limit: time::Duration) -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        format!(
            "the consumer did not accept the connection for {} seconds",
            limit.as_secs()
        ),
    )
}

/// Connects to `address`, waiting for at most `limit`, if there is one.
///
/// # Errors
///
/// Will return `Err` if the connection fails or takes longer than `limit`, or if `limit` is
/// zero.
pub fn connect_tcp(
    address: &net::SocketAddr,
    limit: Option<time::Duration>,
) -> Result<net::TcpStream, io::Error> {
    let Some(limit) = limit else {
        return net::TcpStream::connect(address);
    };
    net::TcpStream::connect_timeout(address, limit).map_err(|e| {
        if e.kind() == io::ErrorKind::TimedOut {
            not_accepted(limit)
        } else {
            e
        }
    })
}

/// Connects to the Unix socket at `path`, waiting for at most `limit`, if there is one, while
/// the backlog of its listener is full. The socket keeps `limit` as its write timeout.
///
/// # Errors
///
/// Will return `Err` if the connection fails or takes longer than `limit`, or if `limit` is
/// zero.
#[cfg(unix)]
pub fn connect_unix(
    path: &path::Path,
    limit: Option<time::Duration>,
) -> Result<UnixStream, io::Error> {
    use std::os::{
        fd::{AsRawFd, FromRawFd},
        unix::ffi::OsStrExt,
    };

    let Some(limit) = limit else {
        return UnixStream::connect(path);
    };

    // SAFETY: all fields of `sockaddr_un` are integers, for which zero is valid.
    let mut address = unsafe { mem::zeroed::<libc::sockaddr_un>() };
    address.sun_family = libc::sa_family_t::try_from(libc::AF_UNIX)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("AF_UNIX: {e}")))?;
    let name = path.as_os_str().as_bytes();
    // A zero byte has to follow the name, and none may be in it.
    if name.is_empty() || name.len() >= address.sun_path.len() || name.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid Unix socket path {}", path.display()),
        ));
    }
    // SAFETY: the name fits in `sun_path`, as just checked, and the two do not overlap.
    unsafe {
        ptr::copy_nonoverlapping(
            name.as_ptr(),
            address.sun_path.as_mut_ptr().cast::<u8>(),
            name.len(),
        );
    }
    let address_len = libc::socklen_t::try_from(mem::size_of::<libc::sockaddr_un>())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("len: {e}")))?;

    // SAFETY: takes no pointer.
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` was just opened, and nothing else owns it.
    let stream = unsafe { UnixStream::from_raw_fd(fd) };
    // Linux applies it to `connect` too, which std cannot limit on a Unix socket.
    stream.set_write_timeout(Some(limit))?;

    // SAFETY: the descriptor is open, and the pointer and length describe `address`, which
    // `connect` only reads.
    let res = unsafe {
        libc::connect(
            stream.as_raw_fd(),
            ptr::addr_of!(address).cast::<libc::sockaddr>(),
            address_len,
        )
    };
    if res == 0 {
        return Ok(stream);
    }
    let error = io::Error::last_os_error();
    Err(if error.kind() == io::ErrorKind::WouldBlock {
        not_accepted(limit)
    } else {
        error
    })
}

/// Waits until `socket` can be read, or written to if `write`, for at most `limit`. Returns
/// whether it can, which may be wrong if a signal ended the wait.
///
/// # Errors
///
/// Will return `Err` if the underlying `poll` call fails.
#[cfg(unix)]
pub fn wait_ready(
    socket: &net::TcpStream,
    write: bool,
    limit: time::Duration,
) -> Result<bool, io::Error> {
    use std::os::fd::AsRawFd;

    let mut poll = libc::pollfd {
        fd: socket.as_raw_fd(),
        events: if write { libc::POLLOUT } else { libc::POLLIN },
        revents: 0,
    };
    // Rounded up, so that a short rest is not a busy loop.
    let timeout =
        libc::c_int::try_from(limit.as_millis().saturating_add(1)).unwrap_or(libc::c_int::MAX);
    // SAFETY: the pointer is to one `pollfd`, as the count says, and its descriptor is open.
    let res = unsafe { libc::poll(&raw mut poll, 1, timeout) };
    if res < 0 {
        let error = io::Error::last_os_error();
        return if error.kind() == io::ErrorKind::Interrupted {
            Ok(true)
        } else {
            Err(error)
        };
    }
    Ok(0 < res)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    const LIMIT: time::Duration = time::Duration::from_secs(1);

    #[test]
    fn unix_connection_is_limited_while_the_backlog_is_full() {
        let path = std::env::temp_dir().join(format!("lidi-connect-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();

        // Until one has to wait: how many fit depends on the system.
        let mut waiting = Vec::new();
        let error = loop {
            let started = time::Instant::now();
            match connect_unix(&path, Some(LIMIT)) {
                Ok(stream) => waiting.push(stream),
                Err(e) => {
                    assert!(started.elapsed() >= LIMIT);
                    break e;
                }
            }
        };
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(error.to_string().contains("did not accept"), "{error}");

        listener.accept().unwrap();
        let connected = connect_unix(&path, Some(LIMIT));
        std::fs::remove_file(&path).unwrap();
        assert!(connected.is_ok());
    }

    #[test]
    fn unix_socket_that_is_not_there_is_not_waited_for() {
        let error = connect_unix(path::Path::new("/nonexistent/socket"), Some(LIMIT)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        let too_long = "x".repeat(200);
        let error = connect_unix(path::Path::new(&too_long), Some(LIMIT)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    }
}
