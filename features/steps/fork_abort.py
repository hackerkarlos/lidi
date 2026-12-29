"""Steps for fork_abort.feature.

  source --TCP 4000--> lidi-send --UDP 5000--> [UdpDropper --UDP 6000-->] lidi-receive
         --TCP or TLS 6000--> consumer
"""

import os
import re
import shlex
import signal
import socket
import ssl
import struct
import subprocess
import threading

from behave import given, then, when

from features.steps.fork_block_loss import numbered_records, send, wait_until
from features.steps.fork_exit_codes import (
    CODING,
    SEND_PORT,
    SINK_PORT,
    UDP_PORT,
    output,
    start,
    wait_for_sender_port,
)
from features.steps.fork_udp_dropper import LossPlan, RawSink, UdpDropper
from features.steps.lidi import wait_for_port_bound

DROPPED_PORT = 6000  # UDP: where lidi-receive listens behind the dropper
RATE = 4_000_000
UNDER_WAY = 1_000_000
SLOW_RECEIVE_BUFFER = 16 * 1024


class Consumer(RawSink):
    """RawSink, over TLS if given a context. Over TLS "eof" means that close_notify came:
    a stream that stops without it is "truncated". `reading` holds back all reads while it
    is clear.

    The socket is read directly and the TLS records are decoded from memory: Python's TLS
    socket reports a reset as a truncated stream with some versions of OpenSSL."""

    def __init__(self, port, tls=None, slow=False):
        super().__init__(port)
        self.tls = tls
        self.reading = threading.Event()
        self.reading.set()
        if slow:
            # Accepted sockets inherit it: the data stays in the sender's kernel.
            self._listener.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, SLOW_RECEIVE_BUFFER)

    def _read(self, client, connection):
        client.settimeout(None)
        try:
            if self.tls:
                self._receive_tls(client, connection)
            else:
                self.reading.wait()
                self._receive(client, connection)
        except ConnectionResetError:
            self._ended(connection, 'reset')
        finally:
            self._finished(client)

    def _receive(self, client, connection):
        while chunk := client.recv(1 << 16):
            self._add(connection, chunk)
        self._ended(connection, 'eof')

    def _receive_tls(self, client, connection):
        incoming, outgoing = ssl.MemoryBIO(), ssl.MemoryBIO()
        tls = self.tls.wrap_bio(incoming, outgoing, server_side=True)

        def feed():
            data = client.recv(1 << 16)
            incoming.write(data)
            return data

        while True:
            try:
                tls.do_handshake()
                break
            except ssl.SSLWantReadError:
                client.sendall(outgoing.read())
                if not feed():
                    self._ended(connection, 'truncated')
                    return
        client.sendall(outgoing.read())  # the TLS 1.3 session tickets
        self.reading.wait()
        while True:
            try:
                if not (chunk := tls.read(1 << 16)):
                    break
                self._add(connection, chunk)
            except ssl.SSLWantReadError:
                if not feed():
                    self._ended(connection, 'truncated')
                    return
            except ssl.SSLZeroReturnError:
                break
        self._ended(connection, 'eof')

    def _add(self, connection, chunk):
        with self._lock:
            connection.data += chunk

    def _ended(self, connection, kind):
        with self._lock:
            connection.close_kind = kind
            connection.closed_at = True

    def _finished(self, client):
        client.close()


class NeverCloses(Consumer):
    """Reads to the end of each stream and then neither answers close_notify nor closes."""

    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.kept = []

    def _finished(self, client):
        self.kept.append(client)


class ClosesFirst(Consumer):
    """Closes its first connection after 100 kB, like a consumer that restarts."""

    def _receive(self, client, connection):
        if connection is not self._connections[0]:
            super()._receive(client, connection)
            return
        while len(connection.data) < 100_000:
            self._add(connection, client.recv(1 << 16))
        self._ended(connection, 'closed by the consumer')


def server_context(context):
    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    tls.load_cert_chain(context.pki_dir / 'server.cert.pem', context.pki_dir / 'server.key.pem')
    return tls


def start_consumer(context, kind='TCP', consumer=Consumer, **options):
    tls = server_context(context) if kind == 'TLS' else None
    context.sink = consumer(SINK_PORT, tls, **options)
    context.sink.start()
    context.add_cleanup(context.sink.stop)
    # A held back reader must not outlive the scenario.
    context.add_cleanup(context.sink.reading.set)


