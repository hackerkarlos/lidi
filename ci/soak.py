#!/usr/bin/env python3
"""Soak lidi-send and lidi-receive over a lossy loopback, and record what happens.

Runs inside a container of its own (see ci/soak.sh), as its main process:

  client 0, 1 --TCP 5000--> lidi-send --UDP 6000, netem loss--> lidi-receive --TCP 7000--> consumer

Payloads are generated from a seed and hashed on the way in and out; nothing is stored. The
results directory gets config.json, events.jsonl (start, end), samples.jsonl (counters and
memory of both processes) and transfers.jsonl (one line per transfer sent and one per
consumer connection). soak_verdict.py judges them.
"""

import argparse
import hashlib
import json
import logging.handlers
import math
import random
import re
import shutil
import signal
import socket
import struct
import subprocess
import threading
import time
import urllib.request
from pathlib import Path

SEND_PORT = 5000
UDP_PORT = 6000
SINK_PORT = 7000
METRICS_PORTS = {'send': 9001, 'receive': 9002}
# The settings ansible deploys (ansible/group_vars/all.yml, roles/lidi_receive/defaults);
# the files below are what roles/lidi_common/templates/lidi.toml.j2 renders from them.
ABORT_TIMEOUT = 60
COMMON_CONFIG = f"""mtu = 1500
ports = [ {UDP_PORT} ]
block = 220000
repair = 5
max_clients = 2
heartbeat = 5
"""
SEND_CONFIG = COMMON_CONFIG + f"""
[send]
log = "Info"
prometheus_listen = "127.0.0.1:{METRICS_PORTS['send']}"
from = ["tcp[hash=false,flush=false]:127.0.0.1:{SEND_PORT}"]
to = "127.0.0.1"
"""
SINK = f'"tcp[hash=false,flush=false]:127.0.0.1:{SINK_PORT}"'
RECEIVE_CONFIG = COMMON_CONFIG + f"""
[receive]
log = "Info"
prometheus_listen = "127.0.0.1:{METRICS_PORTS['receive']}"
from = "127.0.0.1"
to = [{SINK}, {SINK}]
abort_timeout = {ABORT_TIMEOUT}
client_queue_size = 1024
max_queued_blocks = 3200
dispatch_queue_size = 128
clients_queue_size = 256
"""

# net.core.rmem_max as ansible sets it for these settings (ansible/README.md, "Kernel buffer").
DEPLOYED_RMEM_MAX = 30_670_500
SMALLEST, LARGEST = 1024, 1 << 30
CHUNK = 65536
# Magic, client, transfer number, size, chunk number: at the start of every chunk, so that
# skipped, repeated or moved data differs from what is expected.
HEADER = struct.Struct('<8sIIQQ')
MAGIC = b'LIDISOAK'
LOG_BYTES = 5_000_000
SOCKET_TIMEOUT = 300


class Source:
    """The bytes of one transfer."""

    def __init__(self, filler, client, number, size):
        self.client, self.number, self.size = client, number, size
        self._filler = filler

    def chunk(self, index):
        start = (index * 8191 + self.number * 131) % CHUNK
        body = self._filler[start:start + CHUNK - HEADER.size]
        data = HEADER.pack(MAGIC, self.client, self.number, self.size, index) + body
        return data[:max(0, self.size - index * CHUNK)]


def transfer_size(seed, client, number):
    """Log-uniform between 1 KB and 1 GB. Each client starts with one of the two ends."""
    if number < 2:
        return (LARGEST, SMALLEST)[(client + number) % 2]
    draw = random.Random(f'{seed} {client} {number}').random()
    return round(math.exp(math.log(SMALLEST) + draw * math.log(LARGEST / SMALLEST)))


