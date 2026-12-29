use lidi_command_utils::config;
#[cfg(feature = "to-tls")]
use lidi_command_utils::tls;
use lidi_protocol as protocol;
#[cfg(feature = "to-tcp")]
use std::net;
#[cfg(feature = "to-unix")]
use std::os::unix;
use std::{io, process, thread, time};

/// How often within the limit a blocked write is tried again.
const WRITE_ATTEMPTS: u32 = 4;

/// The longest a consumer may accept no byte, if limited: `abort_timeout`, unless that is 0,
/// which sockets refuse as a timeout.
fn consumer_limit(abort_timeout: Option<time::Duration>) -> Option<time::Duration> {
    abort_timeout.filter(|timeout| !timeout.is_zero())
}

/// A consumer that is given up once it has accepted no byte for `limit`, whose socket has a
/// write timeout of a fraction of it.
///
/// A write timeout alone does not show that: a blocked write is only woken once a good part of
/// the send buffer is free, so it times out on a consumer that reads slowly. The next write
/// takes whatever has become free.
struct Bounded<C> {
    client: C,
    limit: time::Duration,
}

impl<C> Bounded<C> {
    fn retry<T>(&mut self, mut operation: impl FnMut(&mut C) -> io::Result<T>) -> io::Result<T> {
        let started = time::Instant::now();
        loop {
            match operation(&mut self.client) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if started.elapsed() >= self.limit {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            format!(
                                "the consumer did not read for {} seconds",
                                self.limit.as_secs()
                            ),
                        ));
                    }
                }
                result => return result,
            }
        }
    }
}

impl<C: lidi_receive::Client> io::Write for Bounded<C> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.retry(|client| client.write(buf))
    }

    fn flush(&mut self) -> io::Result<()> {
        self.retry(io::Write::flush)
    }
}

impl<C: lidi_receive::Client> lidi_receive::Client for Bounded<C> {
    fn reset_on_close(&mut self, enabled: bool) -> io::Result<()> {
        self.client.reset_on_close(enabled)
    }

    fn finish(&mut self) -> io::Result<()> {
        self.retry(lidi_receive::Client::finish)
    }
}

/// `client`, bounded by `limit` if there is one.
#[cfg(any(feature = "to-tcp", feature = "to-tls", feature = "to-unix"))]
fn bounded<C: lidi_receive::Client + 'static>(
    client: C,
    limit: Option<time::Duration>,
    set_write_timeout: impl FnOnce(&C, Option<time::Duration>) -> io::Result<()>,
) -> Result<Box<dyn lidi_receive::Client>, lidi_receive::Error> {
    let Some(limit) = limit else {
        return Ok(Box::new(client));
    };
    set_write_timeout(&client, Some(limit / WRITE_ATTEMPTS))?;
    Ok(Box::new(Bounded { client, limit }))
}

struct Lifecycle {
    #[cfg(feature = "to-tls")]
    tls: lidi_command_utils::tls::ClientContext,
    consumer_limit: Option<time::Duration>,
}

