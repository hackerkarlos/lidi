#!/usr/bin/env python3
"""Judge a soak run from what soak.py wrote: PASS only if every rule holds.

    python3 ci/soak_verdict.py <results directory>

Anything missing or unreadable is a failure, never a rule that is silently not applied.
"""

import collections
import json
import statistics
import sys
from pathlib import Path

ROLES = ('send', 'receive')
# The size a completed transfer must reach at least once, and the size a small one must not pass.
LARGE = 500_000_000
SMALL = 65_536
# Load time is cut in eighths: an 8-hour run gives hours.
PARTS = 8
MEMORY_TOLERANCE = 0.10
# Of what the two clients would deliver at their configured rate.
LEAST_LOAD = 0.5
# How many ways of pairing unnamed resets with sends are tried before giving up, which fails.
PAIRING_TRIES = 10_000
# The counters that show that data was lost: blocks on the receiver, datagrams on the sender.
LOSS_COUNTERS = (('receive', 'blocks_lost'), ('receive', 'decode_failed'), ('send', 'udp_errors'))
SAMPLE_FIELDS = ('rss', 'pid', 'uptime', 'started', 'finished', 'aborted', 'active')


class Unreadable(Exception):
    pass


def load(directory):
    def parse(name, text):
        try:
            return json.loads(text)
        except ValueError:
            raise Unreadable(f'{name}: a line is not JSON: {text[:80]!r}') from None

    def read(name):
        try:
            return (directory / name).read_text()
        except OSError as error:
            raise Unreadable(f'{name}: {error}') from None

    run = {'config': parse('config.json', read('config.json'))}
    for part in ('events', 'samples', 'transfers'):
        run[part] = [parse(f'{part}.jsonl', line)
                     for line in read(f'{part}.jsonl').splitlines()]
    return run


def evaluate(directory):
    """(problems, summary) of the run in `directory`. No problem is a pass."""
    try:
        run = load(Path(directory))
        return judge(run)
    except Unreadable as error:
        return [str(error)], {}
    except (KeyError, TypeError, IndexError, AttributeError) as error:
        return [f'the results are incomplete or malformed: {error!r}'], {}


def judge(run):
    config = run['config']
    problems = []
    end = check_events(config, run['events'], problems)
    samples = check_samples(config, run['samples'], problems)
    summary = check_transfers(config, run['transfers'], samples, problems)
    summary.update(check_memory(config, samples, problems))
    if end:
        summary.update(check_netem(config, end, problems))
        # Not rules: they tell why blocks were lost, if any were.
        summary.update(rmem_max=config.get('rmem_max'),
                       udp_rcvbuf_errors=end.get('udp_rcvbuf_errors'))
    return problems, summary


def check_events(config, events, problems):
    names = [e['event'] for e in events]
    if names != ['start', 'end']:
        problems.append(f'events are {names}, expected one start and then one end '
                        '(no end: the run was killed or is still going)')
        return None
    end = events[1]
    if end['reason'] != 'duration':
        problems.append(f'the run ended for {end["reason"]!r}, not after its duration')
    if end['load_seconds'] < config['duration']:
        problems.append(f'load ran {end["load_seconds"]} s of {config["duration"]} s')
    for role in ROLES:
        if end['alive'][role] is not True:
            problems.append(f'lidi-{role} was not running at the end')
    return end


def check_samples(config, samples, problems):
    """The samples that are complete, after checking that none is missing."""
    interval, duration = config['interval'], config['duration']
    complete = []
    for sample in samples:
        missing = [f'{role} {field}' for role in ROLES for field in SAMPLE_FIELDS
                   if sample.get(role, {}).get(field) is None]
        missing += [f'{role} {name}' for role, name in LOSS_COUNTERS
                    if sample.get(role, {}).get(name) is None]
        if missing:
            problems.append(f'sample at {sample.get("t")} s lacks {", ".join(missing[:4])}')
        else:
            complete.append(sample)

    times = [s['t'] for s in complete]
    if len(times) < 0.9 * duration / interval or not times \
            or times[0] > 3 * interval or times[-1] < duration - 3 * interval:
        problems.append(f'{len(times)} samples from {times[:1]} to {times[-1:]} s do not cover '
                        f'{duration} s every {interval} s')
    gaps = [b - a for a, b in zip(times, times[1:]) if b - a > 3 * interval]
    if gaps:
        problems.append(f'gap of {max(gaps):.0f} s between samples')

    for role in ROLES:
        if len({s[role]['pid'] for s in complete}) > 1:
            problems.append(f'lidi-{role} restarted: its process id changed')
        uptimes = [s[role]['uptime'] for s in complete]
        if any(b < a for a, b in zip(uptimes, uptimes[1:])):
            problems.append(f'lidi-{role} restarted: its uptime went back')
        if any(s[role]['rss'] <= 0 for s in complete):
            problems.append(f'lidi-{role} has a sample with no rss')
    return complete


