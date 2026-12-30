#!/usr/bin/env python3
"""Tests of soak_verdict.py: a good run passes, and each way a run can be bad fails.

    python3 ci/test_soak_verdict.py
"""

import json
import tempfile
import unittest
from pathlib import Path

import soak_verdict

DURATION = 800
INTERVAL = 10
ABORT_TIMEOUT = 60


def metrics(started, finished, aborted, uptime):
    return {'started': started, 'finished': finished, 'aborted': aborted, 'active': 0,
            'uptime': uptime}


def good_run():
    """A run of 800 s: each client completes a transfer every 20 s."""
    transfers = []
    sizes = [1024, 1_000_000_000, 5_000_000]
    for client in (0, 1):
        for n, t in enumerate(range(10, DURATION, 20)):
            size = sizes[n % 3]
            sha = f'{client}-{n}'
            transfers.append({'type': 'sent', 'client': client, 'n': n, 'size': size,
                              'sha256': sha, 'error': None, 't': t})
            transfers.append({'type': 'recv', 'client': client, 'n': n, 'bytes': size,
                              'sha256': sha, 'end': 'eof', 'bad_offset': None, 't': t + 1})
    samples = []
    for t in range(0, DURATION + 1, INTERVAL):
        done = sum(x['type'] == 'recv' and x['t'] <= t for x in transfers)
        side = metrics(done, done, 0, t + 1)
        samples.append({'t': t, 'send': {'rss': 20_000_000, 'pid': 7, **side,
                                         'udp_errors': 0},
                        'receive': {'rss': 100_000_000, 'pid': 8, **side,
                                    'blocks_lost': 0, 'decode_failed': 0, 'queue_full': 0}})
    total = sum(x['type'] == 'recv' for x in transfers)
    samples[-1]['send'].update(metrics(total, total, 0, DURATION + 1))
    samples[-1]['receive'].update(metrics(total, total, 0, DURATION + 1))
    events = [{'event': 'start', 't': 0},
              {'event': 'end', 't': DURATION + 5, 'reason': 'duration', 'load_seconds': DURATION,
               'alive': {'send': True, 'receive': True},
               'netem': {'sent': 1_000_000, 'dropped': 1000}}]
    config = {'duration': DURATION, 'interval': INTERVAL, 'abort_timeout': ABORT_TIMEOUT,
              'loss_percent': 0.1, 'rate_per_client': 20_000_000}
    return {'config': config, 'events': events, 'samples': samples, 'transfers': transfers}


def write(directory, run):
    (directory / 'config.json').write_text(json.dumps(run['config']))
    for name in ('events', 'samples', 'transfers'):
        lines = ''.join(json.dumps(line) + '\n' for line in run[name])
        (directory / f'{name}.jsonl').write_text(lines)


def recv(run, index=0):
    return [x for x in run['transfers'] if x['type'] == 'recv'][index]


