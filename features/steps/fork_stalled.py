"""Steps for fork_stalled.feature.

  source --TCP 4000--> lidi-send --UDP 5000--> lidi-receive --TCP, TLS or Unix--> consumer
"""

import socket
import threading
import time

from behave import given, then, when

from features.steps.fork_abort import (
    connect_source,
    destination,
    logs,
    send_at_rate,
    start_consumer,
    unix_path,
)
from features.steps.fork_block_loss import numbered_records, wait_until
from features.steps.fork_exit_codes import (
    CODING,
    SEND_PORT,
    UDP_PORT,
    output,
    start,
    wait_for_sender_port,
)
from features.steps.fork_metrics import LISTEN
from features.steps.fork_udp_dropper import POLL_INTERVAL
from features.steps.fork_workers import Holds
from features.steps.lidi import wait_for_port_bound

SETTLE = 15
SLOW_CHUNK = 8192


class Paced(Holds):
    """Reads at `rate` bytes per second for the first `slow_for` seconds of a connection,
    then as fast as it can."""

    def __init__(self, *args, rate, slow_for, **kwargs):
        super().__init__(*args, held=0, **kwargs)
        self.rate = rate
        self.slow_for = slow_for
        self.slow_until = None

    def _ready(self, client):
        self.slow_until = time.monotonic() + self.slow_for

    def _receive(self, client, connection):
        while chunk := client.recv(SLOW_CHUNK):
            self._add(connection, chunk)
        self._ended(connection, 'eof')

    def _add(self, connection, chunk):
        super()._add(connection, chunk)
        if time.monotonic() < self.slow_until:
            time.sleep(len(chunk) / self.rate)


def over_unix(consumer):
    """`consumer`, listening on a Unix socket."""
    class OverUnix(consumer):
        def __init__(self, port, tls, path, **kwargs):
            super().__init__(0, tls, **kwargs)
            self._listener.close()
            self._listener = socket.socket(socket.AF_UNIX)
            self._listener.bind(path)
            self._listener.listen()
            self._listener.settimeout(POLL_INTERVAL)

    return OverUnix


def start_diode(context, kind, consumer, arguments, coding=CODING, **options):
    if kind == 'Unix':
        consumer = over_unix(consumer)
        options['path'] = unix_path(context)
    start_consumer(context, kind, consumer, **options)
    # A held connection must not outlive the scenario.
    context.add_cleanup(context.sink.release.set)
    context.receiver = start(context, 'lidi-receive', [
        '--from', '127.0.0.1', '--ports', str(UDP_PORT), *destination(context, kind),
        *LISTEN['receive'], *coding, *arguments])
    assert wait_for_port_bound(UDP_PORT, tcp=False, proc=context.receiver), (
        output(context.receiver))
    context.sender = start(context, 'lidi-send', [
        '--from', f'tcp:127.0.0.1:{SEND_PORT}', '--to', '127.0.0.1', '--ports', str(UDP_PORT),
        *coding])
    wait_for_sender_port(context)


@given('a diode to a {kind:w} consumer that holds its first connection, with an abort timeout '
       'of {seconds:d} seconds and one client at a time')
def step_holding(context, kind, seconds):
    start_diode(context, kind, Holds,
                ['--abort-timeout', str(seconds), '--max-clients', '1'])


@given('a diode to a TLS consumer that never answers its first connection, with an abort '
       'timeout of {seconds:d} seconds and one client at a time')
def step_no_handshake(context, seconds):
    start_diode(context, 'TLS', Holds,
                ['--abort-timeout', str(seconds), '--max-clients', '1'], handshake=False)


@given('a diode to a {kind:w} consumer that reads {rate:d} kB/s for {duration:d} seconds, '
       'with an abort timeout of {seconds:d} seconds')
def step_slow(context, kind, rate, duration, seconds):
    start_diode(context, kind, Paced, ['--abort-timeout', str(seconds)], coding=[],
                rate=rate * 1000, slow_for=duration, slow=True)


@given('a diode to a TCP consumer that holds its first {held:d} connections, with an abort '
       'timeout of {seconds:d} seconds, {clients:d} clients at a time and a queue of {size:d}')
def step_all_held(context, held, seconds, clients, size):
    start_diode(context, 'TCP', Holds,
                ['--abort-timeout', str(seconds), '--max-clients', str(clients),
                 '--clients-queue-size', str(size)], held=held)