def loss_increments(samples):
    """(from, to, blocks) for each pair of samples between which a loss counter rose.

    lidi-receive can count one block in both of its counters, so the larger rise of the two is
    taken; datagrams that lidi-send could not send add to it."""
    increments = []
    previous_time, previous = 0, dict.fromkeys(LOSS_COUNTERS, 0)
    for sample in samples:
        now = {(role, name): sample[role][name] for role, name in LOSS_COUNTERS}
        rise = {key: max(0, now[key] - previous[key]) for key in LOSS_COUNTERS}
        blocks = (max(rise['receive', 'blocks_lost'], rise['receive', 'decode_failed'])
                  + rise['send', 'udp_errors'])
        if blocks:
            increments.append((previous_time, sample['t'], blocks))
        previous_time, previous = sample['t'], now
    return increments


def unexplained(events, increments):
    """The events that no loss explains. An event is (earliest, latest, what): a loss that
    explains it happened between those times. A lost block explains at most the two transfers
    that can be under way, and each explanation is used once.

    Served by latest time, each from the oldest loss with room left, which explains as many
    events as any other choice would."""
    room = [2 * blocks for _, _, blocks in increments]
    left = []
    for earliest, latest, what in sorted(events, key=lambda event: event[1]):
        for number, (since, to, _) in enumerate(increments):
            if room[number] and to >= earliest and since <= latest:
                room[number] -= 1
                break
        else:
            left.append(what)
    return left


def largest_pairing(choices):
    """{reset: send}, with as many resets paired as can be and no send used twice.
    `choices` lists for each reset the sends it can stand for."""
    holder = {}

    def place(reset, seen):
        for send in choices[reset]:
            if send not in seen:
                seen.add(send)
                if send not in holder or place(holder[send], seen):
                    holder[send] = reset
                    return True
        return False

    for reset in range(len(choices)):
        place(reset, set())
    return {reset: send for send, reset in holder.items()}


def pairing_the_losses_allow(choices, paired, events, increments):
    """A pairing of the resets of `paired` with which every event has its loss; `paired`
    itself when none is found. `events(pairing, complete)` are the events of a pairing, of
    all transfers or only of those already decided."""
    order = sorted(paired, key=lambda reset: len(choices[reset]))
    tries = PAIRING_TRIES

    def search(chosen):
        nonlocal tries
        if len(chosen) == len(order):
            return None if unexplained(events(chosen, True), increments) else chosen
        reset = order[len(chosen)]
        for send in choices[reset]:
            if send in chosen.values() or tries <= 0:
                continue
            tries -= 1
            trial = {**chosen, reset: send}
            if not unexplained(events(trial, False), increments):
                found = search(trial)
                if found is not None:
                    return found
        return None

    found = search({})
    return paired if found is None else found


