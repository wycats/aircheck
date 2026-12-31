//! `aircheck-corpus`: session manifests, uniform `CorpusRecord` envelopes, and the
//! reversible `CorpusSink` / streaming reader storage seam.
//!
//! `JsonlZstdSink` writes `session.json` + append-only **concatenated bounded zstd frames**
//! (`events.jsonl.zst`). Flushes close complete zstd frames every `flush_every` records or
//! `flush_interval`, so an unexpected crash, OOM, or `SIGKILL` never renders earlier records
//! in the session unreadable.

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use aircheck_wire::{
    Cea608Decoder, Cea708Packet, StreamTime, WireEvent, WireRecord, XdsPacket,
    ac3::parse_ac3_syncframe_header,
    captions::{decode_xds_payload, parse_dtvcc_service_blocks},
    psi::{parse_pat, parse_pmt, parse_scte35},
    psip::{parse_eit, parse_ett, parse_mgt, parse_stt, parse_tvct},
};
use serde::{Deserialize, Serialize};

pub const SCHEMA_VERSION: u32 = 1;

/// Origin of an `aircheck` capture session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    OfflineFile,
    OfflineHttp,
    LivePort65001Udp,
    LiveHttpMux,
    LiveHttpProgram,
}

/// Whether the observed transport stream carried a full RF multiplex, a hardware-filtered
/// multiplex subset, or a single filtered program.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureScope {
    SingleProgram,
    Multiplex,
    FilteredMultiplex,
    Unknown,
}

/// Why a capture session concluded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionEndReason {
    Eof,
    DurationReached,
    YieldedToPrimaryDvr,
    TunerPreempted,
    StreamInterrupted,
    SignalShutdown,
}

/// Session-level lifecycle & telemetry events alongside wire events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CorpusEvent {
    SessionStarted {
        source_kind: SourceKind,
        capture_scope: CaptureScope,
        #[serde(skip_serializing_if = "Option::is_none")]
        rf_channel: Option<u16>,
        #[serde(skip_serializing_if = "Option::is_none")]
        virtual_channel: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pid_filter: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tuner_index: Option<u8>,
        schema_version: u32,
        parser_version: String,
    },
    SessionEnded {
        reason: SessionEndReason,
        packets_seen: u64,
        events_written: u64,
    },
    TunerTelemetry {
        signal_strength: Option<u8>,
        signal_quality: Option<u8>,
        symbol_quality: Option<u8>,
        raw_status: String,
    },
    XdsSilence {
        program: u16,
        silent_seconds: u64,
    },
    #[serde(untagged)]
    Wire(WireEvent),
}

/// Uniform envelope written to every `CorpusSink`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CorpusRecord {
    pub session_id: String,
    pub seq: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_at_utc_ms: Option<i64>,
    pub byte_offset: u64,
    pub stream_time: StreamTime,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stt_utc_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub program: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u16>,
    pub event: CorpusEvent,
}

impl CorpusRecord {
    pub fn from_wire(
        session_id: String,
        seq: u64,
        observed_at_utc_ms: Option<i64>,
        rec: WireRecord,
    ) -> Self {
        Self {
            session_id,
            seq,
            observed_at_utc_ms,
            byte_offset: rec.byte_offset,
            stream_time: rec.stream_time,
            stt_utc_ms: rec.stt_utc_ms,
            program: rec.program,
            pid: rec.pid,
            event: CorpusEvent::Wire(rec.event),
        }
    }
}

/// Metadata written to `session.json` in a corpus session directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionManifest {
    pub session_id: String,
    pub schema_version: u32,
    pub parser_version: String,
    pub source_kind: SourceKind,
    pub source_label: String,
    pub capture_scope: CaptureScope,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rf_channel: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub virtual_channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid_filter: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tuner_index: Option<u8>,
    pub started_at_utc_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_at_utc_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_reason: Option<SessionEndReason>,
    pub packets_seen: u64,
    pub events_written: u64,
    pub events_file: String,
}

/// Reversible storage sink trait so alternative storage backends (SQLite, Parquet, binary)
/// can be swapped or added without touching `aircheck-wire`.
pub trait CorpusSink {
    fn write_record(&mut self, record: &CorpusRecord) -> io::Result<()>;
    fn flush(&mut self) -> io::Result<()>;
    fn finish(self: Box<Self>, manifest: &SessionManifest) -> io::Result<()>;
}