class Run:
    def __init__(self, options):
        self.options = options
        self.results = Path(options.results)
        self.results.mkdir(parents=True, exist_ok=False)
        self.filler = random.Random(options.seed).randbytes(2 * CHUNK)
        self.started = time.monotonic()
        self.no_more_transfers = threading.Event()
        self.reason = None
        self.stop_requested = False  # set by a signal, acted on by the watch loop
        self._lock = threading.Lock()
        self.registered = {}  # (client, number): size of each transfer a client began to send
        self.delivered = set()  # (client, number) of each consumer connection that ended
        self.sent = set()
        self.open_connections = 0

    def now(self):
        return round(time.monotonic() - self.started, 3)

    def stop(self, reason):
        with self._lock:
            self.reason = self.reason or reason
        self.no_more_transfers.set()

    def write(self, name, record):
        with self._lock, open(self.results / f'{name}.jsonl', 'a') as file:
            file.write(json.dumps(record) + '\n')

    def register(self, client, number, size):
        with self._lock:
            self.registered[client, number] = size

    def transfers_beginning(self, head):
        """[client, number] of each transfer still to arrive that `head`, less than a header,
        is the beginning of."""
        with self._lock:
            waiting = [(key, size) for key, size in self.registered.items()
                       if key not in self.delivered]
        return [list(key) for key, size in waiting
                if Source(self.filler, *key, size).chunk(0).startswith(head)]

    # Clients.

    def client(self, client):
        number = 0
        while not self.no_more_transfers.is_set():
            size = transfer_size(self.options.seed, client, number)
            source = Source(self.filler, client, number, size)
            digest, error = hashlib.sha256(), None
            # Before the first byte leaves: the consumer checks what arrives against this.
            self.register(client, number, size)
            start = self.now()
            try:
                self.send(source, digest)
            except OSError as failure:
                error = repr(failure)
            self.write('transfers', {'type': 'sent', 'client': client, 'n': number,
                                     'size': size, 'sha256': digest.hexdigest(),
                                     'error': error, 'start': start, 't': self.now()})
            with self._lock:
                self.sent.add((client, number))
            number += 1
            if error:
                time.sleep(5)

    def send(self, source, digest):
        with socket.create_connection(('127.0.0.1', SEND_PORT), timeout=SOCKET_TIMEOUT) as link:
            began = time.monotonic()
            for index in range(math.ceil(source.size / CHUNK)):
                time.sleep(max(0, began + index * CHUNK / self.options.rate - time.monotonic()))
                chunk = source.chunk(index)
                digest.update(chunk)
                link.sendall(chunk)

    # Consumer.

    def consume(self, listener):
        while True:
            link, _ = listener.accept()
            with self._lock:
                self.open_connections += 1
            threading.Thread(target=self.read, args=(link,), daemon=True).start()

    def read(self, link):
        record = {'type': 'recv', 'client': None, 'n': None, 'bytes': 0, 'bad_offset': None}
        digest, head, source, expected = hashlib.sha256(), b'', None, b''
        end = 'eof'
        with link:
            link.settimeout(None)
            try:
                while data := link.recv(CHUNK):
                    digest.update(data)
                    offset = record['bytes']
                    record['bytes'] += len(data)
                    if source is None:
                        head += data
                        if len(head) < HEADER.size:
                            continue
                        magic, client, number, size, _ = HEADER.unpack_from(head)
                        if magic != MAGIC or self.registered.get((client, number)) != size:
                            record['bad_offset'] = 0
                            source = False
                            continue
                        source = Source(self.filler, client, number, size)
                        record.update(client=client, n=number)
                        data, offset = head, 0
                    if source and record['bad_offset'] is None:
                        view = memoryview(data)
                        while view:
                            index, inside = divmod(offset, CHUNK)
                            if inside == 0 or len(expected) <= inside:
                                expected = source.chunk(index)
                            take = min(len(view), len(expected) - inside)
                            if take <= 0 or view[:take] != expected[inside:inside + take]:
                                record['bad_offset'] = offset
                                break
                            view, offset = view[take:], offset + take
            except ConnectionResetError:
                end = 'reset'
            except OSError as failure:
                end = repr(failure)
        if source is None and head:
            # Which of them it was, the verdict decides.
            record['candidates'] = self.transfers_beginning(head)
            if not record['candidates']:
                record['bad_offset'] = 0
        self.finish_connection(record, digest, end)

    def finish_connection(self, record, digest, end):
        record.update(sha256=digest.hexdigest(), end=end, t=self.now())
        self.write('transfers', record)
        with self._lock:
            self.delivered.add((record['client'], record['n']))
            self.open_connections -= 1

    def drained(self):
        with self._lock:
            return self.sent <= self.delivered and self.open_connections == 0


