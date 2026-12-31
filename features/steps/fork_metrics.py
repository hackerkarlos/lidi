"""Steps for fork_metrics.feature. lidi-send serves its metrics on port 9001, lidi-receive on
9002; both are the defaults."""

import os
import re
import socket
import time
import tomllib
import urllib.request

from behave import given, then, when

from features.steps.fork_abort import (
    ClosesFirst,
    connect_source,
    logs,
    received,
    reset,
    send_at_rate,
    start_consumer,
    start_receiver,
)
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

METRICS_PORTS = {'send': 9001, 'receive': 9002}
# Metrics are off unless a listen address is given.
LISTEN = {role: ['--prometheus-listen', f'127.0.0.1:{port}']
          for role, port in METRICS_PORTS.items()}
SIDES = {'sender': 'send', 'receiver': 'receive'}
# With CODING's block and repair, and the default MTU.
INFO = {'block_bytes': '20000', 'repair_pct': '20', 'mtu': '1500'}
SETTLE = 10
SERIES = re.compile(r'^([A-Za-z_:][A-Za-z0-9_:]*)(?:\{(.*)\})? (\S+)$')
LABEL = re.compile(r'([A-Za-z_][A-Za-z0-9_]*)="((?:[^"\\]|\\.)*)"')


def scrape(role):
    """Every series of one side: {(name, frozenset of labels): value}."""
    url = f'http://127.0.0.1:{METRICS_PORTS[role]}/metrics'
    with urllib.request.urlopen(url, timeout=2) as response:
        text = response.read().decode()
    series = {}
    for line in text.splitlines():
        if not line or line.startswith('#'):
            continue
        name, labels, value = SERIES.match(line).groups()
        key = (name, frozenset(LABEL.findall(labels or '')))
        assert key not in series, f'{line!r} is exposed twice'
        series[key] = float(value)
    return series


def value(series, name, **labels):
    key = (name, frozenset(labels.items()))
    assert key in series, f'no {name}{labels} among {sorted(n for n, _ in series)}'
    return series[key]


def metric(role, name, **labels):
    """A series of the fork, which names its side in `role`."""
    return value(scrape(role), name, role=role, **labels)


def unlabelled(role, name):
    """An upstream series, without labels."""
    return value(scrape(role), name)


def crate_version():
    with open('Cargo.toml', 'rb') as manifest:
        return tomllib.load(manifest)['workspace']['package']['version']


def expected_at_start(role):
    """{key: value} of a side that has done nothing; None for the two times."""
    def key(name, **labels):
        return (name, frozenset({'role': role, **labels}.items()))

    fork = {key('lidi_transfers_total', result=result): 0
            for result in ('started', 'finished', 'aborted')}
    fork.update({key(name): 0 for name in
                 ('lidi_active_transfers', 'lidi_bytes_total', 'lidi_packets_total')})
    fork[key('lidi_uptime_seconds')] = None
    fork[key('lidi_start_time_seconds')] = None
    fork[key('lidi_info', version=crate_version(), **INFO)] = 1
    if role == 'receive':
        fork[key('lidi_last_heartbeat_unix_seconds')] = 0
        upstream = ['lidi_receive_packets_malformed', 'lidi_receive_blocks_lost',
                    'lidi_receive_blocks_decode_failed', 'lidi_receive_client_queue_full',
                    'lidi_receive_heartbeat_missed', 'lidi_receive_udp_packets']
    else:
        upstream = ['lidi_send_udp_packets', 'lidi_error_udp_packets']
    return {**fork, **{(name, frozenset()): 0 for name in upstream}}


def start_metered_receiver(context, arguments=(), **options):
    start_receiver(context, 'TCP', [*LISTEN['receive'], *arguments], **options)


def start_metered_sender(context, arguments=(), endpoints=1):
    sources = [argument for number in range(endpoints)
               for argument in ('--from', f'tcp:127.0.0.1:{SEND_PORT + number}')]
    context.sender = start(context, 'lidi-send', [
        *sources, '--to', '127.0.0.1', '--ports', str(UDP_PORT), *LISTEN['send'], *arguments,
        *CODING])
    wait_for_sender_port(context)


