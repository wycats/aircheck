//! MPEG-2 Transport Stream (188-byte packet) demuxer, PSI/PSIP section reassembler,
//! and PES payload assembler.

use std::collections::{HashMap, HashSet};

use crate::ac3::{Ac3Header, parse_ac3_syncframe_header};
use crate::captions::{Cea608Decoder, Cea708Decoder, XdsDecoder};
use crate::crc::verify_mpeg2_section_crc;
use crate::mpeg2::{AfdPayload, Mpeg2VideoScanner, OrderedPicture};
use crate::psi::{parse_pat, parse_pmt, parse_scte35};
use crate::psip::{parse_eit, parse_ett, parse_mgt, parse_stt, parse_tvct};
use crate::{DiscontinuityKind, RawBytes, StreamTime, WireEvent, WireRecord};

pub const TS_PACKET_SIZE: usize = 188;
pub const PID_PAT: u16 = 0x0000;
pub const PID_PSIP_BASE: u16 = 0x1FFB;
pub const PID_NULL: u16 = 0x1FFF;

#[derive(Debug, Default)]
struct SectionAssembler {
    buf: Vec<u8>,
    expected_len: Option<usize>,
}

impl SectionAssembler {
    fn reset(&mut self) {
        self.buf.clear();
        self.expected_len = None;
    }

    fn push(&mut self, pusi: bool, payload: &[u8], out: &mut Vec<Vec<u8>>) {
        let mut slice = payload;
        if pusi {
            if slice.is_empty() {
                return;
            }
            let ptr = slice[0] as usize;
            slice = &slice[1..];
            if ptr > slice.len() {
                self.reset();
                return;
            }
            if self.expected_len.is_some() && ptr > 0 {
                self.buf.extend_from_slice(&slice[..ptr]);
                self.try_emit(out);
            }
            self.reset();
            slice = &slice[ptr..];

            while slice.len() >= 3 && slice[0] != 0xFF {
                let sec_len = ((u16::from(slice[1] & 0x0F) << 8) | u16::from(slice[2])) as usize;
                let total = 3 + sec_len;
                if total > 4099 {
                    self.reset();
                    return;
                }
                if slice.len() >= total {
                    out.push(slice[..total].to_vec());
                    slice = &slice[total..];
                } else {
                    self.buf.extend_from_slice(slice);
                    self.expected_len = Some(total);
                    return;
                }
            }
        } else if self.expected_len.is_some() {
            self.buf.extend_from_slice(slice);
            self.try_emit(out);
        }
    }

    fn try_emit(&mut self, out: &mut Vec<Vec<u8>>) {
        if let Some(total) = self.expected_len {
            if self.buf.len() >= total {
                out.push(self.buf[..total].to_vec());
                self.reset();
            }
        }
    }
}

#[derive(Debug, Default)]
struct VideoPidState {
    program: u16,
    scanner: Mpeg2VideoScanner,
    cea608: Cea608Decoder,
    xds: XdsDecoder,
    cea708: Cea708Decoder,
    last_afd: Option<AfdPayload>,
    last_xds_raw: HashMap<(u8, u8), Vec<u8>>,
    xds_valid_seen: u64,
}

#[derive(Debug, Default)]
struct AudioPidState {
    program: u16,
    pes_buf: Vec<u8>,
    parsed_current_pes: bool,
    last_header: Option<Ac3Header>,
}

/// Sans-I/O ATSC 1.0 MPEG-TS demuxer turning raw packet chunks into typed + raw `WireRecord`s.
pub struct WireDemuxer {
    synced: bool,
    ts_carry: Vec<u8>,
    byte_offset: u64,
    packets_seen: u64,

    // Per-PID continuity tracking
    last_cc: HashMap<u16, u8>,
    // Latest per-program PCR and PTS
    program_pcr: HashMap<u16, u64>,
    program_pts: HashMap<u16, u64>,
    latest_stt_utc_ms: Option<i64>,

    // Discovered PID roles
    pmt_pids: HashMap<u16, u16>,     // pmt_pid -> program_number
    pcr_to_prog: HashMap<u16, u16>,  // pcr_pid -> program_number
    eit_pids: HashSet<u16>,
    ett_pids: HashSet<u16>,
    scte35_pids: HashMap<u16, u16>,  // scte35_pid -> program_number

