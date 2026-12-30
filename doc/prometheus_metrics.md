# Prometheus Metrics — Lidi v3.0.0

> Complete reference of Prometheus metrics exposed by lidi-send and lidi-receive.

## Overview

Both `lidi-send` and `lidi-receive` expose Prometheus metrics via HTTP endpoints when compiled with the `prometheus` feature (default).

**Endpoints:**
- `lidi-send`: `http://<listen-address>:9001/metrics` (configurable via `prometheus_listen`)
- `lidi-receive`: `http://<listen-address>:9002/metrics` (configurable via `prometheus_listen`)

**Format:** OpenMetrics text format (Prometheus exposition format v0.0.4)

**Configuration:**
```toml
# Enable Prometheus on non-default port
prometheus_listen = "127.0.0.1:9000"

# Disable Prometheus entirely
prometheus_listen = "disabled"  # or omit the setting
```

---

## Transfer Metrics (both sides)

These series of this fork are what monitoring and lidi-mirror read. Each carries
`role="send"` (lidi-send) or `role="receive"` (lidi-receive). All exist, at 0 (except
`lidi_info` and `lidi_start_time_seconds`), from the first answer of the metrics port: a missing series means that metrics are off, which is
the default (set `prometheus_listen`, or `--prometheus-listen`). The oneshot binaries serve no
metrics.

| Series | Type | On lidi-send | On lidi-receive |
|---|---|---|---|
| `lidi_transfers_total{result="started"}` | counter | A source connection taken up by a client worker | A transfer whose start arrived, taken up by a client worker, before connecting to the consumer |
| `lidi_transfers_total{result="finished"}` | counter | The end block was handed to the encoder. Its packets may not be on the wire yet | The consumer got the whole transfer and a normal end |
| `lidi_transfers_total{result="aborted"}` | counter | The source could not be read, or the transfer not passed on | Every other end of a started transfer |
| `lidi_active_transfers` | gauge | Started and neither finished nor aborted | The same |
| `lidi_bytes_total` | counter | Payload bytes read from sources and passed on, counted a block at a time | Payload bytes written to consumers |
| `lidi_packets_total` | counter | UDP datagrams sent, heartbeats included; failed sends are not (equals `lidi_send_udp_packets`). `lidi_error_udp_packets` counts the datagrams that were finally not sent (with `sendmmsg`, one that stopped a call is attempted again and counts as sent if that works); the others of their block are still sent | UDP datagrams received, heartbeats and malformed ones included (equals `lidi_receive_udp_packets`) |
| `lidi_last_heartbeat_unix_seconds` | gauge | Not exposed | Unix time, with a fraction, at which the last heartbeat arrived; 0 until the first |
| `lidi_uptime_seconds` | gauge | Whole seconds since start, updated every second | The same |
| `lidi_start_time_seconds` | gauge | Unix time, with a fraction, at which the process started. Set once: another value means that the process was restarted, however soon after the last scrape | The same |
| `lidi_info{version,block_bytes,repair_pct,mtu}` | gauge | Always 1. The labels are the version and the configured (not the rounded down, effective) block size, repair percentage and MTU | The same |

Each started transfer ends exactly once, as finished or as aborted, so at rest
`lidi_active_transfers` is started - finished - aborted. All series but `lidi_info` and
`lidi_start_time_seconds` restart at 0 with the process.

On lidi-receive:

- A consumer that cannot be reached gives a started and aborted transfer.
- So does a transfer for an endpoint that lidi-receive is not configured with.
- So does a transfer rejected because `clients_queue_size` transfers already wait for a worker.
- So does a transfer whose start never arrives, once its data is given up: after `abort_timeout`
  (without it, only when a block is lost, its queue is full or `lidi-send` starts a new session).
  Until then `lidi_receive_pending_start_count` shows it.
- A transfer of which nothing arrives cannot be counted.
- When the last blocks of a transfer never arrive and nothing follows them, no block counts as lost.
  With `abort_timeout` set the transfer is then counted as aborted; without it, it stays active.

A source that sends a transfer is counted by both sides separately: lidi-send can report
finished for a transfer that lidi-receive aborts, because the diode gives no answer.

