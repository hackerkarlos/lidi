//! Receiver functions module
//!
//! Several threads are involved in the receipt pipeline. Each worker is run with a `start`
//! function of a submodule of this crate ([`crate`]), data being passed through
//! [`crossbeam_channel`] bounded channels to form the following data pipeline:
//!
//! ```text
//!       -----------                              ---------
//! udp --| packets |-> reblock (RaptorQ decode) --| block |-> dispatch -> clients
//!       -----------                              ---------
//! ```
//!
//! The `reblock` worker both regroups the received packets into `RaptorQ` blocks and decodes them;
//! there is no separate decode worker. The `dispatch` worker then routes each decoded block to the
//! `clients` worker handling the matching client, which writes it to the output endpoint.
//!
//! Notes:
//! - heartbeat does not need a dedicated worker on the receiver side, heartbeat blocks are
//!   handled by the dispatch worker,
//! - there are `max_clients` clients workers running in parallel,
//! - there is one `udp` (recv) worker and one `reblock` worker per configured UDP port.

#[cfg(not(any(
    feature = "receive-native",
    feature = "receive-msg",
    feature = "receive-mmsg"
)))]
compile_error!(
    "at least one of receive-native, receive-msg, or receive-mmsg features must be enabled"
);

#[cfg(feature = "to-tls")]
use lidi_command_utils::tls;
use lidi_command_utils::{config, fatal};
use lidi_protocol as protocol;
#[cfg(any(feature = "to-tcp", feature = "prometheus"))]
use std::net;
#[cfg(feature = "to-unix")]
use std::os::unix;
use std::{fmt, io, thread, time};

mod client;
mod client_reorder;
mod clients;
mod dispatch;
mod pending;
mod places;
mod reblock;
mod socket;
mod throttle;
mod trust;
mod udp;

