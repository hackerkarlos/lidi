# Runbook

How to run, watch and roll back lidi 3.1.

`lidi-send` runs on the LOW side of the diode, `lidi-receive` on the HIGH side.
`lidi-send` accepts TCP, TLS or Unix connections and sends what they carry over
UDP. `lidi-receive` connects out to a consumer and writes the data to it. The
link is one-way: HIGH can tell LOW nothing.

## Deployment

Use the Ansible playbook. Its variables, the air-gapped install, static ARP,
firewall ports and the upgrade from 2.1.1 are in
[`ansible/README.md`](../ansible/README.md). It installs:

| Side | Binary | Configuration | Unit |
|------|--------|---------------|------|
| LOW  | `/usr/local/bin/lidi-send`    | `/etc/lidi/lidi-send.toml`    | `lidi-send.service` |
| HIGH | `/usr/local/bin/lidi-receive` | `/etc/lidi/lidi-receive.toml` | `lidi-receive.service` |

```bash
systemctl status lidi-send          # or lidi-receive
journalctl -u lidi-send -f
systemctl restart lidi-send         # after a change of its configuration
```

A restart loses the transfers under way, and raises `LidiRestarted` for 15
minutes. Restart when nothing is being sent.

### By hand

Build on Linux, with Rust 1.96 or later and the OpenSSL development package:

```bash
cargo build --release --locked -p lidi-send -p lidi-receive
# binaries in target/release/
```

Each side reads one TOML file. A minimal pair, with `192.0.2.2` standing for the
receiver's address on the diode link:

`send.toml`, on LOW:

```toml
mtu = 1500
ports = [6000]
block = 220000
repair = 5
heartbeat = 5

[send]
from = ["tcp:127.0.0.1:5000"]
to = "192.0.2.2"
prometheus_listen = "127.0.0.1:9001"
```

`receive.toml`, on HIGH:

```toml
mtu = 1500
ports = [6000]
block = 220000
repair = 5
heartbeat = 5

[receive]
from = "192.0.2.2"
to = ["tcp:127.0.0.1:7000"]
abort_timeout = 60
prometheus_listen = "127.0.0.1:9002"
```

Start the consumer and `lidi-receive` before anything is sent:

```bash
nc -l 7000 > received.bin            # HIGH: a consumer for a test
lidi-receive receive.toml            # HIGH
lidi-send send.toml                  # LOW
nc -N 127.0.0.1 5000 < some-file     # LOW: send it
```

Then compare `sha256sum` of the two files.

`mtu`, `block`, `repair` and `ports` must be the same on both sides. Change them
on both sides together: with another `mtu`, `block` or port, transfers do not
get through (for `block`, also see [`SECURITY.md`](../SECURITY.md)). The receiver's `to` needs one entry for each entry of the sender's
`from`, in the same order (the playbook does this).

## Monitoring

Metrics are off unless `prometheus_listen` is set. The convention is port 9001
on `lidi-send` and 9002 on `lidi-receive`. With Ansible, set the host variable
`lidi_http_addr` to `"127.0.0.1:9001"` on the sender and to `"127.0.0.1:9002"`
on the receiver.

```bash
curl http://127.0.0.1:9001/metrics
```

The series are listed in [`prometheus_metrics.md`](prometheus_metrics.md). The
endpoint has no login and no encryption: see [`SECURITY.md`](../SECURITY.md).

On a real diode each side is watched on its own side: one Prometheus or Zabbix
on LOW, another on HIGH. Nothing on HIGH can reach LOW.

The counters are held in memory and start again at 0 with the process. If lidi
is restarted or dies during a transfer, that transfer is counted nowhere on that
side. A restart shorter than 2 minutes raises no `LidiDown`: `LidiRestarted`
reports it. A failure before the first scrape of a new process is not lost: a
count above 0 raises its alert while the process is younger than the alert's
window.

### Prometheus and Grafana

- [`examples/grafana/prometheus.yml`](../examples/grafana/prometheus.yml):
  scrape configuration. It loads the alert rules. Keep only the target of the
  side that this Prometheus runs on, and keep the job name `lidi`.
- [`examples/prometheus/lidi-alerts.yml`](../examples/prometheus/lidi-alerts.yml):
  alert rules, the same file for both sides. To be notified, add your
  Alertmanager to the Prometheus configuration.
- [`examples/grafana/lidi-dashboard.json`](../examples/grafana/lidi-dashboard.json):
  dashboard. Import it with *Dashboards, New, Import*, then pick the data source
  in the `DS_PROMETHEUS` list at the top. Panels of the side that this
  Prometheus does not see stay empty.

```bash
prometheus --config.file=examples/grafana/prometheus.yml
promtool test rules examples/prometheus/lidi-alerts.test.yml   # after changing a rule
```

### Zabbix

1. Import [`examples/zabbix/lidi-template.yaml`](../examples/zabbix/lidi-template.yaml)
   (Zabbix 6.0 or later).
2. Link the template `lidi diode` to each lidi host.
3. On the receiver host set the macro `{$LIDI_HTTP_PORT}` to `9002`.