def destination(context, kind):
    if kind == 'TLS':
        return ['--to', f'tls:127.0.0.1:{SINK_PORT}',
                '--tls-ca', str(context.pki_dir / 'ca.cert.pem')]
    return ['--to', f'tcp:127.0.0.1:{SINK_PORT}']


def start_receiver(context, kind, arguments=(), port=UDP_PORT):
    context.receiver = start(context, 'lidi-receive', [
        '--from', '127.0.0.1', '--ports', str(port), *destination(context, kind),
        *CODING, *arguments])
    assert wait_for_port_bound(port, tcp=False, proc=context.receiver), output(context.receiver)


def start_sender(context):
    context.sender = start(context, 'lidi-send', [
        '--from', f'tcp:127.0.0.1:{SEND_PORT}', '--to', '127.0.0.1', '--ports', str(UDP_PORT),
        *CODING])
    wait_for_sender_port(context)


def connect_source(context):
    source = socket.create_connection(('127.0.0.1', SEND_PORT), timeout=10)
    context.add_cleanup(source.close)
    return source


def reset(connection):
    """Closing with a zero linger time sends a reset instead of an end of stream."""
    connection.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack('ii', 1, 0))
    connection.close()


def received(context, number=0):
    connections = context.sink.snapshot()
    return len(connections[number].data) if len(connections) > number else 0


def summary(context):
    return [(len(data), kind) for data, kind in context.sink.results]


def logs(context):
    return f'{summary(context)}\n{output(context.receiver)[-3000:]}'


def send_at_rate(context, source, data):
    """Like `send`, but the source stays open."""
    for offset in range(0, len(data), 100_000):
        source.sendall(data[offset:offset + 100_000])
        threading.Event().wait(100_000 / RATE)


@given('a diode with a consumer')
def step_diode(context):
    start_consumer(context)
    start_receiver(context, 'TCP')
    start_sender(context)


@given('a diode with a {kind:w} consumer')
def step_diode_kind(context, kind):
    start_consumer(context, kind)
    start_receiver(context, kind)
    start_sender(context)


@given('a diode with a consumer, with an abort timeout of {seconds:d} seconds')
def step_diode_abort_timeout(context, seconds):
    start_consumer(context)
    start_receiver(context, 'TCP', ['--abort-timeout', str(seconds)])
    start_sender(context)


@given('a diode with a consumer, whose packets go through a dropper that loses block {block:d}')
def step_diode_dropper(context, block):
    start_consumer(context)
    plan = LossPlan()
    plan.drop_once(block, 1000)
    context.dropper = UdpDropper(UDP_PORT, DROPPED_PORT, plan)
    context.dropper.start()
    context.add_cleanup(context.dropper.stop)
    start_receiver(context, 'TCP', ['--abort-timeout', '5'], port=DROPPED_PORT)
    start_sender(context)


@given('a diode with a slow {kind:w} consumer')
def step_diode_slow(context, kind):
    start_consumer(context, kind, slow=True)
    context.sink.reading.clear()
    context.slow = True
    start_receiver(context, kind)
    start_sender(context)


@given('a diode with a TLS consumer that never closes, and one client at a time')
def step_diode_never_closes(context):
    start_consumer(context, 'TLS', NeverCloses)
    start_receiver(context, 'TLS', ['--max-clients', '1'])
    start_sender(context)


@given('a diode with a consumer that {failure}, one client at a time and a queue of {size:d} blocks')
def step_diode_failing_consumer(context, failure, size):
    context.failure = failure
    if failure != 'is not listening':
        start_consumer(context, consumer=ClosesFirst)
    start_receiver(context, 'TCP', ['--max-clients', '1', '--client-queue-size', str(size)])
    start_sender(context)


@when('a source sends {megabytes:d} MB and then resets its connection')
def step_source_resets(context, megabytes):
    data = numbered_records('reset', megabytes * 1_000_000)
    source = connect_source(context)
    send_at_rate(context, source, data)
    # What the source has not sent on would be discarded with its reset.
    assert wait_until(lambda: received(context) >= len(data) - UNDER_WAY, 10), logs(context)
    reset(source)


@when('a source sends {megabytes:d} MB')
def step_source_sends(context, megabytes):
    send(context, numbered_records('sent', megabytes * 1_000_000), RATE)


@when('a transfer is under way')
def step_under_way(context):
    context.source_socket = connect_source(context)
    send_at_rate(context, context.source_socket, numbered_records('open', 2 * UNDER_WAY))
    assert wait_until(lambda: received(context) >= UNDER_WAY, 10), logs(context)
    assert not context.sink.results, summary(context)