impl lidi_receive::ClientLifecycle for Lifecycle {
    fn start(
        &self,
        endpoint: &lidi_command_utils::config::Endpoint,
        _client_id: protocol::ClientId,
    ) -> Result<Box<dyn lidi_receive::Client>, lidi_receive::Error> {
        match endpoint {
            lidi_command_utils::config::Endpoint::Tcp { address, .. } => {
                #[cfg(not(feature = "to-tcp"))]
                {
                    let _ = address;
                    Err(lidi_receive::Error::Io(std::io::Error::new(
                        std::io::ErrorKind::Unsupported,
                        "TCP endpoint not available (was not enabled at compilation)",
                    )))
                }
                #[cfg(feature = "to-tcp")]
                {
                    let client = net::TcpStream::connect(address)?;
                    bounded(
                        client,
                        self.consumer_limit,
                        net::TcpStream::set_write_timeout,
                    )
                }
            }
            lidi_command_utils::config::Endpoint::Tls { address, .. } => {
                #[cfg(not(feature = "to-tls"))]
                {
                    let _ = address;
                    Err(lidi_receive::Error::Io(std::io::Error::new(
                        std::io::ErrorKind::Unsupported,
                        "TLS endpoint not available (was not enabled at compilation)",
                    )))
                }
                #[cfg(feature = "to-tls")]
                {
                    let client = tls::TcpStream::connect_with_timeout(
                        &self.tls,
                        address,
                        self.consumer_limit,
                    )?;
                    bounded(
                        client,
                        self.consumer_limit,
                        tls::TcpStream::set_write_timeout,
                    )
                }
            }
            lidi_command_utils::config::Endpoint::Unix { path, .. } => {
                #[cfg(not(feature = "to-unix"))]
                {
                    let _ = path;
                    Err(lidi_receive::Error::Io(std::io::Error::new(
                        std::io::ErrorKind::Unsupported,
                        "Unix endpoint not available (was not enabled at compilation)",
                    )))
                }
                #[cfg(feature = "to-unix")]
                {
                    let client = unix::net::UnixStream::connect(path)?;
                    bounded(
                        client,
                        self.consumer_limit,
                        unix::net::UnixStream::set_write_timeout,
                    )
                }
            }
        }
    }

    fn end(
        &self,
        _client: Box<dyn lidi_receive::Client>,
        _ok: bool,
    ) -> Result<(), lidi_receive::Error> {
        Ok(())
    }
}