lidi-receive also creates `lidi_receive_packets_malformed`, `lidi_receive_blocks_lost`,
`lidi_receive_blocks_decode_failed`, `lidi_receive_client_queue_full`,
`lidi_receive_heartbeat_missed` and `lidi_receive_udp_packets` at start, and lidi-send
`lidi_send_udp_packets` and `lidi_error_udp_packets`, all at 0, so that alerts on them work before
the first event.

---

## Sender Metrics (`lidi-send`)

### Counter: `lidi_send_udp_packets`

**Type:** Counter (monotonically increasing)

**Description:** Total number of UDP packets sent to the receiver since startup.

**Labels:** None

**Units:** Packets

**Example:**
```
lidi_send_udp_packets 32672
```

**Interpretation:**
- Increases each time `lidi-send` sends a UDP packet to the receiver
- One UDP packet per RaptorQ-encoded data or heartbeat block
- Starts again at 0 when `lidi-send` restarts

**Usage:**
- Monitor throughput: packets/sec = delta(lidi_send_udp_packets) / time
- Verify data is being sent to the receiver
- Detect sender crashes (counter reset)

---

### Gauge: `lidi_send_udp_queue_len`

**Type:** Gauge (point-in-time value)

**Description:** Current number of UDP packets waiting in the send queue.

**Labels:** None

**Units:** Packets

**Example:**
```
lidi_send_udp_queue_len 1
```

**Interpretation:**
- Snapshot of queue length at metric scrape time
- 0 = queue is empty (ideal)
- > 0 = packets buffered waiting to send (may indicate slow network or receiver congestion)

**Usage:**
- Monitor queue backlog
- Alert if queue grows unbounded (receiver might be down or slow)
- Track application performance impact (high queue = more memory usage)

---

### Gauge: `lidi_send_block_recycler_len`

**Type:** Gauge

**Description:** Current number of recycled/reusable block buffers available in the pool.

**Labels:** None

**Units:** Blocks

**Example:**
```
lidi_send_block_recycler_len 3
```

**Interpretation:**
- Memory optimization: reusable RaptorQ block buffers
- Higher value = more buffer reuse (less allocation)
- Lower value = buffers being held by active transfers
- Should be >= 1 to allow concurrent transfers

**Usage:**
- Monitor memory allocation patterns
- Alert if recycler is empty (potential memory pressure)
- Track concurrent transfer efficiency

---

## Receiver Metrics (`lidi-receive`)

### Counter: `lidi_receive_blocks_reassembled`

**Type:** Counter

**Description:** Total number of RaptorQ blocks successfully reassembled (decoded) since startup.

**Units:** Blocks

**Interpretation:**
- One per complete RaptorQ block (contains up to `block_size` bytes)
- Increases when enough packets are received to reconstruct a block
- Does NOT count heartbeat blocks

**Usage:**
- Track data delivery rate
- Monitor decoding performance
- Calculate blocks/sec throughput

---

### Counter: `lidi_receive_blocks_decoded`

**Type:** Counter

**Description:** Total number of RaptorQ blocks successfully decoded using repair packets.

**Units:** Blocks

**Interpretation:**
- Subset of `blocks_reassembled`
- Counts ONLY blocks that required repair packet usage
- High value = high packet loss tolerance in action

**Usage:**
- Monitor packet loss impact
- Verify repair functionality works
- Track FEC (Forward Error Correction) necessity

---

### Counter: `lidi_receive_blocks_decode_failed`

**Type:** Counter

**Description:** Total number of RaptorQ blocks that failed to decode despite repair packets.

**Units:** Blocks

**Interpretation:**
- Blocks lost due to packet loss exceeding repair capacity
- Indicates data corruption on this transfer
- Occurs when (packets_received < symbol_count + 2)

**Usage:**
- Alert on any increment (indicates data loss)
- Monitor network reliability
- Tune `repair` parameter if this counter increments

---

### Counter: `lidi_receive_blocks_lost`

**Type:** Counter

