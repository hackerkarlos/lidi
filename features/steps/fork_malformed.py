"""Steps for fork_malformed.feature.

  client --TCP 4000--> lidi-send --UDP 5000--> lidi-receive --TCP 6000--> RawSink
  the test ---------------------UDP 5000----^
"""

import os
import random
import socket
import time

from behave import given, then, when

from features.steps.fork_block_loss import (
    assert_prefix,
    check_transfer_arrived,
    numbered_records,
    read_counter,
    read_log,
    wait_until,
)
from features.steps.fork_udp_dropper import HEADER, RawSink, UdpDropper
from features.steps.lidi import start_lidi_receive, start_lidi_send

RECEIVER = ('127.0.0.1', 5000)
# 2 bytes of session id, 4 of payload id and the symbol, at MTU 1500.
DATAGRAM_SIZE = 1470
SYMBOL_SIZE = DATAGRAM_SIZE - HEADER.size
WRONG_SIZES = (0, 1, 11, 1472, 9000)
TRANSFER_SIZE = 10_000_000
CHUNK_SIZE = 100_000
RATE = 5_000_000
RESET_TIMEOUT = 2
SMALL_FILE_SIZE = 10_000
SETTLE_TIMEOUT = 15


def setup(context, mode, block_size=20_000, repair=5):
    context.udp_receive_mode = mode
    context.block_size = block_size
    context.repair = repair
    context.reset_timeout = RESET_TIMEOUT
    context.sink = RawSink(context.tcp_receive_port)
    context.sink.start()
    context.add_cleanup(context.sink.stop)
    context.injector = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    context.add_cleanup(context.injector.close)
    context.injected = 0
    start_lidi_receive(context)
    assert f'receive mode is {mode}' in read_log(context, 'lidi_receive.log')


def inject(context, datagram):
    context.injector.sendto(datagram, RECEIVER)
    context.injected += 1


def assert_running(context):
    code = context.proc_lidi_receive.poll()
    assert code is None, (f'lidi-receive ended with code {code}:\n'
                          f'{read_log(context, "lidi_receive.log")[-2000:]}')


def send_paced(context, data, between_chunks=lambda: None):
    """Send `data` as one client at RATE, calling `between_chunks` after each chunk."""
    with socket.create_connection(('127.0.0.1', context.tcp_send_port)) as client:
        started = time.monotonic()
        for offset in range(0, len(data), CHUNK_SIZE):
            time.sleep(max(0, started + offset / RATE - time.monotonic()))
            client.sendall(data[offset:offset + CHUNK_SIZE])
            between_chunks()


@given('a diode receiving in {mode} mode')
def step_diode(context, mode):
    setup(context, mode)
    start_lidi_send(context)


@given('a receiver alone in {mode:w} mode')
def step_receiver(context, mode):
    setup(context, mode)


@given('a receiver alone in {mode:w} mode, with a block size of {block_size:d}')
def step_receiver_block(context, mode, block_size):
    setup(context, mode, block_size)


@given('a sender with a block size of {block_size:d}')
def step_sender_block(context, block_size):
    context.block_size = block_size
    start_lidi_send(context)


@when('10 MB are sent while datagrams of 0, 1, 11, 1472 and 9000 random bytes reach the receiver')
def step_send_with_noise(context):
    def noise():
        for size in WRONG_SIZES:
            inject(context, os.urandom(size))

    context.source = numbered_records('noise', TRANSFER_SIZE)
    context.expected_connections = []
    send_paced(context, context.source, noise)


@when('1000 datagrams of 1468 random bytes reach the receiver')
def step_send_v2(context):
    for number in range(1000):
        inject(context, os.urandom(1468))
        # Slow enough for none to be lost in the socket buffer.
        if number % 20 == 19:
            time.sleep(0.005)


@when('a client sends 10 MB')
def step_send(context):
    context.source = numbered_records('mismatch', TRANSFER_SIZE)
    send_paced(context, context.source)
    # What the receiver still holds is flushed after the reset timeout.
    time.sleep(RESET_TIMEOUT + 2)


@when('30 blocks of random symbols of the right size reach the receiver')
def step_send_random_blocks(context):
    rng = random.Random(4)
    session = 0x1234
    for block_id in range(30):
        # More packets than the 15 needed to try to decode a block, with symbol ids of this
        # configuration and of any other one.
        symbols = rng.sample(range(32), 14) + [rng.randrange(1 << 24) for _ in range(4)]
        for symbol in symbols:
            header = HEADER.pack(session, block_id, symbol.to_bytes(3, 'big'))
            inject(context, header + rng.randbytes(SYMBOL_SIZE))
        time.sleep(0.005)