    // Section assemblers and last-seen raw deduplication
    section_assemblers: HashMap<u16, SectionAssembler>,
    last_pat_raw: Option<Vec<u8>>,
    last_pmt_raw: HashMap<u16, Vec<u8>>,
    last_tvct_raw: Option<Vec<u8>>,
    last_mgt_raw: Option<Vec<u8>>,
    last_eit_raw: HashMap<(u16, u16, u8), Vec<u8>>,
    last_ett_raw: HashMap<u32, Vec<u8>>,
    last_stt_emitted_utc_ms: Option<i64>,
    stt_anchor_interval_ms: i64,

    // Elementary stream states
    video_pids: HashMap<u16, VideoPidState>,
    audio_pids: HashMap<u16, AudioPidState>,

    // Observation metadata
    saw_psip: bool,
}

impl Default for WireDemuxer {
    fn default() -> Self {
        Self::new()
    }
}

impl WireDemuxer {
    pub fn new() -> Self {
        Self {
            synced: false,
            ts_carry: Vec::new(),
            byte_offset: 0,
            packets_seen: 0,
            last_cc: HashMap::new(),
            program_pcr: HashMap::new(),
            program_pts: HashMap::new(),
            latest_stt_utc_ms: None,
            pmt_pids: HashMap::new(),
            pcr_to_prog: HashMap::new(),
            eit_pids: HashSet::new(),
            ett_pids: HashSet::new(),
            scte35_pids: HashMap::new(),
            section_assemblers: HashMap::new(),
            last_pat_raw: None,
            last_pmt_raw: HashMap::new(),
            last_tvct_raw: None,
            last_mgt_raw: None,
            last_eit_raw: HashMap::new(),
            last_ett_raw: HashMap::new(),
            last_stt_emitted_utc_ms: None,
            stt_anchor_interval_ms: 60_000,
            video_pids: HashMap::new(),
            audio_pids: HashMap::new(),
            saw_psip: false,
        }
    }

    pub fn packets_seen(&self) -> u64 {
        self.packets_seen
    }

    pub fn byte_offset(&self) -> u64 {
        self.byte_offset
    }

    pub fn saw_psip(&self) -> bool {
        self.saw_psip
    }

    pub fn program_count(&self) -> usize {
        self.pmt_pids.len()
    }

    /// Returns `(program_number, valid_xds_packet_count)` across all observed video PIDs,
    /// counting every valid XDS packet seen on the wire (before state-change deduplication)
    /// so callers can detect genuine XDS stream silence vs. unchanged ratings.
    pub fn xds_valid_counts(&self) -> Vec<(u16, u64)> {
        self.video_pids
            .values()
            .filter(|v| v.xds_valid_seen > 0)
            .map(|v| (v.program, v.xds_valid_seen))
            .collect()
    }

    /// Feeds an arbitrary chunk of MPEG-TS bytes and appends resulting events to `out`.
    pub fn push_bytes(&mut self, data: &[u8], out: &mut Vec<WireRecord>) {
        self.ts_carry.extend_from_slice(data);

        if !self.synced {
            if let Some(pos) = find_ts_sync(&self.ts_carry) {
                self.ts_carry.drain(..pos);
                self.byte_offset += pos as u64;
                self.synced = true;
            } else {
                // Keep trailing bytes in case sync starts near the end
                let keep = self.ts_carry.len().min(TS_PACKET_SIZE * 3);
                let drop_len = self.ts_carry.len() - keep;
                self.ts_carry.drain(..drop_len);
                self.byte_offset += drop_len as u64;
                return;
            }
        }

        let mut consumed = 0;
        while consumed + TS_PACKET_SIZE <= self.ts_carry.len() {
            let pkt = &self.ts_carry[consumed..consumed + TS_PACKET_SIZE];
            if pkt[0] != 0x47 {
                // Lost sync: re-sync inside remaining buffer
                if let Some(rel) = find_ts_sync(&self.ts_carry[consumed..]) {
                    consumed += rel;
                    self.byte_offset += rel as u64;
                    continue;
                } else {
                    self.synced = false;
                    break;
                }
            }
            let pkt_copy: [u8; TS_PACKET_SIZE] = pkt.try_into().unwrap();
            self.process_packet(&pkt_copy, out);
            consumed += TS_PACKET_SIZE;
            self.byte_offset += TS_PACKET_SIZE as u64;
        }
        if consumed > 0 {
            self.ts_carry.drain(..consumed);
        }
    }

