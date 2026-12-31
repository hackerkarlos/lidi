use std::{fmt, io, net, os, time};

/// After `close_notify`: how long a silent peer is waited for, and any peer at most.
const CLOSE_SILENCE: time::Duration = time::Duration::from_millis(100);
const CLOSE_WAIT: time::Duration = time::Duration::from_secs(1);

/// How long a client of [`TcpListener`] may take for its whole handshake, during which no other
/// client is accepted.
const HANDSHAKE_LIMIT: time::Duration = time::Duration::from_secs(5);

pub enum Error {
    Config(String),
    Io(io::Error),
    OpensslErrorStack(openssl::error::ErrorStack),
    OpensslHandshakeError(openssl::ssl::HandshakeError<net::TcpStream>),
}

impl fmt::Display for Error {
    fn fmt(&self, fmt: &mut fmt::Formatter<'_>) -> Result<(), fmt::Error> {
        match self {
            Self::Config(e) => write!(fmt, "config error: {e}"),
            Self::Io(e) => write!(fmt, "I/O error: {e}"),
            Self::OpensslErrorStack(e) => write!(fmt, "OpenSSL error: {e}"),
            Self::OpensslHandshakeError(e) => write!(fmt, "OpenSSL handshake error: {e}"),
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<openssl::error::ErrorStack> for Error {
    fn from(e: openssl::error::ErrorStack) -> Self {
        Self::OpensslErrorStack(e)
    }
}

impl From<openssl::ssl::HandshakeError<net::TcpStream>> for Error {
    fn from(e: openssl::ssl::HandshakeError<net::TcpStream>) -> Self {
        Self::OpensslHandshakeError(e)
    }
}

pub struct ClientContext(openssl::ssl::SslContext);

impl TryFrom<&crate::config::TlsConfig> for ClientContext {
    type Error = Error;

    fn try_from(config: &crate::config::TlsConfig) -> Result<Self, Self::Error> {
        let method = openssl::ssl::SslMethod::tls_client();

        let mut builder = openssl::ssl::SslContextBuilder::new(method)?;

        let tls_min = match config.tls_min.unwrap_or_default() {
            crate::config::TlsVersion::Tls1_1 => openssl::ssl::SslVersion::TLS1_1,
            crate::config::TlsVersion::Tls1_2 => openssl::ssl::SslVersion::TLS1_2,
            crate::config::TlsVersion::Tls1_3 => openssl::ssl::SslVersion::TLS1_3,
        };
        builder.set_min_proto_version(Some(tls_min))?;

        if let Some(ciphers) = &config.ciphers {
            builder.set_ciphersuites(ciphers)?;
        }

        if let Some(groups) = &config.groups {
            builder.set_groups_list(groups)?;
        }

        let options = builder.options();
        let options = options.union(openssl::ssl::SslOptions::NO_COMPRESSION);
        let options = options.union(openssl::ssl::SslOptions::CIPHER_SERVER_PREFERENCE);
        builder.set_options(options);

        // A write returns after each record it has sent, so that a caller with a write
        // timeout sees the progress of a long one.
        builder.set_mode(openssl::ssl::SslMode::ENABLE_PARTIAL_WRITE);

        if let Some(certificate) = &config.certificate {
            builder.set_certificate_chain_file(certificate)?;
        }

        if let Some(private_key) = &config.key {
            builder.set_private_key_file(private_key, openssl::ssl::SslFiletype::PEM)?;
            builder.check_private_key()?;
        }

        if let Some(ca) = &config.ca {
            builder.set_ca_file(ca)?;
            builder.set_verify(
                openssl::ssl::SslVerifyMode::PEER
                    | openssl::ssl::SslVerifyMode::FAIL_IF_NO_PEER_CERT,
            );
        }

        let tls = builder.build();

        Ok(Self(tls))
    }
}

pub struct TcpStream(openssl::ssl::SslStream<net::TcpStream>);

/// Reads and discards what the peer sends, until it closes, is silent for `CLOSE_SILENCE` or
/// `CLOSE_WAIT` has passed.
fn drain(mut socket: &net::TcpStream) -> Result<(), io::Error> {
    let start = time::Instant::now();
    let mut buffer = [0; 1024];
    loop {
        let left = CLOSE_WAIT.saturating_sub(start.elapsed());
        if left.is_zero() {
            log::debug!("the peer is still sending, not waiting longer");
            return Ok(());
        }
        socket.set_read_timeout(Some(left.min(CLOSE_SILENCE)))?;
        match io::Read::read(&mut socket, &mut buffer) {
            Ok(0) => return Ok(()),
            Ok(_) => (),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => (),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                log::debug!("the peer is silent, not waiting for it to close");
                return Ok(());
            }
            Err(e) => return Err(e),
        }
    }
}

impl TcpStream {
    /// Connects to a TLS server.
    ///
    /// The connection is set to reset on close before the handshake, so that it cannot end
    /// normally before the caller has sent everything and disarmed it with
    /// [`Self::reset_on_close`].
    ///
    /// # Errors
    ///
    /// Will return `Err` if the connection or the handshake fails.
    pub fn connect(context: &ClientContext, sockaddr: &net::SocketAddr) -> Result<Self, Error> {
        Self::connect_with_timeout(context, sockaddr, None)
    }

    /// Like [`Self::connect`], but with a `timeout` also gives up when the server lets the
    /// connection, or a read or a write of the handshake, wait that long. Afterwards reads wait without limit, and
    /// writes keep the timeout: see [`Self::set_write_timeout`].
    ///
    /// # Errors
    ///
    /// Will return `Err` if the connection or the handshake fails, or if `timeout` is zero.
    pub fn connect_with_timeout(
        context: &ClientContext,
        sockaddr: &net::SocketAddr,
        timeout: Option<time::Duration>,
    ) -> Result<Self, Error> {
        let stream = crate::socket::connect_tcp(sockaddr, timeout)?;
        crate::socket::set_reset_on_close(&stream, true)?;
        stream.set_read_timeout(timeout)?;
        stream.set_write_timeout(timeout)?;
        let tls = openssl::ssl::Ssl::new(&context.0)?;
        let stream = tls.connect(stream).map_err(|e| match (e, timeout) {
            (openssl::ssl::HandshakeError::WouldBlock(_), Some(timeout)) => {
                Error::Io(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!(
                        "the consumer did not answer for {} seconds",
                        timeout.as_secs()
                    ),
                ))
            }
            (e, _) => e.into(),
        })?;
        stream.get_ref().set_read_timeout(None)?;

        Ok(Self(stream))
    }

    /// Limits how long a write, also that of [`Self::close_notify`], waits for the peer to
    /// read. One that has waited so long fails with [`io::ErrorKind::WouldBlock`] and can be
    /// tried again.
    ///
    /// # Errors
    ///
    /// Will return `Err` if `timeout` is zero or cannot be set.
    pub fn set_write_timeout(&self, timeout: Option<time::Duration>) -> Result<(), io::Error> {
        self.0.get_ref().set_write_timeout(timeout)
    }

    /// See [`crate::socket::set_reset_on_close`].
    ///
    /// # Errors
    ///
    /// Will return `Err` if the underlying `setsockopt` call fails.
    pub fn reset_on_close(&self, enabled: bool) -> Result<(), io::Error> {
        crate::socket::set_reset_on_close(self.0.get_ref(), enabled)
    }

    /// Sends `close_notify`, which tells the peer that the stream is complete, without waiting
    /// for its own. Like a write of the payload, it can block for as long as the peer does not
    /// read.
    ///
    /// Then reads and discards what the peer sends, such as its TLS 1.3 session tickets,
    /// until it closes, is silent for a moment or a second has passed: closing a socket with
    /// unread data resets the connection, which discards what the peer has not read yet. The
    /// peer has been told by then, so a failure of this part is only logged.
    ///
    /// # Errors
    ///
    /// Will return `Err` if `close_notify` cannot be sent.
    pub fn close_notify(&mut self) -> Result<(), io::Error> {
        // The socket's own error, which tells a write timeout apart.
        self.0
            .shutdown()
            .map_err(|e| e.into_io_error().unwrap_or_else(io::Error::other))?;

        if let Err(e) = drain(self.0.get_ref()) {
            log::debug!("failed to discard what the peer sent: {e}");
        }

        Ok(())
    }
}

impl io::Read for TcpStream {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, io::Error> {
        self.0.read(buf)
    }
}

impl io::Write for TcpStream {
    fn write(&mut self, buf: &[u8]) -> Result<usize, io::Error> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> Result<(), io::Error> {
        self.0.flush()
    }
}

impl os::fd::AsRawFd for TcpStream {
    fn as_raw_fd(&self) -> i32 {
        self.0.get_ref().as_raw_fd()
    }
}

pub struct TcpListener {
    listener: net::TcpListener,
    tls: openssl::ssl::SslAcceptor,
}

impl TcpListener {
    pub fn bind(
        config: &crate::config::TlsConfig,
        sockaddr: &net::SocketAddr,
    ) -> Result<Self, Error> {
        let method = openssl::ssl::SslMethod::tls_server();

        let mut builder = match config.tls_method.unwrap_or_default() {
            crate::config::TlsMethod::Mozilla_Intermediate_v4 => {
                openssl::ssl::SslAcceptor::mozilla_intermediate(method)?
            }
            crate::config::TlsMethod::Mozilla_Intermediate_v5 => {
                openssl::ssl::SslAcceptor::mozilla_intermediate_v5(method)?
            }
            crate::config::TlsMethod::Mozilla_Modern_v4 => {
                openssl::ssl::SslAcceptor::mozilla_modern(method)?
            }
            crate::config::TlsMethod::Mozilla_Modern_v5 => {
                openssl::ssl::SslAcceptor::mozilla_modern_v5(method)?
            }
        };

        let tls_min = match config.tls_min.unwrap_or_default() {
            crate::config::TlsVersion::Tls1_1 => openssl::ssl::SslVersion::TLS1_1,
            crate::config::TlsVersion::Tls1_2 => openssl::ssl::SslVersion::TLS1_2,
            crate::config::TlsVersion::Tls1_3 => openssl::ssl::SslVersion::TLS1_3,
        };
        builder.set_min_proto_version(Some(tls_min))?;

        if let Some(ciphers) = &config.ciphers {
            builder.set_ciphersuites(ciphers)?;
        }

        if let Some(groups) = &config.groups {
            builder.set_groups_list(groups)?;
        }

        let options = builder.options();
        let options = options.union(openssl::ssl::SslOptions::NO_COMPRESSION);
        let options = options.union(openssl::ssl::SslOptions::CIPHER_SERVER_PREFERENCE);
        builder.set_options(options);

        if let Some(certificate) = &config.certificate {
            builder.set_certificate_chain_file(certificate)?;
        }

        if let Some(private_key) = &config.key {
            builder.set_private_key_file(private_key, openssl::ssl::SslFiletype::PEM)?;
            builder.check_private_key()?;
        }

        if let Some(ca) = &config.ca {
            builder.set_ca_file(ca)?;
            builder.set_verify(
                openssl::ssl::SslVerifyMode::PEER
                    | openssl::ssl::SslVerifyMode::FAIL_IF_NO_PEER_CERT,
            );
        }

        let listener = net::TcpListener::bind(sockaddr)?;
        let tls = builder.build();

        Ok(Self { listener, tls })
    }

