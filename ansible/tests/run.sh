#!/usr/bin/env bash
# End-to-end test of the playbook against two Debian 12 systemd containers.
#
#   ansible/tests/run.sh
#
# Needs Docker on Linux (privileged containers). Environment:
#   LIDI_ROLLBACK_BIN   directory with the saved 2.1.1 diode-send and diode-receive
#                       (default ~/lidi-rollback-2.1.1/src/target/release), mounted
#                       read-only.
#   LIDI_STABLE_TAR     tar of `ansible/` at tag stable-2.1.1; needed only where the
#                       checkout has no .git. Elsewhere the script makes it itself.
#                       To make it by hand, in a checkout with the tag:
#                         git archive -o stable-2.1.1.tar stable-2.1.1 ansible
#                       Do not commit it.
#   LIDI_SKIP_ROLLBACK  set to 1 where those binaries do not exist (CI): the
#                       2.1.1 rollback check is then reported as SKIPPED.
#
# The containers and the network are removed on exit. The images and the cargo
# volumes stay as caches; their names start with lidi-ansible-test.
set -euo pipefail

REPO=$(cd "$(dirname "$0")/../.." && pwd -P)
ID=lidi-ansible-test-$(printf %s "$REPO" | cksum | cut -d' ' -f1)
RUN=$ID-$$
LOW=$RUN-low HIGH=$RUN-high CTL=$RUN-ctl NET=$RUN
ROLLBACK_BIN=${LIDI_ROLLBACK_BIN:-$HOME/lidi-rollback-2.1.1/src/target/release}
BUILDER=rust:1.97-bookworm@sha256:0e2bcaef56d041a486784e54104a81aebe0da44bd03019bd70bc0401e42e4a97
LINK_LOW=10.250.7.1 LINK_HIGH=10.250.7.2
# 127 blocks of 161 packets of 1500 bytes (mtu 1500, block 220000, repair 5)
DEFAULT_RMEM=30670500
TMP=$(mktemp -d)
START=$SECONDS

