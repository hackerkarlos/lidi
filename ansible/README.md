# Ansible deployment for lidi

Installs lidi 3.1 on Linux servers, from this fork
(<https://github.com/hackerkarlos/lidi>): the sender side (LOW), the receiver
side (HIGH), or both. Two install methods are supported: build a pinned commit
on the target, or copy a pre-built binary from the control node (for an
air-gapped receiver).

> **Upgrade both sides together.** lidi 3 and lidi 2.1.1 cannot talk to each
> other, and both sides must run the same code with the same link parameters.
> See "Upgrading from 2.1.1".

## What this provisions

For each host:

- A non-login `lidi` system user, which runs the service, and its home
  `/var/lib/lidi/`.
- Source mode: a second non-login user, `lidi-build`, with its own home
  `/var/lib/lidi-build/`, where rustup, the clone (`src/lidi`) and the build
  live. These are fixed, not settings: `lidi_build_user`, `lidi_build_group`,
  `lidi_build_home` and `lidi_source_dir` in an inventory stop the play. The
  service user cannot write there, so a compromised service cannot plant what
  root installs next.
- `/usr/local/bin/lidi-send` or `/usr/local/bin/lidi-receive`.
- `/etc/lidi/lidi-send.toml` or `/etc/lidi/lidi-receive.toml` (`root:lidi`,
  `0640`).
- A hardened systemd unit, `lidi-send.service` or `lidi-receive.service`
  (`ProtectSystem=strict`, `MemoryDenyWriteExecute`, ...). It is restarted 5 s
  after it stops, however often: a receiver whose diode interface has no
  address yet keeps retrying until it can bind.
- On the receiver: `/etc/sysctl.d/60-lidi.conf`, which sets
  `net.core.rmem_max` (see "Kernel buffer").
- `/etc/lidi/*.applied`: what each unit was last restarted on. A run that
  fails before the restart is made good by the next one.
- Source mode: the build packages and a rustup toolchain. Binary mode: the
  OpenSSL 3 package.

The file transfer tools (`lidi-file-send`, `lidi-file-receive`) are not
installed.

## Requirements

| Component     | Version |
|---------------|---------|
| Ansible       | ansible-core 2.14+ (tested with 2.19) |
| Target OS     | Debian 12+, Ubuntu 22.04+, RHEL 9+, Fedora 39+ (tested on Debian 12) |
| Target arch   | x86_64 |
| Target tools  | Python 3, `sysctl` (procps) |
| Privileges    | sudo / become to root on the target |
| Network       | IPv4 only: lidi 3 drops IPv6 addresses |

The `source` install method also needs outbound HTTPS to `github.com`,
`sh.rustup.rs`,
`static.rust-lang.org` and `crates.io` from the target host. The `binary` method needs
only a package repository, and only if the `openssl` package is missing.

## Quick start

```bash
cd ansible/
cp inventory.example.yml inventory.yml
$EDITOR inventory.yml                          # hosts, addresses, commit

ansible-playbook -i inventory.yml site.yml --limit lidi_receive
ansible-playbook -i inventory.yml site.yml --limit lidi_send
```

The first play checks every setting. If one is wrong, nothing is changed on
any host.

After the run, on each side:

```bash
sudo systemctl status lidi-send         # or lidi-receive
journalctl -u lidi-send -f
```

## Inventory layout

Two groups, one host per side, **one inventory per diode link**.

```yaml
all:
  children:
    lidi_send:
      hosts:
        diode-low.example.internal:
          lidi_source_version: "<40-hex commit>"
          lidi_send_from_tcp: "192.0.2.5:5000"
          lidi_send_to: "198.51.100.6:6000"
          lidi_receive_mac: "aa:bb:cc:dd:ee:ff"
          lidi_send_interface: "ens1f0"

    lidi_receive:
      hosts:
        diode-high.example.internal:
          lidi_source_version: "<40-hex commit>"
          lidi_receive_from: "198.51.100.6:6000"
          lidi_receive_to_tcp: "198.51.100.7:7000"
```

`lidi_send_to` on the sender and `lidi_receive_from` on the receiver are the
address and UDP port where the packets land.

## Variables

Set them as host vars, in `group_vars/lidi_send.yml` / `lidi_receive.yml` next
to your inventory, or with `-e`. Group `vars:` written inside the inventory
file do **not** override the variables that the playbook's `group_vars/all.yml`
sets (the ones in "Shared").

### Both sides must agree

| Variable           | Default  | Notes |
|--------------------|----------|-------|
| `lidi_mtu`         | `1500`   | MTU of the diode link, 1280 to 9000 |
| `lidi_block_bytes` | `220000` | RaptorQ block size; lidi rounds it down to a whole number of packets. At most S+1 packets of S bytes (S = `lidi_mtu` - 34, rounded down to 8): 1465 packets, about 2.1 MB, at MTU 1500 |
| `lidi_repair_pct`  | `5`      | repair packets, percent of each block, 0 to 99 |
| UDP port           | none     | the port of `lidi_send_to` and of `lidi_receive_from` |

With the default block and MTU, `lidi_repair_pct: 5` lets a block survive the
loss of 9 of its packets (lidi's own default, 1, only 2).

When the inventory holds both sides, the play stops if any of the four differ,
also with `--limit`.

A block larger than the maximum above is refused: then
`lidi-receive` could not always tell that the other side uses another block
size (see `SECURITY.md`).

**With one side per inventory** (two control nodes, as on
a real diode) it cannot check: it prints
`mtu=... block=... repair=... port=...`. Compare that line between the two
runs yourself.

### Shared

| Variable                   | Default | Notes |
|----------------------------|---------|-------|
| `lidi_user` / `lidi_group` | `lidi`  | service identity |
| `lidi_home`                | `/var/lib/lidi` | home directory of its own: new, or already owned by `lidi_user` (which is not root), and no symlink; apart from `/var/lib/lidi-build`, not above or below it |
| `lidi_install_prefix`      | `/usr/local/bin` | binary install directory |
| `lidi_config_dir`          | `/etc/lidi` | configuration directory |
| `lidi_install_method`      | `source` | `source` or `binary` |
| `lidi_source_repo`         | `https://github.com/hackerkarlos/lidi.git` | git URL |
| `lidi_source_version`      | none, required in source mode | full 40-hex commit; branches, tags and short SHAs are rejected |
| `lidi_force_rebuild`       | `false` | `cargo clean` before building |
| `lidi_rust_channel`        | `1.97`  | toolchain; lidi 3.1 needs 1.96+ |
| `lidi_build_packages_debian` / `_redhat` | see `roles/lidi_common/defaults` | source mode |
| `lidi_runtime_packages_debian` / `_redhat` | `openssl` | binary mode |
| `lidi_binary_send_path`, `lidi_binary_receive_path` | `""` | binary mode: absolute path on the control node |
| `lidi_binary_send_sha256`, `lidi_binary_receive_sha256` | `""` | binary mode: required; checked before anything is changed, and again on the target before the binary takes its place |
| `lidi_max_clients`         | `2`     | simultaneous transfers |
| `lidi_heartbeat_secs`      | `5`     | heartbeat period, `0` disables |
| `lidi_log_level`           | `Info`  | `Off`, `Error`, `Warn`, `Info`, `Debug`, `Trace` |
| `lidi_http_addr`           | `""`    | `<IPv4>:<port>` for `/metrics`, empty disables |

### Sender

| Variable               | Required   | Notes |
|------------------------|------------|-------|
| `lidi_send_from_tcp`   | one or both | `<ip>:<port>` to accept producers on |
| `lidi_send_from_unix`  | one or both | path of a Unix socket, see "Unix sockets" |
| `lidi_send_to`         | yes        | `<ip>:<port>` of the receiver |
| `lidi_send_to_bind`    | no         | source `<ip>:<port>` of the UDP packets |
| `lidi_send_hash`       | no (`false`) | hash each transfer; set `lidi_receive_hash` too |
| `lidi_send_flush`      | no (`false`) | send data without waiting for a full block |
| `lidi_receive_mac`     | yes (static ARP) | neighbour entry, see below |
| `lidi_send_interface`  | yes (static ARP) | neighbour entry, see below |
| `lidi_send_static_arp` | no (`true`) | neighbour entry on/off |

With both sources set, both lead to the receiver's one destination.

### Receiver

| Variable                         | Required   | Notes |
|----------------------------------|------------|-------|
| `lidi_receive_from`              | yes        | `<ip>:<port>` to listen on for the UDP packets |
| `lidi_receive_to_tcp`            | one of two | consumer; `lidi-receive` connects to it |
| `lidi_receive_to_unix`           | one of two | consumer's Unix socket, see "Unix sockets" |
| `lidi_receive_abort_timeout`     | no (`60`)  | seconds, above the reset timeout; see below |
| `lidi_receive_client_queue_size` | no (`1024`) | blocks of one transfer that may wait, above 0; see below |
| `lidi_receive_max_queued_blocks` | no (`3200`) | blocks of all transfers that may wait, at least `lidi_receive_client_queue_size`; see below |
| `lidi_receive_dispatch_queue_size` | no (`128`) | decoded blocks not yet dispatched, above 0 |
| `lidi_receive_clients_queue_size` | no (`256`) | transfers that may wait for one of the `lidi_max_clients` slots, above 0 |
| `lidi_receive_reset_timeout`     | no (lidi: 2) | seconds without packets before the decoder state is reset |
| `lidi_receive_hash`              | no (`false`) | log a hash of each transfer, to compare with the sender's log; it verifies nothing |
| `lidi_receive_flush`             | no (`false`) | pass data on without waiting |
| `lidi_receive_apply_sysctl`      | no (`true`) | manage `net.core.rmem_max`, see "Kernel buffer" |

Ports are 1 to 65535 (`lidi_send_to_bind` also takes 0, any port).

**Paths.** Write socket paths and `lidi_home` plainly: absolute, with no
empty, `.` or `..` part and no trailing slash.

**Unix sockets.** The unit may write to the socket's directory, so give it one
of its own, such as `/run/lidi/`: `/`, `lidi_home` and system directories are
rejected, and `/tmp` is private to the service. The playbook does not create the
directory. It must exist at every boot, for example with
`/etc/tmpfiles.d/lidi.conf`:

    d /run/lidi 0750 lidi lidi -

**Abort timeout.** A transfer is aborted when no data arrives for it, or its
consumer reads nothing, for this long. It must be longer than the longest
pause of a consumer, and of a producer, and longer than the reset timeout
(`lidi_receive_reset_timeout`, 2 s by default). With a TLS consumer (configured by
hand; the playbook writes none) it must take at least 16 kB within that time.

**Queue limits and memory.** `lidi-receive` holds decoded blocks until the
consumer takes them. In the worst case it holds this many blocks of
`lidi_block_bytes`:

| Term | Default | What it is |
|------|---------|------------|
| `lidi_receive_max_queued_blocks`   | 3200 | blocks that wait for the consumers, in whatever queue |
| `lidi_receive_dispatch_queue_size` | 128  | decoded blocks not yet dispatched |
| 17                                 | 17   | held until the sender's block size is proved, and the one being decoded |
| 2 * (`lidi_max_clients` + `lidi_receive_clients_queue_size`) | 516 | two blocks that end each transfer, running or waiting, taken beyond the limit |
| 128                                | 128  | blocks whose packets are not all decoded yet (usually 1 or 2) |
| **Total**                          | **3989** | **x 220000 bytes = 878 MB** |

These are counted blocks, not measured process memory. Beside them are the
program, the socket buffer (see "Kernel buffer") and the received datagrams that
are not yet sorted into blocks: their queue has no limit, and stays near empty
while the decoder keeps up. The figure grows with `lidi_block_bytes`: with a
larger block, lower `lidi_receive_max_queued_blocks`.

What happens at a limit:

- **`lidi_receive_client_queue_size`** (one transfer): the transfer is aborted.
  It sets how far a consumer may lag behind: 1024 blocks are about 225 MB.
- **`lidi_receive_max_queued_blocks`** (all transfers): the transfer whose block
  finds no place is aborted, and its waiting blocks are freed. That can be a
  healthy transfer while a slow one holds the places.
- **`lidi_receive_clients_queue_size`**: with all slots taken and that many
  transfers waiting, the next one is rejected.
- **`lidi_receive_dispatch_queue_size`**: the decoder waits; nothing is aborted.

An aborted or rejected transfer is logged and counted
(`lidi_transfers_total{result="aborted"}`; a full queue or block limit also in
`lidi_receive_client_queue_full`). The source must send it again. A consumer
that does not read keeps its blocks until the abort timeout, and up to 2 blocks
of a transfer already given up.

### Removed since 2.1.1

The play stops if one of these is still set, whatever its value:

| Variable | Instead |
|----------|---------|
| `lidi_batch` | nothing to set |
| `lidi_log_file` | journald |
| `lidi_send_encode_threads`, `lidi_receive_decode_threads` | nothing to set |
| `lidi_send_cpu_affinity`, `lidi_receive_cpu_affinity` | a systemd drop-in with `CPUAffinity=` |
| `lidi_receive_udp_buffer_bytes` | computed from `lidi_mtu`, `lidi_block_bytes` and `lidi_repair_pct`; `lidi_receive_apply_sysctl: false` to manage the kernel value yourself |
| `lidi_receive_min_repair` | `lidi_repair_pct` |
| `lidi_send_heartbeat`, `lidi_receive_heartbeat` | `lidi_heartbeat_secs` |

`lidi_mtu`, `lidi_block_bytes` and `lidi_repair_pct` set to `null` also stop
the play: remove them to get the defaults.

## Kernel buffer

`lidi-receive` asks for a socket buffer of 127 blocks of packets:

    127 * packets_per_block * lidi_mtu

`packets_per_block` includes the repair packets: 161 with the defaults, hence
30670500 bytes. The playbook computes it from `lidi_mtu`, `lidi_block_bytes`
and `lidi_repair_pct`, writes it to `/etc/sysctl.d/60-lidi.conf`, and raises
`net.core.rmem_max` to it before `lidi-receive` starts. A larger value already
in the kernel is left in place until the next reboot.

## Air-gapped deployment

The high (receive) side typically has no path to GitHub or crates.io. Use
`binary` mode there.

1. **On a build host**, at the commit both sides will run. This gives a binary
   for Debian 12; for an older distribution, build on that one.

   ```bash
   git clone https://github.com/hackerkarlos/lidi.git
   cd lidi
   git checkout <40-hex commit>
   docker run --rm -v "$PWD:/src" -w /src rust:1.97-bookworm \
       cargo build --release --locked -p lidi-send -p lidi-receive
   sha256sum target/release/lidi-receive
   ```

2. **Move the binary to the high-side control node**, and take the SHA-256
   there by another route than the file.

3. **In the high-side inventory:**

   ```yaml
   lidi_receive:
     hosts:
       diode-high.example.internal:
         lidi_install_method: binary
         lidi_binary_receive_path: /srv/lidi/lidi-receive
         lidi_binary_receive_sha256: "<64-hex SHA-256>"
         lidi_receive_from: "198.51.100.6:6000"
         lidi_receive_to_tcp: "198.51.100.7:7000"
   ```

4. **Apply:** `ansible-playbook -i inventory.yml site.yml --limit lidi_receive`

## Upgrading from 2.1.1

Upgrade **both sides in the same maintenance window, with the producers
stopped**. While the two sides differ nothing gets through, and `lidi-send`
still accepts data: it is lost, and HIGH cannot tell LOW.

1. **Save what a rollback needs**: the inventory you deployed 2.1.1 with, as it
   is, with any `group_vars/` and `host_vars/` beside it; `ansible/` at tag
   `stable-2.1.1`; and the two 2.1.1 binaries.
2. In a **copy** of the inventory, delete the removed variables, set
   `lidi_source_version` (or the binary paths and SHA-256s), and check
   `lidi_repair_pct` and `lidi_block_bytes` if you had set them. Delete a
   `lidi_source_repo` that points at upstream, and any `lidi_source_dir`.
3. **Stop the producers**, and wait until the transfers under way have reached
   the consumer.
4. **Run the playbook on both sides.** The units keep their names and are
   restarted on the new binaries; the old command-line settings are gone.
5. **Compare the versions**: see "Checking both sides" below. Both must show
   3.1.0, built from the same commit.
6. **Send a test transfer and compare its hash** (see below).
7. **Only then start the producers again.**

Afterwards:

- `/usr/local/bin/diode-send` and `diode-receive` are left in place. Remove
  them once you no longer want to roll back.
- After an earlier source install, `/var/lib/lidi/src`, `.cargo` and `.rustup`
  are no longer used (the build now runs as `lidi-build`). They are left in
  place and can be removed, at the latest when you no longer want to roll back.
- On HIGH, the `net.ipv4.udp_mem` and `udp_rmem_min` values that 2.1.1 set stay
  in the running kernel until a reboot.
- File transfer tools are separate: replace `diode-send-file` /
  `diode-receive-file` with `lidi-file-send` / `lidi-file-receive`.

### Checking both sides

The version that runs, on LOW and on HIGH:

```bash
unit=lidi-send        # on HIGH: lidi-receive; for 2.1.1 the same names
id=$(systemctl show -p InvocationID --value "$unit")
sudo journalctl "_SYSTEMD_INVOCATION_ID=$id" | grep ' version '
```

This shows the process that runs now, not an earlier one. lidi logs the line at
level `Info`: at `Warn` or `Error` there is none. Then compare the `sha256sum`
of the installed binary with that of the one you deployed, and check that the
unit was restarted since (`systemctl status`).

The version number does not tell two commits apart: check also that both sides
got the same `lidi_source_version`, or binaries of the same build.

A test transfer. On HIGH, stop the consumer and take its place:

```bash
nc -l 7000 > /tmp/test.bin        # the port of lidi_receive_to_tcp
```

On a producer:

```bash
head -c 10000000 /dev/urandom > /tmp/test.bin
sha256sum /tmp/test.bin
nc -N <sender_host> 5000 < /tmp/test.bin
```

Then run `sha256sum /tmp/test.bin` on HIGH: the two must be equal. Start the
consumer again.

This needs a TCP port on both sides. With Unix sockets only, use `nc -lU` and
`nc -NU` with the paths of the sockets, as a user who may open them. Over TLS,
send the file with your own producer and compare it at your own consumer.

### Rolling back to 2.1.1

Roll back both sides together, in the same way:

1. **Stop the producers** and let the transfers under way finish.
2. Run the playbook of `ansible/` at tag `stable-2.1.1`, with the **saved 2.1.1
   inventory** and the saved binaries. Do not use the 3.1 inventory: its numbers,
   such as `lidi_receive_abort_timeout: 60`, stop the 2.1.1 playbook. Do not use
   its default `source` method, which builds upstream's `master`.

   ```bash
   ansible-playbook -i inventory-2.1.1.yml site.yml \
       -e lidi_install_method=binary \
       -e lidi_binary_send_path=/path/to/diode-send \
       -e lidi_binary_receive_path=/path/to/diode-receive
   ansible lidi_receive -i inventory-2.1.1.yml -b -m systemd -a "name=lidi-receive state=restarted"
   ```

   The restart is needed: the 2.1.1 playbook restarts the receiver before it
   applies its larger kernel buffer.
3. **Compare the versions** (the commands above): both must show 2.1.1.
4. **Send a test transfer and compare its hash.**
5. **Only then start the producers again.**

## Operating

| Action                | Command |
|-----------------------|---------|
| Status                | `systemctl status lidi-send` (or `lidi-receive`) |
| Live logs             | `journalctl -u lidi-send -f` |
| Restart               | `systemctl restart lidi-send` |
| Upgrade (source mode) | set `lidi_source_version` on both sides, re-run |
| Upgrade (binary mode) | replace the binaries, update the SHA-256s, re-run |
| Force rebuild         | `-e lidi_force_rebuild=true` |
| Disable               | `systemctl disable --now lidi-send` |

## Observability

Set the host variable `lidi_http_addr` to serve Prometheus metrics on
`/metrics`. By convention the sender uses port 9001 and the receiver 9002:

```yaml
lidi_send:
  hosts:
    diode-low.example.internal:
      lidi_http_addr: "127.0.0.1:9001"
lidi_receive:
  hosts:
    diode-high.example.internal:
      lidi_http_addr: "127.0.0.1:9002"
```

The metrics are listed in `doc/prometheus_metrics.md`, and `doc/RUNBOOK.md` says
how to monitor them.

> **Bind to `127.0.0.1` or put it behind a reverse proxy.** The endpoint has no
> authentication and no TLS.

## Firewall

The playbook does **not** modify firewall rules — too environment-specific.
Open these yourself:

| From          | To            | Proto | Port                              | Purpose |
|---------------|---------------|-------|-----------------------------------|---------|
| producers     | sender host   | TCP   | `lidi_send_from_tcp` port         | data ingress |
| sender host   | receiver host | UDP   | `lidi_send_to` port               | the diode link |
| receiver host | consumer      | TCP   | `lidi_receive_to_tcp` port        | data egress |

lidi does not authenticate packets: the diode link must carry nothing else (see
`SECURITY.md`).

## One-way link: static ARP

**Why.** On a real diode the sender (LOW) can only transmit; nothing ever
comes back. To send a UDP packet the LOW kernel must know the receiver's
(HIGH) MAC address, and it normally learns it by ARP. An ARP
reply can never arrive, so without help LOW cannot send at all. The role
therefore pins a **permanent neighbour entry** `HIGH-IP -> HIGH-MAC` on LOW's
fiber interface before `lidi-send` starts and re-applies it at every boot and
every minute (see "Link down/up" below). HIGH needs
nothing: it receives frames addressed to its own MAC. Ansible does not touch
HIGH.

**Read HIGH's MAC once**, at the HIGH console:

```sh
ip link show <fiber-interface>     # the value after "link/ether"
```

**Variables** (set on the `lidi_send` host, see `inventory.example.yml`):

| Variable               | Meaning |
|------------------------|---------|
| `lidi_receive_mac`     | HIGH's fiber NIC MAC, e.g. `"aa:bb:cc:dd:ee:ff"`. Quote it in YAML. Must be a unicast, non-zero MAC; the play fails otherwise. |
| `lidi_send_interface`  | LOW's fiber interface name, e.g. `ens1f0` (`ip -br link`). |
| `lidi_send_static_arp` | Default `true`. Set `false` only for a two-way test link where normal ARP works. |

HIGH's IP is taken from `lidi_send_to` (`<ip>:<port>`). It must be a literal
IPv4 address, not a hostname.

**What gets installed.**
- `lidi-static-neigh.service` (oneshot, remains active) runs
  `ip neigh replace <ip> lladdr <mac> dev <if> nud permanent`. It is idempotent,
  independent of NetworkManager/netplan/systemd-networkd, and starts before
  `lidi-send`. After a reboot it adds the entry again.
- `lidi-static-neigh-refresh.timer` + `.service` run the same command 60 s
  after boot and then every minute.
- `lidi-send.service` `Requires=` the neighbour unit and refuses to start unless
  `ip neigh show <ip> dev <if>` lists the MAC as `PERMANENT`.

Changing `lidi_receive_mac`, `lidi_send_to` or `lidi_send_interface` and
re-running the playbook removes the old entry, adds the new one and restarts
both services.

**Link down/up.** The kernel flushes permanent entries when the interface is
taken down (`ip link set <if> down`, ifdown, a network-manager reconfigure, a
driver reset). Losing carrier alone (a pulled fiber) does not. After a
down/up the entry is gone, but the timer puts it back within a minute (until
then LOW's ARP requests go unanswered). `lidi-send` is not restarted. A
playbook re-run restores a missing entry immediately; so does
`systemctl restart lidi-static-neigh`.

**Missing interface.** If the interface named in `lidi_send_interface` does not
appear within 90 s of boot (wrong name, renamed NIC), `lidi-static-neigh` and
then `lidi-send` fail with result `dependency`. That is intentional: the sender
does not run without the entry. Check `ip -br link`, `systemctl status
lidi-static-neigh`.

**Verify** on the LOW host:

```sh
ip neigh show dev <if>             # <high-ip> lladdr <mac> PERMANENT
systemctl status lidi-static-neigh lidi-send
systemctl list-timers lidi-static-neigh-refresh
```

**Opt out.** `lidi_send_static_arp: false` skips the validation, does not
render the units or the `lidi-send` dependency, and on re-run stops, disables
and removes an existing `lidi-static-neigh.service`, its refresh service and
timer. (The entry is removed when the neighbour service stops.)

## Verifying the deploy

```bash
# On the consumer host: write what comes out of the diode to a file
nc -l 7000 > /tmp/received.bin

# On the producer side: send a marker
echo "hello-$(date -u +%FT%TZ)" | nc -N <sender_host> 5000
```

## Testing the playbook

`ansible/tests/run.sh` runs the playbook against pairs of Debian 12 systemd
containers: install, transfers, restarts, rejected settings, and the rollback
to 2.1.1 and back. It needs Docker on Linux and `flock` on the host; see the top
of the script.

## Layout

```
ansible/
├── README.md                     ← this file
├── site.yml                      ← top-level playbook
├── inventory.example.yml         ← starter inventory
├── group_vars/all.yml            ← shared variables
├── tests/                        ← run.sh, its images and inventory
└── roles/
    ├── lidi_common/              ← checks, user, build or copy, configuration
    │   ├── defaults/, vars/
    │   ├── tasks/{main,validate,compare,apply,build_from_source,install_artifact}.yml
    │   └── templates/lidi.toml.j2
    ├── lidi_send/                ← sender unit, static ARP
    │   ├── defaults/, vars/, handlers/
    │   ├── tasks/{main,validate}.yml
    │   └── templates/*.j2
    └── lidi_receive/             ← receiver unit, sysctl
        ├── defaults/, handlers/
        ├── tasks/{main,validate}.yml
        └── templates/{lidi-receive.service,lidi-sysctl.conf}.j2
```
