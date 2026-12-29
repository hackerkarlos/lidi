"""Steps for fork_exit_codes.feature.

Every process writes to files in the scenario's log directory, so that none can block on a
full pipe, and is killed when the scenario ends.
"""

import os
import resource
import shlex
import socket
import ssl
import struct
import subprocess
import time
import urllib.request

from behave import given, then, when

from features.steps.fork_udp_dropper import RawSink
from features.steps.lidi import wait_for_port_bound

SEND_PORT = 4000
UDP_PORT = 5000
SINK_PORT = 6000
TRANSFER_SIZE = 1_000_000
# Blocks of 16 packets rather than the default of 150, so that bursts fit in socket buffers.
CODING = ['--block', '20000', '--repair', '20']
ACCEPT_ERRORS = {
    'TCP': 'failed to accept TCP client',
    'Unix': 'failed to accept client',
    'TLS': 'failed to accept TCP(TLS) client',
}
OBSERVATION = 1.0


def wait_until(condition, timeout):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if condition():
            return True
        time.sleep(0.02)
    return condition()


def read_file(path, mode='r'):
    with open(path, mode) as file:
        return file.read()


def start(context, binary, arguments, name=None, stdin=subprocess.DEVNULL):
    """Start `binary` with its stdout and stderr in files named after it."""
    prefix = os.path.join(context.log_dir, name or binary)
    with open(f'{prefix}.stdout', 'wb') as stdout, open(f'{prefix}.stderr', 'wb') as stderr:
        process = subprocess.Popen([f'{context.bin_dir}{binary}', *arguments],
                                   stdin=stdin, stdout=stdout, stderr=stderr)
    process.output_prefix = prefix
    context.add_cleanup(stop, process)
    return process


def stop(process):
    if process.poll() is None:
        process.kill()
    process.wait()


def output(process):
    """What the process printed: the default logger splits its lines between both streams."""
    return ''.join(read_file(f'{process.output_prefix}.{stream}')
                   for stream in ('stdout', 'stderr'))


def take_port(context, kind, port):
    holder = socket.socket(socket.AF_INET, kind)
    context.add_cleanup(holder.close)
    holder.bind(('127.0.0.1', port))
    if kind == socket.SOCK_STREAM:
        holder.listen()


@given('UDP port {port:d} is taken')
def step_udp_port_taken(context, port):
    take_port(context, socket.SOCK_DGRAM, port)


@given('TCP port {port:d} is taken')
def step_tcp_port_taken(context, port):
    take_port(context, socket.SOCK_STREAM, port)


@given('a configuration file containing "{content}"')
def step_config_file(context, content):
    context.config_file = os.path.join(context.log_dir, 'fork_exit_codes.toml')
    with open(context.config_file, 'w') as file:
        file.write(content.replace('\\n', '\n') + '\n')


@when('{binary} is run with "{arguments}"')
def step_run(context, binary, arguments):
    context.process = start(context, binary, shlex.split(arguments))


@when('{binary} is run with that file and "{arguments}"')
def step_run_with_config(context, binary, arguments):
    context.process = start(context, binary, [context.config_file, *shlex.split(arguments)])


# behave reads an empty table cell as an empty string, which "{arguments}" does not match.
@when('{binary} is run with that file and ""')
def step_run_with_config_only(context, binary):
    context.process = start(context, binary, [context.config_file])


@when('{binary} is run with a log file and "{arguments}"')
def step_run_with_log_file(context, binary, arguments):
    context.log_file = os.path.join(context.log_dir, 'lidi_receive.log')
    context.process = start(context, binary, [
        '--log4rs-config', context.log_config_lidi_receive, *shlex.split(arguments)])


@then('it exits with code {code:d} within {seconds:d} seconds')
def step_exits(context, code, seconds):
    try:
        returncode = context.process.wait(timeout=seconds)
    except subprocess.TimeoutExpired:
        raise AssertionError(f'still running after {seconds} s:\n{output(context.process)}')
    assert returncode == code, f'exit code {returncode}:\n{output(context.process)}'


@then('its output contains "{message}"')
def step_output_contains(context, message):
    assert message in output(context.process), (
        f'{message!r} not in:\n{output(context.process)}')


