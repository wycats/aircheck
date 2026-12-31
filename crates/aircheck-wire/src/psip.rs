//! ATSC A/65 PSIP table parsers (`STT`, `TVCT`, `MGT`, `EIT`, `ETT`).

use serde::{Deserialize, Serialize};

use crate::psi::{ContentAdvisory, decode_mss_text, parse_content_advisory_descriptor};

/// GPS epoch (`1980-01-06T00:00:00Z`) expressed in Unix seconds.
pub const GPS_EPOCH_UNIX_SECS: i64 = 315_964_800;

/// System Time Table (`PID 0x1FFB`, `table_id 0xCD`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PsipStt {
    pub system_time_gps: u32,
    pub gps_utc_offset: u8,
    pub ds_status: bool,
    pub utc_ms: i64,
}

/// One virtual channel entry inside a `TVCT` (`table_id 0xC8`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TvctChannel {
    pub short_name: String,
    pub major_channel: u16,
    pub minor_channel: u16,
    pub modulation_mode: u8,
    pub program_number: u16,
    pub source_id: u16,
    pub hidden: bool,
}

/// Terrestrial Virtual Channel Table (`PID 0x1FFB`, `table_id 0xC8`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PsipTvct {
    pub transport_stream_id: u16,
    pub version_number: u8,
    pub channels: Vec<TvctChannel>,
}

/// One table mapping inside an `MGT` (`table_id 0xC7`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MgtEntry {
    pub table_type: u16,
    pub pid: u16,
    pub version_number: u8,
    pub number_bytes: u32,
}

/// Master Guide Table (`PID 0x1FFB`, `table_id 0xC7`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PsipMgt {
    pub version_number: u8,
    pub tables: Vec<MgtEntry>,
}

/// One scheduled event inside an `EIT-k` (`table_id 0xCB`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EitEvent {
    pub event_id: u16,
    pub start_time_gps: u32,
    pub length_seconds: u32,
    pub etm_location: u8,
    pub title: Option<String>,
    pub advisories: Vec<ContentAdvisory>,
}

/// Event Information Table (`table_id 0xCB`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PsipEit {
    pub source_id: u16,
    pub version_number: u8,
    pub section_number: u8,
    pub events: Vec<EitEvent>,
}

/// Extended Text Table (`table_id 0xCC`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PsipEtt {
    pub version_number: u8,
    pub etm_id: u32,
    pub source_id: u16,
    pub event_id: Option<u16>,
    pub text: Option<String>,
}

pub fn parse_stt(section: &[u8]) -> Option<PsipStt> {
    if section.len() < 16 || section[0] != 0xCD {
        return None;
    }
    let system_time_gps = u32::from_be_bytes([section[9], section[10], section[11], section[12]]);
    let gps_utc_offset = section[13];
    let ds_status = (section[14] & 0x80) != 0;
    let utc_secs = i64::from(system_time_gps) + GPS_EPOCH_UNIX_SECS - i64::from(gps_utc_offset);
    Some(PsipStt {
        system_time_gps,
        gps_utc_offset,
        ds_status,
        utc_ms: utc_secs * 1000,
    })
}

pub fn parse_tvct(section: &[u8]) -> Option<PsipTvct> {
    if section.len() < 14 || section[0] != 0xC8 {
        return None;
    }
    let section_length = ((u16::from(section[1] & 0x0F) << 8) | u16::from(section[2])) as usize;
    if section.len() < 3 + section_length || section_length < 11 {
        return None;
    }
    let end = 3 + section_length - 4;
    let transport_stream_id = u16::from_be_bytes([section[3], section[4]]);
    let version_number = (section[5] >> 1) & 0x1F;
    let num_channels = section[9] as usize;

    let mut off = 10;
    let mut channels = Vec::with_capacity(num_channels);
    for _ in 0..num_channels {
        if off + 32 > end {
            break;
        }
        let mut units = [0u16; 7];
        for (i, u) in units.iter_mut().enumerate() {
            *u = u16::from_be_bytes([section[off + i * 2], section[off + i * 2 + 1]]);
        }
        let name_len = units.iter().position(|&u| u == 0).unwrap_or(7);
        let short_name = String::from_utf16_lossy(&units[..name_len]);

        let major_channel = (u16::from(section[off + 14] & 0x0F) << 6) | u16::from(section[off + 15] >> 2);
        let minor_channel = (u16::from(section[off + 15] & 0x03) << 8) | u16::from(section[off + 16]);
        let modulation_mode = section[off + 17];
        let program_number = u16::from_be_bytes([section[off + 24], section[off + 25]]);
        let hidden = (section[off + 26] & 0x10) != 0;
        let source_id = u16::from_be_bytes([section[off + 28], section[off + 29]]);
        let desc_len = ((u16::from(section[off + 30] & 0x03) << 8) | u16::from(section[off + 31])) as usize;
        off = (off + 32 + desc_len).min(end);

        channels.push(TvctChannel {
            short_name,
            major_channel,
            minor_channel,
            modulation_mode,
            program_number,
            source_id,
            hidden,
        });
    }

    Some(PsipTvct {
        transport_stream_id,
        version_number,
        channels,
    })
}