/// Crash-safe `CorpusSink`: `session.json` + concatenated bounded zstd frames (`events.jsonl.zst`).
///
/// Each flush emits a complete, self-contained zstd frame and flushes the underlying file
/// buffer. Standard zstd tools (`zstdcat`, `zstd -d`) and `iter_records` read concatenated
/// frames transparently, while any truncated tail from a hard kill leaves all prior frames intact.
pub struct JsonlZstdSink {
    dir: PathBuf,
    writer: BufWriter<File>,
    pending_jsonl: Vec<u8>,
    pending_records: usize,
    flush_every: usize,
    flush_interval: Duration,
    last_flush: Instant,
    compression_level: i32,
}

impl JsonlZstdSink {
    /// Creates a new corpus session directory, refusing to overwrite an existing session.
    pub fn create(dir: impl AsRef<Path>, manifest: &SessionManifest) -> io::Result<Self> {
        Self::create_with_options(dir, manifest, false)
    }

    /// Creates a corpus session directory, optionally allowing overwrite of an existing session.
    pub fn create_with_options(
        dir: impl AsRef<Path>,
        manifest: &SessionManifest,
        overwrite: bool,
    ) -> io::Result<Self> {
        let dir = dir.as_ref().to_path_buf();
        fs::create_dir_all(&dir)?;

        let manifest_path = dir.join("session.json");
        let events_path = dir.join(&manifest.events_file);
        if !overwrite && (manifest_path.exists() || events_path.exists()) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!(
                    "corpus session already exists at {} (pass --overwrite to replace)",
                    dir.display()
                ),
            ));
        }

        write_manifest(&dir, manifest)?;
        let file = File::create(&events_path)?;
        Ok(Self {
            dir,
            writer: BufWriter::new(file),
            pending_jsonl: Vec::with_capacity(64 * 1024),
            pending_records: 0,
            flush_every: 256,
            flush_interval: Duration::from_secs(15),
            last_flush: Instant::now(),
            compression_level: 3,
        })
    }

    fn flush_frame(&mut self) -> io::Result<()> {
        if self.pending_jsonl.is_empty() {
            self.last_flush = Instant::now();
            return Ok(());
        }
        let compressed = zstd::bulk::compress(&self.pending_jsonl, self.compression_level)
            .map_err(|e| io::Error::other(format!("zstd frame compress failed: {e}")))?;
        self.writer.write_all(&compressed)?;
        self.writer.flush()?;
        self.pending_jsonl.clear();
        self.pending_records = 0;
        self.last_flush = Instant::now();
        Ok(())
    }
}

