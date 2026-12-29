"""Steps for fork_block_loss.feature.

  client --TCP 4000--> lidi-send --UDP 5000--> UdpDropper --UDP 6000--> lidi-receive
         --TCP 6000--> RawSink
"""

import os
import socket
import time
import urllib.request

from behave import given, then, when

from features.steps.fork_udp_dropper import LossPlan, RawSink, UdpDropper
from features.steps.lidi import start_lidi_receive, start_lidi_send

BLOCK_SIZE = 20_000
REPAIR = 5
# RaptorQ::new with these values and MTU 1500: 13 source symbols of 1464 bytes, 3 repair
# packets. The dropper checks the two derived values against the real traffic.
SOURCE_SYMBOLS = 13
SYMBOL_SIZE = 1464
PACKETS_PER_BLOCK = 16
DATAGRAM_SIZE = 2 + 4 + SYMBOL_SIZE
BLOCK_DATA = SOURCE_SYMBOLS * SYMBOL_SIZE - 11  # what one block carries of the client's data

RECORD_SIZE = 1024
SECOND_TRANSFER_SIZE = 1_000_000
RATE = 4_000_000
# lidi-send numbers its clients from 0.
FIRST_CLIENT = 0
SECOND_CLIENT = 1

SETTLE_TIMEOUT = 15
# Longer than reset_timeout (2 s): the receiver has flushed what it still held.
FLUSH_DELAY = 3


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


def receiver_log(context):
    with open(os.path.join(context.log_dir, 'lidi_receive.log')) as log:
        return log.read()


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
    def ended():
        blocks = context.dropper.client_blocks(client_id)
        return blocks and blocks[-1].kind == 'end' and blocks[-1].packets == PACKETS_PER_BLOCK
    assert wait_until(ended, SETTLE_TIMEOUT), f'client {client_id:x}: no End block was sent'
    return context.dropper.client_blocks(client_id)[-1].last_packet_at


@given('a diode whose packets go through a dropper, with an abort timeout of {seconds:d} seconds')
def step_start_diode(context, seconds):
    context.block_size = BLOCK_SIZE
    context.repair = REPAIR
    context.max_clients = 2
    context.abort_timeout = seconds  # 0 leaves it out of the configuration
    # Any value here makes the receiver listen on 6000, behind the dropper.
    context.network_drop = 'UdpDropper'

    context.loss_plan = LossPlan()
    context.sink = RawSink(context.tcp_receive_port)
    context.sink.start()
    context.add_cleanup(context.sink.stop)
    context.dropper = UdpDropper(5000, 6000, context.loss_plan)
    context.dropper.start()
    context.add_cleanup(context.dropper.stop)

    start_lidi_receive(context)
    start_lidi_send(context)
    # The sender's first block is a heartbeat; the next one is 10 seconds later.
    assert wait_until(lambda: context.dropper.seen == PACKETS_PER_BLOCK, SETTLE_TIMEOUT), \
        f'expected one heartbeat block, saw {context.dropper.seen} packets'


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
    block_id = len(context.dropper.blocks) % 256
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
    # flushed what it held.
    wait_until(lambda: context.sink.results, FLUSH_DELAY)
    for connection in context.sink.connections:
        assert_prefix(connection.data, context.source)


@then('the consumer connection closes within {seconds:d} seconds of the last packet')
def step_check_closed(context, seconds):
    assert len(context.sink.connections) == 1, f'{len(context.sink.connections)} connections'
    remaining = context.last_packet_at + seconds - time.monotonic()
    closed = wait_until(lambda: context.sink.results, max(0, remaining))
    assert closed, f'still open {seconds} s after the last packet'
    # Again, now that nothing more can arrive.
    assert_prefix(context.sink.results[0][0], context.source)


@then('the receiver never logs "finished transfer" for that client')
def step_check_not_finished(context):
    # Not finished now, and not later: the last step looks again.
    context.must_not_finish = True
    assert not is_finished(context, FIRST_CLIENT), receiver_log(context)


