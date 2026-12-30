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
                              'sha256': sha, 'error': None, 'start': t - 5, 't': t})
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


def lose_transfers(run, indexes, blocks_at=(), counted=0):
    """The consumer never sees these transfers. `blocks_at` are (time, blocks lost by then)
    steps of the receiver's counter; `counted` of them lidi-receive counts as aborted."""
    records = [recv(run, index) for index in indexes]
    for record in records:
        run['transfers'].remove(record)
    for number, record in enumerate(records):
        for sample in run['samples']:
            side = sample['receive']
            if sample['t'] >= record['t']:
                side['finished'] -= 1
                if number < counted:
                    side['aborted'] += 1
                else:
                    side['started'] -= 1
    lose_blocks(run, blocks_at)


def lose_blocks(run, blocks_at):
    for at, total in blocks_at:
        for sample in run['samples']:
            if sample['t'] >= at:
                sample['receive']['blocks_lost'] = total


def unnamed_reset(run, index, lost_block_at=None):
    """An aborted transfer whose connection carried less than a header."""
    record = abort_one(run, index, lost_block_at)
    record.update(client=None, n=None, bytes=0)
    return record


def add_reset(run, at, candidates=None):
    """A connection reset at `at` before a header had arrived, counted by lidi-receive.
    `candidates` are the transfers that what did arrive begins; with none, nothing arrived."""
    record = {'type': 'recv', 'client': None, 'n': None, 'bytes': 0, 'sha256': 'x',
              'end': 'reset', 'bad_offset': None, 't': at}
    if candidates:
        record.update(bytes=12, candidates=candidates)
    run['transfers'].append(record)
    for sample in run['samples']:
        if sample['t'] >= at:
            sample['receive']['started'] += 1
            sample['receive']['aborted'] += 1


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

    # Transfer n of client 0 is sent from 20n+5 to 20n+10, received at 20n+11.

    def test_a_missing_transfer_with_a_loss_in_its_time_passes_and_is_printed(self):
        run = good_run()
        lose_transfers(run, [20], blocks_at=[(recv(run, 20)['t'], 1)])
        with tempfile.TemporaryDirectory() as directory:
            write(Path(directory), run)
            problems, summary = soak_verdict.evaluate(Path(directory))
        self.assertEqual(problems, [])
        self.assertIn('missing (0, 20)', summary)

    def test_a_missing_transfer_that_lidi_receive_counts_as_aborted_passes(self):
        self.assertEqual(self.problems(lambda run: lose_transfers(
            run, [20], blocks_at=[(recv(run, 20)['t'], 1)], counted=1)), [])

    def test_more_aborts_than_resets_and_missing_transfers_fails(self):
        def change(run):
            lose_transfers(run, [20], blocks_at=[(recv(run, 20)['t'], 1)], counted=1)
            side = run['samples'][-1]['receive']
            side.update(finished=side['finished'] - 1, aborted=2)
        self.assert_fails('consumer', change)

    def test_a_loss_far_from_a_missing_transfer_does_not_explain_it(self):
        self.assert_fails('transfer (0, 20) never reached',
                          lambda run: lose_transfers(run, [20], blocks_at=[(700, 9)]))

    def test_one_lost_block_explains_two_transfers_and_no_third(self):
        # All three are near enough to the loss at 411 for it to explain any of them.
        def two(run):
            lose_transfers(run, [20, 21], blocks_at=[(recv(run, 20)['t'], 1)])

        def three(run):
            lose_transfers(run, [20, 21, 22], blocks_at=[(recv(run, 20)['t'], 1), (700, 5)])
        self.assertEqual(self.problems(two), [])
        self.assert_fails('never reached', three)

    def test_aborts_and_missing_transfers_share_the_allowance_of_a_loss(self):
        def change(run):
            abort_one(run, 19)
            lose_transfers(run, [20, 21], blocks_at=[(recv(run, 19)['t'], 1), (700, 5)])
        self.assert_fails('no loss counter', change)

    def test_a_block_counted_by_both_receiver_counters_is_one_loss(self):
        def change(run):
            at = recv(run, 20)['t']
            lose_transfers(run, [20, 21, 22], blocks_at=[(at, 1)])
            for sample in run['samples']:
                if sample['t'] >= at:
                    sample['receive']['decode_failed'] = 1
        self.assert_fails('never reached', change)

    def test_a_reset_without_a_header_stands_for_the_transfer_under_way(self):
        def change(run):
            unnamed_reset(run, 20, lost_block_at=recv(run, 20)['t'])
        self.assertEqual(self.problems(change), [])

    # Indexes 20 and 21 are transfers (0, 20), sent 405-410 s, and (0, 21), sent 425-430 s.
    # A reset can stand for a send from its start until 90 s after its end.

    def test_a_reset_before_the_send_it_could_stand_for_fails(self):
        def change(run):
            lose_transfers(run, [20], blocks_at=[(310, 1)])
            add_reset(run, 395)
        self.assert_fails('stands for no transfer', change)

    def test_a_reset_long_after_the_only_send_fails(self):
        def change(run):
            lose_transfers(run, [20], blocks_at=[(420, 1)])
            add_reset(run, 501)
        self.assert_fails('stands for no transfer', change)

    def test_a_reset_with_the_header_of_another_client_fails(self):
        def change(run):
            lose_transfers(run, [20], blocks_at=[(420, 1)])
            add_reset(run, 411, candidates=[[1, 20]])
        self.assert_fails('stands for no transfer', change)

    def test_a_reset_with_a_matching_partial_header_passes(self):
        def change(run):
            lose_transfers(run, [20], blocks_at=[(420, 1)])
            add_reset(run, 411, candidates=[[0, 20]])
        self.assertEqual(self.problems(change), [])

    def test_a_partial_header_without_its_candidates_fails(self):
        def change(run):
            lose_transfers(run, [20], blocks_at=[(420, 1)])
            add_reset(run, 411)
            run['transfers'][-1]['bytes'] = 12
        self.assert_fails('candidates', change)

    def test_two_resets_and_one_send_fail(self):
        def change(run):
            lose_transfers(run, [20], blocks_at=[(420, 2)])
            add_reset(run, 411)
            add_reset(run, 412)
        self.assert_fails('stands for no transfer', change)

    def test_two_resets_find_the_one_pairing_that_names_allow(self):
        def change(run):
            lose_transfers(run, [20, 21], blocks_at=[(440, 1)])
            add_reset(run, 440)
            add_reset(run, 441, candidates=[[0, 21]])
        self.assertEqual(self.problems(change), [])

    def test_the_pairing_that_the_losses_allow_is_found(self):
        # The loss at 460 is too late for (0, 20) to be missing: the reset must stand for it.
        def change(run):
            lose_transfers(run, [20, 21], blocks_at=[(460, 1)])
            add_reset(run, 500)
        self.assertEqual(self.problems(change), [])

    def test_the_loss_of_a_reset_cannot_come_before_its_send(self):
        def change(run):
            lose_transfers(run, [20, 21], blocks_at=[(380, 1)])
            add_reset(run, 465, candidates=[[0, 21]])
        self.assert_fails('no loss counter rose near the abort', change)

    def test_a_named_reset_outside_the_time_of_its_send_fails(self):
        def change(run):
            record = abort_one(run, 20, lost_block_at=600)
            record['t'] = 600
        self.assert_fails('outside the time of its send', change)

    def test_a_reset_that_no_transfer_was_under_way_for_fails(self):
        def change(run):
            at = recv(run, 20)['t']
            run['transfers'].append({'type': 'recv', 'client': None, 'n': None, 'bytes': 0,
                                     'sha256': 'x', 'end': 'reset', 'bad_offset': None,
                                     't': at})
            lose_blocks(run, [(at, 1)])
            for sample in run['samples']:
                if sample['t'] >= at:
                    sample['receive']['started'] += 1
                    sample['receive']['aborted'] += 1
        self.assert_fails('stands for no transfer', change)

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