fn main() {
    let config = match lidi_command_utils::command_arguments(
        lidi_command_utils::Role::Receive,
        false,
        true,
        true,
    ) {
        Ok(config) => config,
        Err(e) => {
            eprintln!("{e}");
            process::exit(1);
        }
    };

    let config = config::ReceiveConfig::from(config);

    log::info!(
        "using {} as global allocator",
        lidi_command_utils::ALLOCATOR_NAME
    );

    // Validate that at least one endpoint is configured
    if config.receive.to().is_empty() {
        log::error!(
            "configuration error: at least one 'to' endpoint must be configured in [receive] section"
        );
        process::exit(1);
    }

    // Validate max_clients is greater than 0
    if config.common.max_clients() == 0 {
        eprintln!("configuration error: max_clients must be greater than 0 (got 0)");
        process::exit(1);
    }

    // Validate MTU minimum (1280 is IPv6 minimum)
    let mtu = config.common.mtu();
    if mtu < 1280 {
        log::error!("configuration error: MTU must be at least 1280 bytes (got {mtu})");
        process::exit(1);
    }

    let raptorq = match protocol::RaptorQ::new(
        config.common.mtu(),
        config.common.block(),
        config.common.repair(),
    ) {
        Ok(raptorq) => raptorq,
        Err(e) => {
            log::error!("{e}");
            process::exit(1);
        }
    };

    #[cfg(feature = "to-tls")]
    let tls = match lidi_command_utils::tls::ClientContext::try_from(&config.receive.tls()) {
        Ok(tls) => tls,
        Err(e) => {
            log::error!("{e}");
            process::exit(1);
        }
    };

    let lifecycle = Lifecycle {
        #[cfg(feature = "to-tls")]
        tls,
        consumer_limit: consumer_limit(config.receive.abort_timeout()),
    };

    let receiver = match lidi_receive::Receiver::new(&config, raptorq, lifecycle) {
        Ok(receiver) => receiver,
        Err(e) => {
            log::error!("{e}");
            process::exit(1);
        }
    };

    thread::scope(|scope| {
        if let Err(e) = receiver.start(scope) {
            log::error!("failed to start diode receiver: {e}");
            process::exit(1);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const LIMIT: time::Duration = time::Duration::from_millis(50);

    /// Refuses `refusals` times, each after a short wait like a socket with a write timeout,
    /// and then accepts everything.
    struct Busy {
        refusals: u32,
    }

    impl Busy {
        fn accept(&mut self) -> io::Result<()> {
            if self.refusals == 0 {
                return Ok(());
            }
            self.refusals -= 1;
            thread::sleep(LIMIT / 10);
            Err(io::ErrorKind::WouldBlock.into())
        }
    }

    impl io::Write for Busy {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.accept().map(|()| buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            self.accept()
        }
    }

    impl lidi_receive::Client for Busy {
        fn finish(&mut self) -> io::Result<()> {
            self.accept()
        }
    }

    fn busy(refusals: u32) -> Bounded<Busy> {
        Bounded {
            client: Busy { refusals },
            limit: LIMIT,
        }
    }

    #[test]
    fn consumer_that_accepts_again_within_the_limit_gets_everything() {
        assert_eq!(busy(3).write(b"data").unwrap(), 4);
        assert!(busy(3).flush().is_ok());
        assert!(lidi_receive::Client::finish(&mut busy(3)).is_ok());
    }

    #[test]
    fn consumer_that_accepts_nothing_for_the_limit_is_given_up() {
        let started = time::Instant::now();
        let error = busy(u32::MAX).write(b"data").unwrap_err();
        assert!(started.elapsed() >= LIMIT);
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(
            error
                .to_string()
                .starts_with("the consumer did not read for")
        );
    }

    #[test]
    fn end_of_a_transfer_is_bounded_too() {
        let error = lidi_receive::Client::finish(&mut busy(u32::MAX)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }

    /// Writes to `stream` until the kernel takes nothing more, and returns how much it took.
    /// Nothing may be reading the other end.
    #[cfg(any(feature = "to-tcp", feature = "to-tls"))]
    fn fill(stream: &mut std::net::TcpStream) -> usize {
        stream
            .set_write_timeout(Some(time::Duration::from_millis(200)))
            .unwrap();
        let (mut queued, mut refusals) = (0, 0);
        while refusals < 3 {
            match stream.write(&[0; 16 * 1024]) {
                Ok(written) => (queued, refusals) = (queued + written, 0),
                Err(_) => refusals += 1,
            }
        }
        queued
    }

    /// `close_notify` over a real TLS connection.
    #[cfg(feature = "to-tls")]
    mod close_notify {
        use super::*;
        use lidi_command_utils::config::TlsConfig;
        use openssl::ssl::{SslAcceptor, SslFiletype, SslMethod, SslStream};
        use std::{
            io::Read,
            net,
            os::fd::{AsRawFd, BorrowedFd},
        };

        const LIMIT: time::Duration = time::Duration::from_secs(1);
        /// A TLS 1.3 alert: record header, two bytes, content type and tag.
        const ALERT_RECORD: usize = 24;

        /// A server with a certificate of its own.
        fn acceptor(name: &str) -> SslAcceptor {
            let directory = std::env::temp_dir().join(format!("lidi-{name}-{}", process::id()));
            std::fs::create_dir_all(&directory).unwrap();
            let (key, certificate) = (directory.join("key.pem"), directory.join("cert.pem"));
            let made = process::Command::new("openssl")
                .args([
                    "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
                ])
                .args(["-subj", "/CN=localhost", "-keyout"])
                .arg(&key)
                .arg("-out")
                .arg(&certificate)
                .output()
                .unwrap();
            assert!(made.status.success(), "openssl failed");

            let mut builder =
                SslAcceptor::mozilla_intermediate_v5(SslMethod::tls_server()).unwrap();
            builder
                .set_private_key_file(&key, SslFiletype::PEM)
                .unwrap();
            builder.set_certificate_chain_file(&certificate).unwrap();
            std::fs::remove_dir_all(&directory).unwrap();
            builder.build()
        }

        /// A consumer connection as the receiver has it at the end of a transfer, with nothing
        /// more fitting in the socket, and how much was put there.
        fn full_connection(
            name: &str,
        ) -> (
            Box<dyn lidi_receive::Client>,
            SslStream<net::TcpStream>,
            usize,
        ) {
            let acceptor = acceptor(name);
            let listener = net::TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let server =
                thread::spawn(move || acceptor.accept(listener.accept().unwrap().0).unwrap());

            let context = tls::ClientContext::try_from(&TlsConfig::default())
                .unwrap_or_else(|e| panic!("{e}"));
            let client = tls::TcpStream::connect_with_timeout(&context, &address, Some(LIMIT))
                .unwrap_or_else(|e| panic!("{e}"));
            let consumer = server.join().unwrap();

            // Under the TLS layer, so that no record is left half written there.
            // SAFETY: the descriptor is that of `client`, which is open while it is borrowed.
            let socket = unsafe { BorrowedFd::borrow_raw(client.as_raw_fd()) };
            let mut socket = net::TcpStream::from(socket.try_clone_to_owned().unwrap());
            let queued = fill(&mut socket);

            let mut client = bounded(client, Some(LIMIT), tls::TcpStream::set_write_timeout)
                .unwrap_or_else(|e| panic!("{e}"));
            client.reset_on_close(false).unwrap();
            (client, consumer, queued)
        }

        #[test]
        fn a_consumer_that_does_not_read_is_given_up() {
            let (mut client, _consumer, _) = full_connection("stalled");

            let started = time::Instant::now();
            let error = client.finish().unwrap_err();

            assert_eq!(error.to_string(), "the consumer did not read for 1 seconds");
            assert!(started.elapsed() >= LIMIT && started.elapsed() < 3 * LIMIT);
        }

        #[test]
        fn a_consumer_that_reads_again_within_the_limit_gets_it() {
            let (mut client, consumer, queued) = full_connection("resumed");
            consumer
                .get_ref()
                .set_read_timeout(Some(5 * LIMIT))
                .unwrap();

            let reader = thread::spawn(move || {
                thread::sleep(LIMIT / 2);
                let mut received = Vec::new();
                consumer.get_ref().read_to_end(&mut received).unwrap();
                received.len()
            });
            let started = time::Instant::now();
            client.finish().unwrap();
            assert!(started.elapsed() >= LIMIT / 2, "close_notify did not block");
            drop(client);

            assert_eq!(reader.join().unwrap(), queued + ALERT_RECORD);
        }
    }

    /// On a real socket, a write that times out does not mean that nothing was read: with
    /// less than a third of the send buffer free, the writer is not woken.
    #[cfg(feature = "to-tcp")]
    #[test]
    fn socket_consumer_that_read_a_little_is_not_given_up() {
        use std::io::Read;

        let listener = net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut stream = net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut consumer, _) = listener.accept().unwrap();

        // Nobody reads yet: fill the buffers until the kernel takes nothing more.
        stream
            .set_write_timeout(Some(time::Duration::from_millis(200)))
            .unwrap();
        let queued = fill(&mut stream);

        let limit = time::Duration::from_secs(1);
        // Enough to open the window, and well under a third of what is queued.
        consumer.set_read_timeout(Some(2 * limit)).unwrap();
        let mut client = bounded(stream, Some(limit), net::TcpStream::set_write_timeout)
            .unwrap_or_else(|e| panic!("{e}"));

        thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(limit / 10);
                consumer.read_exact(&mut vec![0; queued / 8]).unwrap();
            });
            client.write_all(&[0; 16 * 1024]).unwrap();
        });
    }

    #[test]
    fn abort_timeout_of_zero_does_not_limit_consumers() {
        let second = time::Duration::from_secs(1);
        assert_eq!(consumer_limit(Some(time::Duration::ZERO)), None);
        assert_eq!(consumer_limit(Some(second)), Some(second));
        assert_eq!(consumer_limit(None), None);
    }
}
