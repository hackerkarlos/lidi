# Acceptance

What must pass before lidi 3.1 is called production ready. Part 1 runs in Docker.
Part 2 runs on the real diode, by hand. Fill in the result fields and the table at
the end. Call it production ready only when every row has a result.

## Part 1: soak test

Two clients send files of 1 KB to 1 GB, at 20 MB/s each, for 8 hours, through
`lidi-send` and `lidi-receive` with the settings Ansible deploys. 0.1 % of the
UDP packets are dropped at random. Nothing but checksums, counters and logs is
stored.

On a Linux machine with Docker, in a checkout of the commit to be accepted. A
container cannot set `net.core.rmem_max`: on the machine that runs Docker it
should be 30670500 or more, as Ansible sets it, or `start` warns that the
receiver's socket buffer is smaller than in production.

`start` builds only when Docker's disk has room: 6 GiB free before the image,
4 GiB before the release build.

```bash
ci/soak.sh start          # builds, starts a detached container, returns
ci/soak.sh status         # any time: state, progress, CPU, memory, disk
ci/soak.sh stop           # only to give up: the verdict is then FAIL
ci/soak.sh evaluate       # after 8 hours and a few minutes
ci/soak.sh remove         # after the result is written down
```

The run does not depend on the shell that started it. It ends by itself, also
when the free disk falls below 2 GB (the verdict is then FAIL). A restart of the
Docker daemon or of the machine ends it, and it is not resumed.

`evaluate` prints `VERDICT: PASS` only when all of this holds:

- every file that ended normally has the sent size and SHA-256, and no
  connection ever carried a byte that does not belong to a transfer that was sent;
- every file that was sent either arrived, had its connection reset, or is listed
  as `missing`; each reset and each missing file has a rise of a loss counter in
  its own time, and one lost block answers for two of them at most;
- on the receiver, started = finished + aborted, with none still active;
- the memory of each process in the last hour is within 10 % of the second hour;
- no process restarted or died, and no sample is missing;
- both clients completed transfers, some were completed in every eighth of the
  run, and at least half of what the clients are paced to send arrived;
- packets were really dropped.

| Step | Command | Expected | Result |
|------|---------|----------|--------|
| 1.0 | `sysctl net.core.rmem_max` on the Docker machine | 30670500 or more | 4194304: smaller than in production, see 1.1 |
| 1.1 | `ci/soak.sh start` | `started for 28800 s`, no `WARNING` | 2026-12-31, commit `c9e0cd4`: started, with the `WARNING` about the smaller socket buffer (4194304) |
| 1.2 | `ci/soak.sh evaluate` | `VERDICT: PASS` (note `complete`, `aborted`, `complete_bytes`) | **PASS**: `complete` 14708 of 14708, `aborted` 0, `complete_bytes` 1152418223567; 850094 of 849712115 packets dropped, no socket buffer errors |

## Part 2: the real diode

Placeholders: `<IF-LOW>` and `<IF-HIGH>` are the fiber interfaces, `<HIGH-IP>`
the receiver's address on the link, `6000` the UDP port, `5000` the sender's TCP
port (`lidi_send_from_tcp`, here on `127.0.0.1`; else use its address) and `7000`
the consumer's (`lidi_receive_to_tcp`). Use your own values.

### Before the tests

Deploy as [`ansible/README.md`](../ansible/README.md) says, with `lidi_http_addr`
set on both hosts (`127.0.0.1:9001` on LOW, `127.0.0.1:9002` on HIGH), and set up
monitoring as [`RUNBOOK.md`](RUNBOOK.md) says, once on each side.

**The test transfer**, used below. Start the HIGH command first; `nc` takes one
connection and exits.

```bash
nc -l 7000 > received.bin && sha256sum received.bin     # HIGH (the consumer host)
head -c 100M /dev/urandom > test.bin                    # LOW
sha256sum test.bin && nc -N 127.0.0.1 5000 < test.bin   # LOW
```

It passes when the two checksums are equal. The sender's `finished` does not
show that the file arrived: only HIGH knows.

| Step | Command | Expected | Result |
|------|---------|----------|--------|
| 2.0.1 | LOW, HIGH: `systemctl is-active lidi-send` / `lidi-receive` | `active` | |
| 2.0.2 | HIGH: `sysctl net.core.rmem_max` | `30670500` or more (with the default `mtu`, `block`, `repair`) | |
| 2.0.3 | HIGH: `journalctl -u lidi-receive -b \| grep 'recv buffer'` | `receive buffer size set to 61341000`, and no `may be too small` | |
| 2.0.4 | HIGH: `curl -s http://127.0.0.1:9002/metrics \| grep last_heartbeat` twice, 10 s apart | a Unix time that advances | |
| 2.0.5 | the test transfer | equal checksums | |