| Macro | Default | Meaning |
|-------|---------|---------|
| `{$LIDI_HTTP_HOST}` | `127.0.0.1` | address of `prometheus_listen` |
| `{$LIDI_HTTP_PORT}` | `9001` | port of `prometheus_listen` |
| `{$LIDI_HEARTBEAT_AGE_WARN}` | `30` | heartbeat age, in seconds, that triggers |

The Zabbix server, or the proxy that monitors the host, reads the endpoint. With
`127.0.0.1`, install a proxy on the lidi host; a Zabbix agent does not read
these items. The items and triggers of one side are discovered after the first
scrapes.

The triggers carry the same signals as the alerts below. A trigger fires when
its counter increases, and, in the first 5 minutes after a start of lidi (15 for
aborted transfers), on any count above 0. The alert rules do the same.

### Heartbeats switched off

With `lidi_heartbeat_secs: 0` (`heartbeat = 0`) no heartbeat is sent, and the
monitoring cannot tell that apart from a dead sender. Remove the rule
`LidiNoHeartbeat` from `lidi-alerts.yml` (or silence it), and disable the Zabbix
trigger `lidi: no heartbeat` on the receiver host.

The alert threshold is 30 s, and the playbook's period is 5 s. If you set a
period of 25 s or more, raise the threshold in the rule and in
`{$LIDI_HEARTBEAT_AGE_WARN}`.

## Alerts

Read the metrics named below on the side that raised the alert, with `curl` as
above.

### LidiDown

**Meaning:** Prometheus has not reached the metrics port for 2 minutes. Zabbix:
`scrape failing`, no data for 2 minutes.

**First check:** `systemctl status lidi-send` (or `lidi-receive`) and
`journalctl -u lidi-send -n 50`. If the service runs, `curl` the port.

**Fix:**

- The service restarts in a loop: the journal says why. A wrong setting stops it
  at the start. `lidi-receive` cannot start while the diode interface has no
  address yet; it keeps retrying.
- The service runs but the port does not answer: `prometheus_listen` is not set,
  or differs from the scrape target.

### LidiRestarted

**Meaning:** the start time of lidi (`lidi_start_time_seconds`) changed in the
last 15 minutes: the process restarted. A planned restart raises it too. A transfer that was under way is
lost, and the side that restarted does not count it. Zabbix: `restarted`.

**First check:**

```bash
journalctl -u lidi-send --since -20min      # or lidi-receive: why it stopped
```

**Fix:** if the restart was not planned, remove its cause (see `LidiDown`).
Find in the journals of both sides what was under way, and **send it again from
the source**.

### LidiNoHeartbeat

**Meaning:** `lidi-receive` got no heartbeat for 30 seconds, or none since it
started more than 60 seconds ago. Nothing is getting through.

**First check:** on HIGH, does `lidi_receive_udp_packets` increase?

- **No:** no packet arrives. On LOW check that `lidi-send` runs, whether
  `LidiSendErrors` fires, and the static neighbour entry
  (`ip neigh show dev <interface>`). Check the fiber, the HIGH interface and
  address, the UDP port and the HIGH firewall.
- **Yes:** the packets are not accepted. If `lidi_receive_packets_malformed`
  increases too, see `LidiMalformedPackets`. Else compare `lidi_info` of both
  sides: another block size gives no heartbeat either.

**Fix:** restart what is down, or set the same version, `mtu`, `block` and
`ports` on both sides. A side still on 2.1.1 causes this: upgrade both, or roll
both back.

The heartbeat time is that of the HIGH clock, compared with the clock of the
Prometheus or Zabbix server: they must agree.

### LidiBlocksLost

**Meaning:** packets were lost on the link beyond what the repair packets cover
(`lidi_receive_blocks_lost`, `lidi_receive_blocks_decode_failed`). The
transfers under way at that moment were aborted. `lidi_receive_blocks_lost`
also counts decoded blocks dropped because the sender's block size was not
proved to be the same: the journal then says so, and both sides must be checked
(`lidi_info`).

**First check:** on HIGH:

```bash
journalctl -u lidi-receive | grep -E 'lost |block size|recv buffer'
nstat -az UdpRcvbufErrors       # datagrams the kernel dropped
ip -s link show <interface>     # drops and errors of the card
```