    /// Flushes all buffered GOPs at end-of-stream.
    pub fn finish(&mut self, out: &mut Vec<WireRecord>) {
        let pids: Vec<u16> = self.video_pids.keys().copied().collect();
        for pid in pids {
            let mut pics = Vec::new();
            if let Some(vs) = self.video_pids.get_mut(&pid) {
                vs.scanner.flush_eof(&mut pics);
            }
            self.emit_ordered_pictures(pid, pics, out);
        }
    }

    fn process_packet(&mut self, pkt: &[u8; TS_PACKET_SIZE], out: &mut Vec<WireRecord>) {
        self.packets_seen += 1;
        let tei = (pkt[1] & 0x80) != 0;
        let pusi = (pkt[1] & 0x40) != 0;
        let pid = (u16::from(pkt[1] & 0x1F) << 8) | u16::from(pkt[2]);
        if pid == PID_NULL {
            return;
        }

        let afc = (pkt[3] >> 4) & 0x03;
        let cc = pkt[3] & 0x0F;
        let has_adaptation = (afc & 0x02) != 0;
        let has_payload = (afc & 0x01) != 0;

        if tei {
            self.reset_pid_on_discontinuity(pid);
            out.push(self.make_record(
                None,
                Some(pid),
                WireEvent::Discontinuity {
                    kind: DiscontinuityKind::TransportError,
                    expected: None,
                    observed: None,
                    detail: "transport_error_indicator set".to_string(),
                },
            ));
            return;
        }

        // Adaptation field: check discontinuity_indicator and extract PCR
        let mut payload_off = 4usize;
        let mut af_discontinuity = false;
        if has_adaptation {
            let af_len = pkt[4] as usize;
            payload_off = 5 + af_len;
            if af_len >= 1 && payload_off <= TS_PACKET_SIZE {
                let flags = pkt[5];
                af_discontinuity = (flags & 0x80) != 0;
                if (flags & 0x10) != 0 && af_len >= 7 {
                    let pcr_base = (u64::from(pkt[6]) << 25)
                        | (u64::from(pkt[7]) << 17)
                        | (u64::from(pkt[8]) << 9)
                        | (u64::from(pkt[9]) << 1)
                        | u64::from(pkt[10] >> 7);
                    if let Some(&prog) = self.pcr_to_prog.get(&pid) {
                        self.program_pcr.insert(prog, pcr_base);
                    }
                }
            }
        }

        // Continuity counter check (only on payload-bearing packets)
        if has_payload {
            if let Some(&prev) = self.last_cc.get(&pid) {
                if !af_discontinuity {
                    let expected = (prev + 1) & 0x0F;
                    if cc == prev {
                        // Duplicate packet: skip payload without raising discontinuity
                        return;
                    }
                    if cc != expected {
                        self.reset_pid_on_discontinuity(pid);
                        out.push(self.make_record(
                            self.program_for_pid(pid),
                            Some(pid),
                            WireEvent::Discontinuity {
                                kind: DiscontinuityKind::ContinuityGap,
                                expected: Some(expected),
                                observed: Some(cc),
                                detail: format!("CC jumped from {prev} to {cc}"),
                            },
                        ));
                    }
                }
            }
            self.last_cc.insert(pid, cc);
        }

        if !has_payload || payload_off >= TS_PACKET_SIZE {
            return;
        }
        let payload = &pkt[payload_off..TS_PACKET_SIZE];

        // Dispatch by PID role
        if pid == PID_PAT
            || pid == PID_PSIP_BASE
            || self.pmt_pids.contains_key(&pid)
            || self.eit_pids.contains(&pid)
            || self.ett_pids.contains(&pid)
            || self.scte35_pids.contains_key(&pid)
        {
            let mut sections = Vec::new();
            self.section_assemblers
                .entry(pid)
                .or_default()
                .push(pusi, payload, &mut sections);
            for sec in sections {
                self.handle_section(pid, sec, out);
            }
            return;
        }

        if self.video_pids.contains_key(&pid) {
            self.handle_video_payload(pid, pusi, payload, out);
            return;
        }

        if self.audio_pids.contains_key(&pid) {
            self.handle_audio_payload(pid, pusi, payload, out);
        }
    }