### LOW reboots: static ARP and boot order

| Step | Command | Expected | Result |
|------|---------|----------|--------|
| 2.1.1 | LOW: `sudo reboot` | it comes back | |
| 2.1.2 | LOW: `ip neigh show dev <IF-LOW>` | `<HIGH-IP> lladdr <HIGH-MAC> PERMANENT` | |
| 2.1.3 | LOW: `systemctl status lidi-static-neigh lidi-send` | both active, no `dependency` failure | |
| 2.1.4 | LOW: `journalctl -b -o short-monotonic -u lidi-static-neigh -u lidi-send` | the neighbour unit finished before `lidi-send` started | |
| 2.1.5 | LOW: `systemctl show lidi-static-neigh -p After` | lists `sys-subsystem-net-devices-<IF-LOW>.device` | |
| 2.1.6 | LOW: `systemctl list-timers lidi-static-neigh-refresh` | a next run within a minute | |
| 2.1.7 | the test transfer | equal checksums | |
| 2.1.8 | LOW: `sudo ip link set <IF-LOW> down && sleep 10 && sudo ip link set <IF-LOW> up`, wait 70 s, `ip neigh show dev <IF-LOW>` | the `PERMANENT` entry is back (if the interface needs its address set again, do that first) | |
| 2.1.9 | the test transfer | equal checksums | |

### Cable pulled for 5 minutes

Make `big.bin` large enough to take over a minute (`head -c 5G /dev/urandom > big.bin`),
and send it as in the test transfer.

| Step | Command | Expected | Result |
|------|---------|----------|--------|
| 2.2.1 | pull the fiber during the transfer; keep it out 5 minutes | HIGH: `nc` ends within about a minute; `received.bin` is shorter than `big.bin` | |
| 2.2.2 | HIGH: monitoring | `LidiNoHeartbeat` and `LidiTransfersAborted` fire | |
| 2.2.3 | put the fiber back; LOW: `ip neigh show dev <IF-LOW>` | the entry is still `PERMANENT` | |
| 2.2.4 | HIGH: heartbeat time, as in 2.0.4 | advances again, without a restart | |
| 2.2.5 | the test transfer | equal checksums | |

### HIGH reboots during a transfer

| Step | Command | Expected | Result |
|------|---------|----------|--------|
| 2.3.1 | send `big.bin`; during it, HIGH: `sudo reboot` | the consumer gets a connection reset or a short file, never a full one. With `nc` on HIGH itself: `received.bin` is shorter than `big.bin` | |
| 2.3.2 | after the boot, HIGH: `systemctl is-active lidi-receive`, `sysctl net.core.rmem_max` | `active`; still raised | |
| 2.3.3 | the test transfer | equal checksums | |
| 2.3.4 | send `big.bin`; during it, cut HIGH's power | the consumer, if it is another host, can get **no** reset: it must treat a transfer without a normal end as incomplete (note what it did) | |
| 2.3.5 | power on; the test transfer | equal checksums | |

### 24 hours at the target rate

Target rate: ______ MiB/s. Install `pv` on LOW. Restart nothing during the run.

`pv` holds the rate only while a file is being sent, and HIGH needs a few seconds
between two files. So set `RATE` 5 % above the target, and use a file that takes
about 5 minutes to send. What counts is what arrived over 24 hours, read on HIGH:
bytes and clock at the start and at the end, while LOW is still sending.

Define these first, on each host, in the shell that will use them:

```bash
# HIGH: one line per loss counter; fails when the page or one of them is missing
counters() {
    page=$(curl -fsS http://127.0.0.1:9002/metrics) || return 1
    for series in '^lidi_receive_blocks_lost ' '^lidi_receive_blocks_decode_failed ' \
        '^lidi_receive_client_queue_full ' '^lidi_transfers_total[{].*result="aborted"'; do
        printf '%s\n' "$page" | grep -- "$series" || return 1
    done
}
# HIGH: the time, and the bytes that have arrived so far
reading() {
    done_bytes=$(awk '{ sum += $1 } END { printf "%.0f", sum }' received.log)
    current=$(stat -c %s received.bin 2>/dev/null || echo 0)
    echo "$(date +%s) $((done_bytes + current))"
}
```

