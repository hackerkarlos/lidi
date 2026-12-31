"""Steps for fork_combined_loss.feature. The diode, the data check and several steps are those of
fork_block_loss.py; the dropper here chooses blocks by what they are (client, sequence number,
type) instead of by their id, and can reorder what it forwards.

  client --TCP 4000--> lidi-send --UDP 5000--> FaultyLink --UDP 6000--> lidi-receive
         --TCP 6000--> RawSink
"""

import threading
import time
from dataclasses import dataclass

from behave import given, then, when

from features.steps.fork_block_loss import (
    BLOCK_DATA,
    BLOCK_SIZE,
    DATAGRAM_SIZE,
    FIRST_CLIENT,
    FLUSH_DELAY,
    HEARTBEAT,
    PACKETS_PER_BLOCK,
    REPAIR,
    RESET_TIMEOUT,
    SETTLE_TIMEOUT,
    assert_prefix,
    is_finished,
    numbered_records,
    read_counter,
    read_udp_counters,
    receiver_log,
    send,
    stream_problems,
    wait_for_last_packet,
    wait_until,
)
from features.steps.fork_metrics import metric
from features.steps.fork_udp_dropper import (
    BLOCK_HEADER,
    BLOCK_TYPES,
    HEADER,
    RawSink,
    UdpDropper,
)
from features.steps.lidi import start_lidi_receive, start_lidi_send

SLOW_RATE = 2_000_000
# A block is 13 source and 3 repair packets. lidi-receive decodes it at once with 15 of them,
# so it repairs the loss of 1. With 14 the block can still be decoded, but only once 127 more
# blocks have come or the link is idle. With 12 it cannot be decoded.
REPAIRABLE = 1
# How long the reordered block is held back, in blocks.
DELAY = 5


@dataclass
class Loss:
    """Lose `packets` of the first block that `matches`."""
    matches: object
    packets: int
    used: bool = False


class Reorderer:
    """Stands for the dropper's socket. It sends the datagrams of each block in reverse order,
    and those of one data block only after `DELAY` further blocks."""

    def __init__(self, link_socket):
        self._socket = link_socket
        self._batch = []
        self._held = None
        self._blocks_since = 0
        self._address = None
        self.reordered = 0
        self.delayed = 0

    def __getattr__(self, name):
        return getattr(self._socket, name)

    def sendto(self, datagram, address):
        self._batch.append(datagram)
        self._address = address

    def block_complete(self, sequence, kind):
        batch, self._batch = self._batch, []
        batch.reverse()
        self.reordered += len(batch)
        if kind == 'data' and sequence == DELAY and self._held is None:
            self._held, self._blocks_since = batch, 0
            return
        self._send(batch)
        if self._held:
            self._blocks_since += 1
            if self._blocks_since == DELAY:
                self._send(self._held)
                self._held = []
                self.delayed += 1

    def _send(self, batch):
        for datagram in batch:
            self._socket.sendto(datagram, self._address)


class FaultyLink(UdpDropper):
    def __init__(self, listen_port, forward_port):
        super().__init__(listen_port, forward_port, self._lose)
        self.losses = []
        self.planned = []  # (client, sequence, type, packets) of each loss that happened
        self.reorderer = None
        self._current = None
        self._current_id = None
        self._loss = None
        # Whether client 0's transfer is under way, and a heartbeat came during it.
        self.first_started = self.heartbeat_inside = False

    def reorder(self):
        self.reorderer = self._socket = Reorderer(self._socket)

    def _handle(self, datagram):
        _, block_id, _ = HEADER.unpack_from(datagram)
        if block_id != self._current_id:
            client, sequence, kind = BLOCK_HEADER.unpack_from(datagram, HEADER.size)
            self._current_id = block_id
            self._current = (client, sequence, BLOCK_TYPES.get(kind, f'unknown {kind}'))
        super()._handle(datagram)
        if self._blocks[-1].packets == PACKETS_PER_BLOCK and self.reorderer:
            self.reorderer.block_complete(self._current[1], self._current[2])

    def _lose(self, _block_id, index):
        client, sequence, kind = self._current
        if index == 0:
            if kind == 'heartbeat':
                self.heartbeat_inside |= self.first_started
            elif (client, kind) == (FIRST_CLIENT, 'start'):
                self.first_started = True
            elif (client, kind) == (FIRST_CLIENT, 'end'):
                self.first_started = False
            self._loss = next(
                (l for l in self.losses if not l.used and l.matches(self._current)), None)
            if self._loss:
                self._loss.used = True
                self.planned.append((client, sequence, kind, self._loss.packets))
        return self._loss is not None and index < self._loss.packets