def handle_signals(run):
    def request(*_):
        # Only this: the handler interrupts the main thread, which may hold the lock.
        run.stop_requested = True

    for number in (signal.SIGTERM, signal.SIGINT):
        signal.signal(number, request)


def start_netem(percent):
    """Drop `percent` of the datagrams to lidi-receive, and of nothing else, on this
    container's own loopback."""
    def tc(command):
        subprocess.run(['tc', *command.split()], check=True)
    tc('qdisc add dev lo root handle 1: prio bands 3 priomap 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0')
    tc(f'qdisc add dev lo parent 1:3 handle 30: netem loss {percent}% limit 100000')
    tc('filter add dev lo parent 1: protocol ip prio 1 u32 match ip protocol 17 0xff '
       f'match ip dport {UDP_PORT} 0xffff flowid 1:3')


def netem_counts():
    text = subprocess.run(['tc', '-s', 'qdisc', 'show', 'dev', 'lo'], check=True,
                          capture_output=True, text=True).stdout
    found = re.search(r'qdisc netem .*?\n\s*Sent \d+ bytes (\d+) pkt \(dropped (\d+)', text)
    return {'sent': int(found[1]), 'dropped': int(found[2])}


def rmem_max():
    return int(Path('/proc/sys/net/core/rmem_max').read_text())


def udp_rcvbuf_errors():
    """Datagrams that the kernel dropped in this container for want of socket buffer."""
    names, values = (line.split() for line in Path('/proc/net/snmp').read_text().splitlines()
                     if line.startswith('Udp:'))
    return int(values[names.index('RcvbufErrors')])