```bash
# LOW
counters() {
    page=$(curl -fsS http://127.0.0.1:9001/metrics) || return 1
    for series in '^lidi_error_udp_packets[ {]' '^lidi_transfers_total[{].*result="aborted"'; do
        printf '%s\n' "$page" | grep -- "$series" || return 1
    done
}
```

Just before the run, on each host:

```bash
# HIGH
counters > before.txt || echo FAILED
nstat -az UdpRcvbufErrors; ip -s link show <IF-HIGH>                    # note both
ps -o rss= -C lidi-receive
# LOW
counters > before.txt || echo FAILED
```

Then the run:

```bash
# HIGH, first shell: one line in received.log for each file that arrived
rm -f received.bin received.sha256
: > received.log
while true; do
    nc -l 7000 > received.bin
    mv received.bin done.bin                       # hash it while the next one arrives
    stat -c %s done.bin >> received.log
    sha256sum < done.bin | cut -d' ' -f1 >> received.sha256 &
done
# LOW, once HIGH is listening: sends until the file `stop` exists
RATE=11010048                                   # bytes/s: here 10 MiB/s and 5 %
head -c "$((RATE * 300))" /dev/urandom > test.bin
hash=$(sha256sum test.bin | cut -d' ' -f1)
rm -f sent.sha256 stop
while [ ! -e stop ]; do
    echo "$hash" >> sent.sha256
    pv -q -L "$RATE" test.bin | nc -N 127.0.0.1 5000
    sleep 5
done
# HIGH, second shell, in the same directory, once the first file is arriving
reading > first.txt; sleep 86400; reading > last.txt
sleep 30; reading                               # more bytes than last.txt: LOW is still sending
```

Then, on LOW, `touch stop` in a second shell and wait for the loop to end. When the
last file has arrived, stop the HIGH loop with Ctrl-C and `wait` for its checksum.

```bash
# HIGH
cat first.txt last.txt | awk 'NR == 1 { t = $1; b = $2 } NR == 2 { printf "%d s, %.2f MiB/s\n", $1 - t, ($2 - b) / ($1 - t) / 1048576 }'
counters > after.txt && [ "$(wc -l < before.txt)" -eq 4 ] && diff before.txt after.txt && echo UNCHANGED || echo FAILED
# LOW
counters > after.txt && [ "$(wc -l < before.txt)" -eq 2 ] && diff before.txt after.txt && echo UNCHANGED || echo FAILED
```

| Step | Command | Expected | Result |
|------|---------|----------|--------|
| 2.4.1 | the `first.txt last.txt` line on HIGH, and the reading 30 s after the end | at least 86400 s and the target rate; the later reading has more bytes | |
| 2.4.2 | compare `sent.sha256` and `received.sha256` with `diff` | no difference | |
| 2.4.3 | both: the `after.txt` line | `UNCHANGED`: both readings have every counter and none rose | |
| 2.4.4 | both: `curl -s http://127.0.0.1:900X/metrics \| grep uptime` | at least 86400: no restart | |
| 2.4.5 | HIGH: `nstat -az UdpRcvbufErrors`; `ip -s link show <IF-HIGH>` | the same drop and error counts as before the run | |
| 2.4.6 | both: `ps -o rss= -C lidi-send` / `lidi-receive`, after 1 hour and at the end | about the same | |

### Each alert, once, on purpose

Every alert must reach the person who is to act on it. After each step, wait until
the alert clears. `iptables` rules are removed with the same command, `-D` for `-I`.

| Step | Alert | How to raise it | Expected | Result |
|------|-------|-----------------|----------|--------|
| 2.5.1 | `LidiDown` | LOW: `sudo systemctl stop lidi-send` for 3 minutes, then `start` | fires on LOW | |
| 2.5.2 | `LidiRestarted` | HIGH: after it has run some minutes, `sudo systemctl restart lidi-receive` | fires on HIGH | |
| 2.5.3 | `LidiNoHeartbeat` | LOW: `sudo systemctl stop lidi-send` for 2 minutes | fires on HIGH | |
| 2.5.4 | `LidiBlocksLost` and `LidiTransfersAborted` (critical) | HIGH: `sudo iptables -I INPUT -p udp --dport 6000 -m statistic --mode random --probability 0.3 -j DROP`, send `big.bin`, remove the rule | both fire on HIGH; `received.bin` is shorter | |
| 2.5.5 | `LidiSendErrors` | LOW: `sudo iptables -I OUTPUT -p udp --dport 6000 -j DROP` for 1 minute | fires on LOW | |
| 2.5.6 | `LidiTransfersAborted` (warning) | LOW: the command below, which resets its connection | fires on LOW, and the critical one on HIGH | |
| 2.5.7 | `LidiMalformedPackets` | LOW: `echo junk \| nc -u -w1 <HIGH-IP> 6000` | fires on HIGH | |
| 2.5.8 | `LidiClientQueueFull` | HIGH: `nc -l 7000 \| pv -q -L 100k > /dev/null` as the consumer (install `pv`), LOW: send `big.bin` at the target rate; stop the consumer afterwards | fires on HIGH | |

