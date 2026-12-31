"""Steps for fork_block_loss.feature.

  client --TCP 4000--> lidi-send --UDP 5000--> UdpDropper --UDP 6000--> lidi-receive
         --TCP 6000--> RawSink
"""

import os
import socket
import time
import urllib.request

from behave import given, then, when

from features.steps.fork_udp_dropper import SOURCE_SYMBOLS, LossPlan, RawSink, UdpDropper
from features.steps.lidi import start_lidi_receive, start_lidi_send

BLOCK_SIZE = 20_000
REPAIR = 5
# RaptorQ::new with these values and MTU 1500: 13 source symbols of 1464 bytes, 3 repair
# packets. The dropper checks the two derived values against the real traffic.
SYMBOL_SIZE = 1464
PACKETS_PER_BLOCK = 16
DATAGRAM_SIZE = 2 + 4 + SYMBOL_SIZE
BLOCK_DATA = SOURCE_SYMBOLS * SYMBOL_SIZE - 11  # what one block carries of the client's data

RECORD_SIZE = 1024
SECOND_TRANSFER_SIZE = 1_000_000
RATE = 4_000_000
RESET_TIMEOUT = 2
# lidi-send numbers its clients from 0.
FIRST_CLIENT = 0
SECOND_CLIENT = 1

SETTLE_TIMEOUT = 15
# After this long without traffic the receiver has flushed what it still held.
FLUSH_DELAY = RESET_TIMEOUT + 1
# lidi-send sends a heartbeat when it starts and then one per interval. With none during a
# scenario every packet is known in advance, so none can make up for one that was lost.
HEARTBEAT = 3600


def numbered_records(label, size):
    """`size` bytes of 1 KB records that each hold their number, so that skipped, repeated or
    moved data differs from the source."""
    count = size // RECORD_SIZE + 1
    data = b''.join(f'{label} record {i:09d} '.encode().ljust(RECORD_SIZE, b'.')
                    for i in range(count))
    return data[:size]


def first_difference(received, source):
    """Offset of the first received byte that is not the source's byte at that offset (or is
    past its end), None when `received` is a prefix of `source`."""
    if source.startswith(received):
        return None
    for offset, (got, expected) in enumerate(zip(received, source)):
        if got != expected:
            return offset
    return len(source)


def assert_prefix(received, source):
    offset = first_difference(received, source)
    assert offset is None, (
        f'wrong data at offset {offset} of {len(received)} received bytes: '
        f'got {bytes(received[offset:offset + 40])!r}, '
        f'the source has {source[offset:offset + 40]!r}')


def wait_until(condition, timeout):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if condition():
            return True
        time.sleep(0.05)
    return condition()


def read_counter(port, name):
    """Value of a Prometheus counter, 0 when it was never incremented."""
    with urllib.request.urlopen(f'http://127.0.0.1:{port}/metrics', timeout=2) as response:
        for line in response.read().decode().splitlines():
            if line.split('{')[0].split(' ')[0] == name:
                return int(float(line.split()[-1]))
    return 0


def read_log(context, name):
    with open(os.path.join(context.log_dir, name)) as log:
        return log.read()


def receiver_log(context):
    return read_log(context, 'lidi_receive.log')


def is_finished(context, client_id):
    return f'client {client_id:x}: finished transfer' in receiver_log(context)


def send(context, data, rate):
    """Send `data` as one client, a block at a time at `rate` bytes per second."""
    with socket.create_connection(('127.0.0.1', context.tcp_send_port)) as client:
        started = time.monotonic()
        for offset in range(0, len(data), BLOCK_DATA):
            time.sleep(max(0, started + offset / rate - time.monotonic()))
            client.sendall(data[offset:offset + BLOCK_DATA])


def wait_for_last_packet(context, client_id):
    """Wait until the client's End block went through the dropper; return the time it did."""
    def end_block():
        blocks = context.dropper.snapshot().client_blocks(client_id)
        return next((b for b in blocks if b.kind == 'end' and b.packets == PACKETS_PER_BLOCK), None)
    assert wait_until(end_block, SETTLE_TIMEOUT), f'client {client_id:x}: no End block was sent'
    return end_block().last_packet_at


