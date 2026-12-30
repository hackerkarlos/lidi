//! Definition of the Lidi protocol used to transfer data over UDP
//!
//! The Lidi protocol is rather simple: since the communications are unidirectional, it is defined
//! by the blocks structure. There are 5 block types:
//! - `BlockType::Heartbeat` lets know the receiver that transfer can happen,
//! - `BlockType::Start` informs the receiver that the sent data chunk represents the beginning of
//!   a new transfer, including as data the encoded `EndpointId`,
//! - `BlockType::Data` is used to send a data chunk that is not the beginning nor the ending of
//!   a transfer,
//! - `BlockType::Abort` informs the receiver that the current transfer has been aborted on the
//!   sender side,
//! - `BlockType::End` informs the receiver that the current transfer is completed (i.e. all
//!   data have been sent).
//!
//! A block is stored in a `Vec` of `u8`s, with the following representation:
//!
//! ```text
//!
//!  <- 2 bytes -> <- 4 bytes -> <-- 1 byte --> <-- 4 bytes -->
//! --------------+-------------+--------------+---------------+--------------------------------------
//! |             |             |              |               |                                     |
//! |  client_id  |   seq_num   |  block_type  |  data_length  |  payload = data + optional padding  |
//! |             |             |              |               |                                     |
//! --------------+-------------+--------------+---------------+--------------------------------------
//!  <------------------ SERIALIZE_OVERHEAD ------------------> <----------- block_length ----------->
//!
//! ```
//!
//! byte values are encoded in little-endian byte order.
//!
//! In `Heartbeat` blocks, `client_id` is unused and should be set to 0 by the constructor
//! caller. Also no data payload should be provided by the constructor caller in case the block
//! is of type `Heartbeat`, `Abort` or `End`. For `Start`, it contains only the encoded `EndpointId`.

use std::{fmt, io, sync};

/// Errors that can occur while building the protocol configuration or (de)serializing blocks.
pub enum Error {
    /// The data payload of a block is larger than the block can hold.
    DataTooLarge(String),
    /// Received block bytes, of the given length, are shorter than a block header or than the
    /// payload length written in that header.
    InvalidBlockLength(usize),
    /// An underlying I/O operation failed.
    Io(io::Error),
    /// A block carried an unknown or missing block-type byte.
    InvalidBlockType(Option<u8>),
    /// A packet's symbol id shows that its block was encoded with another block size or MTU.
    OtherBlockSize,
    /// A block referenced an endpoint that is not configured.
    InvalidEndpoint(EndpointId),
    /// The requested repair percentage is 100 or more (must be strictly lower).
    InvalidRepairPercentage(u8),
    /// The number of `RaptorQ` symbols derived from the block and packet sizes does not fit in a
    /// `u16`.
    SymbolCountTooLarge(String),
    /// The `RaptorQ` transfer length does not fit in the target integer type.
    TransferLengthTooLarge(String),
}