impl CorpusSink for JsonlZstdSink {
    fn write_record(&mut self, record: &CorpusRecord) -> io::Result<()> {
        serde_json::to_writer(&mut self.pending_jsonl, record)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        self.pending_jsonl.push(b'\n');
        self.pending_records += 1;
        if self.pending_records >= self.flush_every
            || self.last_flush.elapsed() >= self.flush_interval
        {
            self.flush_frame()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_frame()
    }

    fn finish(mut self: Box<Self>, manifest: &SessionManifest) -> io::Result<()> {
        self.flush_frame()?;
        self.writer.flush()?;
        write_manifest(&self.dir, manifest)?;
        Ok(())
    }
}

fn write_manifest(dir: &Path, manifest: &SessionManifest) -> io::Result<()> {
    let tmp = dir.join("session.json.tmp");
    let final_path = dir.join("session.json");
    let json = serde_json::to_string_pretty(manifest)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    fs::write(&tmp, format!("{json}\n"))?;
    fs::rename(tmp, final_path)?;
    Ok(())
}

/// Reads a `session.json` manifest from a corpus session directory.
pub fn read_manifest(dir: impl AsRef<Path>) -> io::Result<SessionManifest> {
    let raw = fs::read_to_string(dir.as_ref().join("session.json"))?;
    serde_json::from_str(&raw).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Streaming O(1)-memory iterator over `CorpusRecord`s from `events.jsonl.zst`.
///
/// Supports concatenated multi-frame zstd files. When `tolerant` is `true`, an I/O or JSON
/// truncation error at the tail of a crashed capture terminates iteration cleanly and records
/// `truncated = true` instead of discarding all previously yielded records.
pub struct CorpusRecordIter {
    lines: io::Lines<BufReader<zstd::stream::read::Decoder<'static, BufReader<File>>>>,
    tolerant: bool,
    truncated: bool,
    done: bool,
}

impl CorpusRecordIter {
    /// Returns `true` if a tolerant scan encountered a truncated/corrupt tail frame.
    pub fn was_truncated(&self) -> bool {
        self.truncated
    }
}

impl Iterator for CorpusRecordIter {
    type Item = io::Result<CorpusRecord>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        loop {
            match self.lines.next()? {
                Ok(line) => {
                    if line.trim().is_empty() {
                        continue;
                    }
                    match serde_json::from_str::<CorpusRecord>(&line) {
                        Ok(rec) => return Some(Ok(rec)),
                        Err(e) => {
                            if self.tolerant {
                                self.truncated = true;
                                self.done = true;
                                return None;
                            }
                            self.done = true;
                            return Some(Err(io::Error::new(io::ErrorKind::InvalidData, e)));
                        }
                    }
                }
                Err(e) => {
                    if self.tolerant {
                        self.truncated = true;
                        self.done = true;
                        return None;
                    }
                    self.done = true;
                    return Some(Err(e));
                }
            }
        }
    }
}

/// Opens a strict streaming iterator over `events.jsonl.zst` in a corpus session directory.
pub fn iter_records(dir: impl AsRef<Path>) -> io::Result<CorpusRecordIter> {
    open_record_iter(dir, false)
}

/// Opens a crash-tolerant streaming iterator that yields all complete records before any
/// truncated zstd/JSON tail.
pub fn iter_records_tolerant(dir: impl AsRef<Path>) -> io::Result<CorpusRecordIter> {
    open_record_iter(dir, true)
}

fn open_record_iter(dir: impl AsRef<Path>, tolerant: bool) -> io::Result<CorpusRecordIter> {
    let dir = dir.as_ref();
    let manifest = read_manifest(dir)?;
    let file = File::open(dir.join(&manifest.events_file))?;
    let decoder = zstd::stream::read::Decoder::new(file)?;
    let reader = BufReader::new(decoder);
    Ok(CorpusRecordIter {
        lines: reader.lines(),
        tolerant,
        truncated: false,
        done: false,
    })
}

/// Loads all decoded `CorpusRecord`s from `events.jsonl.zst` strictly.
pub fn read_records(dir: impl AsRef<Path>) -> io::Result<Vec<CorpusRecord>> {
    iter_records(dir)?.collect()
}

/// Loads all complete `CorpusRecord`s before any truncated tail, returning `(records, truncated)`.
pub fn read_records_tolerant(dir: impl AsRef<Path>) -> io::Result<(Vec<CorpusRecord>, bool)> {
    let mut iter = iter_records_tolerant(dir)?;
    let mut out = Vec::new();
    for item in &mut iter {
        out.push(item?);
    }
    Ok((out, iter.was_truncated()))
}

/// Summary returned by `replay_session`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReplayStats {
    pub total_records: u64,
    pub redecoded_wire_events: u64,
    pub changed_events: u64,
    pub skipped_wire_events: u64,
    pub truncated_input: bool,
}

/// Re-decodes an archived corpus session's compact raw wire payloads through the current
/// `aircheck-wire` decoders and writes the re-projected session to `dst_dir`.
pub fn replay_session(
    src_dir: impl AsRef<Path>,
    dst_dir: impl AsRef<Path>,
    parser_version: &str,
) -> io::Result<ReplayStats> {
    replay_session_with_options(src_dir, dst_dir, parser_version, false)
}

