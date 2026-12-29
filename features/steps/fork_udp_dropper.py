"""Test doubles for both ends of the diode: a UDP forwarder that loses chosen packets, and a
TCP consumer that records exactly what it receives and how the connection ends."""

import socket
import struct
import threading
import time
from dataclasses import dataclass, replace

# v3 datagram: session id (2 bytes, little-endian), block id (1 byte), symbol id (3 bytes,
# big-endian), then the symbol. See lidi-send/src/udp.rs.
HEADER = struct.Struct('<HB3s')
# The source symbols are sent first and are the block itself, so the first packet of a block
# starts with the block header: client id, sequence number, type. See lidi-protocol/src/lib.rs.
BLOCK_HEADER = struct.Struct('<HIB')
# Symbol ids 0 to 12 are the source symbols, sent in order; repair symbols follow.
SOURCE_SYMBOLS = 13
BLOCK_TYPES = {0: 'heartbeat', 1: 'start', 2: 'data', 3: 'abort', 4: 'end'}

RECEIVE_BUFFER = 64 * 1024 * 1024  # the kernel caps it at net.core.rmem_max
POLL_INTERVAL = 0.2


@dataclass
class SentBlock:
    """A block as the dropper saw it."""
    block_id: int
    client_id: int
    sequence: int
    kind: str
    packets: int = 0
    dropped: int = 0
    last_symbol: int = -1
    last_packet_at: float = 0.0


@dataclass(frozen=True)
class Traffic:
    """What went through the dropper up to one moment."""
    seen: int
    dropped: int
    blocks: tuple
    sizes: frozenset
    sessions: frozenset
    misplaced_symbols: int
    error: Exception | None

    @property
    def forwarded(self):
        return self.seen - self.dropped

    @property
    def last_packet_at(self):
        return self.blocks[-1].last_packet_at if self.blocks else 0.0

    def client_blocks(self, client_id):
        return [b for b in self.blocks if b.kind != 'heartbeat' and b.client_id == client_id]

    def layout_problems(self, datagram_size, packets_per_block):
        """What contradicts this module's idea of the datagram layout. Without this check a
        wrong offset would lose the wrong packets and still look like a test."""
        problems = []
        if self.error is not None:
            problems.append(f'the dropper stopped: {self.error!r}')
        if self.sizes != {datagram_size}:
            problems.append(f'datagram sizes {sorted(self.sizes)}, expected {datagram_size}')
        if len(self.sessions) != 1:
            problems.append(f'{len(self.sessions)} session ids')
        if self.misplaced_symbols:
            problems.append(f'{self.misplaced_symbols} unexpected symbol ids')
        for position, block in enumerate(self.blocks):
            if block.block_id != position % 256 or block.packets != packets_per_block:
                problems.append(f'block number {position} is {block}')
                break
        unknown = {b.kind for b in self.blocks} - set(BLOCK_TYPES.values())
        if unknown:
            problems.append(f'block types {sorted(unknown)}')
        return problems


def is_expected_symbol(symbol, index, previous):
    """Source symbols arrive as 0 to 12, then repair symbols with increasing ids. The index of
    a packet in its block, which selects the packets to lose, relies on it."""
    if index < SOURCE_SYMBOLS:
        return symbol == index
    return symbol >= SOURCE_SYMBOLS and symbol > previous


class LossPlan:
    """A `should_drop` callback that loses packets of one block, only the first time its id
    is used: ids are one byte, so each comes back every 256 blocks."""

    def __init__(self):
        self._block_id = None
        self._packets = 0
        self._occurrences = 0

    def drop_once(self, block_id, packets):
        self._block_id, self._packets, self._occurrences = block_id, packets, 0

    def __call__(self, block_id, packet_index):
        if block_id != self._block_id:
            return False
        if packet_index == 0:
            self._occurrences += 1
        return self._occurrences == 1 and packet_index < self._packets


