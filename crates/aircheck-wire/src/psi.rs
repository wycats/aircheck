//! MPEG-2 PSI (`PAT`, `PMT`, ATSC `0x87` Content Advisory) and `SCTE-35` section parsers.

use serde::{Deserialize, Serialize};

/// A single program mapping inside a `PAT` (`table_id 0x00`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatEntry {
    pub program_number: u16,
    pub pmt_pid: u16,
}

/// Decoded Program Association Table (`PID 0x0000`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatTable {
    pub transport_stream_id: u16,
    pub version_number: u8,
    pub entries: Vec<PatEntry>,
}

/// An elementary stream advertised inside a `PMT`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PmtStream {
    pub pid: u16,
    pub stream_type: u8,
    pub language: Option<String>,
    pub registration: Option<String>,
}

/// Decoded ATSC A/65 Content Advisory descriptor (`tag 0x87`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentAdvisory {
    pub rating_region: u8,
    pub dimensions: Vec<(u8, u8)>,
    pub description: Option<String>,
}

/// Decoded Program Map Table (`table_id 0x02`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PmtTable {
    pub program_number: u16,
    pub version_number: u8,
    pub pcr_pid: u16,
    pub registration: Option<String>,
    pub advisories: Vec<ContentAdvisory>,
    pub streams: Vec<PmtStream>,
}

/// Decoded `SCTE-35` (`table_id 0xFC`) splice information section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scte35Info {
    pub protocol_version: u8,
    pub encrypted_packet: bool,
    pub pts_adjustment: u64,
    pub cw_index: u8,
    pub tier: u16,
    pub splice_command_type: u8,
    pub splice_event_id: Option<u32>,
    pub out_of_network: Option<bool>,
}

/// Parses a verified MPEG-2 `PAT` section (`table_id == 0x00`).
pub fn parse_pat(section: &[u8]) -> Option<PatTable> {
    if section.len() < 12 || section[0] != 0x00 {
        return None;
    }
    let section_length = ((u16::from(section[1] & 0x0F) << 8) | u16::from(section[2])) as usize;
    if section.len() < 3 + section_length || section_length < 9 {
        return None;
    }
    let transport_stream_id = u16::from_be_bytes([section[3], section[4]]);
    let version_number = (section[5] >> 1) & 0x1F;

    let mut entries = Vec::new();
    let end = 3 + section_length - 4;
    let mut off = 8;
    while off + 4 <= end {
        let program_number = u16::from_be_bytes([section[off], section[off + 1]]);
        let pmt_pid = (u16::from(section[off + 2] & 0x1F) << 8) | u16::from(section[off + 3]);
        if program_number != 0 {
            entries.push(PatEntry {
                program_number,
                pmt_pid,
            });
        }
        off += 4;
    }

    Some(PatTable {
        transport_stream_id,
        version_number,
        entries,
    })
}

/// Parses ATSC A/65 Content Advisory Descriptor (`tag 0x87`) payload.
pub fn parse_content_advisory_descriptor(data: &[u8]) -> Vec<ContentAdvisory> {
    if data.is_empty() {
        return Vec::new();
    }
    let region_count = (data[0] & 0x3F) as usize;
    let mut off = 1;
    let mut out = Vec::new();
    for _ in 0..region_count {
        if off + 2 > data.len() {
            break;
        }
        let rating_region = data[off];
        let rated_dimensions = data[off + 1] as usize;
        off += 2;
        let mut dimensions = Vec::new();
        for _ in 0..rated_dimensions {
            if off + 2 > data.len() {
                break;
            }
            dimensions.push((data[off], data[off + 1] & 0x0F));
            off += 2;
        }
        if off >= data.len() {
            break;
        }
        let desc_len = data[off] as usize;
        off += 1;
        let desc_end = (off + desc_len).min(data.len());
        let description = decode_mss_text(&data[off..desc_end]);
        off = desc_end;
        out.push(ContentAdvisory {
            rating_region,
            dimensions,
            description,
        });
    }
    out
}