def abort_one(run, index=20, lost_block_at=None):
    """Turn a completed transfer into an aborted one, counted by both receiver and consumer."""
    record = recv(run, index)
    record.update(end='reset', bytes=record['bytes'] // 2, sha256='partial')
    for sample in run['samples']:
        side = sample['receive']
        if sample['t'] >= record['t']:
            side['finished'] -= 1
            side['aborted'] += 1
        if lost_block_at is not None and sample['t'] >= lost_block_at:
            side['decode_failed'] = 1
    return record


class Verdict(unittest.TestCase):
    def problems(self, change=None, raw=None):
        run = good_run()
        if change:
            change(run)
        with tempfile.TemporaryDirectory() as directory:
            directory = Path(directory)
            write(directory, run)
            if raw:
                raw(directory)
            return soak_verdict.evaluate(directory)[0]

    def assert_fails(self, needle, change=None, raw=None):
        problems = self.problems(change, raw)
        self.assertTrue(any(needle in p for p in problems), f'{needle!r} not in {problems}')

    def test_good_run_passes(self):
        self.assertEqual(self.problems(), [])

    def test_abort_explained_by_a_lost_block_passes(self):
        def change(run):
            abort_one(run, lost_block_at=recv(run, 20)['t'])
        self.assertEqual(self.problems(change), [])

    def test_abort_without_a_loss_counter_fails(self):
        self.assert_fails('no loss counter', lambda run: abort_one(run))

    def test_loss_long_before_an_abort_does_not_explain_it(self):
        self.assert_fails('no loss counter', lambda run: abort_one(run, 30, lost_block_at=0))

    def test_no_transfers_fails(self):
        def change(run):
            run['transfers'] = []
            for sample in run['samples']:
                sample['send'].update(started=0, finished=0)
                sample['receive'].update(started=0, finished=0)
        self.assert_fails('completed no transfer', change)

    def test_one_idle_client_fails(self):
        def change(run):
            run['transfers'] = [x for x in run['transfers'] if x['client'] == 0]
        self.assert_fails('client 1 completed no transfer', change)

    def test_transfers_that_stop_halfway_fail(self):
        def change(run):
            run['transfers'] = [x for x in run['transfers'] if x['t'] < DURATION / 2]
        self.assert_fails('no transfer completed between', change)

    def test_load_far_below_the_configured_rate_fails(self):
        self.assert_fails('delivered only',
                          lambda run: run['config'].update(rate_per_client=60_000_000))

    def test_no_large_file_fails(self):
        def change(run):
            for x in run['transfers']:
                x['size'] = 1024
                if x['type'] == 'recv':
                    x['bytes'] = 1024
        self.assert_fails('no file of at least', change)

    def test_wrong_sha_fails(self):
        self.assert_fails('WRONG DATA', lambda run: recv(run).update(sha256='other'))

    def test_shortened_data_with_a_normal_end_fails(self):
        self.assert_fails('WRONG DATA', lambda run: recv(run).update(bytes=1000))

    def test_wrong_byte_in_an_aborted_transfer_fails(self):
        def change(run):
            abort_one(run, lost_block_at=recv(run, 20)['t'])['bad_offset'] = 17
        self.assert_fails('WRONG DATA', change)

    def test_connection_of_unknown_data_fails(self):
        def change(run):
            recv(run).update(client=None, n=None, bad_offset=0)
        self.assert_fails('WRONG DATA', change)

    def test_data_delivered_twice_fails(self):
        self.assert_fails('delivered 2 times',
                          lambda run: run['transfers'].append(dict(recv(run))))

    def test_transfer_that_never_arrived_fails(self):
        self.assert_fails('never reached the consumer',
                          lambda run: run['transfers'].remove(recv(run, 20)))

    def test_delivery_of_something_never_sent_fails(self):
        self.assert_fails('never sent', lambda run: recv(run).update(n=999))

    def test_failed_send_fails(self):
        self.assert_fails('could not send',
                          lambda run: run['transfers'][0].update(error='timed out'))

    def test_receiver_counts_that_do_not_add_up_fail(self):
        self.assert_fails('started', lambda run: run['samples'][-1]['receive'].update(started=999))

    def test_transfer_still_active_fails(self):
        self.assert_fails('active', lambda run: run['samples'][-1]['receive'].update(active=1))

    def test_consumer_and_receiver_disagreeing_fails(self):
        def change(run):
            side = run['samples'][-1]['receive']
            side.update(finished=side['finished'] - 1, aborted=1)
        self.assert_fails('consumer', change)

    def test_missing_end_fails(self):
        self.assert_fails('end', lambda run: run['events'].pop())

    def test_second_start_fails(self):
        self.assert_fails('start', lambda run: run['events'].insert(1, {'event': 'start', 't': 9}))

    def test_stopped_for_low_disk_fails(self):
        self.assert_fails('disk_low', lambda run: run['events'][-1].update(reason='disk_low'))

    def test_short_run_fails(self):
        self.assert_fails('load ran', lambda run: run['events'][-1].update(load_seconds=100))

    def test_dead_process_at_the_end_fails(self):
        self.assert_fails('not running',
                          lambda run: run['events'][-1]['alive'].update(receive=False))

    def test_dead_process_in_a_sample_fails(self):
        self.assert_fails('sample', lambda run: run['samples'][40].pop('send'))

    def test_restart_shows_as_another_pid(self):
        self.assert_fails('restarted', lambda run: run['samples'][40]['receive'].update(pid=99))

    def test_restart_shows_as_lower_uptime(self):
        self.assert_fails('restarted', lambda run: run['samples'][40]['send'].update(uptime=1))

    def test_gap_in_the_samples_fails(self):
        def change(run):
            del run['samples'][30:40]
        self.assert_fails('gap', change)

    def test_samples_that_stop_early_fail(self):
        def change(run):
            del run['samples'][60:]
        self.assert_fails('samples', change)

    def test_no_samples_fails(self):
        self.assert_fails('samples', lambda run: run.update(samples=[]))

    def test_sample_without_memory_fails(self):
        self.assert_fails('rss', lambda run: run['samples'][40]['receive'].pop('rss'))

    def test_zero_memory_fails(self):
        def change(run):
            for sample in run['samples']:
                sample['send']['rss'] = 0
        self.assert_fails('rss', change)

    def test_growing_memory_fails_for_each_process(self):
        for role in ('send', 'receive'):
            def change(run, role=role):
                for sample in run['samples']:
                    if sample['t'] >= 700:
                        sample[role]['rss'] = sample[role]['rss'] * 12 // 10
            self.assert_fails(f'lidi-{role} memory', change)

    def test_no_packet_dropped_fails(self):
        self.assert_fails('netem', lambda run: run['events'][-1]['netem'].update(dropped=0))

    def test_too_many_packets_dropped_fails(self):
        self.assert_fails('netem', lambda run: run['events'][-1]['netem'].update(dropped=50_000))

    def test_truncated_line_fails(self):
        def raw(directory):
            with open(directory / 'transfers.jsonl', 'a') as file:
                file.write('{"type": "re')
        self.assert_fails('transfers.jsonl', raw=raw)

    def test_missing_file_fails(self):
        self.assert_fails('samples.jsonl', raw=lambda d: (d / 'samples.jsonl').unlink())

    def test_empty_directory_fails(self):
        with tempfile.TemporaryDirectory() as directory:
            self.assertTrue(soak_verdict.evaluate(Path(directory))[0])

    def test_exit_status(self):
        with tempfile.TemporaryDirectory() as directory:
            self.assertEqual(soak_verdict.main([directory]), 1)
            write(Path(directory), good_run())
            self.assertEqual(soak_verdict.main([directory]), 0)


if __name__ == '__main__':
    unittest.main()