class UdpDropper:
    """Forwards UDP datagrams between two local ports, except those `should_drop` selects."""

    def __init__(self, listen_port, forward_port, should_drop):
        self._forward_to = ('127.0.0.1', forward_port)
        self._should_drop = should_drop
        self._socket = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        self._socket.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, RECEIVE_BUFFER)
        self._socket.settimeout(POLL_INTERVAL)
        self._socket.bind(('127.0.0.1', listen_port))
        self._stopping = threading.Event()
        self._thread = threading.Thread(target=self._run, daemon=True)
        self._lock = threading.Lock()
        self._blocks = []
        self._sizes = set()
        self._sessions = set()
        self._misplaced_symbols = 0
        self._error = None
        self.seen = 0
        self.dropped = 0

    def snapshot(self):
        with self._lock:
            return Traffic(self.seen, self.dropped, tuple(replace(b) for b in self._blocks),
                           frozenset(self._sizes), frozenset(self._sessions),
                           self._misplaced_symbols, self._error)

    def start(self):
        self._thread.start()

    def stop(self):
        self._stopping.set()
        self._thread.join()
        self._socket.close()

    def _run(self):
        try:
            while not self._stopping.is_set():
                try:
                    datagram = self._socket.recv(65535)
                except socket.timeout:
                    continue
                self._handle(datagram)
        except Exception as e:  # reported by layout_problems: a thread cannot fail a step
            self._error = e

    def _handle(self, datagram):
        session, block_id, symbol = HEADER.unpack_from(datagram)
        symbol = int.from_bytes(symbol, 'big')
        # Only this thread changes the records, so it can read them without the lock.
        if self._blocks and self._blocks[-1].block_id == block_id:
            block = self._blocks[-1]
        else:
            client, sequence, kind = BLOCK_HEADER.unpack_from(datagram, HEADER.size)
            block = SentBlock(block_id, client, sequence, BLOCK_TYPES.get(kind, f'unknown {kind}'))
        index = block.packets
        drop = self._should_drop(block_id, index)
        if not drop:
            self._socket.sendto(datagram, self._forward_to)

        # Recorded once the packet is dealt with, all at the same time.
        with self._lock:
            if index == 0:
                self._blocks.append(block)
            if not is_expected_symbol(symbol, index, block.last_symbol):
                self._misplaced_symbols += 1
            block.last_symbol = symbol
            block.packets += 1
            block.dropped += drop
            block.last_packet_at = time.monotonic()
            self._sizes.add(len(datagram))
            self._sessions.add(session)
            self.seen += 1
            self.dropped += drop


@dataclass
class SinkConnection:
    data: bytes | bytearray
    close_kind: str | None = None
    closed_at: float | None = None


class RawSink:
    """A TCP consumer: keeps the bytes of each connection and how it was closed."""

    def __init__(self, port):
        self._lock = threading.Lock()
        self._connections = []
        self._stopping = threading.Event()
        self._listener = socket.create_server(('127.0.0.1', port))
        self._listener.settimeout(POLL_INTERVAL)
        self._thread = threading.Thread(target=self._accept, daemon=True)

    @property
    def results(self):
        """(bytes, "eof" or "reset") of each closed connection, in order of connection."""
        return [(c.data, c.close_kind) for c in self.snapshot() if c.closed_at is not None]

    def snapshot(self):
        """Every connection ever accepted, open or closed, as it is at one moment."""
        with self._lock:
            return [replace(c, data=bytes(c.data)) for c in self._connections]

    def start(self):
        self._thread.start()

    def stop(self):
        self._stopping.set()
        self._thread.join()
        self._listener.close()

    def _accept(self):
        while not self._stopping.is_set():
            try:
                client, _ = self._listener.accept()
            except socket.timeout:
                continue
            connection = SinkConnection(bytearray())
            with self._lock:
                self._connections.append(connection)
            threading.Thread(target=self._read, args=(client, connection), daemon=True).start()

    def _read(self, client, connection):
        client.settimeout(None)
        with client:
            try:
                while chunk := client.recv(1 << 16):
                    with self._lock:
                        connection.data += chunk
                close_kind = 'eof'
            except ConnectionResetError:
                close_kind = 'reset'
            with self._lock:
                connection.close_kind = close_kind
                connection.closed_at = time.monotonic()
