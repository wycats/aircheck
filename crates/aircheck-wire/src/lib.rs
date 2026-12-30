//! `aircheck-wire`: pure sans-I/O ATSC 1.0 MPEG-TS and broadcast metadata parser.
//!
//! Accepts raw 188-byte MPEG-TS byte chunks and emits display-ordered, strongly typed
//! broadcast metadata events paired with compact raw wire payloads, discarding all
//! MPEG-2 video macroblocks and AC-3 audio samples.

pub mod ac3;
pub mod captions;
pub mod crc;
pub mod mpeg2;
pub mod psi;
pub mod psip;
pub mod ts;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub use ac3::{Ac3AudioCodingMode, Ac3Header};
pub use captions::{
    Cea608Channel, Cea608Decoder, Cea608Frame, Cea608Mode, Cea608Op, Cea608Pac, Cea708Command,
    Cea708Packet, Cea708ServiceBlock, Cea708WindowDef, XdsDecoded, XdsPacket,
};
pub use psi::{ContentAdvisory, PatEntry, PatTable, PmtStream, PmtTable, Scte35Info};
pub use psip::{EitEvent, MgtEntry, PsipEit, PsipEtt, PsipMgt, PsipStt, PsipTvct, TvctChannel};
pub use ts::WireDemuxer;

/// Compact raw wire payload serialized as lowercase hex in text formats (JSONL).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RawBytes(pub Vec<u8>);

impl Serialize for RawBytes {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut hex = String::with_capacity(self.0.len() * 2);
        const HEX: &[u8; 16] = b"0123456789abcdef";
        for &b in &self.0 {
            hex.push(char::from(HEX[(b >> 4) as usize]));
            hex.push(char::from(HEX[(b & 0x0F) as usize]));
        }
        serializer.serialize_str(&hex)
    }
}

impl<'de> Deserialize<'de> for RawBytes {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        if s.len() % 2 != 0 {
            return Err(serde::de::Error::custom("odd hex string length"));
        }
        let mut out = Vec::with_capacity(s.len() / 2);
        let bytes = s.as_bytes();
        for pair in bytes.chunks_exact(2) {
            let hi = hex_nibble(pair[0]).ok_or_else(|| serde::de::Error::custom("invalid hex"))?;
            let lo = hex_nibble(pair[1]).ok_or_else(|| serde::de::Error::custom("invalid hex"))?;
            out.push((hi << 4) | lo);
        }
        Ok(RawBytes(out))
    }
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Latest per-program 90 kHz MPEG-TS timestamps.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamTime {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pcr_90khz: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pts_90khz: Option<u64>,
}

/// Categories of wire-level discontinuities or corruption.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscontinuityKind {
    ContinuityGap,
    TransportError,
    SectionCrcError,
    Cea708SequenceGap,
    GopBufferOverflow,
}

/// One typed + raw wire event emitted by `WireDemuxer`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WireEvent {
    Discontinuity {
        kind: DiscontinuityKind,
        #[serde(skip_serializing_if = "Option::is_none")]
        expected: Option<u8>,
        #[serde(skip_serializing_if = "Option::is_none")]
        observed: Option<u8>,
        detail: String,
    },
    PatChanged {
        table: PatTable,
        raw: RawBytes,
    },
    PmtChanged {
        table: PmtTable,
        raw: RawBytes,
    },
    PsipStt {
        table: PsipStt,
        raw: RawBytes,
    },
    PsipTvctChanged {
        table: PsipTvct,
        raw: RawBytes,
    },
    PsipMgtChanged {
        table: PsipMgt,
        raw: RawBytes,
    },
    PsipEitChanged {
        table: PsipEit,
        raw: RawBytes,
    },
    PsipEttChanged {
        table: PsipEtt,
        raw: RawBytes,
    },
    Scte35Section {
        info: Scte35Info,
        raw: RawBytes,
    },
    XdsPacket(XdsPacket),
    Cea608Frame(Cea608Frame),
    Cea708Packet(Cea708Packet),
    AfdChanged {
        active_format_flag: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        active_format: Option<u8>,
        raw: RawBytes,
    },
    Ac3HeaderChanged {
        header: Ac3Header,
        raw: RawBytes,
    },
}

/// Positioned wire record emitted by `WireDemuxer` before session-level wrapping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireRecord {
    pub byte_offset: u64,
    pub stream_time: StreamTime,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stt_utc_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub program: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u16>,
    pub event: WireEvent,
}
