use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aircheck_corpus::{
    CaptureScope, CorpusEvent, CorpusRecord, CorpusSink, JsonlZstdSink, SCHEMA_VERSION,
    SessionEndReason, SessionManifest, SourceKind, read_manifest, read_records, replay_session,
};
use aircheck_tuner::{HdHomeRunClient, UnlockedUdpCapture, parse_debug_telemetry};
use aircheck_wire::{
    Cea608Op, Cea708Command, StreamTime, WireDemuxer, WireEvent, XdsDecoded,
};
use clap::{Parser, Subcommand, ValueEnum};

#[derive(Parser)]
#[command(
    name = "aircheck",
    version,
    about = "Pixel-free ATSC 1.0 metadata corpus collector and inspector"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Clone, Copy, ValueEnum)]
enum LiveTransport {
    /// Unlocked native SiliconDust port 65001 UDP stream with optional hardware PID filter.
    #[value(name = "65001")]
    Port65001,
    /// Explicit HTTP :5004 stream (/auto/ch<rf> or /auto/v<major>.<minor>).
    Http,
}

#[derive(Subcommand)]
enum Commands {
    /// Ingest an offline MPEG-TS recording (local path or http:// URL) into a corpus directory.
    Ingest {
        /// Local .ts/.mpg file path or http:// URL.
        source: String,
        /// Output corpus session directory.
        #[arg(long)]
        out: PathBuf,
        /// Optional human-readable source label stored in session.json (avoids leaking URLs/paths).
        #[arg(long)]
        label: Option<String>,
        /// Optional cap on input bytes to read (useful for quick smoke tests).
        #[arg(long)]
        max_bytes: Option<u64>,
    },
    /// Passively capture live ATSC 1.0 metadata from a network tuner (HDHomeRun).
    Capture {
        /// Network tuner host or base URL (e.g. http://tuner.local).
        #[arg(long)]
        tuner: String,
        /// Physical RF channel number (e.g. 24).
        #[arg(long, conflicts_with = "channel")]
        rf: Option<u16>,
        /// Virtual channel number (e.g. 2.1; uses HTTP transport).
        #[arg(long, conflicts_with = "rf")]
        channel: Option<String>,
        /// Live transport protocol (defaults to unlocked port 65001 for --rf, HTTP for --channel).
        #[arg(long, value_enum)]
        transport: Option<LiveTransport>,
        /// Hardware PID filter for port 65001 (e.g. "0x0000 0x0030-0x0031 0x0034-0x0035 0x1d00-0x1e80 0x1ffb").
        #[arg(long)]
        filter: Option<String>,
        /// Tuner index to use for unlocked port 65001 capture (default: 1).
        #[arg(long, default_value_t = 1)]
        tuner_index: u8,
        /// Local UDP bind port for port 65001 capture (0 = ephemeral).
        #[arg(long, default_value_t = 0)]
        udp_port: u16,
        /// Stop capture cleanly after this many seconds (0 = continuous until SIGINT/SIGTERM).
        #[arg(long, default_value_t = 60)]
        duration: u64,
        /// When running continuously (--duration 0), rotate into fresh session subdirectories every N seconds.
        #[arg(long, default_value_t = 3600)]
        rotate_secs: u64,
        /// Automatically wait with backoff and resume a new session if preempted by a primary DVR.
        #[arg(long, default_value_t = false)]
        auto_resume: bool,
        /// Output corpus session directory (or parent directory when rotating continuously).
        #[arg(long)]
        out: PathBuf,
    },
    /// Summarize a captured corpus session directory.
    Summary {
        /// Corpus session directory containing session.json + events.jsonl.zst.
        dir: PathBuf,
    },
    /// Re-decode an archived corpus session from its stored raw wire payloads through current parsers.
    Replay {
        /// Existing corpus session directory.
        src: PathBuf,
        /// Output directory for the re-decoded corpus session.
        #[arg(long)]
        out: PathBuf,
    },
    /// Inspect individual decoded events matching an event type filter.
    Inspect {
        /// Corpus session directory containing session.json + events.jsonl.zst.
        dir: PathBuf,
        /// Optional event type filter (e.g. afd_changed, discontinuity, xds_packet, ac3_header_changed).
        #[arg(long)]
        kind: Option<String>,
        /// Maximum number of matching records to print.
        #[arg(long, default_value_t = 25)]
        limit: usize,
    },
    /// Render a readable chronological timeline of structural events and caption cues (in seconds from start).
    Timeline {
        /// Corpus session directory containing session.json + events.jsonl.zst.
        dir: PathBuf,
        /// Optional start time in seconds from first stream PTS.
        #[arg(long)]
        from_sec: Option<f64>,
        /// Optional end time in seconds from first stream PTS.
        #[arg(long)]
        to_sec: Option<f64>,
        /// Optional MPEG program number filter.
        #[arg(long)]
        program: Option<u16>,
        /// Include CEA-708 DefineWindow and discontinuity lines in addition to structural + caption cues.
        #[arg(long, default_value_t = false)]
        verbose: bool,
    },
}

fn now_utc_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn make_session_id(prefix: &str) -> String {
    format!("{prefix}-{}", now_utc_ms())
}