    fn handle_section(&mut self, pid: u16, section: Vec<u8>, out: &mut Vec<WireRecord>) {
        if !verify_mpeg2_section_crc(&section) {
            out.push(self.make_record(
                self.program_for_pid(pid),
                Some(pid),
                WireEvent::Discontinuity {
                    kind: DiscontinuityKind::SectionCrcError,
                    expected: None,
                    observed: section.first().copied(),
                    detail: format!("CRC-32 failed on PID {pid:#06x}"),
                },
            ));
            return;
        }

        let table_id = section[0];
        if pid == PID_PAT && table_id == 0x00 {
            if self.last_pat_raw.as_deref() == Some(section.as_slice()) {
                return;
            }
            if let Some(pat) = parse_pat(&section) {
                for entry in &pat.entries {
                    self.pmt_pids.insert(entry.pmt_pid, entry.program_number);
                }
                self.last_pat_raw = Some(section.clone());
                out.push(self.make_record(
                    None,
                    Some(pid),
                    WireEvent::PatChanged {
                        table: pat,
                        raw: RawBytes(section),
                    },
                ));
            }
        } else if let Some(&prog) = self.pmt_pids.get(&pid) {
            if table_id == 0x02 {
                if self.last_pmt_raw.get(&prog).map(|v| v.as_slice()) == Some(section.as_slice()) {
                    return;
                }
                if let Some(pmt) = parse_pmt(&section) {
                    self.pcr_to_prog.insert(pmt.pcr_pid, pmt.program_number);
                    for s in &pmt.streams {
                        match s.stream_type {
                            0x02 => {
                                self.video_pids.entry(s.pid).or_insert_with(|| VideoPidState {
                                    program: pmt.program_number,
                                    ..Default::default()
                                });
                            }
                            0x81 => {
                                self.audio_pids.entry(s.pid).or_insert_with(|| AudioPidState {
                                    program: pmt.program_number,
                                    ..Default::default()
                                });
                            }
                            0x86 => {
                                self.scte35_pids.insert(s.pid, pmt.program_number);
                            }
                            _ => {}
                        }
                    }
                    self.last_pmt_raw.insert(prog, section.clone());
                    out.push(self.make_record(
                        Some(prog),
                        Some(pid),
                        WireEvent::PmtChanged {
                            table: pmt,
                            raw: RawBytes(section),
                        },
                    ));
                }
            }
        } else if pid == PID_PSIP_BASE {
            self.saw_psip = true;
            match table_id {
                0xCD => {
                    if let Some(stt) = parse_stt(&section) {
                        let prev_utc = self.latest_stt_utc_ms;
                        self.latest_stt_utc_ms = Some(stt.utc_ms);
                        let should_emit = match self.last_stt_emitted_utc_ms {
                            None => true,
                            Some(last) => {
                                (stt.utc_ms - last).abs() >= self.stt_anchor_interval_ms
                                    || prev_utc.is_some_and(|p| (stt.utc_ms - p).abs() > 5_000)
                            }
                        };
                        if should_emit {
                            self.last_stt_emitted_utc_ms = Some(stt.utc_ms);
                            out.push(self.make_record(
                                None,
                                Some(pid),
                                WireEvent::PsipStt {
                                    table: stt,
                                    raw: RawBytes(section),
                                },
                            ));
                        }
                    }
                }
                0xC8 => {
                    if self.last_tvct_raw.as_deref() == Some(section.as_slice()) {
                        return;
                    }
                    if let Some(tvct) = parse_tvct(&section) {
                        self.last_tvct_raw = Some(section.clone());
                        out.push(self.make_record(
                            None,
                            Some(pid),
                            WireEvent::PsipTvctChanged {
                                table: tvct,
                                raw: RawBytes(section),
                            },
                        ));
                    }
                }
                0xC7 => {
                    if self.last_mgt_raw.as_deref() == Some(section.as_slice()) {
                        return;
                    }
                    if let Some(mgt) = parse_mgt(&section) {
                        for t in &mgt.tables {
                            if (0x0100..=0x017F).contains(&t.table_type) {
                                self.eit_pids.insert(t.pid);
                            } else if t.table_type == 0x0004 || (0x0200..=0x027F).contains(&t.table_type) {
                                self.ett_pids.insert(t.pid);
                            }
                        }
                        self.last_mgt_raw = Some(section.clone());
                        out.push(self.make_record(
                            None,
                            Some(pid),
                            WireEvent::PsipMgtChanged {
                                table: mgt,
                                raw: RawBytes(section),
                            },
                        ));
                    }
                }
                _ => {}
            }
        } else if self.eit_pids.contains(&pid) && table_id == 0xCB {
            if let Some(eit) = parse_eit(&section) {
                // ATSC A/65 separates EIT-0, EIT-1, EIT-2, ... by PID while reusing table_id 0xCB,
                // source_id, and section_number, so the dedup key MUST include `pid`.
                let key = (pid, eit.source_id, eit.section_number);
                if self.last_eit_raw.get(&key).map(|v| v.as_slice()) == Some(section.as_slice()) {
                    return;
                }
                self.last_eit_raw.insert(key, section.clone());
                out.push(self.make_record(
                    None,
                    Some(pid),
                    WireEvent::PsipEitChanged {
                        table: eit,
                        raw: RawBytes(section),
                    },
                ));
            }
        } else if self.ett_pids.contains(&pid) && table_id == 0xCC {
            if let Some(ett) = parse_ett(&section) {
                if self.last_ett_raw.get(&ett.etm_id).map(|v| v.as_slice()) == Some(section.as_slice()) {
                    return;
                }
                self.last_ett_raw.insert(ett.etm_id, section.clone());
                out.push(self.make_record(
                    None,
                    Some(pid),
                    WireEvent::PsipEttChanged {
                        table: ett,
                        raw: RawBytes(section),
                    },
                ));
            }
        } else if let Some(&prog) = self.scte35_pids.get(&pid) {
            if table_id == 0xFC {
                if let Some(info) = parse_scte35(&section) {
                    out.push(self.make_record(
                        Some(prog),
                        Some(pid),
                        WireEvent::Scte35Section {
                            info,
                            raw: RawBytes(section),
                        },
                    ));
                }
            }
        }
    }