@then('its log file contains "{message}"')
def step_log_file_contains(context, message):
    log = read_file(context.log_file)
    assert message in log, f'{message!r} not in:\n{log}'


@then('it is still running after {seconds:d} seconds')
def step_still_running(context, seconds):
    time.sleep(seconds)
    assert context.process.poll() is None, (
        f'ended with code {context.process.returncode}:\n{output(context.process)}')


@then('its counter {name} on port {port:d} is above 0')
def step_counter_above_zero(context, name, port):
    with urllib.request.urlopen(f'http://127.0.0.1:{port}/metrics', timeout=2) as response:
        lines = response.read().decode().splitlines()
    values = [float(line.split()[-1]) for line in lines if line.split(' ')[0] == name]
    assert values and values[0] > 0, f'{name} is {values}'


@when('{size:d} bytes go from lidi-send-oneshot to lidi-receive-oneshot on ports "{ports}"')
def step_oneshot_transfer(context, size, ports):
    context.data = os.urandom(size)
    source = os.path.join(context.send_dir, 'oneshot.bin')
    with open(source, 'wb') as file:
        file.write(context.data)
    # The destination is required but never connected to.
    context.receiver = start(context, 'lidi-receive-oneshot', [
        '--from', '127.0.0.1', '--ports', ports, '--to', f'tcp:127.0.0.1:{SINK_PORT}', *CODING])
    for port in ports.split(','):
        assert wait_for_port_bound(int(port), tcp=False, proc=context.receiver), (
            output(context.receiver))
    with open(source, 'rb') as stdin:
        context.sender = start(context, 'lidi-send-oneshot', [
            '--to', '127.0.0.1', '--ports', ports, *CODING], stdin=stdin)


@then('both oneshot processes exit with code 0')
def step_oneshot_exit_codes(context):
    for process in (context.sender, context.receiver):
        context.process = process
        step_exits(context, 0, 20)


@then('lidi-receive-oneshot wrote data identical to the input')
def step_oneshot_data(context):
    received = read_file(f'{context.receiver.output_prefix}.stdout', 'rb')
    assert received == context.data, f'{len(received)} bytes, expected {len(context.data)}'


def start_diode(context, send_arguments):
    context.receiver = start(context, 'lidi-receive', [
        '--from', '127.0.0.1', '--ports', str(UDP_PORT),
        '--to', f'tcp:127.0.0.1:{SINK_PORT}', *CODING])
    assert wait_for_port_bound(UDP_PORT, tcp=False, proc=context.receiver), (
        output(context.receiver))
    context.sender = start(context, 'lidi-send', [
        '--to', '127.0.0.1', '--ports', str(UDP_PORT), *send_arguments, *CODING])


def wait_for_sender_port(context):
    assert wait_for_port_bound(SEND_PORT, proc=context.sender), output(context.sender)


def start_sink(context):
    context.sink = RawSink(SINK_PORT)
    context.sink.start()
    context.add_cleanup(context.sink.stop)


def assert_arrives(context, data):
    assert wait_until(lambda: (data, 'eof') in context.sink.results, 10), (
        f'the consumer got {[(len(d), kind) for d, kind in context.sink.results]}\n'
        f'{output(context.sender)}\n{output(context.receiver)}')


def send_transfer(data):
    with socket.create_connection(('127.0.0.1', SEND_PORT), timeout=5) as source:
        source.sendall(data)


@given('a running diode with no consumer listening')
def step_diode_without_consumer(context):
    start_diode(context, ['--from', f'tcp:127.0.0.1:{SEND_PORT}'])
    wait_for_sender_port(context)


@when('a source resets its connection in the middle of a transfer')
def step_source_resets(context):
    source = socket.create_connection(('127.0.0.1', SEND_PORT), timeout=5)
    source.sendall(os.urandom(TRANSFER_SIZE))
    assert wait_until(lambda: 'client 0: connected' in output(context.sender), 5)
    # Closing with a zero linger time sends a reset instead of an end of stream.
    source.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack('ii', 1, 0))
    source.close()
    assert wait_until(lambda: 'client 0: error' in output(context.sender), 5), (
        output(context.sender))