@then('the consumer receives nothing')
def step_check_nothing(context):
    time.sleep(FLUSH_DELAY)
    assert not context.sink.connections, \
        f'{len(context.sink.connections)} connections, {context.sink.results!r:.200}'


@then('lidi_receive_blocks_decode_failed plus lidi_receive_blocks_lost is at least {value:d}')
def step_check_loss_counted(context, value):
    total = (read_counter(9002, 'lidi_receive_blocks_decode_failed')
             + read_counter(9002, 'lidi_receive_blocks_lost'))
    assert total >= value, f'{total} lost blocks counted'


@then('the consumer receives data identical to the source')
def step_check_identical(context):
    assert wait_until(lambda: context.sink.results, SETTLE_TIMEOUT), 'the transfer did not end'
    data, close_kind = context.sink.results[0]
    assert_prefix(data, context.source)
    assert len(data) == len(context.source), f'{len(data)} of {len(context.source)} bytes'
    assert close_kind == 'eof', close_kind
    # Shows that the log check of the loss scenarios looks for the right text.
    assert wait_until(lambda: is_finished(context, FIRST_CLIENT), 2), receiver_log(context)


@then('a second 1 MB transfer arrives identical')
def step_second_transfer(context):
    source = numbered_records('second', SECOND_TRANSFER_SIZE)
    before = len(context.sink.connections)
    send(context, source, RATE)
    wait_for_last_packet(context, SECOND_CLIENT)
    assert wait_until(lambda: len(context.sink.results) > before, SETTLE_TIMEOUT), \
        'the second transfer did not end'
    assert len(context.sink.connections) == before + 1
    data, close_kind = context.sink.results[before]
    assert_prefix(data, source)
    assert len(data) == len(source), f'{len(data)} of {len(source)} bytes'
    assert close_kind == 'eof', close_kind


@then('only the chosen packets were lost')
def step_check_harness(context):
    """The faults seen are lidi's: the test lost what it meant to lose and nothing else."""
    dropper = context.dropper

    def counters():
        return (read_counter(9001, 'lidi_send_udp_packets'), dropper.seen,
                dropper.seen - dropper.dropped, read_counter(9002, 'lidi_receive_udp_packets'))

    def agree():
        sent, seen, forwarded, received = counters()
        return sent == seen and forwarded == received

    agreed = wait_until(agree, SETTLE_TIMEOUT)
    print_summary(context, counters())
    assert agreed, 'sent %d, seen %d, forwarded %d, received %d' % counters()

    problems = dropper.layout_problems(DATAGRAM_SIZE, PACKETS_PER_BLOCK)
    assert not problems, problems
    sequences = [b.sequence for b in dropper.client_blocks(FIRST_CLIENT)]
    assert sequences == list(range(len(sequences))), 'sequence numbers are not consecutive'

    lost = [(b.block_id, b.kind, b.dropped) for b in dropper.blocks if b.dropped]
    expected = [context.lost] if hasattr(context, 'lost') else []
    assert lost == expected, f'dropped {lost}, expected {expected}'

    if getattr(context, 'must_not_finish', False):
        assert not is_finished(context, FIRST_CLIENT), receiver_log(context)


def print_summary(context, counters):
    """Measurements of the scenario, visible with `behave --no-capture`."""
    sent, seen, _, received = counters
    first = context.sink.connections[0] if context.sink.connections else None
    after = f'{first.closed_at - context.last_packet_at:+.2f}s' if first and first.closed_at else '-'
    print(f'SUMMARY {context.scenario.name} | seen={seen} dropped={context.dropper.dropped} '
          f'sent={sent} received={received} | '
          f'connections={[(len(d), k) for d, k in context.sink.results]} '
          f'source={len(context.source)} closed={after} after last packet | '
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