def check_transfers(config, transfers, samples, problems):
    sent, received, unidentified = {}, collections.defaultdict(list), []
    for record in transfers:
        key = (record['client'], record['n'])
        if record['type'] == 'sent':
            sent[key] = record
        elif record['client'] is None:
            unidentified.append(record)
        else:
            received[key].append(record)

    complete, resets, nameless, missing = [], [], [], []
    for record in unidentified:
        # A reset before the 32 bytes that name a transfer is an abort like any other. soak.py
        # sets bad_offset unless what did arrive begins a transfer that was under way.
        if record['end'] == 'reset' and record['bad_offset'] is None:
            nameless.append(record)
        else:
            problems.append(f'WRONG DATA: a connection carried unknown data: {record}')
    for key, records in received.items():
        source = sent.get(key)
        if source is None:
            problems.append(f'the consumer got transfer {key}, which was never sent')
            continue
        if len(records) > 1:
            problems.append(f'transfer {key} was delivered {len(records)} times')
        for record in records:
            whole = (record['bytes'], record['sha256']) == (source['size'], source['sha256'])
            if record['bad_offset'] is not None or record['bytes'] > source['size'] \
                    or record['end'] == 'eof' and not whole:
                problems.append(f'WRONG DATA in transfer {key}: {record}')
            elif record['end'] == 'eof':
                complete.append((key, source, record))
            elif record['end'] == 'reset':
                resets.append(record)
            else:
                problems.append(f'transfer {key} ended with {record["end"]!r}')
    for key, source in sent.items():
        if source['error'] is not None:
            problems.append(f'could not send transfer {key}: {source["error"]}')
        elif key not in received:
            missing.append(source)

    # A sample shows a loss up to `window` late; a reset follows its send, and the loss
    # that caused it, by `delay` at most.
    window = 3 * config['interval']
    delay = config['abort_timeout'] + window

    def under_way(source, t):
        return source['start'] <= t <= source['t'] + delay

    def abort_event(record, source):
        earliest = record['t'] - delay
        if source:
            earliest = max(earliest, source['start'] - window)
        return (earliest, record['t'] + window,
                f'no loss counter rose near the abort at {record["t"]} s: {record}')

    def missing_event(source):
        return (source['start'] - window, source['t'] + window,
                f'transfer ({source["client"]}, {source["n"]}) never reached the consumer and '
                'no loss counter rose near it that is not used up')

    for record in resets:
        if not under_way(sent[record['client'], record['n']], record['t']):
            problems.append(f'a reset outside the time of its send: {record}')

    # A reset that names no transfer stands for one that was under way, that what did arrive
    # begins, and that nothing else accounts for. What is left after that is missing.
    increments = loss_increments(samples)
    nameless.sort(key=lambda record: record['t'])
    choices = []
    for record in nameless:
        fitting = [number for number, source in enumerate(missing)
                   if under_way(source, record['t'])
                   and (record['bytes'] == 0
                        or [source['client'], source['n']] in record['candidates'])]
        # First those that only this reset can account for.
        fitting.sort(key=lambda number: (
            not unexplained([missing_event(missing[number])], increments),
            -missing[number]['start']))
        choices.append(fitting)

    named = [abort_event(record, sent[record['client'], record['n']]) for record in resets]

    def events(pairing, complete):
        found = named + [abort_event(nameless[reset], missing[send])
                         for reset, send in pairing.items()]
        if complete:
            found += [abort_event(record, None) for reset, record in enumerate(nameless)
                      if reset not in pairing]
            found += [missing_event(source) for number, source in enumerate(missing)
                      if number not in pairing.values()]
        return found

    pairing = pairing_the_losses_allow(choices, largest_pairing(choices), events, increments)
    for reset, record in enumerate(nameless):
        if reset not in pairing:
            problems.append(f'a reset stands for no transfer that was under way: {record}')
    problems.extend(unexplained(events(pairing, True), increments))
    missing = [source for number, source in enumerate(missing)
               if number not in pairing.values()]
    aborted = resets + nameless

    check_coverage(config, complete, problems)
    check_load(config, complete, problems)
    if samples:
        check_counters(samples[-1], sent, complete, aborted, missing, problems)
    summary = {'sent': len(sent), 'complete': len(complete), 'aborted': len(aborted),
               'missing': len(missing), 'lost_blocks': sum(n for _, _, n in increments),
               'complete_bytes': sum(source['size'] for _, source, _ in complete),
               'largest': max((source['size'] for _, source, _ in complete), default=0),
               'smallest': min((source['size'] for _, source, _ in complete), default=0)}
    for source in missing:
        summary[f'missing ({source["client"]}, {source["n"]})'] = (
            f'{source["size"]} bytes, sent from {source["start"]} to {source["t"]} s')
    return summary