def start_metered_diode(context, receiver_arguments=(), **consumer):
    start_consumer(context, **consumer)
    start_metered_receiver(context, receiver_arguments)
    start_metered_sender(context)


@given('a metered diode with a consumer')
def step_diode(context):
    start_metered_diode(context)


@given('a metered diode with a consumer, with an abort timeout of {seconds:d} seconds')
def step_diode_abort_timeout(context, seconds):
    start_metered_diode(context, ['--abort-timeout', str(seconds)])


@given('a metered diode with a consumer that {failure}, one client at a time '
       'and a queue of {size:d} blocks')
def step_diode_failing_consumer(context, failure, size):
    queue = ['--max-clients', '1', '--client-queue-size', str(size)]
    if failure == 'is not listening':
        start_metered_receiver(context, queue)
        start_metered_sender(context)
    else:
        start_metered_diode(context, queue, consumer=ClosesFirst)


def assert_label_sets(role, series):
    """The fork's series have exactly these label sets: lidi-mirror adds up every set of a
    name, so one more would be counted twice."""
    expected = {key for key in expected_at_start(role) if key[1]}
    names = {name for name, _ in expected} | {'lidi_last_heartbeat_unix_seconds'}
    found = {key for key in series if key[0] in names}

    def listed(keys):
        return sorted((name, sorted(labels)) for name, labels in keys)

    assert found == expected, (
        f'{role}: extra {listed(found - expected)}, missing {listed(expected - found)}')


def first_page(role, process):
    deadline = time.monotonic() + SETTLE
    while True:
        try:
            return scrape(role)
        except OSError:
            assert process.poll() is None and time.monotonic() < deadline, output(process)


@when('lidi-send and lidi-receive start and are read as soon as they answer')
def step_first_pages(context):
    context.pages, context.started = {}, {}
    before = time.time()
    receiver = start(context, 'lidi-receive', [
        '--from', '127.0.0.1', '--ports', str(UDP_PORT),
        '--to', f'tcp:127.0.0.1:{SINK_PORT}', *LISTEN['receive'], *CODING])
    context.pages['receive'] = first_page('receive', receiver)
    context.started['receive'] = (before, time.time())
    before = time.time()
    sender = start(context, 'lidi-send', [
        '--from', f'tcp:127.0.0.1:{SEND_PORT}', '--to', '127.0.0.1', '--ports', str(UDP_PORT),
        *LISTEN['send'], *CODING])
    context.pages['send'] = first_page('send', sender)
    context.started['send'] = (before, time.time())


@then('the first page of each metrics port has every series at 0')
def step_all_zero(context):
    problems = []
    for role, page in context.pages.items():
        for key, expected in expected_at_start(role).items():
            if key not in page:
                problems.append(f'{role}: {key[0]}{dict(key[1])} is missing')
            elif expected is not None and page[key] != expected:
                problems.append(f'{role}: {key[0]} is {page[key]}, not {expected}')
    assert not problems, '\n'.join(problems)
    for role, page in context.pages.items():
        assert_label_sets(role, page)


@then('lidi_uptime_seconds reaches {seconds:d} on both sides')
def step_uptime(context, seconds):
    for role in METRICS_PORTS:
        assert wait_until(lambda: metric(role, 'lidi_uptime_seconds') >= seconds, seconds + 3), (
            f'{role}: {metric(role, "lidi_uptime_seconds")}')


@then('lidi_start_time_seconds stays the time each side was started')
def step_start_time(context):
    for role, page in context.pages.items():
        started = metric(role, 'lidi_start_time_seconds')
        earliest, latest = context.started[role]
        assert earliest <= started <= latest, f'{role}: {earliest}, {started}, {latest}'
        assert started == value(page, 'lidi_start_time_seconds', role=role), role


def transfers(role):
    series = scrape(role)
    counts = [value(series, 'lidi_transfers_total', role=role, result=result)
              for result in ('started', 'finished', 'aborted')]
    return (*counts, value(series, 'lidi_active_transfers', role=role))