cleanup() {
    local status=$?
    trap - EXIT
    if [ "$status" -ne 0 ]; then
        for host in "$LOW" "$HIGH"; do
            echo "--- journal of $host"
            docker exec "$host" journalctl --no-pager -n 40 -u 'lidi-*' 2>/dev/null || true
        done
    fi
    docker rm -f -v "$LOW" "$HIGH" "$CTL" >/dev/null 2>&1 || true
    docker network rm "$NET" >/dev/null 2>&1 || true
    rm -rf "$TMP"
    echo "run.sh: exit $status after $((SECONDS - START)) s"
    exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

step() { echo "== [$((SECONDS - START)) s] $*"; }
ok() { echo "   ok: $*"; }
fail() {
    echo "FAIL: $*" >&2
    exit 1
}

low() { docker exec "$LOW" "$@"; }
high() { docker exec "$HIGH" "$@"; }
ctl() { docker exec "$CTL" "$@"; }

# wait_for <seconds> <command...>: until the command succeeds
wait_for() {
    local deadline=$((SECONDS + $1))
    shift
    until "$@" >/dev/null 2>&1; do
        [ "$SECONDS" -lt "$deadline" ] || return 1
        sleep 0.3
    done
}

# play <log name> [ansible-playbook args]: the current playbook with the test inventory
play() {
    local log=$TMP/$1.log
    shift
    docker exec --workdir /work/ansible "$CTL" ansible-playbook -i tests/inventory.yml \
        -e @/work/checksums.json "$@" site.yml >"$log" 2>&1
}

play_ok() {
    play "$@" || {
        cat "$TMP/$1.log"
        fail "play '$1' failed"
    }
}

# recap_is <log name> <extended regex every recap line must match>
recap_is() {
    local recap
    recap=$(sed -n '/^PLAY RECAP/,$p' "$TMP/$1.log" | grep ': ok=') || fail "no recap in $1.log"
    if grep -Ev "$2" <<<"$recap"; then
        cat "$TMP/$1.log"
        fail "$1: a recap line does not match '$2'"
    fi
}

second_run_unchanged() {
    play_ok "$1" "${@:2}"
    recap_is "$1" 'changed=0 +unreachable=0 +failed=0'
    [ "$(sed -n '/^PLAY RECAP/,$p' "$TMP/$1.log" | grep -c ': ok=')" -eq 2 ] || fail "$1: both hosts expected"
    ok "a second run reports changed=0 on both hosts"
}

listening() { # listening <host function> <-ltn|-lun> <address:port>
    grep -qF " $3 " <<<"$("$1" ss -H "$2")"
}
not_listening() { ! listening "$@"; }
runs() { # runs <host function> <unit> <binary>: the unit's process is this binary
    [ "$("$1" readlink "/proc/$(pid_of "$1" "$2")/exe")" = "$3" ]
}

active() { "$1" systemctl is-active --quiet "$2"; }
pid_of() { "$1" systemctl show -p MainPID --value "$2"; }

new_file() { # new_file <MiB>: a random file on LOW, prints its SHA-256
    low sh -c "head -c $(($1 * 1024 * 1024)) /dev/urandom > /root/in && sha256sum /root/in" | cut -d' ' -f1
}

# transfer <label> [MiB] [socat address of the source]: a file through LOW must reach HIGH unchanged
transfer() {
    local label=$1 size=${2:-10} sum got
    shift
    [ $# -eq 0 ] || shift
    [ $# -gt 0 ] || set -- TCP:127.0.0.1:5000
    sum=$(new_file "$size")
    high sh -c 'pkill -x socat; rm -f /root/out /root/done; true'
    wait_for 5 not_listening high -ltn 127.0.0.1:7000 || fail "$label: port 7000 still in use"
    docker exec -d "$HIGH" sh -c \
        'socat -u TCP-LISTEN:7000,bind=127.0.0.1,reuseaddr OPEN:/root/out,creat,trunc; touch /root/done'
    wait_for 5 listening high -ltn 127.0.0.1:7000 || fail "$label: the consumer did not start"
    low socat -u OPEN:/root/in "$1" || fail "$label: could not send"
    wait_for 60 high test -f /root/done || fail "$label: the consumer saw no end of transfer"
    got=$(high sha256sum /root/out | cut -d' ' -f1)
    [ "$got" = "$sum" ] || fail "$label: received $(high stat -c %s /root/out) bytes, SHA-256 differs"
    ok "$label: $size MiB arrived with the same SHA-256"
}

services_ready() {
    wait_for 15 active low lidi-send.service || fail "lidi-send is not active"
    wait_for 15 active high lidi-receive.service || fail "lidi-receive is not active"
    wait_for 15 listening low -ltn 127.0.0.1:5000 || fail "lidi-send does not listen"
    wait_for 15 listening high -lun "$LINK_HIGH:6000" || fail "lidi-receive does not listen"
}

# --- setup ------------------------------------------------------------------

[ -d "$ROLLBACK_BIN" ] || [ "${LIDI_SKIP_ROLLBACK:-}" = 1 ] \
    || fail "no 2.1.1 binaries in $ROLLBACK_BIN (LIDI_ROLLBACK_BIN, or LIDI_SKIP_ROLLBACK=1)"
if [ "${LIDI_SKIP_ROLLBACK:-}" != 1 ]; then
    if [ -n "${LIDI_STABLE_TAR:-}" ]; then
        cp "$LIDI_STABLE_TAR" "$TMP/stable.tar"
    else
        git -C "$REPO" archive --format=tar -o "$TMP/stable.tar" stable-2.1.1 ansible \
            || fail "cannot archive tag stable-2.1.1 (set LIDI_STABLE_TAR)"
    fi
fi

step "build the images and the Debian 12 binaries"
docker build -q -f "$REPO/ansible/tests/systemd.Dockerfile" --target target \
    -t "$ID-target" "$REPO/ansible/tests" >"$TMP/image-target.log" 2>&1 &
image_target=$!
docker build -q -f "$REPO/ansible/tests/systemd.Dockerfile" --target controller \
    -t "$ID-controller" "$REPO/ansible/tests" >"$TMP/image-controller.log" 2>&1 &
image_controller=$!
docker run --rm --name "$RUN-build" -v "$REPO:/src:ro" -v "$ID-cargo-target:/target" \
    -v "$ID-cargo-registry:/usr/local/cargo/registry" -e CARGO_TARGET_DIR=/target -w /src \
    "$BUILDER" cargo build --release --locked -p lidi-send -p lidi-receive >"$TMP/build.log" 2>&1 \
    || { tail -40 "$TMP/build.log"; fail "cargo build"; }
wait "$image_target" || { cat "$TMP/image-target.log"; fail "target image"; }
wait "$image_controller" || { cat "$TMP/image-controller.log"; fail "controller image"; }

step "start the containers"
docker network create "$NET" >/dev/null
for pair in "$LOW:low" "$HIGH:high"; do
    docker run -d --name "${pair%:*}" --hostname "${pair#*:}" --network "$NET" --network-alias "${pair#*:}" \
        --privileged --cgroupns=private --tmpfs /run --tmpfs /run/lock "$ID-target" >/dev/null
done
rollback_mount=()
[ "${LIDI_SKIP_ROLLBACK:-}" = 1 ] || rollback_mount=(-v "$ROLLBACK_BIN:/rollback:ro")
docker run -d --name "$CTL" --network "$NET" --init -v "$ID-cargo-target:/bins:ro" \
    -v "$REPO:/repo:ro" "${rollback_mount[@]}" "$ID-controller" sleep 3600 >/dev/null

ctl sh -c 'mkdir -p /root/.ssh /work && ssh-keygen -q -t ed25519 -N "" -f /root/.ssh/id_ed25519
    cp -a /repo/ansible /work/ansible
    cd /bins/release && printf "{\"lidi_binary_send_sha256\": \"%s\", \"lidi_binary_receive_sha256\": \"%s\"}\n" \
        "$(sha256sum lidi-send | cut -d" " -f1)" "$(sha256sum lidi-receive | cut -d" " -f1)" > /work/checksums.json'
key=$(ctl cat /root/.ssh/id_ed25519.pub)
booted() {
    case $(docker exec "$1" systemctl is-system-running) in
        running | degraded) ;;
        *) return 1 ;;
    esac
}
for host in "$LOW" "$HIGH"; do
    wait_for 60 booted "$host" \
        || fail "systemd did not start in $host"
    # the guard of the Docker VM's kernel: see systemd.Dockerfile
    docker exec "$host" grep -q ' /proc/sys ro,' /proc/self/mountinfo || fail "/proc/sys is writable in $host"
    docker exec "$host" sh -c "echo '$key' > /root/.ssh/authorized_keys"
    wait_for 30 ctl ssh -o StrictHostKeyChecking=no "root@${host##*-}" true || fail "no ssh to $host"
done
low ip addr add "$LINK_LOW/24" dev eth0
high ip addr add "$LINK_HIGH/24" dev eth0
# What lidi-receive finds in net.core.rmem_max each time systemd starts it.
high sh -c 'mkdir -p /etc/systemd/system/lidi-receive.service.d && printf "%s\n" "[Service]" \
    "ExecStartPre=+/bin/sh -c \"cat /proc/sys/net/core/rmem_max >> /var/log/rmem-at-start\"" \
    > /etc/systemd/system/lidi-receive.service.d/test.conf && systemctl daemon-reload'

# ansible-lint runs beside the rest and is checked at the end.
docker exec --workdir /work/ansible "$CTL" ansible-lint >"$TMP/lint.log" 2>&1 &
lint=$!

# --- a rejected play changes nothing ----------------------------------------

# rejected <name> <expected message> [ansible-playbook args]
rejected() {
    local name=$1 message=$2
    shift 2
    if play "$name" "$@"; then
        echo "FAIL: $name: the play succeeded" >&2
        return 1
    fi
    grep -qF -- "$message" "$TMP/$name.log" || {
        cat "$TMP/$name.log"
        echo "FAIL: $name: no message '$message'" >&2
        return 1
    }
    recap_is "$name" 'changed=0 '
    echo "   ok: rejected: $name"
}

# in_parallel: run the queued `rejected` calls, four at a time
queue=()
check() { queue+=("$(printf '%q ' "$@")"); }
in_parallel() {
    local i pids=() failed=0
    for i in "${!queue[@]}"; do
        eval "rejected ${queue[$i]}" &
        pids+=($!)
        if [ ${#pids[@]} -eq 4 ] || [ "$i" -eq $((${#queue[@]} - 1)) ]; then
            for pid in "${pids[@]}"; do wait "$pid" || failed=1; done
            pids=()
        fi
    done
    queue=()
    [ "$failed" -eq 0 ] || fail "a rejection case failed"
}

step "rejected settings, on hosts nothing was installed on"
sha=0000000000000000000000000000000000000000000000000000000000000000
src='{"lidi_install_method": "source"}'
# Host variables for one side only, to make the two sides differ.
ctl sh -c 'mkdir -p /work/override
    printf "all:\n  children:\n    lidi_receive:\n      hosts:\n        high:\n          lidi_block_bytes: 100000\n" > /work/override/block.yml
    printf "all:\n  children:\n    lidi_receive:\n      hosts:\n        high:\n          lidi_mtu: 9000\n" > /work/override/mtu.yml
    printf "all:\n  children:\n    lidi_receive:\n      hosts:\n        high:\n          lidi_repair_pct: 10\n" > /work/override/repair.yml'

check batch "lidi_batch was removed" -e '{"lidi_batch": 64}'
check heartbeat "lidi_send_heartbeat was removed: use lidi_heartbeat_secs" -e '{"lidi_send_heartbeat": "5"}'
check log-file "lidi_log_file was removed" -e '{"lidi_log_file": ""}'
check threads "lidi_receive_decode_threads was removed" -e '{"lidi_receive_decode_threads": "4"}'
check affinity "lidi_send_cpu_affinity was removed" -e '{"lidi_send_cpu_affinity": false}'
check min-repair "lidi_receive_min_repair was removed: use lidi_repair_pct" -e '{"lidi_receive_min_repair": "1"}'
check version-branch "lidi_source_version must be a full 40-hex commit" -e "$src" -e lidi_source_version=master
check version-short "lidi_source_version must be a full 40-hex commit" -e "$src" -e lidi_source_version=615ac28
check version-missing "lidi_source_version must be a full 40-hex commit" -e "$src"
check ipv6-to "lidi_send_to must be <IPv4 address or host name>:<port>" -e '{"lidi_send_to": "[fd00::2]:6000"}'
check ipv6-from "lidi_receive_from must be <IPv4 address or host name>:<port>" \
    -e '{"lidi_receive_from": "[fd00::2]:6000"}'
check ipv6-metrics "lidi_http_addr must be <IPv4 address>:<port>" -e '{"lidi_http_addr": "[::1]:9001"}'
check arp-name "lidi_send_static_arp needs lidi_send_to as a literal IPv4 address" \
    -e '{"lidi_send_static_arp": true, "lidi_send_to": "high:6000"}'
check send-sha "lidi_binary_send_sha256 does not match" -e "lidi_binary_send_sha256=$sha"
# the send play comes first: a bad receiver setting must stop it too
check receive-sha "lidi_binary_receive_sha256 does not match" -e "lidi_binary_receive_sha256=$sha"
check mtu-null "lidi_mtu must be a whole number" -e '{"lidi_mtu": null}'
check block-null "lidi_block_bytes must be a whole number" -e '{"lidi_block_bytes": null}'
check repair-null "lidi_repair_pct must be a whole number" -e '{"lidi_repair_pct": null}'
check abort-zero "lidi_receive_abort_timeout must be a whole number of seconds above 0" \
    -e '{"lidi_receive_abort_timeout": 0}'
check abort-fraction "lidi_receive_abort_timeout must be a whole number of seconds above 0" \
    -e '{"lidi_receive_abort_timeout": 1.5}'
check queue-zero "lidi_receive_client_queue_size must be a whole number above 0" \
    -e '{"lidi_receive_client_queue_size": 0}'
check port-differs "LOW and HIGH differ" -e '{"lidi_receive_from": "10.250.7.2:6001"}'
check block-differs "LOW and HIGH differ" -i tests/inventory.yml -i /work/override/block.yml --limit lidi_send
check mtu-differs "LOW and HIGH differ" -i tests/inventory.yml -i /work/override/mtu.yml --limit lidi_receive
check repair-differs "LOW and HIGH differ" -i tests/inventory.yml -i /work/override/repair.yml
in_parallel

untouched() {
    local host=$1
    # one by one: `! ls a b` would pass as soon as one of them is missing
    "$host" sh -c 'id lidi >/dev/null 2>&1 && exit 1
        for path in /etc/lidi /var/lib/lidi /usr/local/bin/lidi-* /etc/sysctl.d/60-lidi.conf \
            /etc/systemd/system/lidi-*.service; do
            [ ! -e "$path" ] || exit 1
        done' || fail "a rejected play changed $host"
    [ "$("$host" cat /proc/sys/net/core/rmem_max)" = 212992 ] || fail "a rejected play set rmem_max on $host"
}
untouched low
untouched high
ok "no user, file, service or sysctl was created"

# With one side in the inventory nothing can be compared: the values are shown.
ctl sh -c 'sed -n "/lidi_receive:/q;p" /work/ansible/tests/inventory.yml > /work/ansible/tests/one-side.yml'
docker exec --workdir /work/ansible "$CTL" ansible-playbook -i tests/one-side.yml -e @/work/checksums.json \
    --tags validate site.yml >"$TMP/one-side.log" 2>&1 || { cat "$TMP/one-side.log"; fail "one-sided inventory"; }
grep -qF 'mtu=1500 block=220000 repair=5 port=6000' "$TMP/one-side.log" \
    || { cat "$TMP/one-side.log"; fail "a one-sided inventory must show mtu, block, repair and port"; }
ctl rm /work/ansible/tests/one-side.yml
ok "a one-sided inventory shows the four values to compare"

# --- install ----------------------------------------------------------------

step "first run"
play_ok first
for pair in "low send" "high receive"; do
    read -r host side <<<"$pair"
    "$host" test -x "/usr/local/bin/lidi-$side" || fail "lidi-$side is not installed"
    [ "$("$host" stat -c '%U:%G %a' "/etc/lidi/lidi-$side.toml")" = "root:lidi 640" ] \
        || fail "/etc/lidi/lidi-$side.toml is not root:lidi 0640"
    "$host" grep -qF "ExecStart=/usr/local/bin/lidi-$side /etc/lidi/lidi-$side.toml" \
        "/etc/systemd/system/lidi-$side.service" || fail "ExecStart of lidi-$side"
    for line in Restart=always RestartSec=5s StartLimitIntervalSec=0; do
        "$host" grep -qx "$line" "/etc/systemd/system/lidi-$side.service" || fail "lidi-$side: no $line"
    done
    # once, not once per restart handler
    [ "$("$host" journalctl --no-pager -u "lidi-$side" | grep -c 'Started lidi-')" -eq 1 ] \
        || fail "lidi-$side was started more than once by the first run"
done
services_ready
ok "both services are installed and running"

step "second run"
second_run_unchanged second

step "net.core.rmem_max before the first start of lidi-receive"
[ "$(high head -n1 /var/log/rmem-at-start)" = "$DEFAULT_RMEM" ] \
    || fail "rmem_max at the first start was $(high head -n1 /var/log/rmem-at-start), not $DEFAULT_RMEM"
high grep -qx "net.core.rmem_max = $DEFAULT_RMEM" /etc/sysctl.d/60-lidi.conf || fail "sysctl drop-in"
[ "$(high grep -c '^[a-z]' /etc/sysctl.d/60-lidi.conf)" -eq 1 ] || fail "the drop-in sets more than rmem_max"
high journalctl --no-pager -u lidi-receive >"$TMP/receive.log"
grep -qF "UDP socket receive buffer size set to $((2 * DEFAULT_RMEM))" "$TMP/receive.log" \
    || fail "lidi-receive did not ask for $DEFAULT_RMEM bytes"
! grep -q 'recv buffer may be too small' "$TMP/receive.log" || fail "recv buffer may be too small"
ok "rmem_max was $DEFAULT_RMEM at the first start"

step "transfer"
transfer "first transfer" 100

step "a rejected play leaves a running installation alone"
before=$(high stat -c %Y /etc/lidi/lidi-receive.toml /etc/sysctl.d/60-lidi.conf; pid_of high lidi-receive; pid_of low lidi-send)
rejected installed "lidi_receive_abort_timeout must be" -e '{"lidi_receive_abort_timeout": "no", "lidi_block_bytes": 100000}' \
    || fail "rejection after install"
[ "$before" = "$(high stat -c %Y /etc/lidi/lidi-receive.toml /etc/sysctl.d/60-lidi.conf; pid_of high lidi-receive; pid_of low lidi-send)" ] \
    || fail "a rejected play changed files or restarted a service"

step "killed services come back"
restarted() { # restarted <host> <unit> <old pid>
    active "$1" "$2" && [ "$(pid_of "$1" "$2")" != "$3" ] && [ "$(pid_of "$1" "$2")" != 0 ]
}
for pair in "low lidi-send" "high lidi-receive"; do
    read -r host unit <<<"$pair"
    pid=$(pid_of "$host" "$unit")
    "$host" systemctl kill -s KILL "$unit"
    wait_for 10 restarted "$host" "$unit" "$pid" || fail "$unit is not active 10 s after SIGKILL"
    services_ready
    ok "$unit is active again after SIGKILL"
    transfer "after killing $unit"
done

step "lidi-receive started before its address exists"
high systemctl stop lidi-receive
high ip addr del "$LINK_HIGH/24" dev eth0
high systemctl start --no-block lidi-receive
retried() { [ "$(high systemctl show -p NRestarts --value lidi-receive)" -ge 2 ]; }
wait_for 30 retried || fail "lidi-receive does not keep retrying"
! listening high -lun "$LINK_HIGH:6000" || fail "bound to an address that does not exist"
high ip addr add "$LINK_HIGH/24" dev eth0
bound() { active high lidi-receive && listening high -lun "$LINK_HIGH:6000"; }
wait_for 10 bound || fail "lidi-receive is not active 10 s after its address appeared"
ok "it retried, and was active within 10 s of the address"
transfer "after the address appeared"

# --- another geometry, unix source, hash, flush -----------------------------

step "another mtu, block and repair, with a unix source, hashes and flush"
other='{"lidi_mtu": 1400, "lidi_block_bytes": 100000, "lidi_repair_pct": 10,
    "lidi_send_from_unix": "/var/lib/lidi/in.sock", "lidi_send_hash": true, "lidi_send_flush": true,
    "lidi_receive_hash": true, "lidi_receive_flush": true, "lidi_receive_reset_timeout": 3,
    "lidi_http_addr": "127.0.0.1:9100", "lidi_send_to_bind": "10.250.7.1:0"}'
pid=$(pid_of high lidi-receive)
high sh -c 'echo 212992 > /proc/sys/net/core/rmem_max'
play_ok geometry -e "$other"
services_ready
[ "$(pid_of high lidi-receive)" != "$pid" ] || fail "lidi-receive was not restarted on the change"
# What the binary itself derives from these values; 127 blocks of that is the buffer.
line=$(high journalctl --no-pager -u lidi-receive | grep 'RaptorQ block' | tail -n1)
read -r data repair < <(sed -E 's/.* in ([0-9]+) packets \+ ([0-9]+) repair.*/\1 \2/' <<<"$line")
want=$((127 * (data + repair) * 1400))
high grep -qx "net.core.rmem_max = $want" /etc/sysctl.d/60-lidi.conf \
    || fail "rmem_max is not $want for $data+$repair packets per block: $(high tail -n1 /etc/sysctl.d/60-lidi.conf)"
[ "$(high cat /proc/sys/net/core/rmem_max)" = "$want" ] || fail "rmem_max was not raised to $want"
ok "rmem_max follows the geometry: 127 * $((data + repair)) * 1400 = $want"
transfer "tcp source with hash and flush"
wait_for 10 low test -S /var/lib/lidi/in.sock || fail "no unix socket"
transfer "unix source with hash and flush" 10 UNIX-CONNECT:/var/lib/lidi/in.sock
low python3 -c 'import urllib.request as u; assert b"lidi_transfers_total" in u.urlopen("http://127.0.0.1:9100/metrics").read()'
high python3 -c 'import urllib.request as u; assert b"lidi_transfers_total" in u.urlopen("http://127.0.0.1:9100/metrics").read()'
ok "/metrics answers on both sides"
second_run_unchanged geometry-second -e "$other"

# --- roll back to 2.1.1 and upgrade again -----------------------------------

if [ "${LIDI_SKIP_ROLLBACK:-}" = 1 ]; then
    echo "SKIPPED: rollback to 2.1.1 and upgrade from it (LIDI_SKIP_ROLLBACK=1)"
else
    step "roll back to 2.1.1 with the playbook at stable-2.1.1"
    ctl mkdir -p /work/stable
    docker exec -i "$CTL" tar -x -C /work/stable <"$TMP/stable.tar"
    docker exec --workdir /work/stable/ansible "$CTL" ansible-playbook -i /work/ansible/tests/inventory.yml \
        -e lidi_binary_send_path=/rollback/diode-send -e lidi_binary_receive_path=/rollback/diode-receive \
        site.yml >"$TMP/rollback.log" 2>&1 || { cat "$TMP/rollback.log"; fail "the 2.1.1 playbook failed"; }
    # as its ROLLBACK.md says: the receiver restarts before 2.1.1 applies its sysctl
    high systemctl restart lidi-receive
    services_ready
    for pair in "low send" "high receive"; do
        read -r host side <<<"$pair"
        runs "$host" "lidi-$side" "/usr/local/bin/diode-$side" \
            || fail "lidi-$side does not run diode-$side"
    done
    transfer "on 2.1.1"

    step "upgrade from 2.1.1 to v3.1"
    play_ok upgrade
    services_ready
    for pair in "low send" "high receive"; do
        read -r host side <<<"$pair"
        runs "$host" "lidi-$side" "/usr/local/bin/lidi-$side" \
            || fail "lidi-$side does not run the new binary"
        ! "$host" grep -qE 'diode-|--from|--to' "/etc/systemd/system/lidi-$side.service" \
            || fail "lidi-$side.service still has 2.1.1 settings"
        "$host" test -x "/usr/local/bin/diode-$side" || fail "the 2.1.1 binary of $side was removed"
    done
    high grep -qx "net.core.rmem_max = $DEFAULT_RMEM" /etc/sysctl.d/60-lidi.conf || fail "sysctl after upgrade"
    ! high grep -q udp_ /etc/sysctl.d/60-lidi.conf || fail "2.1.1 sysctls left in the drop-in"
    transfer "on v3.1 again"
    second_run_unchanged upgrade-second
fi

step "ansible-lint"
wait "$lint" || { cat "$TMP/lint.log"; fail "ansible-lint"; }
tail -n3 "$TMP/lint.log"
step "all checks passed"
