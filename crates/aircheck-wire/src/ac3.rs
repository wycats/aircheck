//! AC-3 (ATSC A/52) syncframe header parser for elementary streams (`stream_type 0x81`).

use serde::{Deserialize, Serialize};

/// Channel coding mode (`acmod`) from ATSC A/52 Table 5.8.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ac3AudioCodingMode {
    DualMono, // 0: 1+1
    Mono,     // 1: 1/0
    Stereo,   // 2: 2/0
    Three0,   // 3: 3/0
    Two1,     // 4: 2/1
    Three1,   // 5: 3/1
    Two2,     // 6: 2/2
    Five0,    // 7: 3/2 (5.1 when lfeon == true)
}

impl Ac3AudioCodingMode {
    pub fn from_bits(bits: u8) -> Self {
        match bits & 0x07 {
            0 => Self::DualMono,
            1 => Self::Mono,
            2 => Self::Stereo,
            3 => Self::Three0,
            4 => Self::Two1,
            5 => Self::Three1,
            6 => Self::Two2,
            _ => Self::Five0,
        }
    }

    pub fn label(self, lfeon: bool) -> &'static str {
        match (self, lfeon) {
            (Self::DualMono, false) => "1+1",
            (Self::DualMono, true) => "1+1.1",
            (Self::Mono, false) => "1.0",
            (Self::Mono, true) => "1.1",
            (Self::Stereo, false) => "2.0",
            (Self::Stereo, true) => "2.1",
            (Self::Three0, false) => "3.0",
            (Self::Three0, true) => "3.1",
            (Self::Two1, false) => "2/1",
            (Self::Two1, true) => "2/1.1",
            (Self::Three1, false) => "3/1",
            (Self::Three1, true) => "3/1.1",
            (Self::Two2, false) => "2/2",
            (Self::Two2, true) => "2/2.1",
            (Self::Five0, false) => "5.0",
            (Self::Five0, true) => "5.1",
        }
    }
}

/// Decoded AC-3 syncframe header metadata (excluding audio samples).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ac3Header {
    pub fscod: u8,
    pub sample_rate_hz: Option<u32>,
    pub frmsizecod: u8,
    pub bitrate_kbps: Option<u16>,
    pub bsid: u8,
    pub bsmod: u8,
    pub acmod: Ac3AudioCodingMode,
    pub lfeon: bool,
    pub layout: String,
    pub dialnorm: u8,
    pub dialnorm2: Option<u8>,
}

impl Ac3Header {
    /// Short ATSC A/52 bitstream mode (`bsmod`) label (`CM` = Complete Main, `VI` = Visually
    /// Impaired / Audio Description, `HI` = Hearing Impaired, etc.).
    pub fn bsmod_label(&self) -> &'static str {
        match self.bsmod & 0x07 {
            0 => "CM",
            1 => "ME",
            2 => "VI",
            3 => "HI",
            4 => "D",
            5 => "C",
            6 => "E",
            _ => "VO",
        }
    }

    /// Returns `true` when `bsmod == 2` (Visually Impaired / Audio Description).
    pub fn is_audio_description(&self) -> bool {
        (self.bsmod & 0x07) == 2
    }
}

/// Lightweight bitreader over a byte slice.
struct BitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit_pos: 0 }
    }

    fn read_bits(&mut self, count: usize) -> Option<u32> {
        if self.bit_pos + count > self.data.len() * 8 {
            return None;
        }
        let mut val = 0u32;
        for _ in 0..count {
            let byte = self.data[self.bit_pos / 8];
            let shift = 7 - (self.bit_pos % 8);
            val = (val << 1) | u32::from((byte >> shift) & 1);
            self.bit_pos += 1;
        }
        Some(val)
    }

    fn skip(&mut self, count: usize) -> Option<()> {
        if self.bit_pos + count > self.data.len() * 8 {
            return None;
        }
        self.bit_pos += count;
        Some(())
    }
}

const AC3_BITRATES_KBPS: [u16; 19] = [
    32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 576, 640,
];