**Description:** Total number of blocks given up, other than those that failed to decode while
packets kept coming (see `lidi_receive_blocks_decode_failed`).

**Units:** Blocks

**Interpretation:**
- Counts a block that was still incomplete when `reset_timeout` expired, if it could not be decoded
  then (`lidi_receive_blocks_decode_failed` counts it too). One that could be decoded is delivered
  and not counted
- Counts a block that was still incomplete when much later ones arrived
- Counts decoded blocks that were not delivered because the sender's block size was not proved to be
  the same (see `SECURITY.md`, "Known limits")

**Usage:**
- Monitor for network interruptions
- Alert on any increment: each one aborts the running transfers

---

### Counter: `lidi_receive_blocks_for_inactive_client`

**Type:** Counter

**Description:** Total number of blocks received for inactive/unknown clients.

**Units:** Blocks

**Interpretation:**
- Blocks with invalid `client_id` or client already closed
- May indicate out-of-order packets or sender/receiver desync

**Usage:**
- Detect protocol violations
- Monitor for multicast/broadcast leakage
- Alert if non-zero

---

### Counter: `lidi_receive_heartbeat_missed`

**Type:** Counter

**Description:** Total number of missed heartbeat intervals detected.

**Units:** Intervals

**Interpretation:**
- Increments when expected heartbeat doesn't arrive within timeout
- Indicates sender disconnection or severe network delay
- Only incremented if heartbeat is enabled (`heartbeat > 0`)

**Usage:**
- Monitor sender availability
- Detect network partitions
- Alert on any increment (indicates connection loss)

---

### Counter: `lidi_receive_packets_ignored`

**Type:** Counter

**Description:** Total number of UDP packets dropped/ignored (not processed).

**Units:** Packets

**Interpretation:**
- Packets for completed/unknown blocks
- Packets with invalid format
- Packets arriving after block timeout

**Usage:**
- Detect late arrivals (packets arriving after block timeout)
- Monitor for out-of-order delivery issues
- Track duplicate/unnecessary packets

---

### Counter: `lidi_receive_client_queue_full`

**Type:** Counter

**Description:** Total number of blocks that found no place on the way to their client: its queue
was full (`client_queue_size`), or too many blocks waited for all clients together
(`max_queued_blocks`). The log says which.

**Units:** Events

**Interpretation:**
- Each one aborts its transfer. The later blocks of that transfer are ignored, and not counted
- Also counts blocks for a client that has just stopped, such as one that closed its connection
- Indicates a consumer that is too slow or does not read

**Usage:**
- Alert on any increment
- Look for the slow consumer: with `max_queued_blocks`, the transfer that failed can be another one
- Tune `client_queue_size`, `max_queued_blocks` and `abort_timeout`

---

### Gauge: `lidi_receive_queued_blocks`

**Type:** Gauge

**Description:** Current number of decoded blocks that wait for all clients together, in whatever
queue, those being written included. This is what `max_queued_blocks` limits. Updated every second,
for the first time one second after start.

**Units:** Blocks

**Interpretation:**
- Near 0 at rest
- Each takes the configured `block` size of memory
- Can exceed `max_queued_blocks` by the blocks that end transfers

**Usage:**
- Compare with `max_queued_blocks`: near it, transfers are about to fail
- Choose `max_queued_blocks` well above the values seen in normal use

---

### Gauge: `lidi_receive_reblock_queue_len`

**Type:** Gauge

**Description:** Current number of blocks in the reblocking queue.

**Units:** Blocks

**Interpretation:**
- Blocks received out-of-order, waiting for missing predecessors
- Part of the sliding window reordering mechanism
- Should be <= `WINDOW_WIDTH` (128 blocks)

**Usage:**
- Monitor out-of-order delivery severity
- Alert if queue consistently high
- Track network reordering patterns

---

### Gauge: `lidi_receive_decode_queue_len`

**Type:** Gauge

**Description:** Current number of blocks awaiting RaptorQ decoding.

**Units:** Blocks

**Interpretation:**
- Blocks with received packets, but not yet decoded
- Indicates decoding backlog
- High value = slow decoding or fast reception