/// Errors returned by the receiver engine and its workers.
pub enum Error {
    /// An underlying I/O operation failed.
    Io(io::Error),
    /// Sending received packets to the reblock worker failed.
    SendPackets,
    /// Sending a block's packets between workers failed.
    SendBlockPackets,
    /// Sending a decoded block to the dispatch worker failed.
    SendBlock,
    /// Sending a client to a client worker failed.
    SendClients,
    /// Receiving from an internal worker channel failed.
    Receive(crossbeam_channel::RecvError),
    /// Receiving from an internal worker channel timed out.
    ReceiveTimeout(crossbeam_channel::RecvTimeoutError),
    /// A protocol-level (block decoding) error occurred.
    Protocol(protocol::Error),
    /// An internal invariant was violated.
    Internal(String),
    /// A TLS error occurred.
    #[cfg(feature = "to-tls")]
    Tls(lidi_command_utils::tls::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, fmt: &mut fmt::Formatter<'_>) -> Result<(), fmt::Error> {
        match self {
            Self::Io(e) => write!(fmt, "I/O error: {e}"),
            Self::SendPackets => write!(fmt, "crossbeam send packets error"),
            Self::SendBlockPackets => write!(fmt, "crossbeam send block packets error"),
            Self::SendBlock => write!(fmt, "crossbeam send block error"),
            Self::SendClients => write!(fmt, "crossbeam send client error"),
            Self::Receive(e) => write!(fmt, "crossbeam receive error: {e}"),
            Self::ReceiveTimeout(e) => write!(fmt, "crossbeam receive timeout error: {e}"),
            Self::Protocol(e) => write!(fmt, "diode protocol error: {e}"),
            Self::Internal(e) => write!(fmt, "internal error: {e}"),
            #[cfg(feature = "to-tls")]
            Self::Tls(e) => write!(fmt, "TLS error: {e}"),
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<crossbeam_channel::SendError<reblock::Message>> for Error {
    fn from(_: crossbeam_channel::SendError<reblock::Message>) -> Self {
        Self::SendPackets
    }
}

impl From<crossbeam_channel::SendError<dispatch::Message>> for Error {
    fn from(_: crossbeam_channel::SendError<dispatch::Message>) -> Self {
        Self::SendBlock
    }
}

impl From<crossbeam_channel::SendError<places::QueuedBlock>> for Error {
    fn from(_: crossbeam_channel::SendError<places::QueuedBlock>) -> Self {
        Self::SendBlock
    }
}

impl From<crossbeam_channel::SendError<Transfer>> for Error {
    fn from(_: crossbeam_channel::SendError<Transfer>) -> Self {
        Self::SendClients
    }
}

impl From<crossbeam_channel::RecvError> for Error {
    fn from(e: crossbeam_channel::RecvError) -> Self {
        Self::Receive(e)
    }
}

impl From<crossbeam_channel::RecvTimeoutError> for Error {
    fn from(e: crossbeam_channel::RecvTimeoutError) -> Self {
        Self::ReceiveTimeout(e)
    }
}

impl From<protocol::Error> for Error {
    fn from(e: protocol::Error) -> Self {
        Self::Protocol(e)
    }
}

#[cfg(feature = "to-tls")]
impl From<tls::Error> for Error {
    fn from(e: tls::Error) -> Self {
        Self::Tls(e)
    }
}

/// A transfer that blocks are still routed to.
#[derive(Clone)]
struct ActiveTransfer {
    /// Tells it apart from a later transfer with the same client id.
    number: u64,
    sendq: crossbeam_channel::Sender<places::QueuedBlock>,
    /// Whether the end of the transfer was queued.
    ended: bool,
    /// The other end of `sendq`, until a worker takes the transfer. Only with a limit of the
    /// waiting blocks.
    waiting: Option<crossbeam_channel::Receiver<places::QueuedBlock>>,
    /// Tells the worker that the transfer was given up.
    stop: crossbeam_channel::Sender<()>,
}

impl ActiveTransfer {
    /// Frees the blocks that wait for a transfer given up, which can wait for long if its
    /// consumer does not read. Without a limit, what has arrived is still delivered before the
    /// transfer fails.
    fn free_blocks(&self, places: &places::Places) {
        if places.limit() == 0 {
            return;
        }
        if let Some(waiting) = self.waiting.as_ref() {
            waiting.try_iter().for_each(drop);
        }
        // If this is full, the worker has been told already.
        let _ = self.stop.try_send(());
    }
}

/// A transfer on its way to a worker.
struct Transfer {
    endpoint_id: protocol::EndpointId,
    client_id: protocol::ClientId,
    number: u64,
    recvq: crossbeam_channel::Receiver<places::QueuedBlock>,
    /// Receives once the transfer is given up.
    stop: crossbeam_channel::Receiver<()>,
    /// Kept until the transfer has ended.
    place: places::Place,
}

struct Config {
    mtu: u16,
    ports: Vec<u16>,
    max_clients: u32,
    #[cfg(feature = "heartbeat")]
    heartbeat: Option<time::Duration>,
    from: String,
    to: Vec<config::Endpoint>,
    reset_timeout: time::Duration,
    abort_timeout: Option<time::Duration>,
    // Per-client block queue size (0 = unbounded). Matches lidi_receive_client_queue_full.
    client_queue_size: usize,
    // Per-stage pipeline queue sizes (0 = unbounded). Match lidi_receive_*_queue_len metrics.
    reblock_queue_size: usize,
    dispatch_queue_size: usize,
    clients_queue_size: usize,
    // Decoded blocks waiting for all clients together (0 = unbounded).
    max_queued_blocks: usize,
    mode: config::Mode,
    #[cfg(feature = "prometheus")]
    prometheus_listen: Option<net::SocketAddr>,
}

impl From<&config::ReceiveConfig> for Config {
    fn from(config: &config::ReceiveConfig) -> Self {
        #[cfg(not(feature = "heartbeat"))]
        if config.common.heartbeat().is_some() {
            log::warn!("heartbeat was not enabled at compilation, ignoring this parameter");
        }

        let available_modes = [
            #[cfg(feature = "receive-mmsg")]
            config::Mode::Mmsg,
            #[cfg(feature = "receive-msg")]
            config::Mode::Msg,
            #[cfg(feature = "receive-native")]
            config::Mode::Native,
        ];

        let mode = config
            .receive
            .mode()
            .filter(|mode| {
                if available_modes.contains(mode) {
                    true
                } else {
                    log::warn!("mode {mode} was not enabled at compilation");
                    false
                }
            })
            .unwrap_or_else(|| available_modes[0]);

        Self {
            mtu: config.common.mtu(),
            ports: config.common.ports(),
            max_clients: config.common.max_clients(),
            #[cfg(feature = "heartbeat")]
            heartbeat: config.common.heartbeat(),
            from: config.receive.from().into(),
            to: config.receive.to(),
            reset_timeout: config.receive.reset_timeout(),
            abort_timeout: config.receive.abort_timeout(),
            client_queue_size: config.receive.client_queue_size(),
            reblock_queue_size: config.receive.reblock_queue_size(),
            dispatch_queue_size: config.receive.dispatch_queue_size(),
            clients_queue_size: config.receive.clients_queue_size(),
            max_queued_blocks: config.receive.max_queued_blocks(),
            mode,
            #[cfg(feature = "prometheus")]
            prometheus_listen: config.receive.prometheus_listen(),
        }
    }
}

/// The receiver engine driving the receive/decode/dispatch pipeline.
///
/// It holds the shared configuration, `RaptorQ` state, worker channels and the active transfers,
/// and starts all workers when [`Receiver::start`] is called. An instance is shared by all workers
/// to synchronize them and to access the communication channels. The `Lifecycle` type parameter
/// customizes how output clients are opened and closed (see [`ClientLifecycle`]).
pub struct Receiver<Lifecycle>
where
    Lifecycle: ClientLifecycle,
{
    config: Config,
    raptorq: protocol::RaptorQ,
    // Shared by all udp workers, so that they warn once per second together.
    malformed: std::sync::Mutex<throttle::Throttle>,
    // The same for the reblock workers.
    other_block_size: std::sync::Mutex<throttle::Throttle>,
    proved: trust::Proved,
    // Batches drained below are sent back here for the udp worker to reuse, mirroring
    // lidi-send's block_recycler.
    #[cfg(feature = "receive-mmsg")]
    packet_vec_recycler: crossbeam_deque::Injector<Vec<raptorq::EncodingPacket>>,
    to_dispatch: crossbeam_channel::Sender<dispatch::Message>,
    for_dispatch: crossbeam_channel::Receiver<dispatch::Message>,
    to_clients: crossbeam_channel::Sender<Transfer>,
    for_clients: crossbeam_channel::Receiver<Transfer>,
    // Of the blocks between dispatch and the consumers.
    block_places: places::Places,
    // Of the transfers that wait for a worker or have one.
    transfer_places: places::Places,
    active_transfers: dashmap::DashMap<protocol::ClientId, ActiveTransfer>,
    failed_transfers: dashmap::DashSet<protocol::ClientId>,
    #[cfg(feature = "prometheus")]
    reblock_queues: std::sync::RwLock<Vec<crossbeam_channel::Receiver<reblock::Message>>>,
    client_lifecycle: Lifecycle,
}

/// A destination a decoded transfer can be written to (a TCP/TLS/Unix stream, or stdout).
///
/// The default methods do nothing: stdout and Unix sockets cannot tell their reader that a
/// stream is incomplete.
pub trait Client: io::Write {
    /// While `enabled`, closing the destination, however it happens, shows its reader that the
    /// stream is incomplete. Only TCP and TLS connections on Unix platforms can do so, by
    /// resetting.
    ///
    /// The transfer fails if this cannot be enabled. Nothing is sent then, and the destination
    /// is closed normally: its reader sees an empty stream.
    ///
    /// # Errors
    ///
    /// Will return `Err` if the destination cannot be set up so.
    fn reset_on_close(&mut self, _enabled: bool) -> io::Result<()> {
        Ok(())
    }

    /// Tells the reader that the stream is complete, and prepares for closing. Called once all
    /// of it is written and flushed, and [`Client::reset_on_close`] is disabled.
    ///
    /// # Errors
    ///
    /// Will return `Err` if the reader cannot be told.
    fn finish(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Client for io::Stdout {}

#[cfg(feature = "to-tcp")]
impl Client for net::TcpStream {
    fn reset_on_close(&mut self, enabled: bool) -> io::Result<()> {
        lidi_command_utils::socket::set_reset_on_close(self, enabled)
    }

    fn finish(&mut self) -> io::Result<()> {
        // The stream is complete whether this succeeds or not.
        if let Err(e) = lidi_command_utils::socket::discard_received(self) {
            log::debug!("failed to discard what the consumer sent: {e}");
        }
        Ok(())
    }
}

#[cfg(feature = "to-tls")]
impl Client for tls::TcpStream {
    fn reset_on_close(&mut self, enabled: bool) -> io::Result<()> {
        Self::reset_on_close(self, enabled)
    }

    fn finish(&mut self) -> io::Result<()> {
        self.close_notify()
    }
}

#[cfg(feature = "to-unix")]
impl Client for unix::net::UnixStream {}

/// Strategy for opening and closing the output [`Client`] of each transfer, letting callers
/// customize what a transfer is written to (e.g. a socket, a file, or stdout for the oneshot
/// receiver).
pub trait ClientLifecycle: Send + Sync {
    /// Opens the output client for a new transfer on `endpoint` (identified by `client_id`).
    ///
    /// # Errors
    ///
    /// Will return `Err` if the output client cannot be created (e.g. connection failure).
    fn start(
        &self,
        endpoint: &config::Endpoint,
        client_id: protocol::ClientId,
    ) -> Result<Box<dyn Client>, Error>;

    /// Closes the output `client` at the end of a transfer, `ok` indicating whether the transfer
    /// completed successfully.
    ///
    /// # Errors
    ///
    /// Will return `Err` if finalizing the output client fails.
    fn end(&self, client: Box<dyn Client>, ok: bool) -> Result<(), Error>;
}

impl<Lifecycle> Receiver<Lifecycle>
where
    Lifecycle: ClientLifecycle,
{
    #[cfg(feature = "prometheus")]
    #[allow(clippy::cast_precision_loss)]
    fn metrics_loop(&self) {
        let timer = time::Duration::from_secs(1);

        loop {
            thread::sleep(timer);

            if let Ok(queues) = self.reblock_queues.read() {
                let reblock_total: usize =
                    queues.iter().map(crossbeam_channel::Receiver::len).sum();
                log::debug!(
                    "Reblock queue metric: {} queues, total len = {}",
                    queues.len(),
                    reblock_total
                );
                metrics::gauge!("lidi_receive_reblock_queue_len").set(reblock_total as f64);
            }

            metrics::gauge!("lidi_receive_dispatch_queue_len").set(self.for_dispatch.len() as f64);
            metrics::gauge!("lidi_receive_clients_queue_len").set(self.for_clients.len() as f64);

            metrics::gauge!("lidi_receive_queued_blocks").set(self.block_places.taken() as f64);

            metrics::gauge!("lidi_receive_active_transfers_len")
                .set(self.active_transfers.len() as f64);

            let (total, max) =
                self.active_transfers
                    .iter()
                    .fold((0usize, 0usize), |(t, m), ref_multi| {
                        let len = ref_multi.value().sendq.len();
                        (t + len, m.max(len))
                    });
            metrics::gauge!("lidi_receive_client_sendq_total_len").set(total as f64);
            metrics::gauge!("lidi_receive_client_sendq_max_len").set(max as f64);
        }
    }

    /// Builds a new receiver from the given configuration, `RaptorQ` parameters and client
    /// lifecycle. Workers are not started until [`Receiver::start`] is called.
    ///
    /// # Errors
    ///
    /// Will return `Err` if the receiver cannot be constructed from the configuration.
    pub fn new(
        config: &config::ReceiveConfig,
        raptorq: protocol::RaptorQ,
        client_lifecycle: Lifecycle,
    ) -> Result<Self, Error> {
        let config = Config::from(config);

        #[cfg(feature = "receive-mmsg")]
        let packet_vec_recycler = crossbeam_deque::Injector::new();

        let (to_dispatch, for_dispatch) = match config.dispatch_queue_size {
            0 => crossbeam_channel::unbounded(),
            n => crossbeam_channel::bounded(n),
        };
        // Never full, so that dispatch is never blocked: `transfer_places` has the limit.
        let (to_clients, for_clients) = crossbeam_channel::unbounded();
        let block_places = places::Places::new(config.max_queued_blocks);
        let transfer_places = places::Places::new(match config.clients_queue_size {
            0 => 0,
            n => n.saturating_add(
                usize::try_from(config.max_clients)
                    .map_err(|e| Error::Internal(format!("max_clients: {e}")))?,
            ),
        });

        Ok(Self {
            config,
            raptorq,
            malformed: std::sync::Mutex::default(),
            other_block_size: std::sync::Mutex::default(),
            proved: trust::Proved::default(),
            #[cfg(feature = "receive-mmsg")]
            packet_vec_recycler,
            to_dispatch,
            for_dispatch,
            to_clients,
            for_clients,
            block_places,
            transfer_places,
            active_transfers: dashmap::DashMap::new(),
            failed_transfers: dashmap::DashSet::new(),
            #[cfg(feature = "prometheus")]
            reblock_queues: std::sync::RwLock::new(Vec::new()),
            client_lifecycle,
        })
    }

    /// Spawns all worker threads (per-port recv and reblock workers, the dispatch worker, the
    /// optional metrics worker, and `max_clients` client workers) into `scope`, returning once
    /// they are running.
    ///
    /// # Errors
    ///
    /// Will return `Err` if no UDP port is configured or if a scoped thread cannot be spawned.
    #[allow(clippy::too_many_lines)]
    pub fn start<'a>(&'a self, scope: &'a thread::Scope<'a, '_>) -> Result<(), Error> {
        log::info!(
            "max {} simultaneous clients/transfers",
            self.config.max_clients
        );

        log::info!("receive mode is {}", self.config.mode);
        log::info!("sending to {:?}", self.config.to);

        log::info!(
            "queue sizes: reblock={} dispatch={} clients={} client={} max_queued_blocks={}",
            self.config.reblock_queue_size,
            self.config.dispatch_queue_size,
            self.config.clients_queue_size,
            self.config.client_queue_size,
            self.config.max_queued_blocks,
        );

        log::info!(
            "reset timeout is {} seconds",
            self.config.reset_timeout.as_secs()
        );

        if let Some(abort_timeout) = self.config.abort_timeout {
            log::info!(
                "connections abort timeout set to {} seconds",
                abort_timeout.as_secs()
            );
        } else {
            log::info!("no connection abort timeout");
        }

        #[cfg(feature = "heartbeat")]
        if let Some(hb_interval) = self.config.heartbeat {
            log::info!(
                "heartbeat interval is set to {} seconds",
                hb_interval.as_secs()
            );
        } else {
            log::info!("heartbeat is disabled");
        }

        #[cfg(feature = "prometheus")]
        if let Some(prometheus) = self.config.prometheus_listen {
            log::info!("Prometheus is set to {prometheus}");

            thread::Builder::new()
                .name(String::from("metrics"))
                .spawn_scoped(scope, move || {
                    self.metrics_loop();
                })?;
        } else {
            log::info!("Prometheus is disabled");
        }

        for i in 0..self.config.max_clients {
            thread::Builder::new()
                .name(format!("client_{i}"))
                .spawn_scoped(scope, move || {
                    if let Err(e) = clients::start(self, i) {
                        fatal::exit(&format!("client_{i}"), &e);
                    }
                })?;
        }

        thread::Builder::new()
            .name(String::from("dispatch"))
            .spawn_scoped(scope, move || {
                if let Err(e) = dispatch::start(self) {
                    fatal::exit("dispatch", &e);
                }
            })?;

        if self.config.ports.is_empty() {
            return Err(Error::Internal(String::from("no ports configured")));
        }

        for port in &self.config.ports {
            let (to_reblock, for_reblock) = match self.config.reblock_queue_size {
                0 => crossbeam_channel::unbounded(),
                n => crossbeam_channel::bounded(n),
            };

            #[cfg(feature = "prometheus")]
            if let Ok(mut queues) = self.reblock_queues.write() {
                queues.push(for_reblock.clone());
            }

            thread::Builder::new()
                .name(format!("reblock_{port}"))
                .spawn_scoped(scope, move || {
                    if let Err(e) = reblock::start(self, &for_reblock) {
                        fatal::exit("reblock", &e);
                    }
                })?;

            thread::Builder::new()
                .name(format!("recv_{port}"))
                .spawn_scoped(scope, move || {
                    if let Err(e) = udp::start(self, *port, &to_reblock) {
                        fatal::exit(&format!("recv_{port}"), &e);
                    }
                })?;
        }

        log::info!(
            "RaptorQ block {} bytes in {} packets + {} repair packets ",
            self.raptorq.block_size(),
            self.raptorq.min_nb_packets(),
            self.raptorq.nb_packets() - self.raptorq.min_nb_packets(),
        );

        log::debug!("{}", self.raptorq);

        Ok(())
    }
}