@when('a source sends a transfer that nobody can receive')
def step_transfer_without_consumer(context):
    send_transfer(os.urandom(TRANSFER_SIZE))
    assert wait_until(lambda: 'client 1: I/O error' in output(context.receiver), 10), (
        output(context.receiver))


@then('both sides are still running after {seconds:d} seconds')
def step_both_running(context, seconds):
    time.sleep(seconds)
    for process in (context.sender, context.receiver):
        assert process.poll() is None, (
            f'ended with code {process.returncode}:\n{output(process)}')


@then('once the consumer listens, the next transfer arrives identical')
def step_next_transfer(context):
    start_sink(context)
    data = os.urandom(TRANSFER_SIZE)
    send_transfer(data)
    assert_arrives(context, data)


@given('a running diode whose sender listens on a {kind} endpoint')
def step_diode_with_endpoint(context, kind):
    start_sink(context)
    context.kind = kind
    context.unix_path = os.path.join(context.log_dir, 'source.sock')
    arguments = {
        'TCP': ['--from', f'tcp:127.0.0.1:{SEND_PORT}'],
        'Unix': ['--from', f'unix:{context.unix_path}'],
        'TLS': ['--from', f'tls:127.0.0.1:{SEND_PORT}',
                '--tls-key', str(context.pki_dir / 'server.key.pem'),
                '--tls-certificate', str(context.pki_dir / 'server.cert.pem')],
    }[kind]
    start_diode(context, arguments)
    if kind == 'Unix':
        assert wait_until(lambda: os.path.exists(context.unix_path), 5), output(context.sender)
    else:
        wait_for_sender_port(context)
    # The sender is ready once its client worker runs; only then are its descriptors stable.
    assert wait_until(lambda: 'RaptorQ block' in output(context.sender), 5)


@when('lidi-send has no file descriptor left and a source connects')
def step_no_descriptor_left(context):
    context.limits = resource.prlimit(context.sender.pid, resource.RLIMIT_NOFILE)
    # Only 0, 1 and 2 are allowed from now on, and they are in use. Linux reserves the
    # descriptor of a waiting accept before it sleeps, so a first source takes that one;
    # every accept after it fails with EMFILE.
    resource.prlimit(context.sender.pid, resource.RLIMIT_NOFILE, (3, context.limits[1]))
    connect_source(context).close()
    # The kernel completes this connection and keeps it until lidi-send accepts it.
    context.source = connect_source(context)


def connect_source(context):
    unix = context.kind == 'Unix'
    source = socket.socket(socket.AF_UNIX if unix else socket.AF_INET, socket.SOCK_STREAM)
    context.add_cleanup(source.close)
    source.settimeout(5)
    source.connect(context.unix_path if unix else ('127.0.0.1', SEND_PORT))
    return source


@then('lidi-send keeps reporting the failed accept, no faster than every 100 ms')
def step_accept_errors(context):
    def errors():
        return output(context.sender).count(ACCEPT_ERRORS[context.kind])
    assert wait_until(lambda: errors() >= 1, 5), output(context.sender)
    before = errors()
    time.sleep(OBSERVATION)
    reported = errors() - before
    assert 2 <= reported <= OBSERVATION / 0.1 + 2, f'{reported} errors in {OBSERVATION} s'
    assert context.sender.poll() is None, output(context.sender)


@then("once descriptors are available again, that source's transfer arrives identical")
def step_accept_recovers(context):
    resource.prlimit(context.sender.pid, resource.RLIMIT_NOFILE, context.limits)
    source = context.source
    if context.kind == 'TLS':
        tls = ssl.create_default_context(cafile=str(context.pki_dir / 'ca.cert.pem'))
        tls.check_hostname = False
        source = tls.wrap_socket(source)
    data = os.urandom(TRANSFER_SIZE)
    source.sendall(data)
    if context.kind == 'TLS':
        end_tls(source)
    source.close()
    assert_arrives(context, data)


def end_tls(source):
    """End the stream with close_notify and read until lidi-send closes: closing with its
    session tickets unread would reset the connection and lose data."""
    try:
        source.unwrap()
    except OSError:
        pass  # lidi-send closes without answering the close_notify