/// Re-decodes an archived corpus session with explicit overwrite control.
pub fn replay_session_with_options(
    src_dir: impl AsRef<Path>,
    dst_dir: impl AsRef<Path>,
    parser_version: &str,
    overwrite: bool,
) -> io::Result<ReplayStats> {
    let mut manifest = read_manifest(&src_dir)?;
    let mut iter = iter_records_tolerant(&src_dir)?;
    manifest.parser_version = parser_version.to_string();

    let mut sink: Box<dyn CorpusSink> =
        Box::new(JsonlZstdSink::create_with_options(&dst_dir, &manifest, overwrite)?);
    let mut stats = ReplayStats {
        total_records: 0,
        redecoded_wire_events: 0,
        changed_events: 0,
        skipped_wire_events: 0,
        truncated_input: false,
    };

    for item in &mut iter {
        let mut rec = item?;
        stats.total_records += 1;
        match &mut rec.event {
            CorpusEvent::SessionStarted {
                parser_version: pv, ..
            } => {
                *pv = parser_version.to_string();
            }
            CorpusEvent::Wire(orig) => {
                if let Some(redecoded) = redecode_wire_event(orig) {
                    stats.redecoded_wire_events += 1;
                    if &redecoded != orig {
                        stats.changed_events += 1;
                    }
                    *orig = redecoded;
                } else if !matches!(orig, WireEvent::Discontinuity { .. }) {
                    stats.skipped_wire_events += 1;
                }
            }
            _ => {}
        }
        sink.write_record(&rec)?;
    }

    stats.truncated_input = iter.was_truncated();
    manifest.events_written = stats.total_records;
    sink.finish(&manifest)?;
    Ok(stats)
}