@when('lidi-send is killed with SIGKILL')
def step_kill_sender(context):
    context.sender.kill()


@when('lidi-receive is killed with {name:w}')
def step_kill_receiver(context, name):
    context.receiver.send_signal(signal.Signals[name])
    assert context.receiver.wait(timeout=5) == -signal.Signals[name]


@then('the consumer sees a reset within {seconds:d} seconds')
def step_reset(context, seconds):
    assert wait_until(lambda: context.sink.results, seconds), f'still open\n{logs(context)}'
    kinds = [kind for _, kind in context.sink.results]
    assert kinds == ['reset'], logs(context)


@then('lidi-receive logged "{message}"')
def step_receiver_logged(context, message):
    assert message in output(context.receiver), logs(context)


def lidi_connections():
    """(state, bytes not yet acknowledged) of lidi-receive's sockets to the consumer."""
    listing = subprocess.run(['ss', '-tanH', f'dport = :{SINK_PORT}'],
                             capture_output=True, text=True, check=True).stdout
    return [(line.split()[0], int(line.split()[2])) for line in listing.splitlines()]


def release_once_closed(context, number):
    """Let the slow consumer read once lidi-receive has closed, and return what its socket
    still held then, as (state, bytes queued)."""
    def closed():
        return not any(state in ('ESTAB', 'SYN-SENT', 'CLOSE-WAIT')
                       for state, _ in lidi_connections())
    assert wait_until(lambda: len(context.sink.snapshot()) > number, 10), logs(context)
    assert wait_until(closed, 10), f'{lidi_connections()}\n{logs(context)}'
    # TIME-WAIT is what is left of the transfers before.
    sockets = [(state, queued) for state, queued in lidi_connections() if state != 'TIME-WAIT']
    context.sink.reading.set()
    return sockets


@then('each of {count:d} transfers of {size:d} bytes arrives complete and ends normally')
def step_transfers(context, count, size):
    context.size = size
    for number in range(count):
        data = numbered_records(f'transfer {number}', size)
        slow = getattr(context, 'slow', False)
        if slow:
            context.sink.reading.clear()
        with connect_source(context) as source:
            source.sendall(data)
        sockets = release_once_closed(context, number) if slow else None
        assert wait_until(lambda: len(context.sink.results) > number, 10), (
            f'transfer {number} did not end\n{logs(context)}')
        got, kind = context.sink.results[number]
        assert (len(got), kind) == (size, 'eof') and got == data, (
            f'transfer {number}: {len(got)} of {size} bytes, {kind}\n{logs(context)}')
        # Without data still queued at the close, a large transfer would not test anything.
        if slow and size > 10_000:
            assert any(state == 'FIN-WAIT-1' and queued > 0 for state, queued in sockets), (
                f'transfer {number}: nothing was queued when lidi-receive closed: {sockets}')


@then('the failed transfer is over and lidi-receive is still running')
def step_failed_over(context):
    assert wait_until(lambda: 'client 0: I/O error' in output(context.receiver), 10), logs(context)
    assert context.receiver.poll() is None, logs(context)


@then('the next transfer arrives identical')
def step_next(context):
    number = 1
    if context.failure == 'is not listening':
        start_consumer(context)
        number = 0
    data = numbered_records('next', 100_000)
    with connect_source(context) as source:
        source.sendall(data)
    assert wait_until(lambda: len(context.sink.snapshot()) > number
                      and context.sink.snapshot()[number].close_kind, 10), logs(context)
    connection = context.sink.snapshot()[number]
    assert (connection.data, connection.close_kind) == (data, 'eof'), logs(context)


FILE_SIZE = 2_000_000


def capture_transfer(context, kind):
    """The bytes lidi-file-send writes for one file, or lidi-dir-send for one directory
    holding that file."""
    context.file_data = os.urandom(FILE_SIZE)
    context.file_path = 'file.bin' if kind == 'file' else os.path.join('tree', 'file.bin')
    path = os.path.join(context.send_dir, context.file_path)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, 'wb') as file:
        file.write(context.file_data)
    program, source = (('lidi-file-send', path) if kind == 'file'
                       else ('lidi-dir-send', context.send_dir))
    capture = RawSink(SEND_PORT + 1)
    capture.start()
    try:
        subprocess.run([f'{context.bin_dir}{program}', '--to-tcp',
                        f'127.0.0.1:{SEND_PORT + 1}', '--hash', source],
                       check=True, timeout=30, capture_output=True)
        assert wait_until(lambda: capture.results, 5)
        return capture.results[0][0]
    finally:
        capture.stop()