/// Parses an ATSC A/52 AC-3 syncframe header starting at `0x0B 0x77`.
/// Returns the decoded header and the first 12 raw syncframe bytes.
pub fn parse_ac3_syncframe_header(pes_payload: &[u8]) -> Option<(Ac3Header, Vec<u8>)> {
    let start = pes_payload.windows(2).position(|w| w == [0x0B, 0x77])?;
    let frame = &pes_payload[start..];
    if frame.len() < 12 {
        return None;
    }

    let fscod = (frame[4] >> 6) & 0x03;
    let frmsizecod = frame[4] & 0x3F;
    let bsid = (frame[5] >> 3) & 0x1F;
    let bsmod = frame[5] & 0x07;

    // Classic AC-3 uses bsid <= 10 (E-AC-3 uses bsid 16 and has a different BSI layout).
    if bsid > 10 || fscod == 3 || frmsizecod >= 38 {
        return None;
    }

    let sample_rate_hz = match fscod {
        0 => Some(48_000),
        1 => Some(44_100),
        2 => Some(32_000),
        _ => None,
    };
    let bitrate_kbps = AC3_BITRATES_KBPS.get((frmsizecod / 2) as usize).copied();

    // Parse BSI starting at byte 6 per ATSC A/52 Section 5.4.2.
    let mut br = BitReader::new(&frame[6..]);
    let acmod_bits = br.read_bits(3)? as u8;
    let acmod = Ac3AudioCodingMode::from_bits(acmod_bits);

    // cmixlev present if (acmod & 1) != 0 && acmod != 1
    if (acmod_bits & 0x01) != 0 && acmod_bits != 1 {
        br.skip(2)?;
    }
    // surmixlev present if (acmod & 4) != 0
    if (acmod_bits & 0x04) != 0 {
        br.skip(2)?;
    }
    // dsurmod present if acmod == 2 (stereo)
    if acmod_bits == 2 {
        br.skip(2)?;
    }

    let lfeon = br.read_bits(1)? != 0;
    let dialnorm = br.read_bits(5)? as u8;

    let mut dialnorm2 = None;
    // If dual-mono (acmod == 0), walk optional fields to reach dialnorm2 safely.
    if acmod_bits == 0 {
        if let Some(compre) = br.read_bits(1) {
            let ok = if compre != 0 { br.skip(8).is_some() } else { true };
            if ok {
                if let Some(langcode) = br.read_bits(1) {
                    let ok = if langcode != 0 { br.skip(8).is_some() } else { true };
                    if ok {
                        if let Some(audprodie) = br.read_bits(1) {
                            let ok = if audprodie != 0 { br.skip(7).is_some() } else { true };
                            if ok {
                                dialnorm2 = br.read_bits(5).map(|v| v as u8);
                            }
                        }
                    }
                }
            }
        }
    }

    let header = Ac3Header {
        fscod,
        sample_rate_hz,
        frmsizecod,
        bitrate_kbps,
        bsid,
        bsmod,
        acmod,
        lfeon,
        layout: acmod.label(lfeon).to_string(),
        dialnorm,
        dialnorm2,
    };

    Some((header, frame[..12].to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_5_1_and_2_0_syncframes() {
        // 5.1 (acmod=7, cmixlev=0, surmixlev=0, lfeon=1, dialnorm=24 = 0b11000)
        // bits after byte 6: 111 00 00 1 11000 000 = 1110_0001 1100_0000 = 0xE1 0xC0
        let frame_51 = [
            0x0B, 0x77, 0x12, 0x34, // sync + crc1
            0x1C,                   // fscod=0 (48kHz), frmsizecod=28 (384 kbps)
            0x40,                   // bsid=8, bsmod=0
            0xE1, 0xC0, 0x00, 0x00, 0x00, 0x00,
        ];
        let (h, raw) = parse_ac3_syncframe_header(&frame_51).expect("valid 5.1 AC-3");
        assert_eq!(raw.len(), 12);
        assert_eq!(h.sample_rate_hz, Some(48_000));
        assert_eq!(h.bitrate_kbps, Some(384));
        assert_eq!(h.acmod, Ac3AudioCodingMode::Five0);
        assert!(h.lfeon);
        assert_eq!(h.layout, "5.1");
        assert_eq!(h.dialnorm, 24);
        assert_eq!(h.dialnorm2, None);

        // 2.0 (acmod=2, dsurmod=0, lfeon=0, dialnorm=27 = 0b11011, bsmod=2 VI/AD)
        // bits: 010 00 0 11011 00000 = 0100_0011 0110_0000 = 0x43 0x60
        let frame_20 = [
            0x0B, 0x77, 0x00, 0x00,
            0x14, // fscod=0, frmsizecod=20 (192 kbps)
            0x42, // bsid=8, bsmod=2 (VI / Audio Description)
            0x43, 0x60, 0x00, 0x00, 0x00, 0x00,
        ];
        let (h2, _) = parse_ac3_syncframe_header(&frame_20).expect("valid 2.0 AC-3");
        assert_eq!(h2.layout, "2.0");
        assert_eq!(h2.bitrate_kbps, Some(192));
        assert_eq!(h2.dialnorm, 27);
        assert_eq!(h2.bsmod, 2);
        assert_eq!(h2.bsmod_label(), "VI");
        assert!(h2.is_audio_description());
        assert_eq!(h.bsmod_label(), "CM");
        assert!(!h.is_audio_description());
    }
}
