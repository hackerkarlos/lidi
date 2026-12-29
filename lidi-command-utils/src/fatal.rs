//! The one way a worker ends the process.

use std::{fmt, process};

/// Logs that `worker` cannot continue because of `error`, flushes the logger and exits with
/// code 1, so that a supervisor such as systemd restarts the service.
pub fn exit(worker: &str, error: &dyn fmt::Display) -> ! {
    log::error!("fatal {worker} error: {error}");
    log::logger().flush();
    process::exit(1);
}