    fn handle_video_payload(&mut self, pid: u16, pusi: bool, payload: &[u8], out: &mut Vec<WireRecord>) {
        let mut pts_90khz = None;
        let es_data = if pusi {
            if let Some((pts, body)) = strip_pes_header(payload) {
                pts_90khz = pts;
                body
            } else {
                payload
            }
        } else {
            payload
        };

        let (prog, overflowed, pics) = {
            let Some(vs) = self.video_pids.get_mut(&pid) else {
                return;
            };
            let prog = vs.program;
            if let Some(p) = pts_90khz {
                self.program_pts.insert(prog, p);
            }
            let mut pics = Vec::new();
            let overflowed = vs.scanner.push(es_data, pts_90khz, self.byte_offset, &mut pics);
            (prog, overflowed, pics)
        };

        if overflowed {
            out.push(self.make_record(
                Some(prog),
                Some(pid),
                WireEvent::Discontinuity {
                    kind: DiscontinuityKind::GopBufferOverflow,
                    expected: None,
                    observed: None,
                    detail: "GOP reorder buffer hit 64-picture safety cap".to_string(),
                },
            ));
        }
        self.emit_ordered_pictures(pid, pics, out);
    }

    fn emit_ordered_pictures(&mut self, pid: u16, pics: Vec<OrderedPicture>, out: &mut Vec<WireRecord>) {
        for pic in pics {
            let Some(vs) = self.video_pids.get_mut(&pid) else {
                return;
            };
            let prog = vs.program;

            // 1. DTG1 AFD change detection (compare semantic flag/code, ignoring zero stuffing)
            let mut emitted_afd = None;
            if let Some(afd) = pic.afd {
                let changed = match &vs.last_afd {
                    Some(prev) => {
                        prev.active_format_flag != afd.active_format_flag
                            || prev.active_format != afd.active_format
                    }
                    None => true,
                };
                if changed {
                    vs.last_afd = Some(afd.clone());
                    emitted_afd = Some(afd);
                }
            }

            // 2. EIA-608 Field 1, Field 2 XDS, and CEA-708 DTVCC
            let mut f1_pairs = Vec::new();
            let mut xds_events = Vec::new();
            let mut c708_events = Vec::new();
            let mut c708_gaps = Vec::new();

            for t in &pic.cc_triplets {
                match t.cc_type {
                    0 => f1_pairs.push((t.data1, t.data2)),
                    1 => {
                        if let Some(pkt) = vs.xds.push_pair(t.data1, t.data2) {
                            if pkt.checksum_valid {
                                vs.xds_valid_seen += 1;
                            }
                            let key = (pkt.class, pkt.packet_type);
                            let changed = !pkt.checksum_valid
                                || vs.last_xds_raw.get(&key).map(|v| v.as_slice()) != Some(pkt.raw.as_slice());
                            if changed {
                                if pkt.checksum_valid {
                                    vs.last_xds_raw.insert(key, pkt.raw.clone());
                                }
                                xds_events.push(pkt);
                            }
                        }
                    }
                    2 | 3 => {
                        let step = vs.cea708.push_triplet(t.cc_type, t.data1, t.data2);
                        if let Some((exp, obs)) = step.sequence_gap {
                            c708_gaps.push((exp, obs));
                        }
                        if let Some(pkt) = step.packet {
                            c708_events.push(pkt);
                        }
                    }
                    _ => {}
                }
            }

            let c608_frame = if !f1_pairs.is_empty() {
                vs.cea608.decode_picture(&f1_pairs)
            } else {
                None
            };

            let st = StreamTime {
                pcr_90khz: self.program_pcr.get(&prog).copied(),
                pts_90khz: pic.pts_90khz.or_else(|| self.program_pts.get(&prog).copied()),
            };
            let stt = self.latest_stt_utc_ms;

            if let Some(afd) = emitted_afd {
                out.push(WireRecord {
                    byte_offset: pic.byte_offset,
                    stream_time: st,
                    stt_utc_ms: stt,
                    program: Some(prog),
                    pid: Some(pid),
                    event: WireEvent::AfdChanged {
                        active_format_flag: afd.active_format_flag,
                        active_format: afd.active_format,
                        raw: RawBytes(afd.raw),
                    },
                });
            }

            for pkt in xds_events {
                out.push(WireRecord {
                    byte_offset: pic.byte_offset,
                    stream_time: st,
                    stt_utc_ms: stt,
                    program: Some(prog),
                    pid: Some(pid),
                    event: WireEvent::XdsPacket(pkt),
                });
            }

            if let Some(frame) = c608_frame {
                out.push(WireRecord {
                    byte_offset: pic.byte_offset,
                    stream_time: st,
                    stt_utc_ms: stt,
                    program: Some(prog),
                    pid: Some(pid),
                    event: WireEvent::Cea608Frame(frame),
                });
            }

            for (exp, obs) in c708_gaps {
                out.push(WireRecord {
                    byte_offset: pic.byte_offset,
                    stream_time: st,
                    stt_utc_ms: stt,
                    program: Some(prog),
                    pid: Some(pid),
                    event: WireEvent::Discontinuity {
                        kind: DiscontinuityKind::Cea708SequenceGap,
                        expected: Some(exp),
                        observed: Some(obs),
                        detail: format!("DTVCC sequence jumped from {exp} to {obs}"),
                    },
                });
            }

            for pkt in c708_events {
                out.push(WireRecord {
                    byte_offset: pic.byte_offset,
                    stream_time: st,
                    stt_utc_ms: stt,
                    program: Some(prog),
                    pid: Some(pid),
                    event: WireEvent::Cea708Packet(pkt),
                });
            }
        }
    }

