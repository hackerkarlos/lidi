"""Steps for fork_timeouts.feature.

  source --TCP or TLS 4000--> lidi-send --UDP 5000--> lidi-receive --TCP, TLS, Unix--> consumer
"""

import socket
import ssl
import threading
import time

from behave import given, then, when

from features.steps.fork_abort import (
    Consumer,
    connect_source,
    destination,
    logs,
    start_consumer,
)
from features.steps.fork_block_loss import numbered_records, wait_until
from features.steps.fork_exit_codes import (
    CODING,
    SEND_PORT,
    UDP_PORT,
    end_tls,
    output,
    start,
    wait_for_sender_port,
)
from features.steps.fork_metrics import LISTEN, start_metered_diode
from features.steps.fork_stalled import send_and_close, start_diode
from features.steps.lidi import wait_for_port_bound

SETTLE = 15


@given('a diode to a consumer, with an abort timeout of {seconds:d} seconds')
def step_diode(context, seconds):
    start_metered_diode(context, ['--abort-timeout', str(seconds)])


@when('a source pauses for {seconds:d} seconds in the middle of a transfer')
def step_pause(context, seconds):
    context.data = numbered_records('paused', 200_000)
    with connect_source(context) as source:
        source.sendall(context.data[:100_000])
        time.sleep(seconds)
        source.sendall(context.data[100_000:])


@then('the consumer gets the whole transfer')
def step_whole(context):
    assert wait_until(lambda: context.sink.results, SETTLE), logs(context)
    assert context.sink.results == [(context.data, 'eof')], logs(context)


def fill_backlog(listener):
    """Connects to `listener`, which accepts nothing, until a connection has to wait."""
    listener.listen(0)
    fillers = []
    while True:
        filler = socket.socket(listener.family, socket.SOCK_STREAM)
        filler.settimeout(0.5)
        try:
            filler.connect(listener.getsockname())
        except OSError:  # timed out, or, on a Unix socket, would block
            filler.close()
            assert fillers, 'not even one connection fits'
            return fillers
        fillers.append(filler)


class Unaccepting(Consumer):
    """Accepts nothing until `open`: until then its backlog is full."""

    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.release = threading.Event()  # what `start_diode` sets at the end; not needed here

    def start(self):
        self.fillers = fill_backlog(self._listener)

    def open(self):
        for filler in self.fillers:
            filler.close()
        super().start()

    def stop(self):
        if self._thread.is_alive():
            super().stop()
        self._listener.close()

    def transfers(self):
        """The connections that carried data: the fillers' did not."""
        return [(c.data, c.close_kind) for c in self.snapshot() if c.closed_at and c.data]


@given('a diode to a {kind:w} consumer that accepts no connection, with an abort timeout of '
       '{seconds:d} seconds and one client at a time')
def step_unaccepting(context, kind, seconds):
    start_diode(context, kind, Unaccepting,
                ['--abort-timeout', str(seconds), '--max-clients', '1'])


@when('a source sends {size:d} kB to the consumer that does not accept')
def step_send_unaccepted(context, size):
    send_and_close(context, numbered_records('refused', size * 1000))


@then('lidi-receive logs within {limit:d} seconds that the consumer did not accept the '
      'connection for {seconds:d} seconds')
def step_not_accepted(context, limit, seconds):
    message = f'the consumer did not accept the connection for {seconds} seconds'
    assert wait_until(lambda: message in output(context.receiver), limit), (
        output(context.receiver)[-3000:])


@then('once the consumer accepts, the next transfer arrives complete')
def step_next_accepted(context):
    context.sink.open()
    data = numbered_records('next', 500_000)
    send_and_close(context, data)
    assert wait_until(context.sink.transfers, SETTLE), logs(context)
    assert context.sink.transfers() == [(data, 'eof')], logs(context)


@given('a diode with a TLS source port and a consumer')
def step_tls_source(context):
    start_consumer(context)
    context.receiver = start(context, 'lidi-receive', [
        '--from', '127.0.0.1', '--ports', str(UDP_PORT), *destination(context, 'TCP'),
        *LISTEN['receive'], *CODING])
    assert wait_for_port_bound(UDP_PORT, tcp=False, proc=context.receiver)
    context.sender = start(context, 'lidi-send', [
        '--from', f'tls:127.0.0.1:{SEND_PORT}', '--to', '127.0.0.1', '--ports', str(UDP_PORT),
        '--tls-key', str(context.pki_dir / 'server.key.pem'),
        '--tls-certificate', str(context.pki_dir / 'server.cert.pem'), *CODING])
    wait_for_sender_port(context)


@when('a source connects to the TLS port and says nothing')
def step_silent_source(context):
    context.silent = connect_source(context)


@then('a transfer from another TLS source arrives complete within {seconds:d} seconds')
def step_other_source(context, seconds):
    deadline = time.monotonic() + seconds
    data = numbered_records('tls', 500_000)
    tls = ssl.create_default_context(cafile=str(context.pki_dir / 'ca.cert.pem'))
    tls.check_hostname = False
    raw = socket.create_connection(('127.0.0.1', SEND_PORT), timeout=seconds)
    context.add_cleanup(raw.close)
    try:
        source = tls.wrap_socket(raw)
    except TimeoutError:
        raise AssertionError(f'no handshake within {seconds} s\n{output(context.sender)}')
    context.add_cleanup(source.close)
    source.sendall(data)
    end_tls(source)
    assert wait_until(lambda: context.sink.results, max(0, deadline - time.monotonic())), (
        logs(context))
    assert context.sink.results == [(data, 'eof')], logs(context)