def start_lidi(run, role, binary, config):
    path = run.results / f'lidi-{role}.toml'
    path.write_text(config)
    # A session of its own: `timeout` passes a stop signal to its whole process group, and
    # lidi must keep running until everything sent has been delivered.
    process = subprocess.Popen([f'{run.options.bin}/{binary}', str(path)], start_new_session=True,
                               stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    log = logging.handlers.RotatingFileHandler(run.results / f'{binary}.log',
                                               maxBytes=LOG_BYTES, backupCount=1)

    def pump():
        for line in process.stdout:
            log.emit(logging.makeLogRecord({'msg': line.decode(errors='replace').rstrip()}))
    threading.Thread(target=pump, daemon=True).start()
    return process


def scrape(port):
    """{(name, result label or None): value}, empty when the page cannot be read."""
    for _ in range(3):
        try:
            with urllib.request.urlopen(f'http://127.0.0.1:{port}/metrics', timeout=5) as page:
                text = page.read().decode()
        except OSError:
            time.sleep(0.2)
            continue
        series = {}
        for line in text.splitlines():
            found = re.match(r'^(\w+)(?:\{(.*)\})? (\S+)$', line)
            if found:
                result = re.search(r'result="(\w+)"', found[2] or '')
                series[found[1], result and result[1]] = float(found[3])
        return series
    return {}


def sample_side(role, process):
    series = scrape(METRICS_PORTS[role])
    try:
        status = Path(f'/proc/{process.pid}/status').read_text()
        rss = int(re.search(r'VmRSS:\s+(\d+) kB', status)[1]) * 1024
    except (OSError, TypeError):
        rss = None
    wanted = {'uptime': ('lidi_uptime_seconds', None),
              'active': ('lidi_active_transfers', None),
              **{result: ('lidi_transfers_total', result)
                 for result in ('started', 'finished', 'aborted')}}
    if role == 'send':
        wanted['udp_errors'] = ('lidi_error_udp_packets', None)
    else:
        wanted.update({name: (f'lidi_receive_{metric}', None) for name, metric in (
            ('blocks_lost', 'blocks_lost'), ('decode_failed', 'blocks_decode_failed'),
            ('queue_full', 'client_queue_full'))})
    side = {name: int(series[key]) for name, key in wanted.items() if key in series}
    return {'pid': process.pid if process.poll() is None else None, 'rss': rss, **side}


def soak(run):
    options = run.options
    (run.results / 'config.json').write_text(json.dumps({
        'duration': options.duration, 'interval': options.interval,
        'abort_timeout': ABORT_TIMEOUT, 'loss_percent': options.loss,
        'rate_per_client': options.rate, 'seed': options.seed, 'rmem_max': rmem_max(),
        'send_config': SEND_CONFIG, 'receive_config': RECEIVE_CONFIG}, indent=2))
    if rmem_max() < DEPLOYED_RMEM_MAX:
        print(f'WARNING: net.core.rmem_max is {rmem_max()}, ansible sets {DEPLOYED_RMEM_MAX}: '
              'lidi-receive gets a smaller socket buffer than in production', flush=True)
    start_netem(options.loss)
    listener = socket.create_server(('127.0.0.1', SINK_PORT))
    threading.Thread(target=run.consume, args=(listener,), daemon=True).start()
    processes = {'receive': start_lidi(run, 'receive', 'lidi-receive', RECEIVE_CONFIG)}
    time.sleep(1)
    processes['send'] = start_lidi(run, 'send', 'lidi-send', SEND_CONFIG)
    try:
        watch(run, processes)
    finally:
        for process in processes.values():
            process.kill()


def watch(run, processes):
    """Start the load, sample until it is over and delivered, and write how the run ended."""
    options = run.options
    deadline = time.monotonic() + 30
    while not all(scrape(port) for port in METRICS_PORTS.values()):
        assert time.monotonic() < deadline, 'the metrics ports do not answer'
        time.sleep(0.2)
    run.started = time.monotonic()
    run.write('events', {'event': 'start', 't': 0, 'unix_time': time.time()})
    clients = [threading.Thread(target=run.client, args=(client,), daemon=True)
               for client in (0, 1)]
    for client in clients:
        client.start()

    load_seconds, drain_deadline, next_report = None, None, 0
    number = 0
    while True:
        t = run.now()
        sample = {role: sample_side(role, process) for role, process in processes.items()}
        run.write('samples', {'t': t, **sample})
        if any(process.poll() is not None for process in processes.values()):
            run.stop('process_exit')
            break
        if shutil.disk_usage(run.results).free < options.min_free:
            run.stop('disk_low')
            break
        if run.stop_requested:
            run.stop('stopped')
        if t >= options.duration:
            run.stop('duration')
        if run.no_more_transfers.is_set():
            if load_seconds is None:
                load_seconds = min(t, options.duration)
            if not any(client.is_alive() for client in clients):
                if drain_deadline is None:
                    drain_deadline = time.monotonic() + ABORT_TIMEOUT + 30
                idle = all(side.get('active') == 0 for side in sample.values())
                if run.drained() and idle or time.monotonic() > drain_deadline:
                    break
        if t >= next_report:
            next_report = t + 60
            print(f'{t:.0f}/{options.duration} s: {len(run.sent)} sent, '
                  f'{len(run.delivered)} delivered, ' + ', '.join(
                      f'{role} rss {side["rss"]} aborted {side.get("aborted")}'
                      for role, side in sample.items()), flush=True)
        number += 1
        time.sleep(max(0, run.started + number * options.interval - time.monotonic()))

    # The last sample, once everything that was going to arrive has.
    time.sleep(1)
    run.write('samples', {'t': run.now(), **{role: sample_side(role, process)
                                             for role, process in processes.items()}})
    run.write('events', {
        'event': 'end', 't': run.now(), 'reason': run.reason,
        'load_seconds': load_seconds if load_seconds is not None else run.now(),
        'alive': {role: process.poll() is None for role, process in processes.items()},
        'netem': netem_counts(), 'udp_rcvbuf_errors': udp_rcvbuf_errors(),
        'unix_time': time.time()})
    print(f'ended: {run.reason}', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--results', required=True)
    parser.add_argument('--bin', required=True)
    parser.add_argument('--duration', type=int, required=True, help='seconds of load')
    parser.add_argument('--interval', type=int, default=10, help='seconds between samples')
    parser.add_argument('--rate', type=int, default=20_000_000, help='bytes per second of each client')
    parser.add_argument('--loss', type=float, default=0.1, help='percent of datagrams dropped')
    parser.add_argument('--seed', type=int, default=1)
    parser.add_argument('--min-free', type=int, default=2 * 1024**3,
                        help='stop when the disk of the results has fewer free bytes')
    run = Run(parser.parse_args())
    handle_signals(run)
    threading.excepthook = lambda args: (run.stop('error'), threading.__excepthook__(args))
    soak(run)


if __name__ == '__main__':
    main()
