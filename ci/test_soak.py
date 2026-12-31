#!/usr/bin/env python3
"""Tests of soak.py: what the consumer accepts from a connection, and stopping on a signal.

    python3 ci/test_soak.py
"""

import json
import random
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
import types
import unittest
from pathlib import Path

import soak

SIZE = 200_000


class Reader(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.run_ = soak.Run(types.SimpleNamespace(results=f'{directory.name}/r', seed=1))
        self.run_.register(1, 7, SIZE)
        self.source = soak.Source(self.run_.filler, 1, 7, SIZE)
        self.data = b''.join(self.source.chunk(i) for i in range(-(-SIZE // soak.CHUNK)))

    def consume(self, data, reset=False):
        """What Run.read records for a connection that carries `data` and then ends."""
        with socket.create_server(('127.0.0.1', 0)) as listener:
            client = socket.create_connection(listener.getsockname())
            link, _ = listener.accept()
        self.run_.open_connections += 1
        thread = threading.Thread(target=self.run_.read, args=(link,))
        thread.start()
        client.sendall(data)
        if reset:
            time.sleep(0.2)
            client.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack('ii', 1, 0))
        client.close()
        thread.join(10)
        self.assertFalse(thread.is_alive())
        return json.loads((self.run_.results / 'transfers.jsonl').read_text().splitlines()[-1])

    def header(self, client=1, number=7, size=SIZE, magic=soak.MAGIC):
        return soak.HEADER.pack(magic, client, number, size, 0)

    def assert_accepted(self, record):
        self.assertIsNone(record['bad_offset'], record)

    def assert_refused(self, record):
        self.assertEqual(record['bad_offset'], 0, record)

    def test_a_whole_transfer_is_identified(self):
        record = self.consume(self.data)
        self.assert_accepted(record)
        self.assertEqual((record['client'], record['n'], record['bytes']), (1, 7, SIZE))

    def test_a_reset_with_a_prefix_is_accepted(self):
        record = self.consume(self.data[:100_000], reset=True)
        self.assert_accepted(record)
        self.assertEqual(record['end'], 'reset')

    def test_a_wrong_byte_is_found(self):
        data = bytearray(self.data)
        data[150_000] ^= 1
        self.assertEqual(self.consume(bytes(data))['bad_offset'] // soak.CHUNK, 150_000 // soak.CHUNK)

    def test_a_header_of_a_client_that_sent_nothing_is_refused(self):
        self.assert_refused(self.consume(self.header(client=0) + self.data[32:1000]))

    def test_a_header_with_another_number_is_refused(self):
        self.assert_refused(self.consume(self.header(number=8)))

    def test_a_header_with_another_size_is_refused(self):
        source = soak.Source(self.run_.filler, 1, 7, SIZE - 1)
        self.assert_refused(self.consume(source.chunk(0), reset=True))

    def test_a_partial_header_of_a_sent_transfer_is_accepted(self):
        for length in (1, 8, 12, 20, 31):
            self.assert_accepted(self.consume(self.data[:length], reset=True))

    def test_a_partial_header_keeps_the_transfers_it_could_begin(self):
        self.run_.register(0, 3, SIZE)
        self.run_.register(1, 8, SIZE)
        record = self.consume(self.data[:12], reset=True)  # up to the client number
        self.assertEqual(sorted(record['candidates']), [[1, 7], [1, 8]])
        record = self.consume(self.data[:16], reset=True)  # and the transfer number
        self.assertEqual(record['candidates'], [[1, 7]])

    def test_a_connection_without_a_partial_header_has_no_candidates(self):
        self.assertNotIn('candidates', self.consume(b''))
        self.assertNotIn('candidates', self.consume(self.data))

    def test_a_partial_header_with_a_damaged_client_is_refused(self):
        self.assert_refused(self.consume(self.header(client=3)[:12], reset=True))

    def test_a_partial_header_with_a_damaged_number_is_refused(self):
        self.assert_refused(self.consume(self.header(number=9)[:16], reset=True))

    def test_a_partial_header_with_a_damaged_size_is_refused(self):
        self.assert_refused(self.consume(self.header(size=SIZE + 1)[:24]))

    def test_a_partial_header_with_a_damaged_magic_is_refused(self):
        self.assert_refused(self.consume(b'LIDIx', reset=True))

    def test_a_partial_header_of_a_transfer_already_delivered_is_refused(self):
        self.consume(self.data)
        self.assert_refused(self.consume(self.data[:20], reset=True))

    def test_an_empty_connection_is_accepted(self):
        self.assert_accepted(self.consume(b''))


# A process of its own, as a deadlock in the handler would hang it.
STOPPED_REPEATEDLY = '''
import os, random, signal, sys, threading, time, types
sys.path.insert(0, sys.argv[1])
import soak

soak.scrape = lambda port: {'up': 1}
soak.netem_counts = lambda: {'sent': 1, 'dropped': 0}
soak.udp_rcvbuf_errors = lambda: 0
run = soak.Run(types.SimpleNamespace(results=sys.argv[2], seed=1, duration=60,
                                     interval=0.0005, min_free=0))
run.client = lambda client: None
soak.handle_signals(run)

def pepper():
    time.sleep(random.uniform(0.01, 0.1))
    while True:
        os.kill(os.getpid(), signal.SIGTERM)
        time.sleep(random.random() / 2000)

threading.Thread(target=pepper, daemon=True).start()
soak.watch(run, {})
'''


class Signals(unittest.TestCase):
    def test_repeated_stop_signals_end_the_run(self):
        for _ in range(5):
            with tempfile.TemporaryDirectory() as directory:
                results = Path(directory) / 'r'
                subprocess.run([sys.executable, '-B', '-c', STOPPED_REPEATEDLY,
                                str(Path(__file__).parent.resolve()), str(results)],
                               check=True, timeout=30, capture_output=True)
                end = json.loads((results / 'events.jsonl').read_text().splitlines()[-1])
                self.assertEqual((end['event'], end['reason']), ('end', 'stopped'))


if __name__ == '__main__':
    unittest.main()