fn redecode_wire_event(event: &WireEvent) -> Option<WireEvent> {
    match event {
        WireEvent::PatChanged { raw, .. } => parse_pat(&raw.0).map(|table| WireEvent::PatChanged {
            table,
            raw: raw.clone(),
        }),
        WireEvent::PmtChanged { raw, .. } => parse_pmt(&raw.0).map(|table| WireEvent::PmtChanged {
            table,
            raw: raw.clone(),
        }),
        WireEvent::PsipStt { raw, .. } => parse_stt(&raw.0).map(|table| WireEvent::PsipStt {
            table,
            raw: raw.clone(),
        }),
        WireEvent::PsipTvctChanged { raw, .. } => {
            parse_tvct(&raw.0).map(|table| WireEvent::PsipTvctChanged {
                table,
                raw: raw.clone(),
            })
        }
        WireEvent::PsipMgtChanged { raw, .. } => {
            parse_mgt(&raw.0).map(|table| WireEvent::PsipMgtChanged {
                table,
                raw: raw.clone(),
            })
        }
        WireEvent::PsipEitChanged { raw, .. } => {
            parse_eit(&raw.0).map(|table| WireEvent::PsipEitChanged {
                table,
                raw: raw.clone(),
            })
        }
        WireEvent::PsipEttChanged { raw, .. } => {
            parse_ett(&raw.0).map(|table| WireEvent::PsipEttChanged {
                table,
                raw: raw.clone(),
            })
        }
        WireEvent::Scte35Section { raw, .. } => {
            parse_scte35(&raw.0).map(|info| WireEvent::Scte35Section {
                info,
                raw: raw.clone(),
            })
        }
        WireEvent::XdsPacket(pkt) => Some(WireEvent::XdsPacket(XdsPacket {
            class: pkt.class,
            packet_type: pkt.packet_type,
            checksum_valid: pkt.checksum_valid,
            decoded: decode_xds_payload(pkt.class, pkt.packet_type, &pkt.raw),
            raw: pkt.raw.clone(),
        })),
        WireEvent::Cea608Frame(frame) => {
            let mut dec = Cea608Decoder::default();
            let pairs: Vec<(u8, u8)> = frame.raw_pairs.iter().map(|p| (p[0], p[1])).collect();
            dec.decode_picture(&pairs).map(WireEvent::Cea608Frame)
        }
        WireEvent::Cea708Packet(pkt) => Some(WireEvent::Cea708Packet(Cea708Packet {
            sequence_number: pkt.sequence_number,
            services: parse_dtvcc_service_blocks(&pkt.raw),
            raw: pkt.raw.clone(),
        })),
        WireEvent::AfdChanged { raw, .. } if raw.0.len() >= 5 => {
            let active_format_flag = (raw.0[4] & 0x40) != 0;
            let active_format = if active_format_flag && raw.0.len() >= 6 {
                Some(raw.0[5] & 0x0F)
            } else {
                None
            };
            Some(WireEvent::AfdChanged {
                active_format_flag,
                active_format,
                raw: raw.clone(),
            })
        }
        WireEvent::Ac3HeaderChanged { raw, .. } => {
            parse_ac3_syncframe_header(&raw.0).map(|(header, _)| WireEvent::Ac3HeaderChanged {
                header,
                raw: raw.clone(),
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aircheck_wire::{Cea608Channel, Cea608Mode, Cea608Op, Cea608Pac, DiscontinuityKind, XdsDecoded};
    use std::fs::OpenOptions;

    fn sample_manifest(id: &str) -> SessionManifest {
        SessionManifest {
            session_id: id.to_string(),
            schema_version: SCHEMA_VERSION,
            parser_version: "0.1.0+abc1234".to_string(),
            source_kind: SourceKind::LivePort65001Udp,
            source_label: "rf24".to_string(),
            capture_scope: CaptureScope::FilteredMultiplex,
            rf_channel: Some(24),
            virtual_channel: None,
            pid_filter: Some("0x0000 0x0030-0x0031 0x1FFB".to_string()),
            tuner_index: Some(1),
            started_at_utc_ms: 1_700_000_000_000,
            ended_at_utc_ms: None,
            end_reason: None,
            packets_seen: 0,
            events_written: 0,
            events_file: "events.jsonl.zst".to_string(),
        }
    }

    fn sample_record(id: &str, seq: u64) -> CorpusRecord {
        CorpusRecord {
            session_id: id.to_string(),
            seq,
            observed_at_utc_ms: Some(1_700_000_000_000 + seq as i64 * 100),
            byte_offset: seq * 188,
            stream_time: StreamTime {
                pcr_90khz: Some(90_000),
                pts_90khz: Some(90_000 + seq * 3003),
            },
            stt_utc_ms: None,
            program: Some(3),
            pid: Some(0x31),
            event: CorpusEvent::Wire(WireEvent::Discontinuity {
                kind: DiscontinuityKind::ContinuityGap,
                expected: Some(2),
                observed: Some(5),
                detail: format!("gap {seq}"),
            }),
        }
    }

    #[test]
    fn roundtrips_manifest_and_zstd_jsonl_records() {
        let dir = std::env::temp_dir().join(format!("aircheck_corpus_test_{}", std::process::id()));
        let replay_dir =
            std::env::temp_dir().join(format!("aircheck_corpus_replay_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&replay_dir);

        let mut manifest = sample_manifest("test-session");
        let mut sink: Box<dyn CorpusSink> = Box::new(JsonlZstdSink::create(&dir, &manifest).unwrap());
        let rec0 = CorpusRecord {
            session_id: "test-session".to_string(),
            seq: 0,
            observed_at_utc_ms: None,
            byte_offset: 0,
            stream_time: StreamTime::default(),
            stt_utc_ms: None,
            program: None,
            pid: None,
            event: CorpusEvent::SessionStarted {
                source_kind: SourceKind::LivePort65001Udp,
                capture_scope: CaptureScope::FilteredMultiplex,
                rf_channel: Some(24),
                virtual_channel: None,
                pid_filter: manifest.pid_filter.clone(),
                tuner_index: Some(1),
                schema_version: SCHEMA_VERSION,
                parser_version: "0.0.1".to_string(),
            },
        };
        let rec1 = sample_record("test-session", 1);
        let rec2 = CorpusRecord {
            session_id: "test-session".to_string(),
            seq: 2,
            observed_at_utc_ms: None,
            byte_offset: 376,
            stream_time: StreamTime::default(),
            stt_utc_ms: None,
            program: Some(3),
            pid: Some(0x31),
            event: CorpusEvent::Wire(WireEvent::XdsPacket(XdsPacket {
                class: 0x01,
                packet_type: 0x05,
                checksum_valid: true,
                decoded: XdsDecoded::Raw,
                raw: vec![0x48, 0x43],
            })),
        };
        sink.write_record(&rec0).unwrap();
        sink.write_record(&rec1).unwrap();
        sink.flush().unwrap(); // Explicitly split across concatenated zstd frames
        sink.write_record(&rec2).unwrap();
        manifest.packets_seen = 10;
        manifest.events_written = 3;
        manifest.end_reason = Some(SessionEndReason::Eof);
        sink.finish(&manifest).unwrap();

        // Refuses silent overwrite by default
        let dup_err = JsonlZstdSink::create(&dir, &manifest).err().expect("should refuse overwrite");
        assert_eq!(dup_err.kind(), io::ErrorKind::AlreadyExists);

        let loaded_manifest = read_manifest(&dir).unwrap();
        assert_eq!(loaded_manifest.packets_seen, 10);
        assert_eq!(loaded_manifest.capture_scope, CaptureScope::FilteredMultiplex);
        assert_eq!(loaded_manifest.tuner_index, Some(1));
        let records = read_records(&dir).unwrap();
        assert_eq!(records, vec![rec0, rec1, rec2]);

        let stats = replay_session(&dir, &replay_dir, "0.2.0+new").unwrap();
        assert_eq!(stats.total_records, 3);
        assert_eq!(stats.redecoded_wire_events, 1);
        assert_eq!(stats.changed_events, 1);
        assert_eq!(stats.skipped_wire_events, 0);
        assert!(!stats.truncated_input);

        let replayed = read_records(&replay_dir).unwrap();
        match &replayed[0].event {
            CorpusEvent::SessionStarted { parser_version, .. } => {
                assert_eq!(parser_version, "0.2.0+new");
            }
            other => panic!("expected SessionStarted, got {other:?}"),
        }
        match &replayed[2].event {
            CorpusEvent::Wire(WireEvent::XdsPacket(pkt)) => match &pkt.decoded {
                XdsDecoded::UsTvRating { rating, .. } => assert_eq!(rating, "TV-G"),
                other => panic!("expected UsTvRating after replay, got {other:?}"),
            },
            other => panic!("unexpected event {other:?}"),
        }

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&replay_dir);
    }

    #[test]
    fn concatenated_zstd_frames_survive_truncated_tail_crash() {
        let dir =
            std::env::temp_dir().join(format!("aircheck_corpus_crash_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);

        let manifest = sample_manifest("crash-test");
        let mut sink = JsonlZstdSink::create(&dir, &manifest).unwrap();
        sink.write_record(&sample_record("crash-test", 1)).unwrap();
        sink.write_record(&sample_record("crash-test", 2)).unwrap();
        sink.flush().unwrap(); // Frame 1 committed to disk
        sink.write_record(&sample_record("crash-test", 3)).unwrap();
        sink.flush().unwrap(); // Frame 2 committed to disk
        drop(sink); // Simulate abrupt termination without finish()

        // Append corrupted/truncated partial zstd frame bytes simulating mid-write SIGKILL
        let mut f = OpenOptions::new()
            .append(true)
            .open(dir.join(&manifest.events_file))
            .unwrap();
        f.write_all(&[0x28, 0xB5, 0x2F, 0xFD, 0x04, 0x58, 0x99]).unwrap();
        drop(f);

        // Strict reader reports the error
        assert!(read_records(&dir).is_err());

        // Crash-tolerant reader recovers all 3 previously flushed records cleanly!
        let (recovered, truncated) = read_records_tolerant(&dir).unwrap();
        assert!(truncated);
        assert_eq!(recovered.len(), 3);
        assert_eq!(recovered[0].seq, 1);
        assert_eq!(recovered[2].seq, 3);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn deserializes_legacy_cea608_ops_and_manifest_without_new_fields() {
        let edm: Cea608Op = serde_json::from_str(r#"{"op":"erase_displayed_memory"}"#).unwrap();
        assert_eq!(
            edm,
            Cea608Op::EraseDisplayedMemory {
                channel: Cea608Channel::Cc1
            }
        );
        let mode: Cea608Op =
            serde_json::from_str(r#"{"op":"mode","mode":"paint_on"}"#).unwrap();
        assert_eq!(
            mode,
            Cea608Op::Mode {
                channel: Cea608Channel::Cc1,
                mode: Cea608Mode::PaintOn
            }
        );
        let pac: Cea608Op =
            serde_json::from_str(r#"{"op":"pac","row":14,"indent":4,"underline":false}"#).unwrap();
        assert_eq!(
            pac,
            Cea608Op::Pac(Cea608Pac {
                channel: Cea608Channel::Cc1,
                row: 14,
                indent: Some(4),
                underline: false
            })
        );

        let legacy_manifest: SessionManifest = serde_json::from_str(
            r#"{
              "session_id": "legacy-1",
              "schema_version": 1,
              "parser_version": "0.1.0",
              "source_kind": "live_port65001_udp",
              "source_label": "rf24",
              "capture_scope": "multiplex",
              "rf_channel": 24,
              "started_at_utc_ms": 1700000000000,
              "packets_seen": 100,
              "events_written": 5,
              "events_file": "events.jsonl.zst"
            }"#,
        )
        .unwrap();
        assert_eq!(legacy_manifest.pid_filter, None);
        assert_eq!(legacy_manifest.tuner_index, None);
    }
}
