"""Steps for fork_session_zero.feature.

  client --TCP 4000--> lidi-send --UDP 5000--> SessionZero --UDP 6000--> lidi-receive
         --TCP 6000--> RawSink
"""

from behave import given, when

from features.steps.fork_block_loss import numbered_records
from features.steps.fork_malformed import TRANSFER_SIZE, send_paced, setup
from features.steps.fork_udp_dropper import UdpDropper
from features.steps.lidi import start_lidi_send


class SessionZero(UdpDropper):
    """Forwards every datagram with its session id, its first two bytes, set to 0."""

    def _handle(self, datagram):
        super()._handle(bytes(2) + datagram[2:])


@given('a diode whose sender has session id 0, receiving in {mode} mode')
def step_diode(context, mode):
    # Any value here makes the receiver listen on 6000, behind the forwarder.
    context.network_drop = 'SessionZero'
    forwarder = SessionZero(5000, 6000, lambda block_id, packet_index: False)
    forwarder.start()
    context.add_cleanup(forwarder.stop)
    context.forwarder = forwarder
    setup(context, mode)
    start_lidi_send(context)


@when('a client sends 10 MB in session 0')
def step_send(context):
    context.source = numbered_records('session zero', TRANSFER_SIZE)
    context.expected_connections = []
    send_paced(context, context.source)
    traffic = context.forwarder.snapshot()
    assert traffic.error is None, traffic
    assert traffic.sessions == {0}, traffic.sessions