/// Minimal ATSC A/65 Multiple String Structure (MSS) text extractor shared by PSI & PSIP.
pub fn decode_mss_text(data: &[u8]) -> Option<String> {
    if data.is_empty() {
        return None;
    }
    let num_strings = data[0] as usize;
    let mut off = 1;
    let mut first = None;
    for _ in 0..num_strings {
        if off + 4 > data.len() {
            break;
        }
        let _lang = &data[off..off + 3];
        let num_segments = data[off + 3] as usize;
        off += 4;
        let mut s = String::new();
        for _ in 0..num_segments {
            if off + 3 > data.len() {
                break;
            }
            let compression_type = data[off];
            let mode = data[off + 1];
            let num_bytes = data[off + 2] as usize;
            off += 3;
            let end = (off + num_bytes).min(data.len());
            let seg = &data[off..end];
            off = end;
            match (compression_type, mode) {
                (0x00, 0x00) => {
                    for &b in seg {
                        if b != 0 {
                            s.push(char::from(b));
                        }
                    }
                }
                (0x00, 0x3F) => {
                    // UTF-16BE
                    let units: Vec<u16> = seg
                        .chunks_exact(2)
                        .map(|c| u16::from_be_bytes([c[0], c[1]]))
                        .collect();
                    s.push_str(&String::from_utf16_lossy(&units));
                }
                (c, m) => {
                    s.push_str(&format!("[mss:comp={c:#04x},mode={m:#04x},len={num_bytes}]"));
                }
            }
        }
        if first.is_none() && !s.is_empty() {
            first = Some(s);
        }
    }
    first
}

/// Parses a verified MPEG-2 `PMT` section (`table_id == 0x02`).
pub fn parse_pmt(section: &[u8]) -> Option<PmtTable> {
    if section.len() < 16 || section[0] != 0x02 {
        return None;
    }
    let section_length = ((u16::from(section[1] & 0x0F) << 8) | u16::from(section[2])) as usize;
    if section.len() < 3 + section_length || section_length < 13 {
        return None;
    }
    let program_number = u16::from_be_bytes([section[3], section[4]]);
    let version_number = (section[5] >> 1) & 0x1F;
    let pcr_pid = (u16::from(section[8] & 0x1F) << 8) | u16::from(section[9]);
    let prog_info_len = ((u16::from(section[10] & 0x0F) << 8) | u16::from(section[11])) as usize;

    let end = 3 + section_length - 4;
    let prog_desc_end = (12 + prog_info_len).min(end);
    let mut registration = None;
    let mut advisories = Vec::new();
    let mut dp = 12;
    while dp + 2 <= prog_desc_end {
        let tag = section[dp];
        let len = section[dp + 1] as usize;
        let d_end = (dp + 2 + len).min(prog_desc_end);
        let d_val = &section[dp + 2..d_end];
        match tag {
            0x05 if d_val.len() >= 4 => {
                registration = Some(String::from_utf8_lossy(&d_val[..4]).into_owned());
            }
            0x87 => {
                advisories.extend(parse_content_advisory_descriptor(d_val));
            }
            _ => {}
        }
        dp = d_end;
    }

    let mut streams = Vec::new();
    let mut ep = prog_desc_end;
    while ep + 5 <= end {
        let stream_type = section[ep];
        let pid = (u16::from(section[ep + 1] & 0x1F) << 8) | u16::from(section[ep + 2]);
        let es_info_len = ((u16::from(section[ep + 3] & 0x0F) << 8) | u16::from(section[ep + 4])) as usize;
        let es_end = (ep + 5 + es_info_len).min(end);
        let mut lang = None;
        let mut es_reg = None;
        let mut edp = ep + 5;
        while edp + 2 <= es_end {
            let tag = section[edp];
            let len = section[edp + 1] as usize;
            let d_end = (edp + 2 + len).min(es_end);
            let d_val = &section[edp + 2..d_end];
            match tag {
                0x0A if d_val.len() >= 3 => {
                    lang = Some(String::from_utf8_lossy(&d_val[..3]).into_owned());
                }
                0x05 if d_val.len() >= 4 => {
                    es_reg = Some(String::from_utf8_lossy(&d_val[..4]).into_owned());
                }
                _ => {}
            }
            edp = d_end;
        }
        streams.push(PmtStream {
            pid,
            stream_type,
            language: lang,
            registration: es_reg,
        });
        ep = es_end;
    }

    Some(PmtTable {
        program_number,
        version_number,
        pcr_pid,
        registration,
        advisories,
        streams,
    })
}

