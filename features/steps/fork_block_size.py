"""Steps for fork_block_size.feature.

  client --TCP 4000--> lidi-send --UDP 5000--> UdpDropper --UDP 6000--> lidi-receive
         --TCP 6000--> RawSink
"""

import socket
import time

from behave import given, then, when

from features.steps.fork_block_loss import numbered_records, read_counter, read_log, wait_until
from features.steps.fork_malformed import (
    DATAGRAM_SIZE,
    RESET_TIMEOUT,
    SETTLE_TIMEOUT,
    assert_running,
    send_paced,
    setup,
)
from features.steps.fork_udp_dropper import HEADER, UdpDropper
from features.steps.lidi import start_lidi_send

REPAIR = 30
FOREIGN_SYMBOL = 13  # the first number after the source packets of blocks of 20000 bytes


class Link(UdpDropper):
    """Remembers the session that lidi-send uses."""
    session = None

    def _handle(self, datagram):
        self.session, _, _ = HEADER.unpack_from(datagram)
        super()._handle(datagram)


def start_receiver(context, block_size, lose):
    # Any value here makes the receiver listen on 6000, behind the dropper.
    context.network_drop = 'UdpDropper'
    context.dropper = Link(5000, 6000, lose)
    context.dropper.start()
    context.add_cleanup(context.dropper.stop)
    # Only the first heartbeat: the blocks of the transfer are the next ones.
    context.heartbeat = 3600
    setup(context, 'mmsg', block_size, repair=REPAIR)


@given('a receiver with blocks of {block_size:d} bytes behind a link that loses the packets '
       '{lost} of every block')
def step_always(context, block_size, lost):
    lost = {int(index) for index in lost.split(',')}
    start_receiver(context, block_size, lambda _, index: index in lost)


@given('a receiver with blocks of {block_size:d} bytes behind a link that loses packet '
       '{lost:d} of the first {count:d} blocks')
def step_first(context, block_size, lost, count):
    start_receiver(context, block_size,
                   lambda block_id, index: block_id < count and index == lost)


@given('a sender with blocks of {block_size:d} bytes')
def step_sender(context, block_size):
    context.block_size = block_size
    context.repair = REPAIR
    start_lidi_send(context)
    # The sender's first block is a heartbeat.
    assert wait_until(lambda: context.dropper.snapshot().blocks, SETTLE_TIMEOUT)


@when('a client sends {size:d} kB over that link')
def step_send(context, size):
    context.source = numbered_records('proof', size * 1000)
    send_paced(context, context.source)


@then('the consumer gets nothing')
def step_nothing(context):
    time.sleep(RESET_TIMEOUT + 2)
    assert_running(context)
    traffic = context.dropper.snapshot()
    assert traffic.error is None, traffic.error
    assert traffic.dropped, 'nothing was lost'
    connections = [(len(c.data), c.close_kind) for c in context.sink.snapshot()]
    wrong = [c for c in context.sink.snapshot() if not context.source.startswith(c.data)]
    assert not connections, f'{connections}, wrong data: {bool(wrong)}'


@then('the consumer gets all of it')
def step_all(context):
    log = 'lidi_receive.log'
    assert wait_until(lambda: context.sink.results, SETTLE_TIMEOUT), read_log(context, log)
    assert context.sink.results == [(context.source, 'eof')], read_log(context, log)
    assert context.dropper.snapshot().dropped == 5


@then('lidi_receive_blocks_lost is at least {count:d}')
def step_lost(context, count):
    lost = read_counter(9002, 'lidi_receive_blocks_lost')
    assert lost >= count, lost


@then('no block is counted as lost on that link')
def step_none_lost(context):
    assert read_counter(9002, 'lidi_receive_blocks_lost') == 0


@when('{size:d} kB are sent and the link goes idle')
def step_send_and_idle(context, size):
    context.arrived = 0
    if size:
        send_paced(context, numbered_records('before', size * 1000))
        assert wait_until(lambda: context.sink.results, SETTLE_TIMEOUT)
        context.arrived = 1
    time.sleep(RESET_TIMEOUT + 1)


@when('a foreign packet of the running session reaches the receiver')
def step_foreign(context):
    foreign = HEADER.pack(context.dropper.session, 0, FOREIGN_SYMBOL.to_bytes(3, 'big'))
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as link:
        link.sendto(foreign.ljust(DATAGRAM_SIZE, b'\0'), ('127.0.0.1', 6000))

    def lost():
        return read_counter(9002, 'lidi_receive_blocks_decode_failed') == 1
    assert wait_until(lost, SETTLE_TIMEOUT), read_log(context, 'lidi_receive.log')


@then('the next transfer over that link arrives complete')
def step_next(context):
    data = numbered_records('after', 100_000)
    send_paced(context, data)
    assert wait_until(lambda: len(context.sink.results) > context.arrived, SETTLE_TIMEOUT), (
        read_log(context, 'lidi_receive.log'))
    assert context.sink.results[context.arrived:] == [(data, 'eof')]
