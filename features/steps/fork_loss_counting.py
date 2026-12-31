"""Steps for fork_loss_counting.feature. The faulty link is that of fork_combined_loss.py; the
other scenarios use:

  source --TCP 4000--> lidi-send --UDP 5000--> UdpDropper --UDP 6000--> lidi-receive
         --TCP 6000--> consumer
"""

import time

from behave import given, then, when

from features.steps.fork_abort import DROPPED_PORT, connect_source, logs, start_consumer
from features.steps.fork_block_loss import numbered_records, read_counter, wait_until
from features.steps.fork_exit_codes import UDP_PORT, output
from features.steps.fork_metrics import start_metered_receiver, start_metered_sender
from features.steps.fork_stalled import send_and_close
from features.steps.fork_udp_dropper import LossPlan, UdpDropper

SETTLE = 10
RESET_TIMEOUT = 2  # lidi-receive's default


@then('{count:d} block is counted as lost and as not decoded')
def step_counted_once(context, count):
    def counts():
        return (read_counter(9002, 'lidi_receive_blocks_lost'),
                read_counter(9002, 'lidi_receive_blocks_decode_failed'))
    assert wait_until(lambda: counts() == (count, count), SETTLE), counts()


def start_diode(context, arguments):
    start_consumer(context)
    plan = LossPlan()
    plan.drop_once(0, 1000)  # without heartbeats, the first block is the first Start
    context.dropper = UdpDropper(UDP_PORT, DROPPED_PORT, plan)
    context.dropper.start()
    context.add_cleanup(context.dropper.stop)
    start_metered_receiver(context, arguments, port=DROPPED_PORT)
    start_metered_sender(context)


@given('a diode behind a link that loses the first block, with an abort timeout of '
       '{seconds:d} seconds')
def step_diode(context, seconds):
    start_diode(context, ['--abort-timeout', str(seconds)])


@given('a diode behind a link that loses the first block, without an abort timeout')
def step_diode_no_timeout(context):
    start_diode(context, [])


@when('a source sends a transfer whose start is lost')
def step_send(context):
    send_and_close(context, numbered_records('orphan', 100_000))
    time.sleep(RESET_TIMEOUT + 1)
    assert [(b.kind, b.dropped > 0) for b in context.dropper.snapshot().blocks][:2] == [
        ('start', True), ('data', False)], context.dropper.snapshot().blocks


@when('a source whose start is lost sends for {seconds:d} seconds')
def step_send_long(context, seconds):
    source = connect_source(context)
    data = numbered_records('orphan', 50_000)
    for _ in range(5 * seconds):
        source.sendall(data)
        time.sleep(0.2)
    source.close()


@then('lidi-receive logs that client 0 waited for its start for {seconds:d} seconds')
def step_logged(context, seconds):
    message = f'client 0: its start did not arrive within {seconds} seconds'
    assert wait_until(lambda: message in output(context.receiver), SETTLE), logs(context)


def assert_next_arrives(context):
    data = numbered_records('next', 200_000)
    send_and_close(context, data)
    assert wait_until(lambda: context.sink.results, SETTLE), logs(context)
    assert context.sink.results == [(data, 'eof')], logs(context)
    assert len(context.sink.snapshot()) == 1, logs(context)


@then('the consumer got no connection, and gets the next transfer complete')
def step_next(context):
    assert not context.sink.snapshot(), logs(context)
    assert_next_arrives(context)


@when('lidi-send is restarted and a transfer arrives')
def step_restart(context):
    context.sender.kill()
    context.sender.wait()
    start_metered_sender(context)
    assert_next_arrives(context)