    pub fn accept(&self) -> Result<Result<(TcpStream, net::SocketAddr), Error>, Error> {
        let (stream, client_addr) = self.listener.accept()?;
        Ok(accept_within(&self.tls, stream, HANDSHAKE_LIMIT)
            .map(|stream| (TcpStream(stream), client_addr)))
    }
}

/// The server side of the handshake on `stream`, given up after `limit` as a whole: a timeout
/// of the socket would start again with every byte that the client sends.
fn accept_within(
    tls: &openssl::ssl::SslAcceptor,
    stream: net::TcpStream,
    limit: time::Duration,
) -> Result<openssl::ssl::SslStream<net::TcpStream>, Error> {
    let started = time::Instant::now();
    stream.set_nonblocking(true)?;

    let mut result = tls.accept(stream);
    let stream = loop {
        let handshake = match result {
            Ok(stream) => break stream,
            Err(openssl::ssl::HandshakeError::WouldBlock(handshake)) => handshake,
            Err(e) => return Err(e.into()),
        };
        let left = limit.saturating_sub(started.elapsed());
        let write = handshake.error().code() == openssl::ssl::ErrorCode::WANT_WRITE;
        if left.is_zero() || !crate::socket::wait_ready(handshake.get_ref(), write, left)? {
            return Err(Error::Io(io::Error::new(
                io::ErrorKind::TimedOut,
                format!(
                    "the client did not complete the handshake within {} seconds",
                    limit.as_secs()
                ),
            )));
        }
        result = handshake.handshake();
    };

    stream.get_ref().set_nonblocking(false)?;
    Ok(stream)
}

pub(crate) fn init() {
    log::debug!("{}", openssl::version::version());
    openssl::init();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        thread,
    };