def files_left(context):
    return [os.path.join(root, name)
            for directory in (context.receive_dir, context.tmp_dir)
            for root, _, names in os.walk(directory) for name in names]


def start_file_receiver(context, options):
    context.quarantine = os.path.join(context.log_dir, 'quarantine')
    arguments = options.format(tmp=context.tmp_dir, quarantine=context.quarantine)
    context.file_receiver = start(context, 'lidi-file-receive', [
        '--from-tcp', f'127.0.0.1:{SINK_PORT}', '--buffer-size', '65536',
        *shlex.split(arguments), context.receive_dir])
    assert wait_for_port_bound(SINK_PORT, proc=context.file_receiver)


def start_file_diode(context, options, kind):
    context.stream = capture_transfer(context, kind)
    start_file_receiver(context, options)
    start_receiver(context, 'TCP')
    start_sender(context)


@given('a diode to lidi-file-receive with "{options}", for a {kind:w} transfer')
def step_file_diode(context, options, kind):
    start_file_diode(context, options, kind)


# behave reads an empty table cell as an empty string, which "{options}" does not match.
@given('a diode to lidi-file-receive with "", for a {kind:w} transfer')
def step_file_diode_without_options(context, kind):
    start_file_diode(context, '', kind)


@given('lidi-file-receive with "{options}"')
def step_file_receiver(context, options):
    context.stream = capture_transfer(context, 'file')
    start_file_receiver(context, options)


def partial_file_written(context, size):
    return any(os.path.getsize(path) >= size for path in files_left(context))


