//! `aircheck-corpus`: session manifests, uniform `CorpusRecord` envelopes, and the
//! reversible `CorpusSink` / `CorpusReader` storage seam.
//!
//! The initial Stage 2 sink writes `session.json` + append-only zstd-compressed JSONL
//! (`events.jsonl.zst`), while keeping storage formats cleanly swappable behind `CorpusSink`.

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

use aircheck_wire::{StreamTime, WireEvent, WireRecord};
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

/// Whether the observed transport stream carried multiplex-level PSIP or a single filtered program.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureScope {
    SingleProgram,
    Multiplex,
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

/// Initial Stage 2 `CorpusSink`: `session.json` + append-only `events.jsonl.zst`.
pub struct JsonlZstdSink {
    dir: PathBuf,
    encoder: zstd::stream::write::Encoder<'static, BufWriter<File>>,
    since_flush: usize,
    flush_every: usize,
}

impl JsonlZstdSink {
    pub fn create(dir: impl AsRef<Path>, manifest: &SessionManifest) -> io::Result<Self> {
        let dir = dir.as_ref().to_path_buf();
        fs::create_dir_all(&dir)?;
        write_manifest(&dir, manifest)?;
        let file = File::create(dir.join(&manifest.events_file))?;
        let encoder = zstd::stream::write::Encoder::new(BufWriter::new(file), 3)?;
        Ok(Self {
            dir,
            encoder,
            since_flush: 0,
            flush_every: 256,
        })
    }
}

impl CorpusSink for JsonlZstdSink {
    fn write_record(&mut self, record: &CorpusRecord) -> io::Result<()> {
        serde_json::to_writer(&mut self.encoder, record)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        self.encoder.write_all(b"\n")?;
        self.since_flush += 1;
        if self.since_flush >= self.flush_every {
            self.encoder.flush()?;
            self.since_flush = 0;
        }
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.encoder.flush()?;
        self.since_flush = 0;
        Ok(())
    }

    fn finish(mut self: Box<Self>, manifest: &SessionManifest) -> io::Result<()> {
        self.encoder.flush()?;
        let mut inner = self.encoder.finish()?;
        inner.flush()?;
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

/// Streams decoded `CorpusRecord`s from `events.jsonl.zst` in a corpus session directory.
pub fn read_records(dir: impl AsRef<Path>) -> io::Result<Vec<CorpusRecord>> {
    let dir = dir.as_ref();
    let manifest = read_manifest(dir)?;
    let file = File::open(dir.join(&manifest.events_file))?;
    let decoder = zstd::stream::read::Decoder::new(BufReader::new(file))?;
    let reader = BufReader::new(decoder);
    let mut out = Vec::new();
    for line in reader.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let rec: CorpusRecord = serde_json::from_str(&line)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        out.push(rec);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aircheck_wire::DiscontinuityKind;

    #[test]
    fn roundtrips_manifest_and_zstd_jsonl_records() {
        let dir = std::env::temp_dir().join(format!("aircheck_corpus_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);

        let mut manifest = SessionManifest {
            session_id: "test-session".to_string(),
            schema_version: SCHEMA_VERSION,
            parser_version: "0.1.0".to_string(),
            source_kind: SourceKind::OfflineFile,
            source_label: "fixture.ts".to_string(),
            capture_scope: CaptureScope::SingleProgram,
            rf_channel: None,
            virtual_channel: Some("2.1".to_string()),
            started_at_utc_ms: 1_700_000_000_000,
            ended_at_utc_ms: None,
            end_reason: None,
            packets_seen: 0,
            events_written: 0,
            events_file: "events.jsonl.zst".to_string(),
        };

        let mut sink: Box<dyn CorpusSink> = Box::new(JsonlZstdSink::create(&dir, &manifest).unwrap());
        let rec = CorpusRecord {
            session_id: "test-session".to_string(),
            seq: 1,
            observed_at_utc_ms: None,
            byte_offset: 188,
            stream_time: StreamTime {
                pcr_90khz: Some(90_000),
                pts_90khz: Some(93_003),
            },
            stt_utc_ms: None,
            program: Some(3),
            pid: Some(0x31),
            event: CorpusEvent::Wire(WireEvent::Discontinuity {
                kind: DiscontinuityKind::ContinuityGap,
                expected: Some(2),
                observed: Some(5),
                detail: "test gap".to_string(),
            }),
        };
        sink.write_record(&rec).unwrap();
        manifest.packets_seen = 10;
        manifest.events_written = 1;
        manifest.end_reason = Some(SessionEndReason::Eof);
        sink.finish(&manifest).unwrap();

        let loaded_manifest = read_manifest(&dir).unwrap();
        assert_eq!(loaded_manifest.packets_seen, 10);
        let records = read_records(&dir).unwrap();
        assert_eq!(records, vec![rec]);

        let _ = fs::remove_dir_all(&dir);
    }
}