    const TIMEOUT: time::Duration = time::Duration::from_millis(200);
    /// How long the peer and the retries are given before the test fails.
    const PATIENCE: time::Duration = time::Duration::from_secs(5);
    const PAYLOAD: [u8; 32 * 1024] = [7; 32 * 1024];

    /// A server with a certificate of its own, made in memory.
    fn listener() -> TcpListener {
        use openssl::{asn1::Asn1Time, hash::MessageDigest, pkey::PKey, rsa::Rsa, x509};

        let key = PKey::from_rsa(Rsa::generate(2048).unwrap()).unwrap();
        let mut name = x509::X509NameBuilder::new().unwrap();
        name.append_entry_by_text("CN", "localhost").unwrap();
        let name = name.build();
        let mut certificate = x509::X509Builder::new().unwrap();
        certificate.set_version(2).unwrap();
        certificate.set_subject_name(&name).unwrap();
        certificate.set_issuer_name(&name).unwrap();
        certificate.set_pubkey(&key).unwrap();
        certificate
            .set_not_before(&Asn1Time::days_from_now(0).unwrap())
            .unwrap();
        certificate
            .set_not_after(&Asn1Time::days_from_now(1).unwrap())
            .unwrap();
        certificate.sign(&key, MessageDigest::sha256()).unwrap();

        let method = openssl::ssl::SslMethod::tls_server();
        let mut tls = openssl::ssl::SslAcceptor::mozilla_intermediate_v5(method).unwrap();
        tls.set_private_key(&key).unwrap();
        tls.set_certificate(&certificate.build()).unwrap();

        TcpListener {
            listener: net::TcpListener::bind("127.0.0.1:0").unwrap(),
            tls: tls.build(),
        }
    }

