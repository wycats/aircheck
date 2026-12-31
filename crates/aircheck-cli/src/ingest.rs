use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use aircheck_corpus::{
    CaptureScope, CorpusEvent, CorpusRecord, CorpusSink, JsonlZstdSink, SCHEMA_VERSION,
    SessionEndReason, SessionManifest, SourceKind, VchipSilenceTracker,
};
use aircheck_wire::{StreamTime, WireDemuxer};

use crate::common::{
    install_shutdown_flag, make_session_id, now_utc_ms, parser_version, preflight_writable_dir,
};

pub fn run_ingest(
    source: String,
    out_dir: PathBuf,
    label: Option<String>,
    max_bytes: Option<u64>,
    overwrite: bool,
) -> io::Result<()> {
    if source.starts_with("https://") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "https:// sources are not supported (ureq is built without TLS); use a local path or http:// URL",
        ));
    }

    preflight_writable_dir(&out_dir)?;
    let shutdown = install_shutdown_flag();

    let is_http = source.starts_with("http://");
    let source_kind = if is_http {
        SourceKind::OfflineHttp
    } else {
        SourceKind::OfflineFile
    };
    let source_label = label.unwrap_or_else(|| {
        if is_http {
            "http-stream".to_string()
        } else {
            PathBuf::from(&source)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "offline.ts".to_string())
        }
    });

    let mut reader: Box<dyn Read> = if is_http {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .timeout_read(Duration::from_secs(30))
            .build();
        let resp = agent
            .get(&source)
            .call()
            .map_err(|e| io::Error::other(e.to_string()))?;
        Box::new(resp.into_reader())
    } else {
        Box::new(BufReader::with_capacity(256 * 1024, File::open(&source)?))
    };

    let session_id = make_session_id("ingest");
    let started_ms = now_utc_ms();
    let pver = parser_version().to_string();
    let mut manifest = SessionManifest {
        session_id: session_id.clone(),
        schema_version: SCHEMA_VERSION,
        parser_version: pver.clone(),
        source_kind,
        source_label,
        capture_scope: CaptureScope::Unknown,
        rf_channel: None,
        virtual_channel: None,
        pid_filter: None,
        tuner_index: None,
        started_at_utc_ms: started_ms,
        ended_at_utc_ms: None,
        end_reason: None,
        packets_seen: 0,
        events_written: 0,
        events_file: "events.jsonl.zst".to_string(),
    };

    let mut sink: Box<dyn CorpusSink> =
        Box::new(JsonlZstdSink::create_with_options(&out_dir, &manifest, overwrite)?);
    let mut seq = 0u64;

    sink.write_record(&CorpusRecord {
        session_id: session_id.clone(),
        seq,
        observed_at_utc_ms: None,
        byte_offset: 0,
        stream_time: StreamTime::default(),
        stt_utc_ms: None,
        program: None,
        pid: None,
        event: CorpusEvent::SessionStarted {
            source_kind,
            capture_scope: CaptureScope::Unknown,
            rf_channel: None,
            virtual_channel: None,
            pid_filter: None,
            tuner_index: None,
            schema_version: SCHEMA_VERSION,
            parser_version: pver,
        },
    })?;
    seq += 1;

    let mut demuxer = WireDemuxer::new();
    let mut vchip_tracker = VchipSilenceTracker::default();
    let mut buf = vec![0u8; 256 * 1024];
    let mut wire_events = Vec::new();
    let mut total_read = 0u64;
    let mut end_reason = SessionEndReason::Eof;
    let t0 = Instant::now();

    loop {
        if shutdown.load(Ordering::SeqCst) {
            end_reason = SessionEndReason::SignalShutdown;
            break;
        }
        let to_read = match max_bytes {
            Some(limit) if total_read >= limit => break,
            Some(limit) => ((limit - total_read) as usize).min(buf.len()),
            None => buf.len(),
        };
        let n = match reader.read(&mut buf[..to_read]) {
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                if shutdown.load(Ordering::SeqCst) {
                    end_reason = SessionEndReason::SignalShutdown;
                    break;
                }
                continue;
            }
            Err(e) => return Err(e),
        };
        if n == 0 {
            break;
        }
        total_read += n as u64;
        demuxer.push_bytes(&buf[..n], &mut wire_events);
        for rec in wire_events.drain(..) {
            let crecord = CorpusRecord::from_wire(session_id.clone(), seq, None, rec);
            sink.write_record(&crecord)?;
            seq += 1;
        }
        for srec in vchip_tracker.poll(&demuxer, &session_id, &mut seq, None) {
            sink.write_record(&srec)?;
        }
    }

    if end_reason == SessionEndReason::Eof {
        demuxer.finish(&mut wire_events);
        for rec in wire_events.drain(..) {
            let crecord = CorpusRecord::from_wire(session_id.clone(), seq, None, rec);
            sink.write_record(&crecord)?;
            seq += 1;
        }
        for srec in vchip_tracker.poll(&demuxer, &session_id, &mut seq, None) {
            sink.write_record(&srec)?;
        }
    }

    let capture_scope = if demuxer.saw_psip() || demuxer.program_count() > 1 {
        CaptureScope::Multiplex
    } else if demuxer.program_count() == 1 {
        CaptureScope::SingleProgram
    } else {
        CaptureScope::Unknown
    };

    sink.write_record(&CorpusRecord {
        session_id: session_id.clone(),
        seq,
        observed_at_utc_ms: None,
        byte_offset: demuxer.byte_offset(),
        stream_time: StreamTime::default(),
        stt_utc_ms: None,
        program: None,
        pid: None,
        event: CorpusEvent::SessionEnded {
            reason: end_reason,
            packets_seen: demuxer.packets_seen(),
            events_written: seq + 1,
        },
    })?;
    seq += 1;

    manifest.capture_scope = capture_scope;
    manifest.ended_at_utc_ms = Some(now_utc_ms());
    manifest.end_reason = Some(end_reason);
    manifest.packets_seen = demuxer.packets_seen();
    manifest.events_written = seq;
    sink.finish(&manifest)?;

    let out_size = std::fs::metadata(out_dir.join(&manifest.events_file))
        .map(|m| m.len())
        .unwrap_or(0);
    let elapsed = t0.elapsed().as_secs_f64();
    println!(
        "Ingested {:.2} MB ({} TS packets, reason={:?}) in {:.2}s -> {} events ({:.1} KB compressed, {:.0}x smaller) at {}",
        total_read as f64 / 1e6,
        manifest.packets_seen,
        end_reason,
        elapsed,
        manifest.events_written,
        out_size as f64 / 1024.0,
        if out_size > 0 {
            total_read as f64 / out_size as f64
        } else {
            0.0
        },
        out_dir.display()
    );
    Ok(())
}
