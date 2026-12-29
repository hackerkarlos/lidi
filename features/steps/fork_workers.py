"""Steps for fork_workers.feature.

  source --TCP 4000--> lidi-send --UDP 5000--> [UdpRecorder --UDP 6000-->] lidi-receive
         --TCP 6000--> consumer
"""

import socket
import struct
import threading
import time

from behave import given, then, when

from features.steps.fork_abort import (
    Consumer,
    connect_source,
    lidi_connections,
    logs,
    received,
    send_at_rate,
    start_consumer,
)
from features.steps.fork_block_loss import numbered_records, wait_until
from features.steps.fork_exit_codes import UDP_PORT
from features.steps.fork_metrics import (
    metric,
    start_metered_receiver,
    start_metered_sender,
)
from features.steps.fork_udp_dropper import HEADER, UdpDropper

RECORDED_PORT = 6000  # UDP: where lidi-receive listens behind the recorder
SETTLE = 10
FIRST_SIZE = 8_000_000  # far more than the socket buffers on the way to a consumer hold
SECOND_SIZE = 2_000_000
RESET_TIMEOUT = 2  # lidi-receive's default


class Holds(Consumer):
    """Leaves its first `held` connections unread until `release` is set, and then reads them,
    or, with `close` set, closes them with a reset. Later connections are read at once."""

    def __init__(self, *args, held=1, **kwargs):
        super().__init__(*args, **kwargs)
        self.held = held
        self.release = threading.Event()
        self.close = False

    def is_held(self, connection):
        with self._lock:
            return any(c is connection for c in self._connections[:self.held])

    def _receive(self, client, connection):
        if self.is_held(connection):
            self.release.wait()
            if self.close:
                client.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack('ii', 1, 0))
                self._ended(connection, 'closed by the consumer')
                return
        super()._receive(client, connection)


@given('a metered diode with a consumer that holds its first connection')
def step_holding_diode(context):
    start_consumer(context, consumer=Holds, slow=True)
    # A held connection must not outlive the scenario.
    context.add_cleanup(context.sink.release.set)
    start_metered_receiver(context)
    start_metered_sender(context)


@when('a transfer of {megabytes:d} MB fills the held connection')
def step_fill(context, megabytes):
    source = connect_source(context)
    send_at_rate(context, source, numbered_records('first', megabytes * 1_000_000))

    def blocked():
        return any(queued > 0 for _, _, queued in lidi_connections())
    assert wait_until(blocked, SETTLE), f'{lidi_connections()}\n{logs(context)}'


@when('the metered lidi-send is restarted')
def step_restart_sender(context):
    context.sender.kill()
    context.sender.wait()
    start_metered_sender(context)


@when('a second transfer is under way')
def step_second_under_way(context):
    context.data = numbered_records('second', SECOND_SIZE)
    context.source_socket = connect_source(context)
    send_at_rate(context, context.source_socket, context.data[:SECOND_SIZE // 2])
    assert wait_until(lambda: received(context, 1) > 0, SETTLE), logs(context)


@when('the held consumer {release}')
def step_release(context, release):
    context.sink.close = release == 'closes its connection'
    context.sink.release.set()
    assert wait_until(lambda: metric('receive', 'lidi_transfers_total', result='aborted') >= 1,
                      SETTLE), logs(context)
    first = context.sink.snapshot()[0]
    assert wait_until(lambda: context.sink.snapshot()[0].close_kind, SETTLE), logs(context)
    first = context.sink.snapshot()[0]
    expected = 'closed by the consumer' if context.sink.close else 'reset'
    assert first.close_kind == expected, logs(context)
    # The count is made just before the worker lets go of its client number.
    time.sleep(0.5)


@when('the second source sends the rest and closes')
def step_second_rest(context):
    send_at_rate(context, context.source_socket, context.data[SECOND_SIZE // 2:])
    context.source_socket.close()


@then('the second consumer connection gets the whole transfer')
def step_second_whole(context):
    assert wait_until(lambda: context.sink.snapshot()[1].close_kind, SETTLE), logs(context)
    connection = context.sink.snapshot()[1]
    assert (connection.data, connection.close_kind) == (context.data, 'eof'), (
        f'{len(connection.data)} of {len(context.data)} bytes, {connection.close_kind}\n'
        f'{logs(context)}')


class UdpRecorder(UdpDropper):
    """Forwards every datagram and keeps it."""

    def __init__(self, listen_port, forward_port):
        super().__init__(listen_port, forward_port, lambda block_id, index: False)
        self.datagrams = []

    def _handle(self, datagram):
        self.datagrams.append(datagram)
        super()._handle(datagram)


@given('a metered diode that records its packets')
def step_recording_diode(context):
    start_consumer(context)
    context.recorder = UdpRecorder(UDP_PORT, RECORDED_PORT)
    context.recorder.start()
    context.add_cleanup(context.recorder.stop)
    start_metered_receiver(context, port=RECORDED_PORT)
    start_metered_sender(context)


@when('a source connects and its transfer starts')
def step_connect(context):
    context.source_socket = connect_source(context)
    assert wait_until(lambda: context.sink.snapshot(), SETTLE), logs(context)


@when('the start block arrives again after the reset timeout')
def step_replay(context):
    # Only after that silence does lidi-receive take an old block number again.
    time.sleep(RESET_TIMEOUT + 1)
    start_block = [d for d in context.recorder.datagrams if HEADER.unpack_from(d)[1] == 0]
    assert start_block and len(start_block) == len(context.recorder.datagrams), (
        'more than the start block was sent')
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as link:
        for datagram in start_block:
            link.sendto(datagram, ('127.0.0.1', RECORDED_PORT))
    time.sleep(1)


@when('the source sends {size:d} bytes and closes')
def step_send_and_close(context, size):
    context.data = numbered_records('once', size)
    send_at_rate(context, context.source_socket, context.data)
    context.source_socket.close()


@then('the only consumer connection gets the whole transfer')
def step_only_connection(context):
    assert wait_until(lambda: all(c.close_kind for c in context.sink.snapshot()), SETTLE), (
        logs(context))
    got = [(len(c.data), c.close_kind) for c in context.sink.snapshot()]
    assert got == [(len(context.data), 'eof')], f'{got}\n{logs(context)}'
    assert context.sink.snapshot()[0].data == context.data, logs(context)