@then('lidi_receive_packets_malformed counts every injected datagram')
def step_check_malformed(context):
    def count():
        return read_counter(9002, 'lidi_receive_packets_malformed')

    assert_running(context)
    wait_until(lambda: count() >= context.injected, SETTLE_TIMEOUT)
    assert count() == context.injected, f'{count()} counted, {context.injected} injected'
    assert 'malformed datagram' in read_log(context, 'lidi_receive.log')


@then('lidi_receive_blocks_decode_failed is at least {value:d}')
def step_check_decode_failed(context, value):
    def count():
        return read_counter(9002, 'lidi_receive_blocks_decode_failed')

    assert_running(context)
    assert wait_until(lambda: count() >= value, SETTLE_TIMEOUT), f'{count()} blocks'


@then('the consumer gets no connection')
def step_check_no_connection(context):
    time.sleep(RESET_TIMEOUT + 1)
    connections = context.sink.snapshot()
    assert not connections, [len(c.data) for c in connections]


def assert_none_malformed():
    """The datagrams of a sender with another block size have the right size."""
    malformed = read_counter(9002, 'lidi_receive_packets_malformed')
    assert malformed == 0, f'{malformed} datagrams counted as malformed'


@then('the consumer gets no wrong byte')
def step_check_no_wrong_byte(context):
    assert_running(context)
    # Shows that the packets of the mismatched sender did arrive.
    assert read_counter(9002, 'lidi_receive_udp_packets') > TRANSFER_SIZE // SYMBOL_SIZE
    assert_none_malformed()
    for connection in context.sink.snapshot():
        assert_prefix(connection.data, context.source)


@then('lidi-receive is still running')
def step_check_running(context):
    assert_running(context)


@then('once a sender is there, a transfer arrives identical')
def step_check_next_transfer(context):
    start_lidi_send(context)
    data = numbered_records('after', 1_000_000)
    send_paced(context, data)
    context.expected_connections = [(data, True)]
    check_transfer_arrived(context)


@given('a receiver behind a dropper in {mode:w} mode, with a block size of {block_size:d}')
def step_receiver_behind_dropper(context, mode, block_size):
    # Any value here makes the receiver listen on 6000, behind the dropper.
    context.network_drop = 'UdpDropper'
    context.lost_block = None
    context.dropper = UdpDropper(
        5000, 6000, lambda block_id, index: block_id == context.lost_block and index == 3)
    context.dropper.start()
    context.add_cleanup(context.dropper.stop)
    # No heartbeat during the scenario: the blocks of the transfer are the next two.
    context.heartbeat = 3600
    setup(context, mode, block_size, repair=20)


@given('a sender with a block size of {block_size:d} and {repair:d} percent of repair')
def step_sender_block_repair(context, block_size, repair):
    context.block_size = block_size
    context.repair = repair
    start_lidi_send(context)
    # The sender's first block is a heartbeat.
    assert wait_until(lambda: context.dropper.snapshot().blocks, SETTLE_TIMEOUT)


@when('a client sends 10 kB and source packet 3 of its last block is lost')
def step_send_small_with_loss(context):
    # Block 0 is the heartbeat, block 1 the Start, block 2 the End with the whole file.
    context.lost_block = 2
    context.source = numbered_records('small', SMALL_FILE_SIZE)
    send_paced(context, context.source)
    time.sleep(RESET_TIMEOUT + 2)
    traffic = context.dropper.snapshot()
    assert traffic.error is None, traffic.error
    assert [(b.block_id, b.kind, b.dropped) for b in traffic.blocks if b.dropped] == [
        (2, 'end', 1)], traffic.blocks


@then('the consumer gets no wrong byte of the file')
def step_check_file(context):
    assert_running(context)
    assert_none_malformed()
    for connection in context.sink.snapshot():
        assert_prefix(connection.data, context.source)


@then('the receiver reports the block size difference')
def step_check_report(context):
    log = read_log(context, 'lidi_receive.log')
    assert 'block size or mtu differs between lidi-send and lidi-receive' in log, log[-2000:]


@given('a receiver alone in {mode:w} mode, with a repair of {repair:d} percent')
def step_receiver_repair(context, mode, repair):
    setup(context, mode, repair=repair)


@given('a sender with a repair of {repair:d} percent')
def step_sender_repair(context, repair):
    context.repair = repair
    start_lidi_send(context)


@when('a client sends 10 MB with that repair')
def step_send_repair(context):
    context.source = numbered_records('repair', TRANSFER_SIZE)
    context.expected_connections = []
    send_paced(context, context.source)