def client_block_count(size):
    """Start, the full Data blocks, then End with the rest."""
    return size // BLOCK_DATA + 2


def stream_problems(blocks, size):
    """What is wrong with the blocks of a client that sent `size` bytes: Start, the full Data
    blocks, then End with the rest, numbered from 0."""
    expected = ['start', *['data'] * (client_block_count(size) - 2), 'end']
    problems = []
    if [b.kind for b in blocks] != expected:
        problems.append(f'{len(blocks)} blocks, expected {len(expected)}: '
                        f'Start, {len(expected) - 2} Data, End')
    if [b.sequence for b in blocks] != list(range(len(blocks))):
        problems.append('sequence numbers are not consecutive from 0')
    return problems


def closing_problem(connection, last_packet_at, seconds):
    if connection.closed_at is None:
        return f'still open {seconds} s after the last packet'
    if connection.close_kind != 'reset':
        return f'closed with {connection.close_kind}, not a reset'
    delay = connection.closed_at - last_packet_at
    return f'closed {delay:.2f} s after the last packet' if delay > seconds else None


def connection_problems(connections, expected):
    """Compare every connection the consumer ever got with the `expected` ones, given as
    (source, whether all of it must have arrived)."""
    if len(connections) != len(expected):
        sizes = [len(c.data) for c in connections]
        return [f'{len(connections)} connections with {sizes} bytes, expected {len(expected)}']
    problems = []
    for number, (connection, (source, complete)) in enumerate(zip(connections, expected)):
        offset = first_difference(connection.data, source)
        if offset is not None:
            problems.append(f'connection {number}: wrong data at offset {offset}')
        if connection.closed_at is None:
            problems.append(f'connection {number}: still open')
        if complete and (len(connection.data), connection.close_kind) != (len(source), 'eof'):
            problems.append(f'connection {number}: {len(connection.data)} of {len(source)} bytes, '
                            f'{connection.close_kind}')
        if not complete and connection.close_kind != 'reset':
            problems.append(f'connection {number}: incomplete, but {connection.close_kind}')
    return problems


def read_udp_counters():
    return {'sent': read_counter(9001, 'lidi_send_udp_packets'),
            'send_errors': read_counter(9001, 'lidi_error_udp_packets'),
            'received': read_counter(9002, 'lidi_receive_udp_packets')}


def udp_problems(traffic, counters, client_sizes, dropped):
    """Compare all packet counts with what one heartbeat and clients sending `client_sizes`
    bytes must give when only `dropped` packets are lost."""
    blocks = 1 + sum(client_block_count(size) for size in client_sizes)
    seen = blocks * PACKETS_PER_BLOCK
    counted = {'heartbeats': sum(b.kind == 'heartbeat' for b in traffic.blocks),
               'seen': traffic.seen, 'forwarded': traffic.forwarded, **counters}
    expected = {'heartbeats': 1, 'seen': seen, 'forwarded': seen - dropped,
                'sent': seen, 'send_errors': 0, 'received': seen - dropped}
    return [f'{name} is {counted[name]}, expected {value}'
            for name, value in expected.items() if counted[name] != value]


def settled_traffic(dropper, read_counters, client_sizes, dropped):
    """The dropper's traffic and lidi's counters once they are as expected, else as they are
    after SETTLE_TIMEOUT, or as soon as the dropper has failed."""
    deadline = time.monotonic() + SETTLE_TIMEOUT
    while True:
        counters = read_counters()
        traffic = dropper.snapshot()
        if (traffic.error is not None or time.monotonic() > deadline
                or not udp_problems(traffic, counters, client_sizes, dropped)):
            return traffic, counters
        time.sleep(0.05)


