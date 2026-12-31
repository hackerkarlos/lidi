//! The fork's transfer metrics, which monitoring and lidi-mirror depend on. Each series names
//! its side in the `role` label. See `doc/prometheus_metrics.md`.
//!
//! Recording without an installed recorder does nothing, as for every other metric.

use metrics_exporter_prometheus::{BuildError, PrometheusBuilder};
use std::{io, net, thread, time};

/// `role` of lidi-send.
pub const SEND: &str = "send";
/// `role` of lidi-receive.
pub const RECEIVE: &str = "receive";

// Both label values are literals on each branch, so that recording allocates nothing.
macro_rules! series {
    ($role:expr, $kind:ident, $name:literal $(, $label:literal => $value:literal)*) => {
        if $role == SEND {
            metrics::$kind!($name, "role" => "send" $(, $label => $value)*)
        } else {
            metrics::$kind!($name, "role" => "receive" $(, $label => $value)*)
        }
    };
}

/// Serves the metrics on `listen`, with every series of `role` there from the first answer on.
///
/// This is `PrometheusBuilder::install`, except that the series are registered before anything
/// is served: a reader takes a missing series to mean that metrics are off.
///
/// # Errors
///
/// Will return `Err` if `listen` cannot be bound, a recorder is already installed, or a thread
/// cannot be started.
pub(crate) fn serve(
    listen: net::SocketAddr,
    role: &'static str,
    block_bytes: u32,
    repair_pct: u8,
    mtu: u16,
) -> Result<(), BuildError> {
    let thread_error = |e: io::Error| BuildError::FailedToCreateRuntime(e.to_string());

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(thread_error)?;
    let (recorder, exporter) = {
        let _guard = runtime.enter();
        PrometheusBuilder::new()
            .with_http_listener(listen)
            .build()?
    };
    metrics::set_global_recorder(recorder)?;

    register(role, block_bytes, repair_pct, mtu).map_err(thread_error)?;

    thread::Builder::new()
        .name(String::from("metrics-http"))
        .spawn(move || runtime.block_on(exporter))
        .map_err(thread_error)?;

    Ok(())
}

/// Creates every series of `role` at 0, except `lidi_start_time_seconds`, which is now and
/// tells one run of the process from the next, and `lidi_info`, and keeps `lidi_uptime_seconds` up to date.
///
/// # Errors
///
/// Will return `Err` if the uptime thread cannot be started.
pub fn register(role: &'static str, block_bytes: u32, repair_pct: u8, mtu: u16) -> io::Result<()> {
    series!(role, counter, "lidi_transfers_total", "result" => "started").increment(0);
    series!(role, counter, "lidi_transfers_total", "result" => "finished").increment(0);
    series!(role, counter, "lidi_transfers_total", "result" => "aborted").increment(0);
    series!(role, gauge, "lidi_active_transfers").set(0.0);
    bytes_total(role).increment(0);
    packets_total(role).increment(0);

    metrics::gauge!(
        "lidi_info",
        "role" => role,
        "version" => env!("CARGO_PKG_VERSION"),
        "block_bytes" => block_bytes.to_string(),
        "repair_pct" => repair_pct.to_string(),
        "mtu" => mtu.to_string(),
    )
    .set(1.0);

    // Upstream's counters that alerts use: they would otherwise appear with their first event.
    let upstream: &[&'static str] = if role == SEND {
        &["lidi_send_udp_packets", "lidi_error_udp_packets"]
    } else {
        series!(role, gauge, "lidi_last_heartbeat_unix_seconds").set(0.0);
        &[
            "lidi_receive_udp_packets",
            "lidi_receive_packets_malformed",
            "lidi_receive_blocks_lost",
            "lidi_receive_blocks_decode_failed",
            "lidi_receive_client_queue_full",
            "lidi_receive_heartbeat_missed",
        ]
    };
    for &name in upstream {
        metrics::counter!(name).increment(0);
    }

    series!(role, gauge, "lidi_start_time_seconds").set(unix_time());

    let started = time::Instant::now();
    let uptime = series!(role, gauge, "lidi_uptime_seconds");
    uptime.set(0.0);
    thread::Builder::new()
        .name(String::from("uptime"))
        .spawn(move || {
            loop {
                thread::sleep(time::Duration::from_secs(1));
                #[allow(clippy::cast_precision_loss)]
                uptime.set(started.elapsed().as_secs() as f64);
            }
        })?;

    Ok(())
}

/// One started transfer. Dropping it ends the transfer: as finished if [`Transfer::end`] said
/// so, else as aborted. So each transfer ends exactly once, however its worker leaves it.
pub struct Transfer {
    role: &'static str,
    finished: bool,
}

impl Transfer {
    /// Counts a transfer of `role` as started and active.
    #[must_use]
    pub fn start(role: &'static str) -> Self {
        series!(role, counter, "lidi_transfers_total", "result" => "started").increment(1);
        series!(role, gauge, "lidi_active_transfers").increment(1.0);
        Self {
            role,
            finished: false,
        }
    }

    /// Ends the transfer, `finished` telling whether it went through in full.
    pub fn end(mut self, finished: bool) {
        self.finished = finished;
    }
}

impl Drop for Transfer {
    fn drop(&mut self) {
        if self.finished {
            series!(self.role, counter, "lidi_transfers_total", "result" => "finished")
                .increment(1);
        } else {
            series!(self.role, counter, "lidi_transfers_total", "result" => "aborted").increment(1);
        }
        series!(self.role, gauge, "lidi_active_transfers").decrement(1.0);
    }
}

// Looking a counter up locks a part of the recorder's registry: callers that count as data flows
// keep the handle.

/// The payload byte counter of `role`: bytes accepted from sources, or written to consumers.
pub fn bytes_total(role: &'static str) -> metrics::Counter {
    series!(role, counter, "lidi_bytes_total")
}

/// The UDP datagram counter of `role`: datagrams sent, or received.
pub fn packets_total(role: &'static str) -> metrics::Counter {
    series!(role, counter, "lidi_packets_total")
}

/// Records that a heartbeat arrived now.
pub fn heartbeat_seen(role: &'static str) {
    series!(role, gauge, "lidi_last_heartbeat_unix_seconds").set(unix_time());
}

// A clock before 1970 reads as 0, which is also "no heartbeat yet".
fn unix_time() -> f64 {
    time::SystemTime::now()
        .duration_since(time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}