For 2.5.6, with the consumer listening on HIGH:

```bash
python3 -c 'import socket, struct, time
s = socket.create_connection(("127.0.0.1", 5000))
s.sendall(bytes(1000000))
time.sleep(2)
s.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack("ii", 1, 0))
s.close()'
```

### Rollback to 2.1.1 and back

Needs the saved `diode-send` and `diode-receive` binaries of 2.1.1 and the
`ansible/` directory at tag `stable-2.1.1`. Both sides in one maintenance window.

| Step | Command | Expected | Result |
|------|---------|----------|--------|
| 2.6.1 | ["Rolling back to 2.1.1"](../ansible/README.md#rolling-back-to-211), both sides | the play succeeds; the receiver is restarted | |
| 2.6.2 | `systemctl cat lidi-send` / `lidi-receive` | `ExecStart` runs `diode-send` / `diode-receive` | |
| 2.6.3 | the test transfer | equal checksums | |
| 2.6.4 | upgrade again: `ansible-playbook -i inventory.yml site.yml`, per side with `--limit` | the play succeeds, both restart | |
| 2.6.5 | the test transfer; 2.0.2 and 2.0.4 | all pass | |

### Source install method (only if it will be used)

Skip, and write "not used", when both sides install a binary.

| Step | Command | Expected | Result |
|------|---------|----------|--------|
| 2.7.1 | `ansible-playbook` with `lidi_install_method: source` and `lidi_source_version` set to the accepted commit | builds on the target; the service is active | |
| 2.7.2 | the same command again | nothing is rebuilt into place and nothing restarts (`lidi_uptime_seconds` keeps rising) | |
| 2.7.3 | the test transfer | equal checksums | |

## What has only been tested in containers

Everything before Part 2 ran on one machine, over a loopback interface or a
Docker network. **Not shown until Part 2 is filled in:**

- the real link: fiber, network cards, their drivers and rings, the diode itself;
- throughput at the target rate, and loss at that rate;
- static ARP on a link with no return path, after a reboot and after unplugging;
- the boot order of the units: `lidi-static-neigh` waits for its interface's
  device, which containers do not have;
- `net.core.rmem_max` raised on a real host;
- a power cut: no process can then reset the consumer's connection;
- the rollback on real servers, and the source install on them;
- the alerts reaching a person.

Also known:

- A block lost just before the link goes idle can leave both loss counters at 0;
  `LidiTransfersAborted` shows it.
- `lidi_receive_blocks_lost` can count a block that was delivered after all: one
  that had enough packets to be decoded, but not enough to be decoded at once,
  when the link went idle.
- The heartbeat period must stay above the reset timeout (5 s and 2 s by
  default). With heartbeats more often than that, a link with a lost block never
  looks idle, and data behind the block waits until 127 more blocks have come.
- aarch64 builds were tested by emulation only.

## Results

| Part | Date | Commit | Run by | Result | Notes |
|------|------|--------|--------|--------|-------|
| 1. Trial, 5 minutes (not the acceptance run) | 2026-12-30 | lidi as in `dbf6a19`, soak test as in this file's commit | Claude | PASS | `net.core.rmem_max` 4194304, **below** the 30670500 of 1.0: a smaller socket buffer than in production; no datagram dropped for want of it |
| 1. Soak, 8 hours | 2026-12-31 | `c9e0cd4` | Claude | PASS | 14708 files, 1.15 TB, none lost, reset or wrong. Memory from the second to the last hour: `lidi-send` +0.1 %, `lidi-receive` +0.0 %. An earlier run at `9bb759f` failed on memory growth, fixed in `c9e0cd4`. `net.core.rmem_max` 4194304, below the 30670500 of 1.0 |
| 2.0 Deployment | | | | | |
| 2.1 LOW reboot, static ARP | | | | | |
| 2.2 Cable pulled | | | | | |
| 2.3 HIGH reboot | | | | | |
| 2.4 24 hours | | | | | |
| 2.5 Alerts | | | | | |
| 2.6 Rollback and back | | | | | |
| 2.7 Source install | | | | | |