fn run_ingest(
    source: String,
    out_dir: PathBuf,
    label: Option<String>,
    max_bytes: Option<u64>,
) -> io::Result<()> {
    let is_http = source.starts_with("http://") || source.starts_with("https://");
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
    let mut manifest = SessionManifest {
        session_id: session_id.clone(),
        schema_version: SCHEMA_VERSION,
        parser_version: env!("CARGO_PKG_VERSION").to_string(),
        source_kind,
        source_label,
        capture_scope: CaptureScope::Unknown,
        rf_channel: None,
        virtual_channel: None,
        started_at_utc_ms: started_ms,
        ended_at_utc_ms: None,
        end_reason: None,
        packets_seen: 0,
        events_written: 0,
        events_file: "events.jsonl.zst".to_string(),
    };

    let mut sink: Box<dyn CorpusSink> = Box::new(JsonlZstdSink::create(&out_dir, &manifest)?);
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
            schema_version: SCHEMA_VERSION,
            parser_version: env!("CARGO_PKG_VERSION").to_string(),
        },
    })?;
    seq += 1;

    let mut demuxer = WireDemuxer::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut wire_events = Vec::new();
    let mut total_read = 0u64;
    let t0 = Instant::now();

    loop {
        let to_read = match max_bytes {
            Some(limit) if total_read >= limit => break,
            Some(limit) => ((limit - total_read) as usize).min(buf.len()),
            None => buf.len(),
        };
        let n = reader.read(&mut buf[..to_read])?;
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
    }

    demuxer.finish(&mut wire_events);
    for rec in wire_events.drain(..) {
        let crecord = CorpusRecord::from_wire(session_id.clone(), seq, None, rec);
        sink.write_record(&crecord)?;
        seq += 1;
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
            reason: SessionEndReason::Eof,
            packets_seen: demuxer.packets_seen(),
            events_written: seq + 1,
        },
    })?;
    seq += 1;

    manifest.capture_scope = capture_scope;
    manifest.ended_at_utc_ms = Some(now_utc_ms());
    manifest.end_reason = Some(SessionEndReason::Eof);
    manifest.packets_seen = demuxer.packets_seen();
    manifest.events_written = seq;
    sink.finish(&manifest)?;

    let out_size = std::fs::metadata(out_dir.join(&manifest.events_file))
        .map(|m| m.len())
        .unwrap_or(0);
    let elapsed = t0.elapsed().as_secs_f64();
    println!(
        "Ingested {:.2} MB ({} TS packets) in {:.2}s -> {} events ({:.1} KB compressed, {:.0}x smaller) at {}",
        total_read as f64 / 1e6,
        manifest.packets_seen,
        elapsed,
        manifest.events_written,
        out_size as f64 / 1024.0,
        if out_size > 0 { total_read as f64 / out_size as f64 } else { 0.0 },
        out_dir.display()
    );
    Ok(())
}

fn install_shutdown_flag() -> Arc<AtomicBool> {
    let flag = Arc::new(AtomicBool::new(false));
    let f = Arc::clone(&flag);
    let _ = ctrlc::set_handler(move || {
        f.store(true, Ordering::SeqCst);
    });
    flag
}

