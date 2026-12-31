"""Steps for fork_queue_limit.feature.

  source --TCP 4000--> lidi-send --UDP 5000--> lidi-receive --TCP 6000--> consumer
"""

import socket
import struct
import threading
import time

from behave import given, then, when

from features.steps.fork_abort import connect_source, logs, send_at_rate
from features.steps.fork_block_loss import numbered_records, wait_until
from features.steps.fork_exit_codes import output
from features.steps.fork_loss_counting import RESET_TIMEOUT
from features.steps.fork_loss_counting import start_diode as start_lossy_diode
from features.steps.fork_metrics import start_metered_sender, unlabelled
from features.steps.fork_stalled import send_and_close, start_diode
from features.steps.fork_workers import Holds

SETTLE = 15
GAUGE_PERIOD = 1  # seconds between two updates


def has_gauge():
    try:
        waiting()
    except AssertionError:
        return False
    return True


def waiting():
    return unlabelled('receive', 'lidi_receive_queued_blocks')


class Samples:
    """Reads the number of waiting blocks until stopped."""

    def __init__(self):
        self.values = []
        self._stop = threading.Event()
        self._thread = threading.Thread(target=self._run)
        self._thread.start()

    def _run(self):
        while not self._stop.wait(0.2):
            self.values.append(waiting())

    def stop(self):
        self._stop.set()
        self._thread.join()


@given('a diode to a consumer that holds its first connection, with {clients:d} client{s:w} at '
       'a time and a limit of {limit:d} blocks')
@given('a diode to a consumer that holds its first connection, with {clients:d} client at '
       'a time and a limit of {limit:d} blocks')
def step_holding(context, clients, limit, s=''):
    start_diode(context, 'TCP', Holds,
                ['--max-clients', str(clients), '--max-queued-blocks', str(limit)], slow=True)
    assert wait_until(has_gauge, SETTLE), logs(context)
    context.samples = Samples()
    context.add_cleanup(context.samples.stop)


@given('a diode behind a link that loses the first block, with a limit of {limit:d} blocks')
def step_lossy(context, limit):
    start_lossy_diode(context, ['--max-queued-blocks', str(limit)])


@when('a source sends 8 MB to the held connection and goes on')
def step_goes_on(context):
    source = connect_source(context)
    data = numbered_records('held', 8_000_000)
    send_at_rate(context, source, data)
    stop = threading.Event()

    def go_on():
        with source:
            while not stop.wait(0.05):
                source.sendall(data[:50_000])
    context.first_source = threading.Thread(target=go_on)
    context.first_source.start()

    def end():
        stop.set()
        context.first_source.join()
    context.end_first_source = end
    context.add_cleanup(end)


@when('a source sends 8 MB to the held connection and stays open')
def step_stays_open(context):
    source = context.source_socket = connect_source(context)
    context.add_cleanup(source.close)
    send_at_rate(context, source, numbered_records('held', 8_000_000))


@when('that source dies')
def step_source_dies(context):
    context.source_socket.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack('ii', 1, 0))
    context.source_socket.close()


@when('a source sends 8 MB while no worker is free')
def step_no_worker(context):
    send_and_close(context, numbered_records('second', 8_000_000))


@when('a source sends 8 MB in a transfer whose start is lost')
def step_orphan(context):
    send_and_close(context, numbered_records('orphan', 8_000_000))
    time.sleep(RESET_TIMEOUT + 1)
    assert context.dropper.snapshot().blocks[0].dropped > 0


@when('lidi-send is restarted while the consumer is held')
def step_restart(context):
    context.sender.kill()
    context.sender.wait()
    start_metered_sender(context)


@then('lidi-receive logs that the limit of {limit:d} blocks failed client {client:d}')
def step_logged(context, limit, client):
    message = (f'failed to send block to client {client}: '
               f'{limit} blocks (max_queued_blocks) are waiting')
    assert wait_until(lambda: message in output(context.receiver), SETTLE), logs(context)


@then('at most {count:d} blocks wait')
def step_at_most(context, count):
    assert wait_until(lambda: waiting() <= count, 3 * GAUGE_PERIOD), waiting()


@then('no block waits')
def step_none(context):
    assert wait_until(lambda: waiting() == 0, 3 * GAUGE_PERIOD), waiting()


@then('more than {count:d} blocks wait')
def step_more(context, count):
    assert wait_until(lambda: waiting() > count, 3 * GAUGE_PERIOD), waiting()


@then('only the blocks of the first transfer wait')
def step_only_first(context):
    # 8 MB are about 420 blocks, of which the socket buffers hold some.
    time.sleep(2 * GAUGE_PERIOD)
    assert 100 < waiting() < 430, waiting()
    assert max(context.samples.values) <= 600, context.samples.values


@then('never more than {limit:d} blocks waited')
def step_never_more(context, limit):
    assert max(context.samples.values) <= limit, context.samples.values


def assert_complete(context, number, name):
    data = numbered_records(name, 1_000_000)
    send_and_close(context, data)

    def ended():
        connections = context.sink.snapshot()
        return len(connections) > number and connections[number].close_kind
    assert wait_until(ended, SETTLE), logs(context)
    connection = context.sink.snapshot()[number]
    assert (connection.data, connection.close_kind) == (data, 'eof'), (
        f'{len(connection.data)} bytes, {connection.close_kind}\n{logs(context)}')


@then('the next transfer arrives complete while the first source goes on')
def step_next_beside(context):
    assert_complete(context, 1, 'beside')
    assert context.first_source.is_alive(), 'the first source has stopped'
    context.end_first_source()


@then('the next transfer arrives complete')
def step_next(context):
    assert_complete(context, 1, 'next')


@then('another transfer after that arrives complete')
def step_after(context):
    assert_complete(context, 2, 'after')


@then('the held connection gets its whole transfer')
def step_held_whole(context):
    context.sink.release.set()
    assert wait_until(lambda: context.sink.snapshot()[0].close_kind, SETTLE), logs(context)
    connection = context.sink.snapshot()[0]
    data = numbered_records('held', 8_000_000)
    assert (connection.data, connection.close_kind) == (data, 'eof'), (
        f'{len(connection.data)} bytes, {connection.close_kind}\n{logs(context)}')


@then('the second connection is reset without data')
def step_second_reset(context):
    def ended():
        connections = context.sink.snapshot()
        return len(connections) > 1 and connections[1].close_kind
    assert wait_until(ended, SETTLE), logs(context)
    connection = context.sink.snapshot()[1]
    assert (len(connection.data), connection.close_kind) == (0, 'reset'), connection