@when('half of the transfer reaches it and the source resets its connection')
def step_half_transfer(context):
    source = connect_source(context)
    send_at_rate(context, source, context.stream[:len(context.stream) // 2])
    assert wait_until(lambda: partial_file_written(context, 500_000), 10), (
        output(context.file_receiver))
    reset(source)


@when('a file transfer without its footer reaches it and is then reset')
def step_without_footer(context):
    source = socket.create_connection(('127.0.0.1', SINK_PORT), timeout=10)
    context.add_cleanup(source.close)
    source.sendall(context.stream[:-16])  # the footer is the 16 bytes of the hash
    # All of the content must be read, or the reset would discard the rest. The last part of
    # it stays in the write buffer until the footer starts.
    def all_read():
        sockets = subprocess.run(['ss', '-tanH', f'( sport = :{SINK_PORT} or dport = :{SINK_PORT} )'],
                                 capture_output=True, text=True, check=True).stdout.split('\n')
        queues = [line.split()[1:3] for line in sockets if line.startswith('ESTAB')]
        return queues == [['0', '0'], ['0', '0']]
    written = FILE_SIZE - FILE_SIZE % 65536
    assert wait_until(lambda: partial_file_written(context, written) and all_read(), 10), (
        output(context.file_receiver))
    reset(source)


def file_failure(context):
    """What lidi-file-receive logged about the transfer it could not complete."""
    message = 'failed to receive file or directory'
    assert wait_until(lambda: message in output(context.file_receiver), 10), (
        output(context.file_receiver))
    return output(context.file_receiver)


@then('lidi-file-receive reports an invalid file size after a reset')
def step_file_size_failure(context):
    printed = file_failure(context)
    assert 'connection was reset' in printed, printed
    found = re.search(rf'invalid file size: {FILE_SIZE} != (\d+)', printed)
    assert found, printed
    context.received_size = int(found[1])
    assert 0 < context.received_size < FILE_SIZE, printed


@then('lidi-file-receive reports the reset as an I/O error')
def step_file_io_failure(context):
    printed = file_failure(context)
    assert 'I/O error: Connection reset by peer' in printed, printed
    assert 'invalid file size' not in printed, printed


@then('the quarantine holds the part of the file that was received')
def step_quarantine(context):
    path = os.path.join(context.quarantine, context.file_path)
    assert wait_until(lambda: os.path.exists(path), 5), output(context.file_receiver)
    with open(path, 'rb') as file:
        kept = file.read()
    # Also what was still in the write buffer.
    assert len(kept) == context.received_size, (len(kept), context.received_size)
    assert context.file_data.startswith(kept), 'the quarantined data differs from the file'


@then('no file is left behind')
def step_no_file(context):
    assert wait_until(lambda: not files_left(context), 5), files_left(context)


@then('the whole transfer then arrives identical')
def step_whole_transfer(context):
    with connect_source(context) as source:
        source.sendall(context.stream)
    path = os.path.join(context.receive_dir, context.file_path)

    def arrived():
        if not os.path.exists(path):
            return False
        with open(path, 'rb') as file:
            return file.read() == context.file_data
    assert wait_until(arrived, 10), output(context.file_receiver)


def start_oneshot(context, receive_arguments=(), stdout=None):
    """lidi-receive-oneshot, and lidi-send-oneshot with a connection to the test as stdin."""
    arguments = ['--from', '127.0.0.1', '--ports', str(UDP_PORT),
                 # The destination is required but never connected to.
                 '--to', f'tcp:127.0.0.1:{SINK_PORT}', *CODING, *receive_arguments]
    if stdout is None:
        context.receiver = start(context, 'lidi-receive-oneshot', arguments)
    else:
        errors = os.path.join(context.log_dir, 'lidi-receive-oneshot')
        with open(f'{errors}.stderr', 'wb') as stderr:
            context.receiver = subprocess.Popen(
                [f'{context.bin_dir}lidi-receive-oneshot', *arguments],
                stdin=subprocess.DEVNULL, stdout=stdout, stderr=stderr)
        context.receiver.output_prefix = errors
        open(f'{errors}.stdout', 'wb').close()  # so that `output` finds both
        context.add_cleanup(context.receiver.kill)
    assert wait_for_port_bound(UDP_PORT, tcp=False, proc=context.receiver)

    with socket.create_server(('127.0.0.1', SEND_PORT)) as listener:
        stdin = socket.create_connection(('127.0.0.1', SEND_PORT))
        context.source_socket, _ = listener.accept()
    context.add_cleanup(context.source_socket.close)
    with stdin:
        context.sender = start(context, 'lidi-send-oneshot', [
            '--to', '127.0.0.1', '--ports', str(UDP_PORT), *CODING], stdin=stdin.fileno())


def transferred(context):
    """Bytes lidi-receive-oneshot has written: the logger shares its stdout."""
    return os.path.getsize(f'{context.receiver.output_prefix}.stdout')


def oneshot_under_way(context):
    send_at_rate(context, context.source_socket, numbered_records('oneshot', UNDER_WAY))
    assert wait_until(lambda: transferred(context) >= UNDER_WAY // 2, 10), output(context.receiver)


@given('lidi-receive-oneshot, and lidi-send-oneshot reading from a connection')
def step_oneshot(context):
    start_oneshot(context)


@given('lidi-receive-oneshot with an abort timeout of {seconds:d} seconds, '
       'and lidi-send-oneshot reading from a connection')
def step_oneshot_timeout(context, seconds):
    start_oneshot(context, ['--abort-timeout', str(seconds)])


@given('lidi-receive-oneshot writing to a closed pipe, '
       'and lidi-send-oneshot reading from a connection')
def step_oneshot_closed_pipe(context):
    read_end, write_end = os.pipe()
    with open(write_end, 'wb') as stdout:
        start_oneshot(context, stdout=stdout)
    # Its startup log lines went into the pipe while it still had a reader.
    threading.Event().wait(0.5)
    os.close(read_end)


@when('that connection is reset during the transfer')
def step_oneshot_reset(context):
    oneshot_under_way(context)
    reset(context.source_socket)


@when('lidi-send-oneshot is killed during the transfer')
def step_oneshot_killed(context):
    oneshot_under_way(context)
    context.sender.kill()


@when('data is sent through the transfer')
def step_oneshot_data(context):
    context.source_socket.sendall(numbered_records('oneshot', UNDER_WAY))


def assert_exit_code(context, process, code):
    try:
        returncode = process.wait(timeout=10)
    except subprocess.TimeoutExpired:
        raise AssertionError(f'still running after 10 s\n{output(process)[-3000:]}')
    assert returncode == code, f'exit code {returncode}\n{output(process)[-3000:]}'


@then('lidi-send-oneshot exits with code {code:d}')
def step_oneshot_send_exit(context, code):
    assert_exit_code(context, context.sender, code)


@then('lidi-receive-oneshot exits with code {code:d} and logged "{message}"')
def step_oneshot_receive_exit(context, code, message):
    assert_exit_code(context, context.receiver, code)
    printed = ''
    for stream in ('stdout', 'stderr'):
        # The data written to stdout is in there too.
        with open(f'{context.receiver.output_prefix}.{stream}', 'rb') as file:
            printed += file.read().decode(errors='replace')
    assert message in printed, printed[-3000:]