def assert_transfers(role, expected):
    assert wait_until(lambda: transfers(role) == expected, SETTLE), (
        f'{role}: started, finished, aborted, active = {transfers(role)}, expected {expected}')
    # Counted once: nothing is added by a second place that sees the same transfer end.
    time.sleep(0.5)
    assert transfers(role) == expected, f'{role}: {transfers(role)}, expected {expected}'


@then('each side counts {started:d} started, {finished:d} finished, '
      '{aborted:d} aborted and {active:d} active')
def step_both_count(context, started, finished, aborted, active):
    for role in METRICS_PORTS:
        assert_transfers(role, (started, finished, aborted, active))


@then('the {side:w} counts {started:d} started, {finished:d} finished, '
      '{aborted:d} aborted and {active:d} active')
def step_side_counts(context, side, started, finished, aborted, active):
    assert_transfers(SIDES[side], (started, finished, aborted, active))


@when('a transfer of {size:d} bytes arrives')
def step_transfer(context, size):
    data = numbered_records('good', size)
    with connect_source(context) as source:
        source.sendall(data)
    assert wait_until(lambda: context.sink.results, SETTLE), logs(context)
    assert context.sink.results == [(data, 'eof')], logs(context)


@when('a second source sends {megabytes:d} MB and then resets its connection')
def step_second_source_resets(context, megabytes):
    source = connect_source(context)
    context.reset_source_size = megabytes * 1_000_000
    send_at_rate(context, source, numbered_records('reset', context.reset_source_size))
    assert wait_until(lambda: received(context, 1) >= 1_000_000, SETTLE), logs(context)
    reset(source)


@then('each side counts {size:d} payload bytes')
def step_bytes(context, size):
    for role in METRICS_PORTS:
        assert wait_until(lambda: metric(role, 'lidi_bytes_total') == size, SETTLE), (
            f'{role}: {metric(role, "lidi_bytes_total")}')


@then('the aborted transfer adds what was written of it to the {size:d} payload bytes')
def step_more_bytes(context, size):
    assert wait_until(lambda: len(context.sink.results) == 2, SETTLE), logs(context)
    # The reset discards what the consumer had not read, so it can have got less than was
    # written; and lidi-receive cannot have written more than lidi-send read.
    got = size + received(context, 1)
    written = metric('receive', 'lidi_bytes_total')
    accepted = metric('send', 'lidi_bytes_total')
    assert size < got <= written <= accepted <= size + context.reset_source_size, (
        f'the consumer got {got}, receive counts {written}, send counts {accepted}')


@then('each side counts in lidi_packets_total the UDP datagrams of its own counter')
def step_packets(context):
    def counts():
        return {role: (metric(role, 'lidi_packets_total'),
                       unlabelled(role, f'lidi_{role}_udp_packets'))
                for role in METRICS_PORTS}

    def agree():
        now = counts()
        return all(total == upstream > 0 for total, upstream in now.values()) \
            and now['send'] == now['receive']

    assert wait_until(agree, SETTLE), f'(lidi_packets_total, udp_packets): {counts()}'
    for role in METRICS_PORTS:
        assert_label_sets(role, scrape(role))


@given('a metered diode with a consumer that does not read, and a queue of {size:d} blocks')
def step_diode_no_read(context, size):
    start_consumer(context, slow=True)
    context.sink.reading.clear()
    start_metered_receiver(context, ['--max-clients', '1', '--client-queue-size', str(size)])
    start_metered_sender(context)


@then('lidi_receive_client_queue_full is above 0')
def step_queue_full(context):
    assert wait_until(
        lambda: unlabelled('receive', 'lidi_receive_client_queue_full') > 0, SETTLE), logs(context)


@then('once the consumer reads, the receiver counts {started:d} started, {finished:d} finished, '
      '{aborted:d} aborted and {active:d} active')
def step_counts_after_reading(context, started, finished, aborted, active):
    context.sink.reading.set()
    assert_transfers('receive', (started, finished, aborted, active))


@given('a diode whose sender has an endpoint that the receiver does not have')
def step_extra_endpoint(context):
    start_consumer(context)
    start_metered_receiver(context)
    start_metered_sender(context, endpoints=2)
    assert wait_until(lambda: 'RaptorQ block' in output(context.sender), 5)