@given('a diode whose packets go through a dropper, with an abort timeout of {seconds:d} seconds')
def step_start_diode(context, seconds):
    context.block_size = BLOCK_SIZE
    context.repair = REPAIR
    context.max_clients = 2
    context.heartbeat = HEARTBEAT
    context.reset_timeout = RESET_TIMEOUT
    context.abort_timeout = seconds
    # Any value here makes the receiver listen on 6000, behind the dropper.
    context.network_drop = 'UdpDropper'

    context.expected_connections = []
    context.loss_plan = LossPlan()
    context.sink = RawSink(context.tcp_receive_port)
    context.sink.start()
    context.add_cleanup(context.sink.stop)
    context.dropper = UdpDropper(5000, 6000, context.loss_plan)
    context.dropper.start()
    context.add_cleanup(context.dropper.stop)

    start_lidi_receive(context)
    log = receiver_log(context)
    assert f'reset timeout is {RESET_TIMEOUT} seconds' in log, log
    assert f'connections abort timeout set to {seconds} seconds' in log, log
    start_lidi_send(context)
    # The sender's first block is a heartbeat.
    assert wait_until(lambda: context.dropper.seen == PACKETS_PER_BLOCK, SETTLE_TIMEOUT), \
        f'expected one heartbeat block, saw {context.dropper.seen} packets'
    log = read_log(context, 'lidi_send.log')
    assert f'heartbeat block will be sent every {HEARTBEAT} seconds' in log, log


@given('all packets of block {block_id:d} are dropped once')
def step_drop_block(context, block_id):
    context.loss_plan.drop_once(block_id, PACKETS_PER_BLOCK)
    context.lost = (block_id, 'data', PACKETS_PER_BLOCK)


@given('{packets:d} packets of block {block_id:d} are dropped once')
def step_drop_packets(context, packets, block_id):
    assert PACKETS_PER_BLOCK - packets < SOURCE_SYMBOLS, 'the block could still be decoded'
    context.loss_plan.drop_once(block_id, packets)
    context.lost = (block_id, 'data', packets)


@given('all packets of the first block of the transfer are dropped once')
def step_drop_start(context):
    block_id = len(context.dropper.snapshot().blocks) % 256
    context.loss_plan.drop_once(block_id, PACKETS_PER_BLOCK)
    context.lost = (block_id, 'start', PACKETS_PER_BLOCK)


@when('a client streams {blocks:d} blocks at 4 MB/s')
@when('a client sends {blocks:d} blocks and stops')
def step_stream_blocks(context, blocks):
    context.source = numbered_records('first', blocks * BLOCK_DATA)
    send(context, context.source, RATE)
    context.last_packet_at = wait_for_last_packet(context, FIRST_CLIENT)


@then('the consumer never receives a byte that differs from the source at the same offset')
def step_check_prefix(context):
    # Let everything that can still arrive do so: the connection closes, or the receiver has
    # flushed what it held. The last step looks again at all connections.
    context.expected_connections.append((context.source, False))
    wait_until(lambda: context.sink.results, FLUSH_DELAY)
    for connection in context.sink.snapshot():
        assert_prefix(connection.data, context.source)


@then('the consumer connection closes within {seconds:d} seconds of the last packet')
def step_check_closed(context, seconds):
    remaining = context.last_packet_at + seconds - time.monotonic()
    wait_until(lambda: context.sink.results, max(0, remaining))
    connections = context.sink.snapshot()
    assert len(connections) == 1, f'{len(connections)} connections'
    problem = closing_problem(connections[0], context.last_packet_at, seconds)
    assert problem is None, problem


@then('the receiver never logs "finished transfer" for that client')
def step_check_not_finished(context):
    # Not finished now, and not later: the last step looks again.
    context.must_not_finish = True
    assert not is_finished(context, FIRST_CLIENT), receiver_log(context)


@then('the consumer receives nothing')
def step_check_nothing(context):
    time.sleep(FLUSH_DELAY)
    problems = connection_problems(context.sink.snapshot(), [])
    assert not problems, problems


@then('lidi_receive_blocks_decode_failed plus lidi_receive_blocks_lost is at least {value:d}')
def step_check_loss_counted(context, value):
    total = (read_counter(9002, 'lidi_receive_blocks_decode_failed')
             + read_counter(9002, 'lidi_receive_blocks_lost'))
    assert total >= value, f'{total} lost blocks counted'


@then('the consumer receives data identical to the source')
def step_check_identical(context):
    context.expected_connections.append((context.source, True))
    check_transfer_arrived(context)
    # Shows that the log check of the loss scenarios looks for the right text.
    assert wait_until(lambda: is_finished(context, FIRST_CLIENT), 2), receiver_log(context)


