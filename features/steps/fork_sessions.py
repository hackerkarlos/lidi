"""Steps for fork_sessions.feature.

  source --TCP 4000--> lidi-send --UDP 5000--> lidi-receive --TCP 6000--> consumer
  the test --------------------UDP 5001----^
"""

import socket
import time

from behave import given, then, when

from features.steps.fork_abort import connect_source, logs, received, send_at_rate, start_consumer
from features.steps.fork_block_loss import numbered_records, wait_until
from features.steps.fork_exit_codes import UDP_PORT
from features.steps.fork_metrics import (
    start_metered_receiver,
    start_metered_sender,
    unlabelled,
)
from features.steps.fork_udp_dropper import HEADER

OLD_PORT = UDP_PORT + 1
OLD_SESSION = 0x1234
DATAGRAM_SIZE = 1470
RESET_TIMEOUT = 2  # lidi-receive's default
SETTLE = 10


@given('a receiver on two ports, one of which holds part of a block of an old session')
def step_old_session(context):
    start_consumer(context)
    start_metered_receiver(context, ['--ports', str(OLD_PORT)], port=UDP_PORT)
    header = HEADER.pack(OLD_SESSION, 0, (0).to_bytes(3, 'big'))
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as link:
        link.sendto(header.ljust(DATAGRAM_SIZE, b'\0'), ('127.0.0.1', OLD_PORT))
    context.old_block_at = time.monotonic()
    assert wait_until(lambda: unlabelled('receive', 'lidi_receive_udp_packets') == 1, SETTLE)


@when('a new lidi-send on the other port has a transfer under way')
def step_new_session(context):
    start_metered_sender(context)
    context.data = numbered_records('new', 2_000_000)
    context.source_socket = connect_source(context)
    send_at_rate(context, context.source_socket, context.data[:1_000_000])
    assert wait_until(lambda: received(context) > 0, SETTLE), logs(context)
    # Else the old block was given up before the new session began, which proves nothing.
    assert time.monotonic() - context.old_block_at < RESET_TIMEOUT, 'the test was too slow'
    assert unlabelled('receive', 'lidi_receive_blocks_decode_failed') == 0


@when('the reset timeout of the first port passes')
def step_timeout(context):
    assert wait_until(
        lambda: unlabelled('receive', 'lidi_receive_blocks_decode_failed') == 1,
        2 * RESET_TIMEOUT), logs(context)
    time.sleep(0.5)


@when('the source sends the rest and closes')
def step_rest(context):
    send_at_rate(context, context.source_socket, context.data[1_000_000:])
    context.source_socket.close()


@then('the consumer gets the whole transfer of the new session')
def step_whole(context):
    assert wait_until(lambda: context.sink.results, SETTLE), logs(context)
    assert context.sink.results == [(context.data, 'eof')], logs(context)


@then('lidi_receive_blocks_decode_failed is {count:d}')
def step_decode_failed(context, count):
    failed = unlabelled('receive', 'lidi_receive_blocks_decode_failed')
    assert failed == count, failed