pub fn parse_mgt(section: &[u8]) -> Option<PsipMgt> {
    if section.len() < 15 || section[0] != 0xC7 {
        return None;
    }
    let section_length = ((u16::from(section[1] & 0x0F) << 8) | u16::from(section[2])) as usize;
    if section.len() < 3 + section_length || section_length < 12 {
        return None;
    }
    let end = 3 + section_length - 4;
    let version_number = (section[5] >> 1) & 0x1F;
    let tables_defined = u16::from_be_bytes([section[9], section[10]]) as usize;

    let mut off = 11;
    let mut tables = Vec::with_capacity(tables_defined);
    for _ in 0..tables_defined {
        if off + 11 > end {
            break;
        }
        let table_type = u16::from_be_bytes([section[off], section[off + 1]]);
        let pid = (u16::from(section[off + 2] & 0x1F) << 8) | u16::from(section[off + 3]);
        let tbl_version = section[off + 4] & 0x1F;
        let number_bytes = u32::from_be_bytes([
            section[off + 5],
            section[off + 6],
            section[off + 7],
            section[off + 8],
        ]);
        let desc_len = ((u16::from(section[off + 9] & 0x0F) << 8) | u16::from(section[off + 10])) as usize;
        off = (off + 11 + desc_len).min(end);
        tables.push(MgtEntry {
            table_type,
            pid,
            version_number: tbl_version,
            number_bytes,
        });
    }

    Some(PsipMgt {
        version_number,
        tables,
    })
}

pub fn parse_eit(section: &[u8]) -> Option<PsipEit> {
    if section.len() < 14 || section[0] != 0xCB {
        return None;
    }
    let section_length = ((u16::from(section[1] & 0x0F) << 8) | u16::from(section[2])) as usize;
    if section.len() < 3 + section_length || section_length < 11 {
        return None;
    }
    let end = 3 + section_length - 4;
    let source_id = u16::from_be_bytes([section[3], section[4]]);
    let version_number = (section[5] >> 1) & 0x1F;
    let section_number = section[6];
    let num_events = section[9] as usize;

    let mut off = 10;
    let mut events = Vec::with_capacity(num_events);
    for _ in 0..num_events {
        if off + 10 > end {
            break;
        }
        let event_id = (u16::from(section[off] & 0x3F) << 8) | u16::from(section[off + 1]);
        let start_time_gps = u32::from_be_bytes([
            section[off + 2],
            section[off + 3],
            section[off + 4],
            section[off + 5],
        ]);
        let etm_location = (section[off + 6] >> 4) & 0x03;
        let length_seconds = (u32::from(section[off + 6] & 0x0F) << 16)
            | (u32::from(section[off + 7]) << 8)
            | u32::from(section[off + 8]);
        let title_len = section[off + 9] as usize;
        off += 10;
        let title_end = (off + title_len).min(end);
        let title = decode_mss_text(&section[off..title_end]);
        off = title_end;
        if off + 2 > end {
            break;
        }
        let desc_len = ((u16::from(section[off] & 0x0F) << 8) | u16::from(section[off + 1])) as usize;
        off += 2;
        let desc_end = (off + desc_len).min(end);
        let mut advisories = Vec::new();
        let mut dp = off;
        while dp + 2 <= desc_end {
            let tag = section[dp];
            let len = section[dp + 1] as usize;
            let d_end = (dp + 2 + len).min(desc_end);
            if tag == 0x87 {
                advisories.extend(parse_content_advisory_descriptor(&section[dp + 2..d_end]));
            }
            dp = d_end;
        }
        off = desc_end;

        events.push(EitEvent {
            event_id,
            start_time_gps,
            length_seconds,
            etm_location,
            title,
            advisories,
        });
    }

    Some(PsipEit {
        source_id,
        version_number,
        section_number,
        events,
    })
}

pub fn parse_ett(section: &[u8]) -> Option<PsipEtt> {
    if section.len() < 17 || section[0] != 0xCC {
        return None;
    }
    let section_length = ((u16::from(section[1] & 0x0F) << 8) | u16::from(section[2])) as usize;
    if section.len() < 3 + section_length || section_length < 14 {
        return None;
    }
    let end = 3 + section_length - 4;
    let version_number = (section[5] >> 1) & 0x1F;
    let etm_id = u32::from_be_bytes([section[9], section[10], section[11], section[12]]);
    let source_id = ((etm_id >> 16) & 0xFFFF) as u16;
    let event_bits = etm_id & 0xFFFF;
    let event_id = if (event_bits & 0x03) == 0x02 {
        Some(((event_bits >> 2) & 0x3FFF) as u16)
    } else {
        None
    };
    let text = decode_mss_text(&section[13..end]);

    Some(PsipEtt {
        version_number,
        etm_id,
        source_id,
        event_id,
        text,
    })
}