def check_coverage(config, complete, problems):
    """Both clients, all of the time, small and large files."""
    for client in (0, 1):
        if not any(key[0] == client for key, _, _ in complete):
            problems.append(f'client {client} completed no transfer')
    part = config['duration'] / PARTS
    for number in range(PARTS):
        if not any(number * part <= record['t'] < (number + 1) * part
                   for _, _, record in complete):
            problems.append(f'no transfer completed between {number * part:.0f} and '
                            f'{(number + 1) * part:.0f} s')
    sizes = [source['size'] for _, source, _ in complete]
    if not any(size >= LARGE for size in sizes):
        problems.append(f'no file of at least {LARGE} bytes completed')
    if not any(size <= SMALL for size in sizes):
        problems.append(f'no file of at most {SMALL} bytes completed')


def check_load(config, complete, problems):
    delivered = sum(source['size'] for _, source, _ in complete)
    least = LEAST_LOAD * 2 * config['rate_per_client'] * config['duration']
    if delivered < least:
        problems.append(f'delivered only {delivered} bytes, fewer than {least:.0f}: '
                        'the load was far below the configured rate')


def check_counters(last, sent, complete, aborted, missing, problems):
    for role in ROLES:
        side = last[role]
        if side['started'] != side['finished'] + side['aborted']:
            problems.append(f'lidi-{role}: started {side["started"]} is not finished '
                            f'{side["finished"]} + aborted {side["aborted"]}')
        if side['active'] != 0:
            problems.append(f'lidi-{role}: {side["active"]} transfers still active')
    accepted = sum(source['error'] is None for source in sent.values())
    send, receive = last['send'], last['receive']
    if (send['finished'], send['aborted']) != (accepted, 0):
        problems.append(f'lidi-send finished {send["finished"]} and aborted {send["aborted"]} '
                        f'of {accepted} transfers sent')
    # lidi-receive may also count a transfer whose start never came, and which therefore
    # never reached the consumer, as started and aborted.
    if receive['finished'] != len(complete) \
            or not len(aborted) <= receive['aborted'] <= len(aborted) + len(missing):
        problems.append(f'lidi-receive finished {receive["finished"]} and aborted '
                        f'{receive["aborted"]}; the consumer saw {len(complete)} complete '
                        f'and {len(aborted)} reset, and {len(missing)} are missing')


def check_memory(config, samples, problems):
    """Mean rss of the last eighth against that of the second one."""
    part = config['duration'] / PARTS
    summary = {}
    for role in ROLES:
        def mean(number):
            values = [s[role]['rss'] for s in samples
                      if number * part <= s['t'] < (number + 1) * part]
            return statistics.fmean(values) if values else None
        second, last = mean(1), mean(PARTS - 1)
        if not second or not last:
            problems.append(f'no rss samples of lidi-{role} to compare')
            continue
        change = last / second - 1
        summary[f'{role}_rss_second'] = round(second)
        summary[f'{role}_rss_last'] = round(last)
        summary[f'{role}_rss_max'] = max(s[role]['rss'] for s in samples)
        if abs(change) > MEMORY_TOLERANCE:
            problems.append(f'lidi-{role} memory changed by {change:+.1%}: {second:.0f} bytes '
                            f'in the second part, {last:.0f} in the last')
    return summary


def check_netem(config, end, problems):
    """The loss must have happened, at about the configured rate."""
    wanted = config['loss_percent']
    sent, dropped = end['netem']['sent'], end['netem']['dropped']
    percent = 100 * dropped / (sent + dropped) if sent + dropped else 0
    if wanted <= 0 or not wanted / 2 <= percent <= wanted * 2:
        problems.append(f'netem dropped {dropped} of {sent + dropped} packets '
                        f'({percent:.3f} %), expected about {wanted} %')
    return {'packets': sent + dropped, 'packets_dropped': dropped,
            'loss_percent': round(percent, 4)}


def main(arguments):
    if len(arguments) != 1:
        print(__doc__, file=sys.stderr)
        return 2
    problems, summary = evaluate(arguments[0])
    for name, value in summary.items():
        print(f'{name:18} {value}')
    for problem in problems[:50]:
        print(f'FAIL: {problem}')
    if len(problems) > 50:
        print(f'... and {len(problems) - 50} more')
    print('VERDICT: FAIL' if problems else 'VERDICT: PASS')
    return 1 if problems else 0


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