    /// The client and the server of a connection.
    fn connection() -> (TcpStream, TcpStream) {
        let listener = listener();
        let address = listener.listener.local_addr().unwrap();
        let server = thread::spawn(move || listener.accept());

        let context = ClientContext::try_from(&crate::config::TlsConfig::default())
            .unwrap_or_else(|e| panic!("{e}"));
        let client = TcpStream::connect_with_timeout(&context, &address, Some(PATIENCE))
            .unwrap_or_else(|e| panic!("{e}"));
        let (peer, _) = server
            .join()
            .unwrap()
            .and_then(|accepted| accepted)
            .unwrap_or_else(|e| panic!("{e}"));
        (client, peer)
    }

    /// A connection on which `PAYLOAD` is sent and nothing more fits, with its peer, which
    /// has read nothing yet, and the number of bytes of filler after the payload.
    fn full_connection() -> (TcpStream, TcpStream, usize) {
        let (mut client, peer) = connection();
        client.write_all(&PAYLOAD).unwrap();

        // Under the TLS layer, so that no record is left half written there. The peer has to
        // skip these bytes.
        client.set_write_timeout(Some(TIMEOUT)).unwrap();
        let mut socket = client.0.get_ref();
        let (mut filler, mut refusals) = (0, 0);
        while refusals < 3 {
            match socket.write(&[0; 16 * 1024]) {
                Ok(written) => (filler, refusals) = (filler + written, 0),
                Err(_) => refusals += 1,
            }
        }

        (client, peer, filler)
    }