    fn handle_audio_payload(&mut self, pid: u16, pusi: bool, payload: &[u8], out: &mut Vec<WireRecord>) {
        let (prog, emitted) = {
            let Some(audio) = self.audio_pids.get_mut(&pid) else {
                return;
            };
            let prog = audio.program;

            if pusi {
                audio.pes_buf.clear();
                audio.parsed_current_pes = false;
                let Some((pts, body)) = strip_pes_header(payload) else {
                    audio.parsed_current_pes = true;
                    return;
                };
                if let Some(p) = pts {
                    self.program_pts.insert(prog, p);
                }
                let take = body.len().min(32);
                audio.pes_buf.extend_from_slice(&body[..take]);
            } else {
                if audio.parsed_current_pes {
                    return;
                }
                if audio.pes_buf.len() < 32 {
                    let take = (32 - audio.pes_buf.len()).min(payload.len());
                    audio.pes_buf.extend_from_slice(&payload[..take]);
                }
            }

            let emitted = if audio.pes_buf.len() >= 12 {
                audio.parsed_current_pes = true;
                if let Some((header, raw)) = parse_ac3_syncframe_header(&audio.pes_buf) {
                    if audio.last_header.as_ref() != Some(&header) {
                        audio.last_header = Some(header.clone());
                        Some((header, raw))
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            };
            (prog, emitted)
        };

        if let Some((header, raw)) = emitted {
            out.push(self.make_record(
                Some(prog),
                Some(pid),
                WireEvent::Ac3HeaderChanged {
                    header,
                    raw: RawBytes(raw),
                },
            ));
        }
    }

    fn reset_pid_on_discontinuity(&mut self, pid: u16) {
        if let Some(sa) = self.section_assemblers.get_mut(&pid) {
            sa.reset();
        }
        if let Some(vs) = self.video_pids.get_mut(&pid) {
            vs.scanner.reset_on_discontinuity();
            vs.cea608.reset();
            vs.xds.reset();
            vs.cea708.reset();
        }
    }

    fn program_for_pid(&self, pid: u16) -> Option<u16> {
        self.pmt_pids
            .get(&pid)
            .or_else(|| self.scte35_pids.get(&pid))
            .copied()
            .or_else(|| self.video_pids.get(&pid).map(|v| v.program))
            .or_else(|| self.audio_pids.get(&pid).map(|a| a.program))
    }

    fn make_record(&self, program: Option<u16>, pid: Option<u16>, event: WireEvent) -> WireRecord {
        let stream_time = program
            .map(|p| StreamTime {
                pcr_90khz: self.program_pcr.get(&p).copied(),
                pts_90khz: self.program_pts.get(&p).copied(),
            })
            .unwrap_or_default();
        WireRecord {
            byte_offset: self.byte_offset,
            stream_time,
            stt_utc_ms: self.latest_stt_utc_ms,
            program,
            pid,
            event,
        }
    }
}

fn find_ts_sync(buf: &[u8]) -> Option<usize> {
    if buf.len() < TS_PACKET_SIZE * 2 + 1 {
        return buf.iter().position(|&b| b == 0x47);
    }
    for i in 0..=buf.len().saturating_sub(TS_PACKET_SIZE * 2 + 1) {
        if buf[i] == 0x47 && buf[i + TS_PACKET_SIZE] == 0x47 && buf[i + TS_PACKET_SIZE * 2] == 0x47 {
            return Some(i);
        }
    }
    None
}

/// Strips an MPEG-2 PES header (`00 00 01 <stream_id>`) and extracts the 33-bit PTS if present.
fn strip_pes_header(payload: &[u8]) -> Option<(Option<u64>, &[u8])> {
    if payload.len() < 9 || payload[0] != 0x00 || payload[1] != 0x00 || payload[2] != 0x01 {
        return None;
    }
    let flags2 = payload[7];
    let hdr_len = payload[8] as usize;
    let body_start = 9 + hdr_len;
    if body_start > payload.len() {
        return None;
    }
    let pts = if (flags2 & 0x80) != 0 && hdr_len >= 5 && payload.len() >= 14 {
        let p = &payload[9..14];
        let val = (u64::from(p[0] & 0x0E) << 29)
            | (u64::from(p[1]) << 22)
            | (u64::from(p[2] & 0xFE) << 14)
            | (u64::from(p[3]) << 7)
            | u64::from(p[4] >> 1);
        Some(val)
    } else {
        None
    };
    Some((pts, &payload[body_start..]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crc::mpeg2_crc32;

    fn ts_packet(pid: u16, pusi: bool, cc: u8, payload: &[u8]) -> [u8; TS_PACKET_SIZE] {
        let mut pkt = [0xFFu8; TS_PACKET_SIZE];
        pkt[0] = 0x47;
        pkt[1] = (if pusi { 0x40 } else { 0 }) | ((pid >> 8) as u8 & 0x1F);
        pkt[2] = (pid & 0xFF) as u8;
        pkt[3] = 0x10 | (cc & 0x0F);
        let take = payload.len().min(TS_PACKET_SIZE - 4);
        pkt[4..4 + take].copy_from_slice(&payload[..take]);
        pkt
    }

    fn section_packet(pid: u16, cc: u8, mut sec: Vec<u8>) -> [u8; TS_PACKET_SIZE] {
        let crc = mpeg2_crc32(&sec);
        sec.extend_from_slice(&crc.to_be_bytes());
        let mut payload = Vec::with_capacity(1 + sec.len());
        payload.push(0x00); // pointer_field
        payload.extend_from_slice(&sec);
        ts_packet(pid, true, cc, &payload)
    }

    #[test]
    fn ac3_deduplicates_across_per_frame_crc_and_drc_bytes() {
        let mut demux = WireDemuxer::new();
        let mut out = Vec::new();

        // PAT: prog 3 -> PMT PID 0x0030
        let pat = vec![0x00, 0xB0, 0x0D, 0x00, 0x01, 0xC1, 0x00, 0x00, 0x00, 0x03, 0xE0, 0x30];
        // PMT: prog 3, PCR 0x0031, AC-3 audio PID 0x0034 (stream_type 0x81)
        let pmt = vec![
            0x02, 0xB0, 0x12, 0x00, 0x03, 0xC1, 0x00, 0x00, 0xE0, 0x31, 0xF0, 0x00,
            0x81, 0xE0, 0x34, 0xF0, 0x00,
        ];
        // PES header (stream_id=0xBD, no PTS, hdr_len=0) + 5.1 384kbps dialnorm=24 syncframe
        let mut pes1 = vec![0x00, 0x00, 0x01, 0xBD, 0x00, 0x00, 0x80, 0x00, 0x00];
        pes1.extend_from_slice(&[0x0B, 0x77, 0x11, 0x22, 0x1C, 0x40, 0xE1, 0xC0, 0xAA, 0xBB, 0xCC, 0xDD]);
        // Second AC-3 frame: same header metadata, DIFFERENT crc1 & bytes 8..12 (DRC/audio samples)
        let mut pes2 = vec![0x00, 0x00, 0x01, 0xBD, 0x00, 0x00, 0x80, 0x00, 0x00];
        pes2.extend_from_slice(&[0x0B, 0x77, 0x99, 0x88, 0x1C, 0x40, 0xE1, 0xC0, 0x12, 0x34, 0x56, 0x78]);
        // Third AC-3 frame: genuine layout switch to 2.0 192kbps dialnorm=27
        let mut pes3 = vec![0x00, 0x00, 0x01, 0xBD, 0x00, 0x00, 0x80, 0x00, 0x00];
        pes3.extend_from_slice(&[0x0B, 0x77, 0x00, 0x00, 0x14, 0x40, 0x43, 0x60, 0x00, 0x00, 0x00, 0x00]);

        let mut bytes = Vec::new();
        bytes.extend_from_slice(&section_packet(PID_PAT, 0, pat));
        bytes.extend_from_slice(&section_packet(0x0030, 0, pmt));
        bytes.extend_from_slice(&ts_packet(0x0034, true, 0, &pes1));
        bytes.extend_from_slice(&ts_packet(0x0034, true, 1, &pes2));
        bytes.extend_from_slice(&ts_packet(0x0034, true, 2, &pes3));

        demux.push_bytes(&bytes, &mut out);
        let ac3_events: Vec<_> = out
            .iter()
            .filter_map(|r| match &r.event {
                WireEvent::Ac3HeaderChanged { header, .. } => Some((header.layout.as_str(), header.dialnorm)),
                _ => None,
            })
            .collect();
        assert_eq!(ac3_events, vec![("5.1", 24), ("2.0", 27)]);
    }

    #[test]
    fn psip_eit_deduplicates_per_pid() {
        let mut demux = WireDemuxer::new();
        let mut out = Vec::new();

        // MGT registering EIT-0 (0x0100 -> PID 0x1D00) and EIT-1 (0x0101 -> PID 0x1D01)
        // Total = 35 bytes + 4 CRC = 39 -> section_length = 36 (0x24)
        let mgt = vec![
            0xC7, 0xF0, 0x24, 0x00, 0x00, 0xC1, 0x00, 0x00, 0x00, 0x00, 0x02,
            0x01, 0x00, 0xFD, 0x00, 0xE1, 0x00, 0x00, 0x00, 0x10, 0xF0, 0x00,
            0x01, 0x01, 0xFD, 0x01, 0xE1, 0x00, 0x00, 0x00, 0x10, 0xF0, 0x00,
            0xF0, 0x00,
        ];
        // Minimal EIT section for source_id=1, section_number=0, 0 events (different version/body per PID)
        let eit0 = vec![0xCB, 0xF0, 0x0B, 0x00, 0x01, 0xC1, 0x00, 0x00, 0x00, 0x00];
        let eit1 = vec![0xCB, 0xF0, 0x0B, 0x00, 0x01, 0xC3, 0x00, 0x00, 0x00, 0x00];

        let mut bytes = Vec::new();
        bytes.extend_from_slice(&section_packet(PID_PSIP_BASE, 0, mgt));
        // Interleave EIT-0 and EIT-1 twice; each PID should emit once (2 total, not 4!)
        bytes.extend_from_slice(&section_packet(0x1D00, 0, eit0.clone()));
        bytes.extend_from_slice(&section_packet(0x1D01, 0, eit1.clone()));
        bytes.extend_from_slice(&section_packet(0x1D00, 1, eit0));
        bytes.extend_from_slice(&section_packet(0x1D01, 1, eit1));

        demux.push_bytes(&bytes, &mut out);
        let eit_count = out
            .iter()
            .filter(|r| matches!(r.event, WireEvent::PsipEitChanged { .. }))
            .count();
        assert_eq!(eit_count, 2);
    }
}