def start_link(context, heartbeat, abort_timeout=3):
    context.block_size = BLOCK_SIZE
    context.repair = REPAIR
    context.max_clients = 2
    context.heartbeat = heartbeat
    context.reset_timeout = RESET_TIMEOUT
    context.abort_timeout = abort_timeout
    # Any value here makes the receiver listen on 6000, behind the link.
    context.network_drop = 'FaultyLink'

    context.expected_connections = []
    context.unfinished = []
    context.client_sizes = []
    context.sink = RawSink(context.tcp_receive_port)
    context.sink.start()
    context.add_cleanup(context.sink.stop)
    context.dropper = FaultyLink(5000, 6000)
    context.dropper.start()
    context.add_cleanup(context.dropper.stop)

    start_lidi_receive(context)
    start_lidi_send(context)
    assert wait_until(lambda: context.dropper.seen >= PACKETS_PER_BLOCK, SETTLE_TIMEOUT), \
        'no heartbeat block came'


@given('a faulty link')
def step_link(context):
    start_link(context, HEARTBEAT)


@given('a faulty link with a heartbeat every second')
def step_link_heartbeat(context):
    start_link(context, 1)


@given('the link reorders datagrams')
def step_reorder(context):
    context.dropper.reorder()


def lose(context, packets, client, kind, sequence=None):
    context.dropper.losses.append(Loss(
        lambda block: block[0] == client and block[2] == kind
        and sequence in (None, block[1]), packets))


def packet_count(amount):
    return {'all': PACKETS_PER_BLOCK, 'repairable': REPAIRABLE}.get(amount) or int(amount)


@given('{amount} packets of data block {sequence:d} of client {client:d} are lost')
def step_lose_data(context, amount, sequence, client):
    lose(context, packet_count(amount), client, 'data', sequence)


@given('{amount} packets of the End block of client {client:d} are lost')
def step_lose_end(context, amount, client):
    lose(context, packet_count(amount), client, 'end')


@given('the data block that follows a heartbeat inside the first transfer is lost')
def step_lose_after_heartbeat(context):
    link = context.dropper
    link.losses.append(Loss(
        lambda block: block[2] == 'data' and link.heartbeat_inside, PACKETS_PER_BLOCK))


@given('a heartbeat inside the first transfer is lost')
def step_lose_heartbeat(context):
    link = context.dropper
    link.losses.append(Loss(
        lambda block: block[2] == 'heartbeat' and link.first_started, PACKETS_PER_BLOCK))


def stream(context, data, rate):
    context.source = data
    context.client_sizes = [len(data)]
    send(context, data, rate)
    context.last_packet_at = wait_for_last_packet(context, FIRST_CLIENT)


@when('a client streams {blocks:d} blocks at 2 MB/s')
def step_stream_slowly(context, blocks):
    stream(context, numbered_records('first', blocks * BLOCK_DATA), SLOW_RATE)