/// Parses a verified `SCTE-35` (`table_id == 0xFC`) section.
pub fn parse_scte35(section: &[u8]) -> Option<Scte35Info> {
    if section.len() < 18 || section[0] != 0xFC {
        return None;
    }
    let protocol_version = section[3];
    let encrypted_packet = (section[4] & 0x80) != 0;
    let pts_adjustment = (u64::from(section[4] & 0x01) << 32)
        | u64::from(u32::from_be_bytes([section[5], section[6], section[7], section[8]]));
    let cw_index = section[9];
    let tier = (u16::from(section[10]) << 4) | u16::from(section[11] >> 4);
    let _cmd_len = ((u16::from(section[11] & 0x0F) << 8) | u16::from(section[12])) as usize;
    let splice_command_type = section[13];

    let mut splice_event_id = None;
    let mut out_of_network = None;
    // splice_insert (0x05) has 32-bit splice_event_id + cancel/out_of_network flags
    if splice_command_type == 0x05 && section.len() >= 20 {
        splice_event_id = Some(u32::from_be_bytes([
            section[14],
            section[15],
            section[16],
            section[17],
        ]));
        let cancel = (section[18] & 0x80) != 0;
        if !cancel && section.len() >= 21 {
            out_of_network = Some((section[19] & 0x80) != 0);
        }
    }

    Some(Scte35Info {
        protocol_version,
        encrypted_packet,
        pts_adjustment,
        cw_index,
        tier,
        splice_command_type,
        splice_event_id,
        out_of_network,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crc::mpeg2_crc32;

    #[test]
    fn parses_pmt_with_atsc_content_advisory_0x87() {
        // Minimal 0x87 descriptor: 1 region (1=US), 1 dim (0,3), MSS "TV-G"
        let mss = [0x01, b'e', b'n', b'g', 0x01, 0x00, 0x00, 0x04, b'T', b'V', b'-', b'G'];
        let mut desc87 = vec![0x87, (1 + 2 + 2 + 1 + mss.len()) as u8, 0x41, 0x01, 0x01, 0x00, 0x03, mss.len() as u8];
        desc87.extend_from_slice(&mss);
        let desc05 = [0x05, 0x04, b'G', b'A', b'9', b'4'];

        let mut prog_descs = Vec::new();
        prog_descs.extend_from_slice(&desc05);
        prog_descs.extend_from_slice(&desc87);

        let es_video = [0x02, 0xE0, 0x31, 0xF0, 0x00];
        let es_audio = [0x81, 0xE0, 0x34, 0xF0, 0x06, 0x0A, 0x04, b'e', b'n', b'g', 0x00];

        let sec_len = 9 + prog_descs.len() + es_video.len() + es_audio.len() + 4;
        let mut sec = vec![
            0x02,
            0xB0 | ((sec_len >> 8) as u8 & 0x0F),
            (sec_len & 0xFF) as u8,
            0x00, 0x03, // prog=3
            0xC1, 0x00, 0x00,
            0xE0, 0x31, // pcr_pid=0x31
            0xF0 | ((prog_descs.len() >> 8) as u8 & 0x0F),
            (prog_descs.len() & 0xFF) as u8,
        ];
        sec.extend_from_slice(&prog_descs);
        sec.extend_from_slice(&es_video);
        sec.extend_from_slice(&es_audio);
        let crc = mpeg2_crc32(&sec);
        sec.extend_from_slice(&crc.to_be_bytes());

        let pmt = parse_pmt(&sec).expect("valid PMT");
        assert_eq!(pmt.program_number, 3);
        assert_eq!(pmt.registration.as_deref(), Some("GA94"));
        assert_eq!(pmt.advisories.len(), 1);
        assert_eq!(pmt.advisories[0].description.as_deref(), Some("TV-G"));
        assert_eq!(pmt.streams.len(), 2);
        assert_eq!(pmt.streams[0].pid, 0x31);
        assert_eq!(pmt.streams[1].language.as_deref(), Some("eng"));
    }
}