def send_and_close(context, data):
    with connect_source(context) as source:
        send_at_rate(context, source, data)


@when('a source sends {megabytes:d} MB to the held connection')
def step_send_to_held(context, megabytes):
    send_and_close(context, numbered_records('held', megabytes * 1_000_000))


@when('a source sends {size:d} bytes to the held connection')
def step_send_bytes_to_held(context, size):
    send_and_close(context, numbered_records('held', size))


@then('lidi-receive logs that the consumer did not {action:w} for {seconds:d} seconds')
def step_gave_up(context, action, seconds):
    message = f'the consumer did not {action} for {seconds} seconds'
    assert wait_until(lambda: message in output(context.receiver), SETTLE), logs(context)


@then('the held connection ends in {kind:w}')
def step_held_end(context, kind):
    context.sink.release.set()
    assert wait_until(lambda: context.sink.snapshot()[0].close_kind, SETTLE), logs(context)
    assert context.sink.snapshot()[0].close_kind == kind, logs(context)


@then('the next transfer arrives complete on the same worker')
def step_next(context):
    data = numbered_records('next', 1_000_000)
    send_and_close(context, data)

    def ended():
        connections = context.sink.snapshot()
        return len(connections) > 1 and connections[1].close_kind
    assert wait_until(ended, SETTLE), logs(context)
    connection = context.sink.snapshot()[1]
    assert (connection.data, connection.close_kind) == (data, 'eof'), (
        f'{len(connection.data)} bytes, {connection.close_kind}\n{logs(context)}')


@when('a source sends {megabytes:d} MB to the slow consumer')
def step_send_to_slow(context, megabytes):
    context.data = numbered_records('slow', megabytes * 1_000_000)
    context.started = time.monotonic()
    send_and_close(context, context.data)


@then('the slow consumer gets the whole transfer')
def step_slow_whole(context):
    assert wait_until(lambda: context.sink.results, 4 * SETTLE), logs(context)
    got, kind = context.sink.results[0]
    assert (len(got), kind) == (len(context.data), 'eof') and got == context.data, (
        f'{len(got)} of {len(context.data)} bytes, {kind}\n{logs(context)}')
    # Else nothing shows that the limit is not on the whole transfer.
    assert time.monotonic() - context.started > context.sink.slow_for, 'the consumer was fast'
    assert 'did not read' not in output(context.receiver), logs(context)


@when('{count:d} sources each send {megabytes:d} MB to the held connections')
def step_fill_all(context, count, megabytes):
    data = numbered_records('held', megabytes * 1_000_000)
    sources = [connect_source(context) for _ in range(count)]

    def send(source):
        with source:
            send_at_rate(context, source, data)
    threads = [threading.Thread(target=send, args=(source,)) for source in sources]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    assert wait_until(lambda: len(context.sink.snapshot()) == count, SETTLE), logs(context)


@when('{count:d} more sources each send a transfer')
def step_later(context, count):
    context.later = [numbered_records(f'later {number}', 500_000) for number in range(count)]
    for data in context.later:
        send_and_close(context, data)


@then('lidi-receive rejects the second of them while the consumers are held')
def step_rejected(context):
    # Clients 0 and 1 have the workers, 2 waits for one: there is no place for 3.
    message = 'client 3: rejected, 3 transfers are running or waiting'
    assert wait_until(lambda: message in output(context.receiver), 3), logs(context)
    assert len(context.sink.snapshot()) == 2, logs(context)
    assert 'did not read' not in output(context.receiver), logs(context)


def assert_only_later(context, expected):
    def later():
        return [(bytes(c.data), c.close_kind) for c in context.sink.snapshot()[2:]]
    assert wait_until(
        lambda: len(later()) == len(expected) and all(kind for _, kind in later()),
        2 * SETTLE), logs(context)
    assert later() == [(data, 'eof') for data in expected], (
        f'{[(len(data), kind) for data, kind in later()]}\n{logs(context)}')


@then('the first of them arrives complete')
def step_first_arrives(context):
    assert_only_later(context, context.later[:1])


@then('another transfer arrives complete')
def step_another(context):
    data = numbered_records('another', 500_000)
    send_and_close(context, data)
    assert_only_later(context, [context.later[0], data])