@when('a client sends {blocks:d} blocks and a half and stops')
def step_send_and_a_half(context, blocks):
    # The End block then carries data: without it the transfer is short.
    stream(context, numbered_records('first', blocks * BLOCK_DATA + BLOCK_DATA // 2),
           2 * SLOW_RATE)


@when('two clients stream {blocks:d} blocks each at the same time')
def step_two_clients(context, blocks):
    context.sources = [numbered_records(label, blocks * BLOCK_DATA)
                       for label in ('first', 'other')]
    context.client_sizes = [len(source) for source in context.sources]
    threads = [threading.Thread(target=send, args=(context, source, SLOW_RATE))
               for source in context.sources]
    threads[0].start()
    # lidi-send numbers the clients as they connect.
    assert wait_until(lambda: context.dropper.snapshot().client_blocks(0), SETTLE_TIMEOUT)
    threads[1].start()
    for thread in threads:
        thread.join(SETTLE_TIMEOUT)
        assert not thread.is_alive(), 'lidi-send stopped taking data'
    for client in range(2):
        wait_for_last_packet(context, client)


@then('the first connection is complete')
def step_complete(context):
    context.expected_connections.append((context.source, True))
    assert wait_until(lambda: context.sink.results, SETTLE_TIMEOUT), receiver_log(context)
    assert context.sink.results[0] == (context.source, 'eof'), (
        f'{len(context.sink.results[0][0])} of {len(context.source)} bytes, '
        f'{context.sink.results[0][1]}\n{receiver_log(context)}')


@then('the first connection is reset with at most the data of {blocks:d} blocks')
def step_reset_short(context, blocks):
    context.expected_connections.append((context.source, False))
    context.unfinished.append(FIRST_CLIENT)
    assert wait_until(lambda: context.sink.results, SETTLE_TIMEOUT), receiver_log(context)
    [connection] = context.sink.snapshot()
    assert_prefix(connection.data, context.source)
    assert connection.close_kind == 'reset', f'{connection.close_kind}\n{receiver_log(context)}'
    assert len(connection.data) <= blocks * BLOCK_DATA, f'{len(connection.data)} bytes'


def expect(context, source, complete):
    """A connection the last step must find: with all of `source`, or reset within it."""
    context.expected_connections.append((source, complete))


def connection_of(context, source):
    """The one connection that carries `source`, told apart by its first record."""
    found = [c for c in context.sink.snapshot() if c.data and source.startswith(c.data[:1024])]
    assert len(found) == 1, f'{[(len(c.data), c.close_kind) for c in context.sink.snapshot()]}'
    return found[0]


@then('both connections are {end} with their own data')
def step_both(context, end):
    assert wait_until(lambda: len(context.sink.results) == 2, SETTLE_TIMEOUT), \
        receiver_log(context)
    for client, source in enumerate(context.sources):
        expect(context, source, end == 'complete')
        connection = connection_of(context, source)
        assert_prefix(connection.data, source)
        if end == 'complete':
            assert (connection.data, connection.close_kind) == (source, 'eof'), \
                f'client {client}: {len(connection.data)} bytes, {connection.close_kind}'
        else:
            assert end == 'reset', end
            assert connection.close_kind == 'reset', f'client {client}: {connection.close_kind}'
            assert len(connection.data) < len(source), f'client {client}: all of it'
            context.unfinished.append(client)


@then('a third 1 MB transfer arrives identical')
def step_third(context):
    data = numbered_records('third', 1_000_000)
    expect(context, data, True)
    context.client_sizes.append(len(data))
    send(context, data, 2 * SLOW_RATE)
    wait_for_last_packet(context, 2)
    assert wait_until(lambda: len(context.sink.results) == 3, SETTLE_TIMEOUT), \
        receiver_log(context)
    assert connection_of(context, data).data == data
    assert connection_of(context, data).close_kind == 'eof'


@then('no block is counted as lost')
def step_nothing_lost(context):
    for name in ('lidi_receive_blocks_lost', 'lidi_receive_blocks_decode_failed'):
        assert read_counter(9002, name) == 0, f'{name} is {read_counter(9002, name)}'


@then('the receiver counts {count:d} aborted transfer')
def step_aborted(context, count):
    def aborted():
        return metric('receive', 'lidi_transfers_total', result='aborted')
    assert wait_until(lambda: aborted() == count, SETTLE_TIMEOUT), aborted()


@then('every datagram was forwarded out of order, one block {delay:d} blocks late')
def step_was_reordered(context, delay):
    reorderer = context.dropper.reorderer
    assert delay == DELAY and reorderer.delayed == 1, f'{reorderer.delayed} blocks delayed'
    # All but the first heartbeat, which left before the link began to reorder.
    expected = context.dropper.seen - context.dropper.dropped - PACKETS_PER_BLOCK
    assert reorderer.reordered == expected, f'{reorderer.reordered} of {expected}'


@then('a heartbeat came during the first transfer')
def step_heartbeat_came(context):
    blocks = context.dropper.snapshot().blocks
    inside = [i for i, b in enumerate(blocks)
              if b.client_id == FIRST_CLIENT and b.kind in ('start', 'end')]
    assert any(b.kind == 'heartbeat' for b in blocks[inside[0]:inside[1]]), 'none'


def fits(connection, source, complete):
    if complete:
        return (connection.data, connection.close_kind) == (source, 'eof')
    return (connection.close_kind == 'reset' and len(connection.data) < len(source)
            and source.startswith(connection.data))


def check_connections(connections, expected):
    """As many connections as transfers expected, each closed and each one of them."""
    seen = [(len(c.data), c.close_kind) for c in connections]
    assert len(connections) == len(expected), f'{len(expected)} expected, got {seen}'
    unmatched = list(expected)
    for connection in connections:
        assert connection.closed_at, f'a connection is still open: {seen}'
        match = next((e for e in unmatched if fits(connection, *e)), None)
        assert match, f'a connection is none of the expected transfers: {seen}'
        unmatched.remove(match)


@then('the link lost the planned packets and nothing else')
def step_link_faithful(context):
    """The last step, so that a fault seen is lidi's: the planned losses all happened, nothing
    else was lost, and nothing more reached the consumer."""
    dropper = context.dropper

    def settled():
        counters = read_udp_counters()
        traffic = dropper.snapshot()
        return (counters['send_errors'] == 0 and counters['sent'] == traffic.seen
                and counters['received'] == traffic.forwarded)

    time.sleep(FLUSH_DELAY)
    assert wait_until(settled, SETTLE_TIMEOUT), (read_udp_counters(), dropper.snapshot().seen,
                                                 dropper.snapshot().forwarded)
    traffic = dropper.snapshot()
    problems = traffic.layout_problems(DATAGRAM_SIZE, PACKETS_PER_BLOCK)
    for client, size in enumerate(context.client_sizes):
        problems += stream_problems(traffic.client_blocks(client), size)
    assert not problems, problems
    lost = [(b.client_id, b.sequence, b.kind, b.dropped) for b in traffic.blocks if b.dropped]
    assert lost == dropper.planned, f'lost {lost}, planned {dropper.planned}'
    assert all(loss.used for loss in dropper.losses), f'planned loss never came: {lost}'
    check_connections(context.sink.snapshot(), context.expected_connections)
    for client in context.unfinished:
        assert not is_finished(context, client), receiver_log(context)
    print(f'SUMMARY {context.scenario.name} | seen={traffic.seen} dropped={traffic.dropped} '
          f'lost={lost} connections='
          f'{[(len(c.data), c.close_kind) for c in context.sink.snapshot()]} '
          f'blocks_lost={read_counter(9002, "lidi_receive_blocks_lost")} '
          f'decode_failed={read_counter(9002, "lidi_receive_blocks_decode_failed")}')