**Usage:**
- Monitor decoding throughput
- Detect CPU bottleneck in RaptorQ
- Track queue buildup

---

### Gauge: `lidi_receive_dispatch_queue_len`

**Type:** Gauge

**Description:** Current number of decoded blocks waiting for TCP output.

**Units:** Blocks

**Interpretation:**
- Decoded blocks pending TCP transmission to client
- Indicates TCP output bottleneck
- High value = slow client reading or low bandwidth

**Usage:**
- Monitor TCP output backlog
- Detect client connection slowdown
- Track application latency

---

### Histogram: `lidi_receive_decode_with_n_packets`

**Type:** Histogram

**Description:** Distribution of packet counts used to decode each block.

**Buckets:** 
- `le="+"` = total count
- Exponential buckets from 2 to 256+ packets

**Example:**
```
lidi_receive_decode_with_n_packets_bucket{le="8"} 100
lidi_receive_decode_with_n_packets_bucket{le="16"} 150
lidi_receive_decode_with_n_packets_bucket{le="+Inf"} 200
lidi_receive_decode_with_n_packets_sum 2400
lidi_receive_decode_with_n_packets_count 200
```

**Interpretation:**
- Shows how many packets (source + repair) were needed per block
- Lower buckets = minimal repair usage (good network)
- Higher buckets = more repair packets required (lossy network)
- `_sum` / `_count` = average packets per block

**Usage:**
- Characterize network packet loss distribution
- Verify repair packets are effective
- Tune RaptorQ `repair` percentage based on distribution

---

## Example: Full Metrics Scrape

```
# HELP lidi_send_udp_packets Total UDP packets sent
# TYPE lidi_send_udp_packets counter
lidi_send_udp_packets 32672

# HELP lidi_send_udp_queue_len Current UDP send queue length
# TYPE lidi_send_udp_queue_len gauge
lidi_send_udp_queue_len 1

# HELP lidi_send_block_recycler_len Available block buffers
# TYPE lidi_send_block_recycler_len gauge
lidi_send_block_recycler_len 3

# HELP lidi_receive_blocks_reassembled Total blocks reassembled
# TYPE lidi_receive_blocks_reassembled counter
lidi_receive_blocks_reassembled 152

# HELP lidi_receive_blocks_decoded Blocks decoded with repair packets
# TYPE lidi_receive_blocks_decoded counter
lidi_receive_blocks_decoded 8

# HELP lidi_receive_blocks_decode_failed Failed block decodes
# TYPE lidi_receive_blocks_decode_failed counter
lidi_receive_blocks_decode_failed 0

# HELP lidi_receive_blocks_lost Abandoned blocks (timeout)
# TYPE lidi_receive_blocks_lost counter
lidi_receive_blocks_lost 0

# HELP lidi_receive_heartbeat_missed Missed heartbeat intervals
# TYPE lidi_receive_heartbeat_missed counter
lidi_receive_heartbeat_missed 0

# HELP lidi_receive_decode_with_n_packets Packets used to decode blocks
# TYPE lidi_receive_decode_with_n_packets histogram
lidi_receive_decode_with_n_packets_bucket{le="2"} 0
lidi_receive_decode_with_n_packets_bucket{le="4"} 42
lidi_receive_decode_with_n_packets_bucket{le="8"} 100
lidi_receive_decode_with_n_packets_bucket{le="16"} 150
lidi_receive_decode_with_n_packets_bucket{le="+Inf"} 152
lidi_receive_decode_with_n_packets_sum 2400
lidi_receive_decode_with_n_packets_count 152
```

---

## Alerting Rules

The alert rules are in
[`examples/prometheus/lidi-alerts.yml`](../examples/prometheus/lidi-alerts.yml).
[`RUNBOOK.md`](RUNBOOK.md#alerts) says what to do for each alert.

---

## Testing Metrics

Run the Prometheus test suite:

```bash
behave features/prometheus.feature
```

This verifies:
- Prometheus endpoints respond (T15.1)
- Metrics are incremented after transfer (T15.2, T15.4)
- Metrics available under network conditions (T15.5, T15.6)
