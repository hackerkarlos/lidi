"""Steps for fork_workers.feature.

  source --TCP 4000, 4001--> lidi-send --UDP 5000--> [Renumbers --UDP 6000-->] lidi-receive
         --TCP 6000, 6001--> consumers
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
from features.steps.fork_exit_codes import SEND_PORT, SINK_PORT, UDP_PORT
from features.steps.fork_metrics import (
    metric,
    start_metered_receiver,
    start_metered_sender,
)
from features.steps.fork_udp_dropper import (
    BLOCK_HEADER,
    BLOCK_TYPES,
    HEADER,
    RawSink,
    UdpDropper,
)

BEHIND_LINK_PORT = 6000  # UDP: where lidi-receive listens behind the link
SETTLE = 10
FIRST_SIZE = 8_000_000  # far more than the socket buffers on the way to a consumer hold
SECOND_SIZE = 2_000_000
RESET_TIMEOUT = 2  # lidi-receive's default


class Holds(Consumer):
    """Leaves its first `held` connections unread until `release` is set, and then reads them,
    or, with `close` set, resets them. Later connections are read at once. A TLS connection is
    held after its handshake, or before it with `handshake` unset."""

    def __init__(self, *args, held=1, handshake=True, **kwargs):
        super().__init__(*args, **kwargs)
        self.held = held
        self.handshake = handshake
        self.release = threading.Event()
        self.close = False
        self._this = threading.local()

    def _hold(self, client):
        with self._lock:
            held = any(c is self._this.connection for c in self._connections[:self.held])
        if held:
            self.release.wait()
            if self.close:
                client.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack('ii', 1, 0))
                raise ConnectionResetError

    def _read(self, client, connection):
        self._this.connection = connection
        if not self.handshake:
            try:
                self._hold(client)
            except ConnectionResetError:
                pass
        super()._read(client, connection)

    def _ready(self, client):
        if self.handshake:
            self._hold(client)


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
    assert wait_until(lambda: context.sink.snapshot()[0].close_kind, SETTLE), logs(context)
    first = context.sink.snapshot()[0]
    # A consumer that closes has read nothing; one that reads again gets what was sent to it.
    assert (first.close_kind, not first.data) == ('reset', context.sink.close), logs(context)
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


class Renumbers(UdpDropper):
    """Forwards the datagrams, except those of the End block of client 0, and gives the blocks
    of client 1 the client number 0, in their first packet. The repair packets still carry the
    old one, but nothing is lost, so lidi-receive does not use them."""

    def __init__(self, listen_port, forward_port):
        super().__init__(listen_port, forward_port, lambda block_id, index: False)
        self.client = self.kind = None
        self.end_lost = threading.Event()

    def _handle(self, datagram):
        _, _, symbol = HEADER.unpack_from(datagram)
        symbol = int.from_bytes(symbol, 'big')
        if symbol == 0:  # sent first, and starts with the block header
            self.client, _, kind = BLOCK_HEADER.unpack_from(datagram, HEADER.size)
            self.kind = BLOCK_TYPES[kind]
        if (self.client, self.kind) == (0, 'end'):
            self.end_lost.set()
            return
        if (self.client, symbol) == (1, 0):
            datagram = datagram[:HEADER.size] + bytes(2) + datagram[HEADER.size + 2:]
        self._socket.sendto(datagram, self._forward_to)


@given('a metered diode with two endpoints, whose link loses the end of client 0 and '
       'renumbers client 1 to 0')
def step_renumbering_diode(context):
    start_consumer(context)
    context.second_sink = RawSink(SINK_PORT + 1)
    context.second_sink.start()
    context.add_cleanup(context.second_sink.stop)
    context.link = Renumbers(UDP_PORT, BEHIND_LINK_PORT)
    context.link.start()
    context.add_cleanup(context.link.stop)
    start_metered_receiver(context, ['--to', f'tcp:127.0.0.1:{SINK_PORT + 1}'],
                           port=BEHIND_LINK_PORT)
    start_metered_sender(context, endpoints=2)


def send_to(port, data):
    with socket.create_connection(('127.0.0.1', port), timeout=10) as source:
        source.sendall(data)


@when('the first transfer is sent to the first endpoint and its end is lost')
def step_first_without_end(context):
    context.first = numbered_records('first', 100_000)
    send_to(SEND_PORT, context.first)
    assert context.link.end_lost.wait(SETTLE), logs(context)
    assert wait_until(lambda: received(context) > 0, SETTLE), logs(context)
    # After this silence lidi-receive no longer waits for the block numbers of the lost one.
    time.sleep(RESET_TIMEOUT + 1)


@when('a second transfer is sent to the second endpoint')
def step_second_endpoint(context):
    # Far more blocks than the first one had, so among them the number it still waits for.
    context.data = numbered_records('second', 1_000_000)
    send_to(SEND_PORT + 1, context.data)


@then('the second consumer gets exactly the second transfer')
def step_second_exact(context):
    assert wait_until(lambda: context.second_sink.results, SETTLE), (
        f'no second connection; first: {received(context)} bytes\n{logs(context)}')
    assert context.second_sink.results == [(context.data, 'eof')], (
        f'{[(len(d), k) for d, k in context.second_sink.results]}\n{logs(context)}')


@then('the first consumer sees a reset and nothing of the second transfer')
def step_first_reset(context):
    assert wait_until(lambda: context.sink.results, SETTLE), logs(context)
    [(data, kind)] = context.sink.results
    assert kind == 'reset' and context.first.startswith(data), (
        f'{len(data)} bytes, {kind}, of the second transfer: {b"second record" in data}\n'
        f'{logs(context)}')