@when('a source sends a transfer to that endpoint')
def step_send_to_extra_endpoint(context):
    with socket.create_connection(('127.0.0.1', SEND_PORT + 1), timeout=5) as source:
        source.sendall(os.urandom(100_000))


@then('lidi_receive_blocks_lost and lidi_receive_blocks_decode_failed are 0')
def step_no_block_lost(context):
    for name in ('lidi_receive_blocks_lost', 'lidi_receive_blocks_decode_failed'):
        assert unlabelled('receive', name) == 0, f'{name} is {unlabelled("receive", name)}'


@when('{count:d} datagrams of {size:d} bytes reach lidi-receive')
def step_junk(context, count, size):
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as link:
        for _ in range(count):
            link.sendto(bytes(size), ('127.0.0.1', UDP_PORT))


@then("lidi_receive_packets_malformed and the receiver's lidi_packets_total are {count:d}")
def step_junk_counted(context, count):
    def counts():
        return (unlabelled('receive', 'lidi_receive_packets_malformed'),
                metric('receive', 'lidi_packets_total'))

    assert wait_until(lambda: counts() == (count, count), SETTLE), counts()


@given('lidi-send with a heartbeat every second to an address it cannot send to')
def step_unsendable(context):
    # Without SO_BROADCAST every send to the broadcast address fails.
    context.sender = start(context, 'lidi-send', [
        '--from', f'tcp:127.0.0.1:{SEND_PORT}', '--to', '255.255.255.255',
        '--ports', str(UDP_PORT), '--heartbeat', '1', *LISTEN['send'], *CODING])
    wait_for_sender_port(context)


@then("lidi_error_udp_packets is above 0 and the sender's lidi_packets_total stays 0")
def step_errors_not_sent(context):
    assert wait_until(lambda: unlabelled('send', 'lidi_error_udp_packets') > 0, SETTLE), (
        output(context.sender))
    assert metric('send', 'lidi_packets_total') == 0


def start_heartbeat_receiver(context):
    start_metered_receiver(context, ['--heartbeat', '1'])


def start_heartbeat_sender(context):
    start_metered_sender(context, ['--heartbeat', '1'])


@given('a diode with a consumer and a heartbeat every second, lidi-send not yet started')
def step_heartbeat_diode(context):
    start_consumer(context)
    start_heartbeat_receiver(context)


@given('a diode with a heartbeat every second and no consumer listening')
def step_heartbeat_without_consumer(context):
    start_heartbeat_receiver(context)
    start_heartbeat_sender(context)


def last_heartbeat():
    return metric('receive', 'lidi_last_heartbeat_unix_seconds')


@then('the last heartbeat is 0')
def step_no_heartbeat(context):
    assert last_heartbeat() == 0, last_heartbeat()


@when('lidi-send starts')
def step_start_sender(context):
    start_heartbeat_sender(context)


@then('the last heartbeat is the current time and advances')
def step_heartbeat_advances(context):
    assert wait_until(lambda: abs(time.time() - last_heartbeat()) < 2, SETTLE), (
        f'{last_heartbeat()} at {time.time()}\n{output(context.receiver)[-3000:]}')
    seen = last_heartbeat()
    assert wait_until(lambda: last_heartbeat() >= seen + 2, 5), (
        f'{last_heartbeat()} after {seen}\n{output(context.receiver)[-3000:]}')


@when('a transfer fails for want of a consumer')
def step_fail_first_transfer(context):
    send(context, numbered_records('lost', 100_000), 4_000_000)
    assert wait_until(lambda: transfers('receive') == (1, 0, 1, 0), SETTLE), transfers('receive')


@then('lidi_receive_heartbeat_missed stays 0 for {seconds:d} seconds')
def step_no_heartbeat_missed(context, seconds):
    time.sleep(seconds)
    missed = unlabelled('receive', 'lidi_receive_heartbeat_missed')
    assert missed == 0, f'{missed} heartbeats missed\n{output(context.receiver)[-3000:]}'