    /// A client that sends the start of a record, one byte at a time and never all of it.
    #[test]
    fn handshake_that_trickles_in_is_given_up() {
        let listener = listener();
        let mut client = net::TcpStream::connect(listener.listener.local_addr().unwrap()).unwrap();
        let (stream, _) = listener.listener.accept().unwrap();
        let limit = 5 * TIMEOUT;

        let trickle = thread::spawn(move || {
            // A handshake record of 16 kB is announced. Ends when the server has closed.
            let mut record = [0x16, 3, 1, 0x40, 0].into_iter().chain([0; 1000]);
            while record
                .next()
                .is_some_and(|b| client.write_all(&[b]).is_ok())
            {
                thread::sleep(TIMEOUT / 10);
            }
        });
        let started = time::Instant::now();
        let error = accept_within(&listener.tls, stream, limit).err().unwrap();
        let elapsed = started.elapsed();
        trickle.join().unwrap();

        assert!(
            matches!(&error, Error::Io(e) if e.kind() == io::ErrorKind::TimedOut),
            "{error}"
        );
        assert!(limit <= elapsed && elapsed < 2 * limit, "{elapsed:?}");
    }

    #[test]
    fn accepted_client_is_read_without_a_time_limit() {
        let (mut client, mut server) = connection();
        let reader = thread::spawn(move || {
            let mut data = [0; 4];
            server.read_exact(&mut data).map(|()| data)
        });
        thread::sleep(2 * TIMEOUT);
        client.write_all(b"late").unwrap();
        assert_eq!(reader.join().unwrap().unwrap(), *b"late");
    }

    #[test]
    fn close_notify_to_a_peer_that_does_not_read_would_block() {
        let (mut client, _peer, _) = full_connection();

        // Again too: a second call takes up the alert that is still to be sent.
        for _ in 0..2 {
            let error = client.close_notify().unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::WouldBlock, "{error}");
        }
    }

    #[test]
    fn close_notify_tried_again_reaches_a_peer_that_reads() {
        let (mut client, mut peer, filler) = full_connection();
        let error = client.close_notify().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock, "{error}");

        let reader = thread::spawn(move || {
            peer.0.get_ref().set_read_timeout(Some(PATIENCE)).unwrap();
            let mut payload = vec![0; PAYLOAD.len()];
            peer.read_exact(&mut payload).unwrap();
            assert!(payload == PAYLOAD);
            peer.0.get_ref().read_exact(&mut vec![0; filler]).unwrap();
            // The clean end: nothing more, and close_notify rather than a closed socket.
            assert_eq!(peer.read(&mut [0; 1]).unwrap(), 0);
            assert!(
                peer.0
                    .get_shutdown()
                    .contains(openssl::ssl::ShutdownState::RECEIVED)
            );
        });

        let started = time::Instant::now();
        while let Err(error) = client.close_notify() {
            assert_eq!(error.kind(), io::ErrorKind::WouldBlock, "{error}");
            assert!(started.elapsed() < PATIENCE, "close_notify still blocked");
        }
        reader.join().unwrap();
        // Armed by `connect`: dropping would else reset.
        client.reset_on_close(false).unwrap();
    }
}