fn sleep_interruptible(dur: Duration, shutdown: &AtomicBool) -> bool {
    let start = Instant::now();
    while start.elapsed() < dur {
        if shutdown.load(Ordering::SeqCst) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    shutdown.load(Ordering::SeqCst)
}

#[allow(clippy::too_many_arguments)]
fn run_capture(
    tuner: String,
    rf: Option<u16>,
    channel: Option<String>,
    transport: Option<LiveTransport>,
    filter: Option<String>,
    tuner_index: u8,
    udp_port: u16,
    duration_secs: u64,
    rotate_secs: u64,
    auto_resume: bool,
    out_dir: PathBuf,
) -> io::Result<()> {
    let shutdown = install_shutdown_flag();
    let client = HdHomeRunClient::new(&tuner);
    let chosen_transport = match (transport, rf, &channel) {
        (Some(t), _, _) => t,
        (None, Some(_), _) => LiveTransport::Port65001,
        (None, None, Some(_)) => LiveTransport::Http,
        (None, None, None) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "provide either --rf <channel> or --channel <major.minor>",
            ));
        }
    };

    let continuous = duration_secs == 0;
    let resume = auto_resume || continuous;
    let slice_secs = if continuous {
        if rotate_secs > 0 { rotate_secs } else { 3600 }
    } else {
        duration_secs
    };

    let source_label = match (rf, &channel) {
        (Some(r), _) => format!("rf{r}"),
        (None, Some(c)) => format!("v{c}"),
        _ => "live".to_string(),
    };

    let mut backoff_secs = 5u64;
    loop {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }

        let session_dir = if continuous || resume {
            out_dir.join(format!("{source_label}-{}", now_utc_ms()))
        } else {
            out_dir.clone()
        };

        match run_capture_session(
            &client,
            rf,
            channel.as_deref(),
            chosen_transport,
            filter.as_deref(),
            tuner_index,
            udp_port,
            slice_secs,
            &session_dir,
            &shutdown,
        ) {
            Ok(reason) => {
                backoff_secs = 5;
                match reason {
                    SessionEndReason::SignalShutdown => break,
                    SessionEndReason::DurationReached if !continuous => break,
                    SessionEndReason::DurationReached => {
                        // Continuous rotation: open next clean hourly session immediately.
                        continue;
                    }
                    SessionEndReason::TunerPreempted
                    | SessionEndReason::StreamInterrupted
                    | SessionEndReason::YieldedToPrimaryDvr
                    | SessionEndReason::Eof => {
                        if !resume {
                            break;
                        }
                        eprintln!(
                            "Session ended ({reason:?}); waiting politely ({backoff_secs}s backoff) before checking tuner{tuner_index}..."
                        );
                        if sleep_interruptible(Duration::from_secs(backoff_secs), &shutdown) {
                            break;
                        }
                        backoff_secs = (backoff_secs * 2).min(60);
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock && resume => {
                eprintln!(
                    "tuner{tuner_index} is currently in use ({e}); backing off {backoff_secs}s..."
                );
                if sleep_interruptible(Duration::from_secs(backoff_secs), &shutdown) {
                    break;
                }
                backoff_secs = (backoff_secs * 2).min(60);
            }
            Err(e) => return Err(e),
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn run_capture_session(
    client: &HdHomeRunClient,
    rf: Option<u16>,
    channel: Option<&str>,
    chosen_transport: LiveTransport,
    filter: Option<&str>,
    tuner_index: u8,
    udp_port: u16,
    duration_secs: u64,
    out_dir: &PathBuf,
    shutdown: &AtomicBool,
) -> io::Result<SessionEndReason> {
    let (source_kind, capture_scope) = match (chosen_transport, rf, channel) {
        (LiveTransport::Port65001, Some(_), _) => (SourceKind::LivePort65001Udp, CaptureScope::Multiplex),
        (LiveTransport::Http, Some(_), _) => (SourceKind::LiveHttpMux, CaptureScope::Multiplex),
        (_, None, Some(_)) => (SourceKind::LiveHttpProgram, CaptureScope::SingleProgram),
        _ => (SourceKind::LiveHttpMux, CaptureScope::Unknown),
    };

    // Start tuner acquisition BEFORE creating the corpus directory so busy-tuner backoff
    // never leaves empty session directories behind.
    enum LiveSource {
        Udp(UnlockedUdpCapture),
        Http(Box<dyn Read + Send>),
    }

    let mut source = match chosen_transport {
        LiveTransport::Port65001 => {
            let rf_num = rf.ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidInput, "--rf is required for port 65001 capture")
            })?;
            let udp = UnlockedUdpCapture::start(
                client.clone(),
                tuner_index,
                rf_num,
                filter,
                udp_port,
            )?;
            println!(
                "Capturing unlocked port 65001 RF {rf_num} on tuner{tuner_index} -> {} for {duration_secs}s...",
                udp.target_uri()
            );
            LiveSource::Udp(udp)
        }
        LiveTransport::Http => {
            let path = match (rf, channel) {
                (Some(r), _) => format!("auto/ch{r}"),
                (None, Some(c)) => format!("auto/v{c}"),
                _ => unreachable!(),
            };
            let stream = client.open_http_stream(&path)?;
            println!("Capturing HTTP :5004/{path} for {duration_secs}s...");
            LiveSource::Http(stream)
        }
    };

    let session_id = make_session_id("live");
    let started_ms = now_utc_ms();
    let mut manifest = SessionManifest {
        session_id: session_id.clone(),
        schema_version: SCHEMA_VERSION,
        parser_version: env!("CARGO_PKG_VERSION").to_string(),
        source_kind,
        source_label: match (rf, channel) {
            (Some(r), _) => format!("rf{r}"),
            (None, Some(c)) => format!("v{c}"),
            _ => "live".to_string(),
        },
        capture_scope,
        rf_channel: rf,
        virtual_channel: channel.map(str::to_string),
        started_at_utc_ms: started_ms,
        ended_at_utc_ms: None,
        end_reason: None,
        packets_seen: 0,
        events_written: 0,
        events_file: "events.jsonl.zst".to_string(),
    };

    let mut sink: Box<dyn CorpusSink> = Box::new(JsonlZstdSink::create(out_dir, &manifest)?);
    let mut seq = 0u64;
    sink.write_record(&CorpusRecord {
        session_id: session_id.clone(),
        seq,
        observed_at_utc_ms: Some(started_ms),
        byte_offset: 0,
        stream_time: StreamTime::default(),
        stt_utc_ms: None,
        program: None,
        pid: None,
        event: CorpusEvent::SessionStarted {
            source_kind,
            capture_scope,
            rf_channel: rf,
            virtual_channel: channel.map(str::to_string),
            schema_version: SCHEMA_VERSION,
            parser_version: env!("CARGO_PKG_VERSION").to_string(),
        },
    })?;
    seq += 1;

    let mut demuxer = WireDemuxer::new();
    let mut wire_events = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(duration_secs);
    let mut end_reason = SessionEndReason::DurationReached;
    let mut total_bytes = 0u64;
    let mut last_telemetry = Instant::now();
    let mut xds_prev_counts: HashMap<u16, u64> = HashMap::new();
    let mut xds_last_alive: HashMap<u16, Instant> = HashMap::new();
    let mut xds_silence_emitted: HashMap<u16, bool> = HashMap::new();
    let mut pkt_buf = vec![0u8; 65536];

    while Instant::now() < deadline {
        if shutdown.load(Ordering::SeqCst) {
            end_reason = SessionEndReason::SignalShutdown;
            break;
        }

        match &mut source {
            LiveSource::Udp(udp) => match udp.recv(&mut pkt_buf) {
                Ok(n) if n > 0 => {
                    total_bytes += n as u64;
                    let now_ms = now_utc_ms();
                    demuxer.push_bytes(&pkt_buf[..n], &mut wire_events);
                    for rec in wire_events.drain(..) {
                        let cr = CorpusRecord::from_wire(session_id.clone(), seq, Some(now_ms), rec);
                        sink.write_record(&cr)?;
                        seq += 1;
                    }
                }
                Ok(_) => {}
                Err(e)
                    if e.kind() == io::ErrorKind::WouldBlock
                        || e.kind() == io::ErrorKind::TimedOut =>
                {
                    if !udp.still_owns_target().unwrap_or(false) {
                        end_reason = SessionEndReason::TunerPreempted;
                        break;
                    }
                }
                Err(_) => {
                    end_reason = SessionEndReason::StreamInterrupted;
                    break;
                }
            },
            LiveSource::Http(stream) => match stream.read(&mut pkt_buf) {
                Ok(0) => {
                    end_reason = SessionEndReason::StreamInterrupted;
                    break;
                }
                Ok(n) => {
                    total_bytes += n as u64;
                    let now_ms = now_utc_ms();
                    demuxer.push_bytes(&pkt_buf[..n], &mut wire_events);
                    for rec in wire_events.drain(..) {
                        let cr = CorpusRecord::from_wire(session_id.clone(), seq, Some(now_ms), rec);
                        sink.write_record(&cr)?;
                        seq += 1;
                    }
                }
                Err(_) => {
                    end_reason = SessionEndReason::StreamInterrupted;
                    break;
                }
            },
        }

        if last_telemetry.elapsed() >= Duration::from_secs(15) {
            let now = Instant::now();
            last_telemetry = now;
            let now_ms = now_utc_ms();

            // Check per-program XDS liveness (>30s silence marker for active XDS streams).
            for (prog, cnt) in demuxer.xds_valid_counts() {
                let prev = xds_prev_counts.insert(prog, cnt).unwrap_or(0);
                if cnt > prev {
                    xds_last_alive.insert(prog, now);
                    xds_silence_emitted.insert(prog, false);
                } else if let Some(&alive_at) = xds_last_alive.get(&prog) {
                    let silent_secs = now.duration_since(alive_at).as_secs();
                    if silent_secs >= 30 && !xds_silence_emitted.get(&prog).copied().unwrap_or(false) {
                        xds_silence_emitted.insert(prog, true);
                        sink.write_record(&CorpusRecord {
                            session_id: session_id.clone(),
                            seq,
                            observed_at_utc_ms: Some(now_ms),
                            byte_offset: demuxer.byte_offset(),
                            stream_time: StreamTime::default(),
                            stt_utc_ms: None,
                            program: Some(prog),
                            pid: None,
                            event: CorpusEvent::XdsSilence {
                                program: prog,
                                silent_seconds: silent_secs,
                            },
                        })?;
                        seq += 1;
                    }
                }
            }

            if let LiveSource::Udp(ref udp) = source {
                if let Ok(raw_status) = udp.debug_telemetry() {
                    let (ss, snq, seq_q) = parse_debug_telemetry(&raw_status);
                    sink.write_record(&CorpusRecord {
                        session_id: session_id.clone(),
                        seq,
                        observed_at_utc_ms: Some(now_ms),
                        byte_offset: demuxer.byte_offset(),
                        stream_time: StreamTime::default(),
                        stt_utc_ms: None,
                        program: None,
                        pid: None,
                        event: CorpusEvent::TunerTelemetry {
                            signal_strength: ss,
                            signal_quality: snq,
                            symbol_quality: seq_q,
                            raw_status,
                        },
                    })?;
                    seq += 1;
                }
            }
        }
    }

    if let LiveSource::Udp(ref mut udp) = source {
        udp.release();
    }

    // Note: intentionally do NOT flush an incomplete mid-GOP fragment on timed/rotated live cutoff,
    // avoiding spurious truncated-GOP XDS checksum warnings on the final partial frame.
    let end_ms = now_utc_ms();

    sink.write_record(&CorpusRecord {
        session_id: session_id.clone(),
        seq,
        observed_at_utc_ms: Some(end_ms),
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

    manifest.ended_at_utc_ms = Some(end_ms);
    manifest.end_reason = Some(end_reason);
    manifest.packets_seen = demuxer.packets_seen();
    manifest.events_written = seq;
    sink.finish(&manifest)?;

    let out_size = std::fs::metadata(out_dir.join(&manifest.events_file))
        .map(|m| m.len())
        .unwrap_or(0);
    println!(
        "Captured {:.2} MB ({} packets, reason={:?}) -> {} events ({:.1} KB compressed) at {}",
        total_bytes as f64 / 1e6,
        manifest.packets_seen,
        end_reason,
        manifest.events_written,
        out_size as f64 / 1024.0,
        out_dir.display()
    );
    Ok(end_reason)
}

fn run_summary(dir: PathBuf) -> io::Result<()> {
    let manifest = read_manifest(&dir)?;
    let records = read_records(&dir)?;
    let file_size = std::fs::metadata(dir.join(&manifest.events_file))
        .map(|m| m.len())
        .unwrap_or(0);

    println!("=== Corpus Session: {} ===", manifest.session_id);
    println!(
        "Source: {:?} ({}) | Scope: {:?} | Packets: {} | Events: {} | Size: {:.1} KB",
        manifest.source_kind,
        manifest.source_label,
        manifest.capture_scope,
        manifest.packets_seen,
        records.len(),
        file_size as f64 / 1024.0
    );

    let mut counts: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut ac3_transitions = Vec::new();
    let mut pmt_advisories = Vec::new();
    let mut xds_ratings = Vec::new();
    let mut c608_modes: HashMap<String, usize> = HashMap::new();
    let mut c608_rows: BTreeMap<u8, usize> = BTreeMap::new();
    let mut c708_anchors: BTreeMap<(u8, u8, u8), usize> = BTreeMap::new();
    let mut psip_channels = Vec::new();
    let mut psip_eit_titles = Vec::new();
    let mut caption_samples = Vec::new();

    for rec in &records {
        let pts_sec = rec.stream_time.pts_90khz.map(|p| p as f64 / 90_000.0);
        match &rec.event {
            CorpusEvent::SessionStarted { .. } => *counts.entry("session_started").or_default() += 1,
            CorpusEvent::SessionEnded { .. } => *counts.entry("session_ended").or_default() += 1,
            CorpusEvent::TunerTelemetry { .. } => *counts.entry("tuner_telemetry").or_default() += 1,
            CorpusEvent::XdsSilence { .. } => *counts.entry("xds_silence").or_default() += 1,
            CorpusEvent::Wire(we) => match we {
                WireEvent::Discontinuity { .. } => *counts.entry("discontinuity").or_default() += 1,
                WireEvent::PatChanged { .. } => *counts.entry("pat_changed").or_default() += 1,
                WireEvent::PmtChanged { table, .. } => {
                    *counts.entry("pmt_changed").or_default() += 1;
                    let ratings: Vec<String> = table
                        .advisories
                        .iter()
                        .filter_map(|a| a.description.clone())
                        .collect();
                    pmt_advisories.push((
                        pts_sec,
                        table.program_number,
                        if ratings.is_empty() {
                            "ABSENT".to_string()
                        } else {
                            ratings.join(",")
                        },
                    ));
                }
                WireEvent::PsipStt { .. } => *counts.entry("psip_stt").or_default() += 1,
                WireEvent::PsipTvctChanged { table, .. } => {
                    *counts.entry("psip_tvct_changed").or_default() += 1;
                    for ch in &table.channels {
                        psip_channels.push(format!(
                            "{}.{} {} (prog={}, src={})",
                            ch.major_channel, ch.minor_channel, ch.short_name, ch.program_number, ch.source_id
                        ));
                    }
                }
                WireEvent::PsipMgtChanged { .. } => *counts.entry("psip_mgt_changed").or_default() += 1,
                WireEvent::PsipEitChanged { table, .. } => {
                    *counts.entry("psip_eit_changed").or_default() += 1;
                    for ev in &table.events {
                        if let Some(title) = &ev.title {
                            psip_eit_titles.push(format!(
                                "src={} \"{}\" ({}m)",
                                table.source_id,
                                title,
                                ev.length_seconds / 60
                            ));
                        }
                    }
                }
                WireEvent::PsipEttChanged { .. } => *counts.entry("psip_ett_changed").or_default() += 1,
                WireEvent::Scte35Section { .. } => *counts.entry("scte35_section").or_default() += 1,
                WireEvent::XdsPacket(pkt) => {
                    *counts.entry("xds_packet").or_default() += 1;
                    if pkt.checksum_valid {
                        if let XdsDecoded::UsTvRating { rating, .. } = &pkt.decoded {
                            xds_ratings.push((pts_sec, rec.byte_offset, rating.clone()));
                        }
                    }
                }
                WireEvent::Cea608Frame(frame) => {
                    *counts.entry("cea608_frame").or_default() += 1;
                    for op in &frame.ops {
                        match op {
                            Cea608Op::Mode { channel, mode } if *channel == aircheck_wire::Cea608Channel::Cc1 => {
                                *c608_modes.entry(format!("{mode:?}")).or_default() += 1;
                            }
                            Cea608Op::Pac(pac) if pac.channel == aircheck_wire::Cea608Channel::Cc1 => {
                                *c608_rows.entry(pac.row).or_default() += 1;
                            }
                            _ => {}
                        }
                    }
                    if caption_samples.len() < 8 && frame.text.len() >= 18 {
                        caption_samples.push(frame.text.clone());
                    }
                }
                WireEvent::Cea708Packet(pkt) => {
                    *counts.entry("cea708_packet").or_default() += 1;
                    for svc in &pkt.services {
                        for cmd in &svc.commands {
                            if let Cea708Command::DefineWindow(w) = cmd {
                                *c708_anchors
                                    .entry((w.window_id, w.anchor_vertical, w.anchor_horizontal))
                                    .or_default() += 1;
                            }
                        }
                    }
                }
                WireEvent::AfdChanged { .. } => *counts.entry("afd_changed").or_default() += 1,
                WireEvent::Ac3HeaderChanged { header, .. } => {
                    *counts.entry("ac3_header_changed").or_default() += 1;
                    ac3_transitions.push((
                        pts_sec,
                        rec.pid.unwrap_or(0),
                        header.layout.clone(),
                        header.bitrate_kbps,
                        header.dialnorm,
                    ));
                }
            },
        }
    }

    println!("\nEvent counts:");
    for (k, v) in &counts {
        println!("  {k:<20} {v}");
    }
    if !psip_channels.is_empty() {
        println!("\nPSIP TVCT channels: {}", psip_channels.join(", "));
    }
    if !psip_eit_titles.is_empty() {
        psip_eit_titles.sort();
        psip_eit_titles.dedup();
        println!("PSIP EIT sample ({} unique): {}", psip_eit_titles.len(), psip_eit_titles.iter().take(6).cloned().collect::<Vec<_>>().join(" | "));
    }
    if !pmt_advisories.is_empty() {
        println!("\nPMT 0x87 advisory transitions ({}):", pmt_advisories.len());
        for (pts, prog, r) in pmt_advisories.iter().take(10) {
            println!("  pts={:?} prog={prog} -> {r}", pts.map(|x| format!("{x:.1}s")));
        }
    }
    if !xds_ratings.is_empty() {
        println!("\nXDS 0x01:0x05 US TV rating transitions ({}):", xds_ratings.len());
        for (pts, off, r) in xds_ratings.iter().take(20) {
            println!("  off={:.1}MB pts={:?} -> {r}", *off as f64 / 1e6, pts.map(|x| format!("{x:.1}s")));
        }
    }
    if !ac3_transitions.is_empty() {
        println!("\nAC-3 audio header transitions ({}):", ac3_transitions.len());
        for (pts, pid, layout, br, dn) in ac3_transitions.iter().take(15) {
            println!(
                "  pts={:?} pid={pid:#06x} layout={layout} bitrate={br:?}kbps dialnorm=-{dn}",
                pts.map(|x| format!("{x:.1}s"))
            );
        }
    }
    if !c608_modes.is_empty() || !c608_rows.is_empty() {
        println!("\nEIA-608 modes: {c608_modes:?}");
        println!("EIA-608 rows (1=top..15=bot): {c608_rows:?}");
    }
    if !c708_anchors.is_empty() {
        println!("CEA-708 DefineWindow (win,v,h)->count (top 10):");
        let mut pairs: Vec<_> = c708_anchors.into_iter().collect();
        pairs.sort_by(|a, b| b.1.cmp(&a.1));
        for ((w, v, h), cnt) in pairs.into_iter().take(10) {
            println!("  win{w} v={v} h={h} : {cnt}");
        }
    }
    if !caption_samples.is_empty() {
        println!("\nSample EIA-608 text:");
        for s in caption_samples.iter().take(5) {
            println!("  \"{}\"", s);
        }
    }
    Ok(())
}

fn event_kind_name(ev: &CorpusEvent) -> &'static str {
    match ev {
        CorpusEvent::SessionStarted { .. } => "session_started",
        CorpusEvent::SessionEnded { .. } => "session_ended",
        CorpusEvent::TunerTelemetry { .. } => "tuner_telemetry",
        CorpusEvent::XdsSilence { .. } => "xds_silence",
        CorpusEvent::Wire(we) => match we {
            WireEvent::Discontinuity { .. } => "discontinuity",
            WireEvent::PatChanged { .. } => "pat_changed",
            WireEvent::PmtChanged { .. } => "pmt_changed",
            WireEvent::PsipStt { .. } => "psip_stt",
            WireEvent::PsipTvctChanged { .. } => "psip_tvct_changed",
            WireEvent::PsipMgtChanged { .. } => "psip_mgt_changed",
            WireEvent::PsipEitChanged { .. } => "psip_eit_changed",
            WireEvent::PsipEttChanged { .. } => "psip_ett_changed",
            WireEvent::Scte35Section { .. } => "scte35_section",
            WireEvent::XdsPacket(_) => "xds_packet",
            WireEvent::Cea608Frame(_) => "cea608_frame",
            WireEvent::Cea708Packet(_) => "cea708_packet",
            WireEvent::AfdChanged { .. } => "afd_changed",
            WireEvent::Ac3HeaderChanged { .. } => "ac3_header_changed",
        },
    }
}

fn run_inspect(dir: PathBuf, kind: Option<String>, limit: usize) -> io::Result<()> {
    let records = read_records(&dir)?;
    let mut printed = 0usize;
    for rec in records {
        let name = event_kind_name(&rec.event);
        if let Some(ref want) = kind {
            if name != want {
                continue;
            }
        }
        let line = serde_json::to_string(&rec)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        println!("{line}");
        printed += 1;
        if printed >= limit {
            break;
        }
    }
    Ok(())
}

fn run_replay(src: PathBuf, out: PathBuf) -> io::Result<()> {
    let stats = replay_session(&src, &out, env!("CARGO_PKG_VERSION"))?;
    println!(
        "Replayed {} records ({} wire events re-decoded, {} changed) -> {}",
        stats.total_records,
        stats.redecoded_wire_events,
        stats.changed_events,
        out.display()
    );
    Ok(())
}

fn fmt_mmss(secs: f64) -> String {
    let total = secs.max(0.0);
    let mins = (total / 60.0).floor() as u64;
    let rem = total - (mins as f64 * 60.0);
    format!("{mins:02}:{rem:05.2}")
}

fn run_timeline(
    dir: PathBuf,
    from_sec: Option<f64>,
    to_sec: Option<f64>,
    program_filter: Option<u16>,
    verbose: bool,
) -> io::Result<()> {
    let records = read_records(&dir)?;

    // Establish baseline PTS (first observed PTS for the target program, or first overall).
    let base_pts = records
        .iter()
        .filter(|r| program_filter.is_none() || r.program == program_filter)
        .find_map(|r| r.stream_time.pts_90khz);

    let rel_sec = |pts: Option<u64>| -> Option<f64> {
        let (Some(b), Some(p)) = (base_pts, pts) else {
            return None;
        };
        // Handle 33-bit 90 kHz MPEG-TS PTS wrap cleanly.
        let diff = p.wrapping_sub(b) & 0x1_FFFF_FFFF;
        Some(diff as f64 / 90_000.0)
    };

    let mut cur_608_text = String::new();
    let mut cur_608_mode = String::from("?");
    let mut cur_608_row: Option<u8> = None;
    let mut cur_608_indent: Option<u8> = None;
    let mut cur_608_start: Option<f64> = None;
    let mut last_708_win: Option<(u8, u8, u8)> = None;

    let flush_cue = |text: &mut String,
                     start: &mut Option<f64>,
                     mode: &str,
                     row: Option<u8>,
                     indent: Option<u8>,
                     from: Option<f64>,
                     to: Option<f64>| {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            let t = start.unwrap_or(0.0);
            let in_win = from.is_none_or(|f| t >= f) && to.is_none_or(|e| t <= e);
            if in_win {
                println!(
                    "{:>8} ({:>6.1}s)  608 [{mode:<9} r={:<2} i={:<2}]  \"{}\"",
                    fmt_mmss(t),
                    t,
                    row.map(|r| r.to_string()).unwrap_or_else(|| "-".into()),
                    indent.map(|i| i.to_string()).unwrap_or_else(|| "-".into()),
                    trimmed
                );
            }
        }
        text.clear();
        *start = None;
    };

    for rec in &records {
        if let Some(pf) = program_filter {
            if rec.program.is_some() && rec.program != Some(pf) {
                continue;
            }
        }
        let t_opt = rel_sec(rec.stream_time.pts_90khz);
        let in_window = |t: Option<f64>| -> bool {
            match t {
                Some(v) => from_sec.is_none_or(|f| v >= f) && to_sec.is_none_or(|e| v <= e),
                None => from_sec.is_none(),
            }
        };

        match &rec.event {
            CorpusEvent::Wire(WireEvent::PmtChanged { table, .. }) => {
                if in_window(t_opt) {
                    flush_cue(&mut cur_608_text, &mut cur_608_start, &cur_608_mode, cur_608_row, cur_608_indent, from_sec, to_sec);
                    let adv: Vec<String> = table
                        .advisories
                        .iter()
                        .filter_map(|a| a.description.clone())
                        .collect();
                    let t = t_opt.unwrap_or(0.0);
                    println!(
                        "{:>8} ({:>6.1}s)  PMT  prog={} v={} advisory={}",
                        fmt_mmss(t),
                        t,
                        table.program_number,
                        table.version_number,
                        if adv.is_empty() { "ABSENT".to_string() } else { adv.join(",") }
                    );
                }
            }
            CorpusEvent::Wire(WireEvent::XdsPacket(pkt)) => {
                if in_window(t_opt) {
                    flush_cue(&mut cur_608_text, &mut cur_608_start, &cur_608_mode, cur_608_row, cur_608_indent, from_sec, to_sec);
                    let t = t_opt.unwrap_or(0.0);
                    println!(
                        "{:>8} ({:>6.1}s)  XDS  {:02x}:{:02x} ok={} {:?} raw={:02x?}",
                        fmt_mmss(t),
                        t,
                        pkt.class,
                        pkt.packet_type,
                        pkt.checksum_valid,
                        pkt.decoded,
                        pkt.raw
                    );
                }
            }
            CorpusEvent::Wire(WireEvent::Ac3HeaderChanged { header, .. }) => {
                if in_window(t_opt) {
                    let t = t_opt.unwrap_or(0.0);
                    println!(
                        "{:>8} ({:>6.1}s)  AC3  pid={:#06x} {} {:?}kbps dialnorm=-{}",
                        fmt_mmss(t),
                        t,
                        rec.pid.unwrap_or(0),
                        header.layout,
                        header.bitrate_kbps,
                        header.dialnorm
                    );
                }
            }
            CorpusEvent::Wire(WireEvent::AfdChanged {
                active_format_flag,
                active_format,
                ..
            }) => {
                if in_window(t_opt) {
                    let t = t_opt.unwrap_or(0.0);
                    println!(
                        "{:>8} ({:>6.1}s)  AFD  flag={active_format_flag} code={active_format:?}",
                        fmt_mmss(t),
                        t
                    );
                }
            }
            CorpusEvent::Wire(WireEvent::Cea608Frame(frame)) => {
                for op in &frame.ops {
                    match op {
                        Cea608Op::Mode { channel, mode } if *channel == aircheck_wire::Cea608Channel::Cc1 => {
                            let new_mode = format!("{mode:?}");
                            if new_mode != cur_608_mode {
                                flush_cue(&mut cur_608_text, &mut cur_608_start, &cur_608_mode, cur_608_row, cur_608_indent, from_sec, to_sec);
                                cur_608_mode = new_mode;
                            }
                        }
                        Cea608Op::Pac(pac) if pac.channel == aircheck_wire::Cea608Channel::Cc1 => {
                            if cur_608_row != Some(pac.row) && !cur_608_text.is_empty() {
                                cur_608_text.push_str(" / ");
                            }
                            cur_608_row = Some(pac.row);
                            cur_608_indent = pac.indent;
                        }
                        Cea608Op::Text { channel, text } if *channel == aircheck_wire::Cea608Channel::Cc1 => {
                            if cur_608_start.is_none() {
                                cur_608_start = t_opt;
                            }
                            cur_608_text.push_str(text);
                        }
                        Cea608Op::EndOfCaption { channel } | Cea608Op::CarriageReturn { channel }
                            if *channel == aircheck_wire::Cea608Channel::Cc1 =>
                        {
                            flush_cue(&mut cur_608_text, &mut cur_608_start, &cur_608_mode, cur_608_row, cur_608_indent, from_sec, to_sec);
                        }
                        Cea608Op::EraseDisplayedMemory { channel } if verbose => {
                            if in_window(t_opt) {
                                let t = t_opt.unwrap_or(0.0);
                                println!("{:>8} ({:>6.1}s)  608  [EDM {:?}]", fmt_mmss(t), t, channel);
                            }
                        }
                        _ => {}
                    }
                }
            }
            CorpusEvent::Wire(WireEvent::Cea708Packet(pkt)) if verbose => {
                if in_window(t_opt) {
                    for svc in &pkt.services {
                        for cmd in &svc.commands {
                            if let Cea708Command::DefineWindow(w) = cmd {
                                let key = (w.window_id, w.anchor_vertical, w.anchor_horizontal);
                                if last_708_win != Some(key) {
                                    last_708_win = Some(key);
                                    let t = t_opt.unwrap_or(0.0);
                                    println!(
                                        "{:>8} ({:>6.1}s)  708  DefineWindow win={} v={} h={} anchor={} rows={} cols={} vis={}",
                                        fmt_mmss(t),
                                        t,
                                        w.window_id,
                                        w.anchor_vertical,
                                        w.anchor_horizontal,
                                        w.anchor_id,
                                        w.row_count,
                                        w.col_count,
                                        w.visible
                                    );
                                }
                            }
                        }
                    }
                }
            }
            CorpusEvent::Wire(WireEvent::Discontinuity { kind, detail, .. }) if verbose => {
                if in_window(t_opt) {
                    let t = t_opt.unwrap_or(0.0);
                    println!("{:>8} ({:>6.1}s)  DISC {:?}: {detail}", fmt_mmss(t), t, kind);
                }
            }
            CorpusEvent::XdsSilence {
                program,
                silent_seconds,
            } => {
                if in_window(t_opt) {
                    let t = t_opt.unwrap_or(0.0);
                    println!(
                        "{:>8} ({:>6.1}s)  XDS_SILENCE prog={program} silent={silent_seconds}s",
                        fmt_mmss(t),
                        t
                    );
                }
            }
            _ => {}
        }
    }
    flush_cue(&mut cur_608_text, &mut cur_608_start, &cur_608_mode, cur_608_row, cur_608_indent, from_sec, to_sec);
    Ok(())
}

fn main() {
    let cli = Cli::parse();
    let res = match cli.command {
        Commands::Ingest {
            source,
            out,
            label,
            max_bytes,
        } => run_ingest(source, out, label, max_bytes),
        Commands::Capture {
            tuner,
            rf,
            channel,
            transport,
            filter,
            tuner_index,
            udp_port,
            duration,
            rotate_secs,
            auto_resume,
            out,
        } => run_capture(
            tuner,
            rf,
            channel,
            transport,
            filter,
            tuner_index,
            udp_port,
            duration,
            rotate_secs,
            auto_resume,
            out,
        ),
        Commands::Summary { dir } => run_summary(dir),
        Commands::Replay { src, out } => run_replay(src, out),
        Commands::Inspect { dir, kind, limit } => run_inspect(dir, kind, limit),
        Commands::Timeline {
            dir,
            from_sec,
            to_sec,
            program,
            verbose,
        } => run_timeline(dir, from_sec, to_sec, program, verbose),
    };
    if let Err(err) = res {
        eprintln!("aircheck error: {err}");
        std::process::exit(1);
    }
}