impl fmt::Display for Error {
    fn fmt(&self, fmt: &mut fmt::Formatter<'_>) -> Result<(), fmt::Error> {
        match self {
            Self::DataTooLarge(s) => write!(fmt, "data too large: {s}"),
            Self::InvalidBlockLength(len) => write!(fmt, "invalid block length: {len} bytes"),
            Self::Io(e) => write!(fmt, "I/O error: {e}"),
            Self::InvalidBlockType(b) => write!(fmt, "invalid block type: {b:?}"),
            Self::OtherBlockSize => write!(fmt, "block encoded with another block size or MTU"),
            Self::InvalidEndpoint(e) => write!(fmt, "invalid endpoint: {e}"),
            Self::InvalidRepairPercentage(r) => write!(fmt, "invalid repair percentage: {r}"),
            Self::SymbolCountTooLarge(s) => write!(fmt, "symbol count too large: {s}"),
            Self::TransferLengthTooLarge(s) => write!(fmt, "transfer length too large: {s}"),
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// Identifier of a sender session, prepended to each datagram so the receiver can detect a sender
/// restart.
pub type SessionId = u16;
/// Atomic counterpart of [`SessionId`], used to share the current session between workers.
pub type SessionIdAtomic = sync::atomic::AtomicU16;

/// Splits a received datagram into its leading [`SessionId`] and the remaining payload bytes.
#[must_use]
pub fn session_split(data: &[u8]) -> (SessionId, &[u8]) {
    let mut session_id = [0u8; size_of::<SessionId>()];
    session_id.copy_from_slice(&data[0..size_of::<SessionId>()]);
    (
        SessionId::from_le_bytes(session_id),
        &data[size_of::<SessionId>()..],
    )
}

/// Minimum number of `RaptorQ` repair packets always added to a block, regardless of the
/// configured repair percentage.
pub const MIN_NB_REPAIR_PACKETS: u32 = 2;

const PACKET_HEADER_SIZE: u16 = 20 + 8;
const RAPTORQ_ALIGNMENT: u16 = 8;
const RAPTORQ_HEADER_SIZE: u16 = 4;

/// What the symbol id of a packet shows about its sender's block size: see
/// [`RaptorQ::evidence`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Evidence {
    /// Nothing by itself.
    None,
    /// The last source symbol of a block of this size.
    LastSource,
    /// The first repair symbol of a block of this size.
    FirstRepair,
    /// The block has another size.
    OtherBlockSize,
}

/// `RaptorQ` fountain-code parameters derived from the MTU, block size and repair percentage.
///
/// A single instance is shared by all workers to encode (sender side) and decode (receiver side)
/// blocks. It must be built with identical `mtu`, `block_size` and `repair_percentage` on both
/// sides of the diode.
pub struct RaptorQ {
    max_packet_size: u16,
    symbol_count: u32,
    transfer_length: u32,
    plan: raptorq::SourceBlockEncodingPlan,
    config: raptorq::ObjectTransmissionInformation,
    nb_repair_packets: u32,
}

impl RaptorQ {
    /// # Errors
    ///
    /// Will return `Err` if `repair_percentage` is 100 or more
    /// ([`Error::InvalidRepairPercentage`]), or if the `symbol_count` derived from `block_size`
    /// and `mtu` is too large to fit in a `u16` ([`Error::SymbolCountTooLarge`]).
    pub fn new(mtu: u16, block_size: u32, repair_percentage: u8) -> Result<Self, Error> {
        if 100 <= repair_percentage {
            return Err(Error::InvalidRepairPercentage(repair_percentage));
        }

        #[allow(clippy::cast_possible_truncation)]
        let mut max_packet_size =
            mtu - PACKET_HEADER_SIZE - RAPTORQ_HEADER_SIZE - size_of::<SessionId>() as u16;
        max_packet_size -= max_packet_size % RAPTORQ_ALIGNMENT;

        let symbol_count = u16::try_from(block_size / u32::from(max_packet_size))
            .map_err(|e| Error::SymbolCountTooLarge(e.to_string()))?;

        let plan = raptorq::SourceBlockEncodingPlan::generate(symbol_count);

        let transfer_length = u32::from(max_packet_size) * u32::from(symbol_count);

        let config = raptorq::ObjectTransmissionInformation::with_defaults(
            u64::from(transfer_length),
            max_packet_size,
        );

        let symbol_count = u32::from(symbol_count);
        let min_nb_packets = symbol_count + MIN_NB_REPAIR_PACKETS;

        let rate = f64::from(repair_percentage) / 100.0;

        #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
        let nb_repair_packets = MIN_NB_REPAIR_PACKETS
            + ((f64::from(min_nb_packets) * rate) / (1.0 - rate)).ceil() as u32;

        Ok(Self {
            max_packet_size,
            symbol_count,
            transfer_length,
            plan,
            config,
            nb_repair_packets,
        })
    }

    /// Size in bytes of a full block (the `RaptorQ` transfer length), i.e. the amount of source
    /// data that fits in one block.
    #[must_use]
    pub const fn block_size(&self) -> u32 {
        self.transfer_length
    }

    /// Minimum number of packets required to reliably decode a block (all source symbols plus
    /// [`MIN_NB_REPAIR_PACKETS`] repair packets).
    #[must_use]
    pub const fn min_nb_packets(&self) -> u32 {
        // we require to have at least min_nb_repair_packets packets
        // in addition to normal packets to improve integrity of
        // RaptorQ decoding process
        self.symbol_count + MIN_NB_REPAIR_PACKETS
    }

    /// Total number of packets sent for a block: the source symbols plus all repair packets
    /// derived from the configured repair percentage.
    #[must_use]
    pub const fn nb_packets(&self) -> u32 {
        self.symbol_count + self.nb_repair_packets
    }

    /// Encodes a block of `data` (identified by `block_id`) into source and repair
    /// `RaptorQ` packets ready to be sent over UDP.
    #[must_use]
    pub fn encode(&self, block_id: u8, data: &[u8]) -> Vec<raptorq::EncodingPacket> {
        let encoder = raptorq::SourceBlockEncoder::with_encoding_plan(
            block_id,
            &self.config,
            data,
            &self.plan,
        );
        let mut packets = encoder.source_packets();
        if 0 < self.nb_repair_packets {
            packets.extend(
                encoder
                    .repair_packets(u32::from(self.config.symbol_size()), self.nb_repair_packets),
            );
        }
        packets
    }

    /// Size in bytes of every datagram of this configuration: the [`SessionId`], the
    /// `RaptorQ` payload id and one symbol.
    #[must_use]
    pub fn datagram_size(&self) -> usize {
        size_of::<SessionId>()
            + usize::from(RAPTORQ_HEADER_SIZE)
            + usize::from(self.max_packet_size)
    }

    /// The [`SessionId`] of a datagram received from the network, read without copying it.
    ///
    /// Returns `None` if it does not have exactly [`RaptorQ::datagram_size`] bytes.
    #[must_use]
    pub fn datagram_session_id(&self, data: &[u8]) -> Option<SessionId> {
        if data.len() != self.datagram_size() {
            return None;
        }
        data.first_chunk().copied().map(SessionId::from_le_bytes)
    }

    /// Splits a datagram received from the network into its [`SessionId`] and `RaptorQ` packet.
    ///
    /// Returns `None` if it does not have exactly [`RaptorQ::datagram_size`] bytes.
    #[must_use]
    pub fn parse_datagram(&self, data: &[u8]) -> Option<(SessionId, raptorq::EncodingPacket)> {
        let session_id = self.datagram_session_id(data)?;
        let packet = data.get(size_of::<SessionId>()..)?;
        Some((session_id, raptorq::EncodingPacket::deserialize(packet)))
    }

    /// Whether `packet` was encoded with another block size or MTU than this configuration's.
    ///
    /// With `K` source symbols of `S` bytes, [`RaptorQ::encode`] numbers the source packets
    /// from 0 to `K - 1` and the repair packets from `K + S` on, whatever the repair
    /// percentage. An id in between comes from a sender with more source symbols, whose source
    /// packets reach it, or with fewer, whose repair packets start in it.
    #[must_use]
    pub fn is_from_other_block_size(&self, packet: &raptorq::EncodingPacket) -> bool {
        let symbol_size = u32::from(self.config.symbol_size());
        (self.symbol_count..self.symbol_count + symbol_size)
            .contains(&packet.payload_id().encoding_symbol_id())
    }

    /// What `packet` shows about the block size of its sender.
    ///
    /// With `K` source symbols of `S` bytes in a block, a sender numbers its packets 0 to
    /// `K - 1` and then from `K + S` on (see [`RaptorQ::is_from_other_block_size`]). Together,
    /// [`Evidence::LastSource`] (`K - 1`) and [`Evidence::FirstRepair`] (`K + S`) prove that it
    /// has this `K`, for as long as no [`Evidence::OtherBlockSize`] came:
    /// - with more source symbols, up to `K + S`, there is no symbol `K + S`: the source ends
    ///   before it, and the repair starts after it;
    /// - with fewer, down to `K - S`, there is no symbol `K - 1`, for the same reasons;
    /// - with a difference of more than `S` symbols both can exist, but then so do all `S`
    ///   symbols in between, each of which is [`Evidence::OtherBlockSize`].
    #[must_use]
    pub fn evidence(&self, packet: &raptorq::EncodingPacket) -> Evidence {
        let id = packet.payload_id().encoding_symbol_id();
        if self.is_from_other_block_size(packet) {
            Evidence::OtherBlockSize
        } else if id + 1 == self.symbol_count {
            Evidence::LastSource
        } else if id == self.symbol_count + u32::from(self.config.symbol_size()) {
            Evidence::FirstRepair
        } else {
            Evidence::None
        }
    }

    /// Attempts to reconstruct the source data of block `block_id` from the received `packets`.
    /// `packets` is emptied and keeps its allocation, for the caller to reuse.
    ///
    /// Returns `Ok(None)` if not enough packets were received to decode the block.
    ///
    /// # Errors
    ///
    /// Will return `Err` ([`Error::OtherBlockSize`]) if one of the packets
    /// [`is from another block size`](RaptorQ::is_from_other_block_size): decoding the block
    /// could then give wrong data, so no packet of it is given to the decoder.
    pub fn decode(
        &self,
        block_id: u8,
        packets: &mut Vec<raptorq::EncodingPacket>,
    ) -> Result<Option<Vec<u8>>, Error> {
        if packets
            .iter()
            .any(|packet| self.is_from_other_block_size(packet))
        {
            packets.clear();
            return Err(Error::OtherBlockSize);
        }

        let mut decoder = raptorq::SourceBlockDecoder::new(
            block_id,
            &self.config,
            u64::from(self.transfer_length),
        );
        // `into_iter()`, clippy's suggestion, would drop the allocation.
        #[allow(clippy::iter_with_drain)]
        let data = decoder.decode(packets.drain(..));
        Ok(data)
    }
}

impl fmt::Display for RaptorQ {
    fn fmt(&self, fmt: &mut fmt::Formatter<'_>) -> Result<(), fmt::Error> {
        write!(
            fmt,
            "RaptorQ max_packet_size = {} transfer_length = {} symbol_count|nb_packets = {} min_nb_repair_packets == {MIN_NB_REPAIR_PACKETS} nb_repair_packets == {} ",
            self.max_packet_size, self.transfer_length, self.symbol_count, self.nb_repair_packets,
        )
    }
}

/// Type of a protocol block, encoded as a single byte in the block header.
pub enum BlockType {
    /// Periodic keep-alive block letting the receiver know a sender is alive.
    Heartbeat,
    /// Marks the beginning of a new transfer; its data payload is the encoded [`EndpointId`].
    Start,
    /// Carries a chunk of transfer data (neither the first nor the last block).
    Data,
    /// Signals that the current transfer was aborted on the sender side.
    Abort,
    /// Signals that the current transfer completed successfully.
    End,
}

impl BlockType {
    const fn serialized(self) -> u8 {
        match self {
            Self::Heartbeat => ID_HEARTBEAT,
            Self::Start => ID_START,
            Self::Data => ID_DATA,
            Self::Abort => ID_ABORT,
            Self::End => ID_END,
        }
    }
}

impl fmt::Display for BlockType {
    fn fmt(&self, fmt: &mut fmt::Formatter<'_>) -> Result<(), fmt::Error> {
        match self {
            Self::Heartbeat => write!(fmt, "Heartbeat"),
            Self::Start => write!(fmt, "Start"),
            Self::Data => write!(fmt, "Data"),
            Self::Abort => write!(fmt, "Abort"),
            Self::End => write!(fmt, "End"),
        }
    }
}

const ID_HEARTBEAT: u8 = 0x00;
const ID_START: u8 = 0x01;
const ID_DATA: u8 = 0x02;
const ID_ABORT: u8 = 0x03;
const ID_END: u8 = 0x04;

/// Index of a configured client endpoint, sent in a [`BlockType::Start`] block so the receiver
/// can route the transfer to the matching destination.
#[derive(Clone, Copy)]
pub struct EndpointId(u16);

impl EndpointId {
    /// Builds an endpoint identifier from its numeric index.
    #[must_use]
    pub const fn new(endpoint: u16) -> Self {
        Self(endpoint)
    }

    /// Returns the numeric index of this endpoint.
    #[must_use]
    pub const fn value(&self) -> u16 {
        self.0
    }

    /// Serializes the identifier to its little-endian on-wire representation.
    #[must_use]
    pub const fn serialize(&self) -> [u8; 2] {
        self.0.to_le_bytes()
    }

    /// Deserializes an identifier from a 2-byte little-endian payload, or `None` if the payload
    /// does not have exactly 2 bytes.
    #[must_use]
    pub const fn deserialize(payload: &[u8]) -> Option<Self> {
        if payload.len() != 2 {
            return None;
        }
        let mut endpoint = [0u8; 2];
        endpoint.copy_from_slice(payload);
        Some(Self(u16::from_le_bytes(endpoint)))
    }
}

impl fmt::Display for EndpointId {
    fn fmt(&self, fmt: &mut fmt::Formatter<'_>) -> Result<(), fmt::Error> {
        write!(fmt, "{}", self.0)
    }
}

/// Identifier of a client connection within a transfer, carried in every block header.
pub type ClientId = u16;
/// Per-client, monotonically increasing block sequence number used to detect reordering and loss.
pub type SequenceNumber = u32;

type DataLen = u32;

const CLIENT_ID_OFFSET: usize = 0;
const SEQUENCE_NUMBER_OFFSET: usize = CLIENT_ID_OFFSET + size_of::<ClientId>();
const BLOCK_TYPE_OFFSET: usize = SEQUENCE_NUMBER_OFFSET + size_of::<SequenceNumber>();
const DATA_LEN_OFFSET: usize = BLOCK_TYPE_OFFSET + 1;
const SERIALIZE_OVERHEAD: usize = DATA_LEN_OFFSET + size_of::<DataLen>();

/// A serialized protocol block: a header followed by the (optionally padded) data payload, laid
/// out as described at the [crate] level.
pub struct Block {
    data: Vec<u8>,
}

impl Block {
    /// Block constructor, craft a block according to the representation introduced at the
    /// [crate] level.
    ///
    /// Some (unchecked) constraints on arguments must be respected:
    /// - if `block` is [`BlockType::Heartbeat`], [`BlockType::Abort`] or [`BlockType::End`]
    ///   then no data should be provided,
    /// - if `block` is [`BlockType::Heartbeat`] then `client_id` should be equal to 0,
    /// - if there is some `data`, its length must be lower than [`Block::max_data_len()`].
    ///
    /// # Errors
    ///
    /// Will return `Err` if the block's transfer length does not fit in a `usize`
    /// ([`Error::TransferLengthTooLarge`]), or if the provided `data` is too large to fit in the
    /// block ([`Error::DataTooLarge`]).
    pub fn new(
        recycle: Option<Self>,
        block: BlockType,
        raptorq: &RaptorQ,
        client_id: ClientId,
        sequence_number: SequenceNumber,
        data: Option<&[u8]>,
    ) -> Result<Self, Error> {
        let mut res = match recycle {
            Some(mut res) => {
                const DATA_LEN: DataLen = 0;
                res.data[DATA_LEN_OFFSET..DATA_LEN_OFFSET + size_of::<DataLen>()]
                    .copy_from_slice(&DATA_LEN.to_le_bytes());
                res
            }
            None => Self {
                data: vec![
                    0u8;
                    usize::try_from(raptorq.transfer_length)
                        .map_err(|e| Error::TransferLengthTooLarge(e.to_string()))?
                ],
            },
        };
        res.data[CLIENT_ID_OFFSET..CLIENT_ID_OFFSET + size_of::<ClientId>()]
            .copy_from_slice(&client_id.to_le_bytes());
        res.data[SEQUENCE_NUMBER_OFFSET..SEQUENCE_NUMBER_OFFSET + size_of::<SequenceNumber>()]
            .copy_from_slice(&sequence_number.to_le_bytes());
        res.data[BLOCK_TYPE_OFFSET] = block.serialized();

        if let Some(data) = data {
            let data_len = data.len();
            res.data[DATA_LEN_OFFSET..DATA_LEN_OFFSET + size_of::<DataLen>()].copy_from_slice(
                &DataLen::to_le_bytes(
                    DataLen::try_from(data_len).map_err(|e| Error::DataTooLarge(e.to_string()))?,
                ),
            );
            res.data[SERIALIZE_OVERHEAD..SERIALIZE_OVERHEAD + data_len].copy_from_slice(data);
        }

        Ok(res)
    }

    /// Reads the [`ClientId`] stored in the block header.
    #[must_use]
    pub fn client_id(&self) -> ClientId {
        let mut client_id = [0u8; size_of::<ClientId>()];
        client_id.copy_from_slice(
            &self.data[CLIENT_ID_OFFSET..CLIENT_ID_OFFSET + size_of::<ClientId>()],
        );
        ClientId::from_le_bytes(client_id)
    }

    /// Reads the [`SequenceNumber`] stored in the block header.
    #[must_use]
    pub fn sequence_number(&self) -> SequenceNumber {
        let mut sequence_number = [0u8; size_of::<SequenceNumber>()];
        sequence_number.copy_from_slice(
            &self.data
                [SEQUENCE_NUMBER_OFFSET..SEQUENCE_NUMBER_OFFSET + size_of::<SequenceNumber>()],
        );
        SequenceNumber::from_le_bytes(sequence_number)
    }

    /// Reads and decodes the [`BlockType`] stored in the block header.
    ///
    /// # Errors
    ///
    /// Will return `Err` ([`Error::InvalidBlockType`]) if the header byte is missing or does not
    /// correspond to a known block type.
    pub fn block_type(&self) -> Result<BlockType, Error> {
        self.data
            .get(BLOCK_TYPE_OFFSET)
            .ok_or(Error::InvalidBlockType(None))
            .and_then(|b| match *b {
                ID_HEARTBEAT => Ok(BlockType::Heartbeat),
                ID_START => Ok(BlockType::Start),
                ID_DATA => Ok(BlockType::Data),
                ID_ABORT => Ok(BlockType::Abort),
                ID_END => Ok(BlockType::End),
                b => Err(Error::InvalidBlockType(Some(b))),
            })
    }

    fn payload_len(&self) -> DataLen {
        let mut data_len = [0u8; size_of::<DataLen>()];
        data_len
            .copy_from_slice(&self.data[DATA_LEN_OFFSET..DATA_LEN_OFFSET + size_of::<DataLen>()]);
        DataLen::from_le_bytes(data_len)
    }

    /// Wraps raw bytes received from the wire into a [`Block`] without copying.
    ///
    /// # Errors
    ///
    /// Will return `Err` ([`Error::InvalidBlockLength`]) if `data` is shorter than a block
    /// header, or if the payload length in the header runs past the end of `data`.
    pub fn deserialize(data: Vec<u8>) -> Result<Self, Error> {
        let block = Self { data };
        match block.data.len().checked_sub(SERIALIZE_OVERHEAD) {
            Some(capacity) if block.payload_len() as usize <= capacity => Ok(block),
            _ => Err(Error::InvalidBlockLength(block.data.len())),
        }
    }

    /// Maximum number of data bytes that fit in a single block for the given [`RaptorQ`]
    /// configuration (the block size minus the header overhead).
    #[must_use]
    pub const fn max_data_len(raptorq: &RaptorQ) -> usize {
        raptorq.transfer_length as usize - SERIALIZE_OVERHEAD
    }

    /// Returns the data payload of the block, without the header and without padding.
    #[must_use]
    pub fn payload(&self) -> &[u8] {
        let len = self.payload_len();
        &self.data[SERIALIZE_OVERHEAD..(SERIALIZE_OVERHEAD + len as usize)]
    }

    /// Returns the full serialized block (header and payload) ready to be encoded and sent.
    #[must_use]
    pub const fn serialized(&self) -> &[u8] {
        self.data.as_slice()
    }
}

impl fmt::Display for Block {
    fn fmt(&self, fmt: &mut fmt::Formatter<'_>) -> Result<(), fmt::Error> {
        let msg_type = match self.block_type() {
            Err(e) => format!("UNKNOWN {e}"),
            Ok(t) => t.to_string(),
        };
        write!(
            fmt,
            "client {:x} block = {} seq_num = {} data = {} byte(s)",
            self.client_id(),
            msg_type,
            self.sequence_number(),
            self.payload_len()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::{collection, prelude::*};

    const MTU: u16 = 1500;
    const BLOCK: u32 = 20_000;
    // 2 bytes of session id, 4 of payload id and a symbol of 1464 bytes.
    const DATAGRAM: usize = 1470;

    fn raptorq(block: u32) -> RaptorQ {
        RaptorQ::new(MTU, block, 5).unwrap_or_else(|e| panic!("{e}"))
    }

    fn datagram(session_id: SessionId, packet: &raptorq::EncodingPacket) -> Vec<u8> {
        [session_id.to_le_bytes().as_slice(), &packet.serialize()].concat()
    }

    fn block_bytes(raptorq: &RaptorQ, payload: &[u8]) -> Vec<u8> {
        Block::new(None, BlockType::Data, raptorq, 7, 42, Some(payload))
            .unwrap_or_else(|e| panic!("{e}"))
            .serialized()
            .to_vec()
    }

    fn with_payload_len(mut data: Vec<u8>, len: u32) -> Vec<u8> {
        data[DATA_LEN_OFFSET..SERIALIZE_OVERHEAD].copy_from_slice(&len.to_le_bytes());
        data
    }

    fn rejected_length(data: Vec<u8>) -> Option<usize> {
        match Block::deserialize(data) {
            Err(Error::InvalidBlockLength(len)) => Some(len),
            _ => None,
        }
    }

    #[test]
    fn datagrams_of_a_wrong_length_are_rejected() {
        let raptorq = raptorq(BLOCK);
        for len in [0, 1, 2, 5, 6, DATAGRAM - 1, DATAGRAM + 1] {
            assert!(raptorq.parse_datagram(&vec![0; len]).is_none(), "{len}");
        }
    }

    #[test]
    fn a_real_packet_is_parsed() {
        let raptorq = raptorq(BLOCK);
        let data = block_bytes(&raptorq, b"data");
        let packets = raptorq.encode(3, &data);
        let datagram = datagram(0xbeef, &packets[0]);
        assert_eq!(datagram.len(), DATAGRAM);
        let parsed = raptorq.parse_datagram(&datagram);
        assert!(parsed == Some((0xbeef, packets[0].clone())));
    }

    #[test]
    fn the_session_id_is_read_only_from_a_datagram_of_the_right_length() {
        let raptorq = raptorq(BLOCK);
        let mut data = vec![0; DATAGRAM];
        data[..2].copy_from_slice(&0xbeef_u16.to_le_bytes());
        assert_eq!(raptorq.datagram_session_id(&data), Some(0xbeef));
        for len in [0, 1, 2, DATAGRAM - 1, DATAGRAM + 1] {
            data.resize(len, 0);
            assert_eq!(raptorq.datagram_session_id(&data), None, "{len}");
        }
    }

    #[test]
    fn a_block_shorter_than_its_header_is_rejected() {
        for len in [0, 1, SERIALIZE_OVERHEAD - 1] {
            assert_eq!(rejected_length(vec![0; len]), Some(len));
        }
    }

    #[test]
    fn a_payload_length_past_the_data_is_rejected() {
        for payload_len in [u32::MAX, 90] {
            let data = with_payload_len(vec![0; 100], payload_len);
            assert_eq!(rejected_length(data), Some(100), "{payload_len}");
        }
    }

    #[test]
    fn a_payload_filling_the_block_is_accepted() {
        let data = with_payload_len(vec![0; 100], 89);
        let block = Block::deserialize(data).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(block.payload().len(), 89);
    }

    #[test]
    fn a_real_block_round_trips() {
        let raptorq = raptorq(BLOCK);
        let data = block_bytes(&raptorq, b"some data");
        let block = Block::deserialize(data).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(block.client_id(), 7);
        assert_eq!(block.sequence_number(), 42);
        assert!(matches!(block.block_type(), Ok(BlockType::Data)));
        assert_eq!(block.payload(), b"some data");
    }

    // Lengths around the valid ones are too rare in a uniform choice up to 9000.
    fn any_bytes() -> impl Strategy<Value = Vec<u8>> {
        prop_oneof![
            collection::vec(any::<u8>(), 0..=9000),
            collection::vec(any::<u8>(), 0..=20),
            collection::vec(any::<u8>(), DATAGRAM - 1..=DATAGRAM + 1),
        ]
    }

    // Symbol ids of the configuration, of one with larger blocks, and the whole 24 bit range.
    fn symbol_id() -> impl Strategy<Value = u32> {
        prop_oneof![0u32..16, 0u32..64, 0u32..1 << 24]
    }

    // Datagrams of the right size for one block id, with any symbol id and symbol.
    fn any_symbols() -> impl Strategy<Value = Vec<(u32, u8)>> {
        collection::vec((symbol_id(), any::<u8>()), 0..48)
    }

    proptest! {
        #[test]
        fn parsing_any_bytes_does_not_panic(data in any_bytes()) {
            let raptorq = raptorq(BLOCK);
            prop_assert_eq!(raptorq.parse_datagram(&data).is_some(), data.len() == DATAGRAM);
            if let Ok(block) = Block::deserialize(data) {
                prop_assert!(block.payload().len() < block.serialized().len());
            }
        }

        // A sender with another configuration, or anyone else, sends such packets.
        #[test]
        fn decoding_any_well_sized_datagrams_does_not_panic(
            symbols in any_symbols(),
            block_id in any::<u8>(),
        ) {
            let raptorq = raptorq(BLOCK);
            let mut packets: Vec<_> = symbols.into_iter().filter_map(|(symbol, fill)| {
                let mut data = vec![fill; DATAGRAM];
                let id = raptorq::PayloadId::new(block_id, symbol);
                data[2..6].copy_from_slice(&id.serialize());
                raptorq.parse_datagram(&data).map(|(_, packet)| packet)
            }).collect();
            if let Ok(Some(block)) = raptorq.decode(block_id, &mut packets) {
                let _ = Block::deserialize(block).map(|b| b.payload().len());
            }
        }
    }

    // A datagram longer than the receive buffer is cut down to `mtu` bytes by the kernel, so
    // every valid datagram must be shorter than that.
    proptest! {
        #![proptest_config(ProptestConfig::with_cases(32))]

        #[test]
        fn a_truncated_datagram_never_has_a_valid_length(mtu in 1280..=u16::MAX) {
            let raptorq = RaptorQ::new(mtu, 4 * u32::from(u16::MAX), 0)
                .unwrap_or_else(|e| panic!("{e}"));
            prop_assert!(raptorq.parse_datagram(&vec![0; usize::from(mtu)]).is_none());
        }
    }

    // A block of `tx`'s configuration holding `len` bytes of data, as the packets sent for it.
    fn packets_of(tx: &RaptorQ, payload: &[u8]) -> Vec<raptorq::EncodingPacket> {
        tx.encode(0, &block_bytes(tx, payload))
    }

    fn without(packets: Vec<raptorq::EncodingPacket>, lost: usize) -> Vec<raptorq::EncodingPacket> {
        packets
            .into_iter()
            .enumerate()
            .filter_map(|(i, packet)| (i != lost).then_some(packet))
            .collect()
    }

    #[test]
    fn a_block_of_larger_blocks_with_a_lost_packet_is_not_decoded() {
        let payload = vec![7; 10_000];
        let packets = packets_of(&raptorq(2 * BLOCK), &payload);
        let decoded = raptorq(BLOCK).decode(0, &mut without(packets, 3));
        assert!(matches!(decoded, Err(Error::OtherBlockSize)));
    }

    #[test]
    fn a_block_of_smaller_blocks_with_a_lost_packet_is_not_decoded() {
        let payload = vec![7; 10_000];
        let packets = packets_of(&raptorq(BLOCK), &payload);
        let decoded = raptorq(2 * BLOCK).decode(0, &mut without(packets, 3));
        assert!(matches!(decoded, Err(Error::OtherBlockSize)));
    }

    #[test]
    fn a_block_of_another_block_size_never_reaches_the_decoder() {
        let rx = raptorq(BLOCK);
        let symbol = |block_id, symbol_id| {
            let id = raptorq::PayloadId::new(block_id, symbol_id);
            raptorq::EncodingPacket::new(id, vec![0; 1464])
        };
        // The decoder panics on a packet of another block, so this returns only if the
        // decoder is not given any packet. Symbol 13 is the first no sender of `rx` uses.
        let mut packets = vec![symbol(0, 13), symbol(1, 0)];
        let decoded = rx.decode(0, &mut packets);
        assert!(matches!(decoded, Err(Error::OtherBlockSize)));
    }

    // Ids of `tx`'s packets that no sender with `rx`'s block size and MTU emits.
    fn foreign_ids(rx: &RaptorQ, tx: &RaptorQ) -> usize {
        tx.encode(0, &vec![0; tx.block_size() as usize])
            .iter()
            .filter(|packet| rx.is_from_other_block_size(packet))
            .count()
    }

    fn with_symbols(symbols: u32, repair: u8) -> RaptorQ {
        RaptorQ::new(MTU, symbols * 1464, repair).unwrap_or_else(|e| panic!("{e}"))
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        #[test]
        fn a_sender_with_the_same_block_size_emits_no_foreign_id(
            symbols in 1u32..=160,
            rx_repair in 0u8..=60,
            tx_repair in 0u8..=60,
        ) {
            let (rx, tx) = (with_symbols(symbols, rx_repair), with_symbols(symbols, tx_repair));
            prop_assert_eq!(foreign_ids(&rx, &tx), 0);
        }

        // The first ids a sender with another block size emits past what the receiver expects:
        // its source symbols if its blocks are larger, its first repair packets if smaller.
        #[test]
        fn a_sender_with_another_block_size_emits_foreign_ids(
            rx_symbols in 1u32..=160,
            tx_symbols in 1u32..=160,
            tx_repair in 0u8..=60,
        ) {
            prop_assume!(rx_symbols != tx_symbols);
            let (rx, tx) = (with_symbols(rx_symbols, 0), with_symbols(tx_symbols, tx_repair));
            let expected = if rx_symbols < tx_symbols {
                tx_symbols - rx_symbols
            } else {
                (rx_symbols - tx_symbols).min(tx.nb_packets() - tx_symbols)
            };
            prop_assert_eq!(foreign_ids(&rx, &tx), expected as usize);
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        #[test]
        fn another_repair_percentage_gives_identical_data(
            rx_repair in 0u8..=60,
            tx_repair in 0u8..=60,
            lost in 0usize..16,
        ) {
            let new = |repair| RaptorQ::new(MTU, BLOCK, repair).unwrap_or_else(|e| panic!("{e}"));
            let (rx, tx) = (new(rx_repair), new(tx_repair));
            let data = block_bytes(&tx, &[7; 10_000]);
            let packets = tx.encode(0, &data);
            let decoded = rx.decode(0, &mut without(packets, lost));
            prop_assert!(matches!(decoded, Ok(Some(decoded)) if decoded == data));
        }
    }

    // Past a difference of one symbol size in symbols, the first repair ids of the smaller
    // blocks are source ids again. A sender that sends enough packets for the receiver to
    // decode still emits foreign ones.
    #[test]
    fn much_smaller_blocks_that_could_be_decoded_have_foreign_ids() {
        // Symbols of 128 bytes, to get there with small blocks.
        let small = |symbols: u32, repair| {
            RaptorQ::new(162, symbols * 128, repair).unwrap_or_else(|e| panic!("{e}"))
        };
        let (rx, tx) = (small(200, 0), small(13, 99));
        assert!(rx.symbol_count - tx.symbol_count > u32::from(rx.config.symbol_size()));
        assert!(tx.nb_packets() >= rx.min_nb_packets() - MIN_NB_REPAIR_PACKETS);
        assert!(foreign_ids(&rx, &tx) > 0);
    }

    // Symbols of 8 bytes, so that the block sizes can differ by more symbols than that.
    #[test]
    fn both_proofs_without_a_foreign_id_come_only_from_the_same_block_size() {
        const SYMBOL: u32 = 8;
        let new = |symbols, repair| {
            RaptorQ::new(42, symbols * SYMBOL, repair).unwrap_or_else(|e| panic!("{e}"))
        };
        let mut far_apart = 0;
        for tx_symbols in 1..=30 {
            for repair in [0, 50, 80] {
                let tx = new(tx_symbols, repair);
                let packets = tx.encode(0, &vec![0; tx.block_size() as usize]);
                for rx_symbols in 1..=30 {
                    let rx = new(rx_symbols, 0);
                    let count = |evidence| {
                        packets
                            .iter()
                            .filter(|packet| rx.evidence(packet) == evidence)
                            .count()
                    };
                    let both = 0 < count(Evidence::LastSource) && 0 < count(Evidence::FirstRepair);
                    let foreign = count(Evidence::OtherBlockSize);
                    if tx_symbols == rx_symbols {
                        assert!(both && foreign == 0, "{tx_symbols}, repair {repair}");
                    } else if both {
                        // Only then: and every one of the symbols in between shows it.
                        assert!(tx_symbols.abs_diff(rx_symbols) > SYMBOL);
                        assert_eq!(foreign, SYMBOL as usize);
                        far_apart += 1;
                    }
                }
            }
        }
        assert!(0 < far_apart);
    }
}