@then('a second 1 MB transfer arrives identical')
def step_second_transfer(context):
    context.second_source = numbered_records('second', SECOND_TRANSFER_SIZE)
    context.expected_connections.append((context.second_source, True))
    send(context, context.second_source, RATE)
    wait_for_last_packet(context, SECOND_CLIENT)
    check_transfer_arrived(context)


def check_transfer_arrived(context):
    """Wait for the last expected connection to end, then check all of them."""
    expected = context.expected_connections
    wait_until(lambda: len(context.sink.results) >= len(expected), SETTLE_TIMEOUT)
    problems = connection_problems(context.sink.snapshot(), expected)
    assert not problems, problems


@then('only the chosen packets were lost')
def step_check_harness(context):
    """The last step: the faults seen are lidi's, as the test lost what it meant to lose and
    nothing else, and nothing more reached the consumer once the receiver had flushed."""
    last_packet_at = max(b.last_packet_at for b in context.dropper.snapshot().blocks
                         if b.kind != 'heartbeat')
    time.sleep(max(0, last_packet_at + FLUSH_DELAY - time.monotonic()))
    sources = [context.source]
    if hasattr(context, 'second_source'):
        sources.append(context.second_source)
    sizes = [len(source) for source in sources]
    dropped = context.lost[2] if hasattr(context, 'lost') else 0
    traffic, counters = settled_traffic(context.dropper, read_udp_counters, sizes, dropped)
    connections = context.sink.snapshot()
    print_summary(context, traffic, counters, connections)

    problems = (udp_problems(traffic, counters, sizes, dropped)
                + traffic.layout_problems(DATAGRAM_SIZE, PACKETS_PER_BLOCK)
                + connection_problems(connections, context.expected_connections))
    for client_id, size in enumerate(sizes):
        problems += stream_problems(traffic.client_blocks(client_id), size)
    assert not problems, problems

    lost = [(b.block_id, b.kind, b.dropped) for b in traffic.blocks if b.dropped]
    expected = [context.lost] if hasattr(context, 'lost') else []
    assert lost == expected, f'dropped {lost}, expected {expected}'

    if getattr(context, 'must_not_finish', False):
        assert not is_finished(context, FIRST_CLIENT), receiver_log(context)


def print_summary(context, traffic, counters, connections):
    """Measurements of the scenario, visible with `behave --no-capture`."""
    closed = [f'{c.closed_at - context.last_packet_at:+.2f}s' if c.closed_at else 'open'
              for c in connections]
    print(f'SUMMARY {context.scenario.name} | seen={traffic.seen} dropped={traffic.dropped} '
          f'forwarded={traffic.forwarded} {counters} | '
          f'first client blocks={len(traffic.client_blocks(FIRST_CLIENT))} | '
          f'connections={[(len(c.data), c.close_kind) for c in connections]} '
          f'source={len(context.source)} closed={closed} after its last packet | '
          f'blocks_lost={read_counter(9002, "lidi_receive_blocks_lost")} '
          f'decode_failed={read_counter(9002, "lidi_receive_blocks_decode_failed")}')
    for line in receiver_log(context).splitlines():
        if any(word in line for word in ('WARN', 'ERROR', 'finished', 'starting')):
            print('  receiver:', line)


@then('the data check rejects a stream with a block {change}')
def step_check_the_checker(context, change):
    source = numbered_records('first', 20 * BLOCK_DATA)
    blocks = [source[i:i + BLOCK_DATA] for i in range(0, len(source), BLOCK_DATA)]
    corrupted = {
        'skipped': blocks[:5] + blocks[6:],
        'repeated': blocks[:5] + blocks[4:],
        'moved': blocks[:5] + [blocks[6], blocks[5]] + blocks[7:],
        'added at the end': blocks + blocks[-1:],
    }[change]
    expected = len(source) if change == 'added at the end' else 5 * BLOCK_DATA
    offset = first_difference(b''.join(corrupted), source)
    # Records do not line up with blocks, so the first bytes of a wrong block can match.
    assert offset is not None and 0 <= offset - expected < RECORD_SIZE, offset