**Fix:** see [Kernel tuning](#kernel-tuning-receiver); check the fiber and the
card. If the loss stays, raise `lidi_repair_pct` on both sides. Then send the
lost data again from the source.

A block lost just before the link goes idle leaves both counters at 0. Only
`LidiTransfersAborted` shows it.

### LidiTransfersAborted

**Meaning:** critical on the receiver (`role="receive"`): a consumer did not get
the whole of a transfer. This is the catch-all for lost data. A warning on the
sender (`role="send"`): `lidi-send` could not read a source to its end, or could
not pass its data on. That is not a loss on the link, but the receiver aborts
the same transfer, so it raises the critical alert too.

**First check:**

```bash
journalctl -u lidi-receive | grep -E 'client [0-9a-f]+|lost '          # HIGH
journalctl -u lidi-send | grep -E 'client [0-9a-f]+: error'          # LOW
```

Then see whether `LidiBlocksLost` or `LidiClientQueueFull` fires too.

**Fix:** remove the cause (consumer down, slow or closing; source broken off;
link loss; a queue limit, see `LidiClientQueueFull`), then **send the transfer again from the source**. lidi does not
repeat it. A consumer that pauses longer than `abort_timeout` needs a longer
`lidi_receive_abort_timeout`.

### LidiSendErrors

**Meaning:** `lidi-send` could not send some UDP packets
(`lidi_error_udp_packets`). If a block loses more than the repair packets cover,
`lidi-receive` aborts the transfer, while `lidi-send` still counts it as
finished.

**First check:** on LOW:

```bash
journalctl -u lidi-send | grep 'failed to send'    # the error of the kernel
ip link show <interface>
ip neigh show dev <interface>
```

**Fix:** restore what the error names: the interface, the address or route to
the receiver, the static neighbour entry, or a local firewall rule. Then send
again what was under way.

### LidiMalformedPackets

**Meaning:** `lidi-receive` dropped datagrams that do not have the size its
configuration expects (`lidi_receive_packets_malformed`).

**First check:** on HIGH, `journalctl -u lidi-receive | grep malformed` gives
the size received and the size expected. Compare `lidi_info` (version, `mtu`)
of both sides.

**Fix:** set the same `mtu` and version on both sides. A 2.1.1 sender causes
this. If both match, something else sends to the port: the diode link must carry
nothing else.

### LidiClientQueueFull

**Meaning:** `lidi-receive` could not queue a block for a transfer
(`lidi_receive_client_queue_full`), and that transfer is aborted. Three causes:

- the consumer reads more slowly than data arrives;
- the consumer is down or closed the connection. This raises the counter only
  sometimes; `LidiTransfersAborted` fires either way;
- the transfer is for an endpoint that `lidi-receive` is not configured with.
- the blocks of all transfers together reached `max_queued_blocks`. The transfer
  that failed can be another than the slow one;

**First check:** `journalctl -u lidi-receive | grep -E 'client |invalid endpoint'`.

**Fix:** restore or speed up the consumer. For short slow spells raise
`lidi_receive_client_queue_size` or `lidi_receive_max_queued_blocks` (they cost
memory, see `ansible/README.md`).
For `invalid endpoint`, give the receiver's `to` one entry for each of the
sender's `from`. Then send the transfer again.

## Known limits

- **A failed transfer is not repeated.** The link is one-way: the source must
  send it again. `lidi-send` can report "finished" for a transfer that
  `lidi-receive` aborted, so check on HIGH.
- **Set `abort_timeout` on every production receiver**, longer than the longest
  pause of a consumer and of a source, and longer than `reset_timeout`. The
  playbook sets 60 s. Without it, a transfer whose end was lost stays open (see
  [`SECURITY.md`](../SECURITY.md)).
- **Transfers that wait are limited.** The playbook sets `clients_queue_size`:
  beyond it a new transfer is rejected, and `LidiTransfersAborted` fires (memory
  and limits: `ansible/README.md`). By hand, set it with `max_queued_blocks` and
  `dispatch_queue_size`; all three are unlimited by default.
- **`mtu`, `block`, `repair` and `ports` are changed on both sides together.**
  A different `repair` raises no heartbeat alert: compare `lidi_info`.
- Unix sockets have no reset, and UDP packets are not authenticated: see
  [`SECURITY.md`](../SECURITY.md).

## Kernel tuning (receiver)

`lidi-receive` asks for a socket buffer of 127 blocks of packets. The playbook
computes the size and sets `net.core.rmem_max` (see "Kernel buffer" in
`ansible/README.md`). By hand, with `mtu` 1500, `block` 220000 and `repair` 5:

```bash
sysctl -w net.core.rmem_max=30670500
```

Restart `lidi-receive` afterwards. It logs `UDP socket recv buffer may be too
small` when the kernel gives it less. For the ring of the network card
(`ethtool -g`, `ethtool -G`) see `doc/tweaking.rst`.

## Upgrade and rollback

2.1.1 and 3.1 cannot talk to each other. While the two sides differ,
`lidi-send` still accepts data, and it is lost. Upgrade, or roll back, **both
sides together**:

1. Before an upgrade, **save the 2.1.1 inventory** as it is, `ansible/` at tag
   `stable-2.1.1` and the 2.1.1 binaries.
2. **Stop the producers** and let the transfers under way finish.
3. Run the playbook on both sides. For a rollback: the playbook of the tag with
   the saved 2.1.1 inventory and binaries, then restart `lidi-receive`.
4. **Compare the versions** of both sides.
5. **Send a test transfer and compare its SHA-256** on both sides.
6. **Only then start the producers again.**

The commands are in ["Upgrading from 2.1.1"](../ansible/README.md#upgrading-from-211)
and ["Rolling back to 2.1.1"](../ansible/README.md#rolling-back-to-211), the
tested path.

The alert rules, dashboard and Zabbix template here are for 3.1. After a
rollback, use the dashboard and scrape configuration of the tag. It has no alert
rules, and its Zabbix template does not import: keep the one that your Zabbix
server already has.
