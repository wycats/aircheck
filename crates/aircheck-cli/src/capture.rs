use std::collections::HashMap;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use aircheck_corpus::{
    CaptureScope, CorpusEvent, CorpusRecord, CorpusSink, JsonlZstdSink, SCHEMA_VERSION,
    SessionEndReason, SessionManifest, SourceKind,
};
use aircheck_tuner::{
    AutoFilterMode, FULL_MUX_FILTER, HdHomeRunClient, TelemetryPoller, TunerError,
    UnlockedUdpCapture,
};
use aircheck_wire::{DiscontinuityKind, StreamTime, WireDemuxer, WireEvent};
use clap::ValueEnum;

use crate::common::{
    install_shutdown_flag, make_session_id, now_utc_ms, parser_version, preflight_writable_dir,
    sleep_interruptible,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum LiveTransport {
    /// Unlocked native SiliconDust port 65001 UDP stream with optional hardware PID filter.
    #[value(name = "65001")]
    Port65001,
    /// Explicit HTTP :5004 stream (/auto/ch<rf> or /auto/v<major>.<minor>).
    Http,
}

/// Parsed `--filter` option.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FilterSpec {
    FullMux,
    Auto(AutoFilterMode),
    Explicit(String),
}

impl FilterSpec {
    pub fn parse(raw: Option<&str>) -> Self {
        let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return Self::FullMux;
        };
        match s.to_ascii_lowercase().as_str() {
            "auto" | "auto:primary" => Self::Auto(AutoFilterMode::Primary),
            "auto:all" => Self::Auto(AutoFilterMode::All),
            "all" | "full" => Self::FullMux,
            _ => Self::Explicit(s.to_string()),
        }
    }
}

/// Summary returned by a single capture session (shared by `capture` and `survey`).
#[derive(Debug, Clone)]
pub struct SessionOutcome {
    pub end_reason: SessionEndReason,
    pub session_dir: PathBuf,
    pub elapsed: Duration,
    pub packets_seen: u64,
    pub events_written: u64,
    pub transport_errors: u64,
    pub applied_filter: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub fn run_capture(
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
    overwrite: bool,
    out_dir: PathBuf,
) -> io::Result<()> {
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

    // Preflight corpus root writability BEFORE touching tuner hardware.
    preflight_writable_dir(&out_dir)?;

    let shutdown = install_shutdown_flag();
    let client = HdHomeRunClient::new(&tuner);
    let filter_spec = FilterSpec::parse(filter.as_deref());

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

    let mut remaining_budget = if continuous {
        None
    } else {
        Some(Duration::from_secs(duration_secs))
    };

    let mut backoff_secs = 5u64;
    loop {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }

        let this_slice_secs = match remaining_budget {
            Some(rem) if rem.as_secs() == 0 => break,
            Some(rem) => rem.as_secs().min(slice_secs),
            None => slice_secs,
        };

        // Consistent --out semantics: `capture` ALWAYS treats --out as a corpus root directory
        // and writes clean timestamped session subdirectories inside it.
        let session_dir = out_dir.join(format!("{source_label}-{}", now_utc_ms()));

        match run_capture_session(
            &client,
            rf,
            channel.as_deref(),
            chosen_transport,
            &filter_spec,
            tuner_index,
            udp_port,
            this_slice_secs,
            &session_dir,
            overwrite,
            &shutdown,
        ) {
            Ok(outcome) => {
                if let Some(ref mut rem) = remaining_budget {
                    *rem = rem.saturating_sub(outcome.elapsed);
                }
                match outcome.end_reason {
                    SessionEndReason::SignalShutdown => break,
                    SessionEndReason::DurationReached => {
                        backoff_secs = 5;
                        if !continuous {
                            break;
                        }
                        continue;
                    }
                    SessionEndReason::TunerPreempted
                    | SessionEndReason::StreamInterrupted
                    | SessionEndReason::YieldedToPrimaryDvr
                    | SessionEndReason::Eof => {
                        if !resume {
                            break;
                        }
                        // Only reset backoff if the session ran healthily for >= 30s.
                        if outcome.elapsed >= Duration::from_secs(30) {
                            backoff_secs = 5;
                        }
                        eprintln!(
                            "Session ended ({:?} after {:.1}s); waiting politely ({backoff_secs}s backoff) before retrying tuner{tuner_index}...",
                            outcome.end_reason,
                            outcome.elapsed.as_secs_f64()
                        );
                        if sleep_interruptible(Duration::from_secs(backoff_secs), &shutdown) {
                            break;
                        }
                        backoff_secs = (backoff_secs * 2).min(60);
                    }
                }
            }
            Err(e) if e.is_retryable() && resume => {
                eprintln!(
                    "Retryable tuner error on tuner{tuner_index} ({e}); backing off {backoff_secs}s..."
                );
                if sleep_interruptible(Duration::from_secs(backoff_secs), &shutdown) {
                    break;
                }
                backoff_secs = (backoff_secs * 2).min(60);
            }
            Err(e) => return Err(e.into_io_error()),
        }
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn run_capture_session(
    client: &HdHomeRunClient,
    rf: Option<u16>,
    channel: Option<&str>,
    chosen_transport: LiveTransport,
    filter_spec: &FilterSpec,
    tuner_index: u8,
    udp_port: u16,
    duration_secs: u64,
    session_dir: &Path,
    overwrite: bool,
    shutdown: &AtomicBool,
) -> Result<SessionOutcome, TunerError> {
    enum LiveSource {
        Udp(UnlockedUdpCapture),
        Http(Box<dyn Read + Send>),
    }

    let (source_kind, mut applied_filter, mut capture_scope, mut source) = match chosen_transport {
        LiveTransport::Port65001 => {
            let rf_num = rf.ok_or_else(|| {
                TunerError::InvalidInput("--rf is required for port 65001 capture".into())
            })?;
            let initial_filter = match filter_spec {
                FilterSpec::Explicit(s) => Some(s.as_str()),
                FilterSpec::FullMux | FilterSpec::Auto(_) => None,
            };
            let mut udp = UnlockedUdpCapture::start(
                client.clone(),
                tuner_index,
                rf_num,
                initial_filter,
                udp_port,
            )?;

            let applied = match filter_spec {
                FilterSpec::Auto(mode) => {
                    let res = udp.apply_auto_filter(*mode)?;
                    if res.fell_back_to_full_mux {
                        eprintln!(
                            "Warning: RF {rf_num} auto-filter discovery timed out; falling back to full mux ({})",
                            res.filter_spec
                        );
                    } else {
                        println!(
                            "Auto-discovered RF {rf_num} filter (progs {:?}, {} guide PIDs): {}",
                            res.selected_programs,
                            res.psip_guide_pids.len(),
                            res.filter_spec
                        );
                    }
                    res.filter_spec
                }
                _ => udp.applied_filter().to_string(),
            };

            let scope = if applied.eq_ignore_ascii_case(FULL_MUX_FILTER) {
                CaptureScope::Multiplex
            } else {
                CaptureScope::FilteredMultiplex
            };

            println!(
                "Capturing unlocked port 65001 RF {rf_num} on tuner{tuner_index} -> {} for {duration_secs}s (filter: {applied})...",
                udp.target_uri()
            );
            (
                SourceKind::LivePort65001Udp,
                Some(applied),
                scope,
                LiveSource::Udp(udp),
            )
        }
        LiveTransport::Http => {
            let (path, kind, scope) = match (rf, channel) {
                (Some(r), _) => (
                    format!("auto/ch{r}"),
                    SourceKind::LiveHttpMux,
                    CaptureScope::Multiplex,
                ),
                (None, Some(c)) => (
                    format!("auto/v{c}"),
                    SourceKind::LiveHttpProgram,
                    CaptureScope::SingleProgram,
                ),
                _ => {
                    return Err(TunerError::InvalidInput(
                        "provide --rf or --channel for HTTP capture".into(),
                    ));
                }
            };
            let stream = client.open_http_stream(&path)?;
            println!("Capturing HTTP :5004/{path} for {duration_secs}s...");
            (kind, None, scope, LiveSource::Http(stream))
        }
    };

    let session_id = make_session_id("live");
    let started_ms = now_utc_ms();
    let pver = parser_version().to_string();
    let used_tuner_idx = match chosen_transport {
        LiveTransport::Port65001 => Some(tuner_index),
        LiveTransport::Http => None,
    };
    let mut manifest = SessionManifest {
        session_id: session_id.clone(),
        schema_version: SCHEMA_VERSION,
        parser_version: pver.clone(),
        source_kind,
        source_label: match (rf, channel) {
            (Some(r), _) => format!("rf{r}"),
            (None, Some(c)) => format!("v{c}"),
            _ => "live".to_string(),
        },
        capture_scope,
        rf_channel: rf,
        virtual_channel: channel.map(str::to_string),
        pid_filter: applied_filter.clone(),
        tuner_index: used_tuner_idx,
        started_at_utc_ms: started_ms,
        ended_at_utc_ms: None,
        end_reason: None,
        packets_seen: 0,
        events_written: 0,
        events_file: "events.jsonl.zst".to_string(),
    };

    let mut sink: Box<dyn CorpusSink> = Box::new(
        JsonlZstdSink::create_with_options(session_dir, &manifest, overwrite)
            .map_err(TunerError::Io)?,
    );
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
            pid_filter: applied_filter.clone(),
            tuner_index: used_tuner_idx,
            schema_version: SCHEMA_VERSION,
            parser_version: pver,
        },
    })
    .map_err(TunerError::Io)?;
    seq += 1;

    // Decoupled background telemetry polling so the hot UDP recv loop never stalls on TCP I/O.
    let mut telemetry_poller: Option<TelemetryPoller> = match &source {
        LiveSource::Udp(udp) => Some(udp.spawn_telemetry_poller(Duration::from_secs(15))),
        LiveSource::Http(_) => None,
    };

    let mut demuxer = WireDemuxer::new();
    let mut wire_events = Vec::new();
    let session_start = Instant::now();
    let deadline = session_start + Duration::from_secs(duration_secs);
    let mut end_reason = SessionEndReason::DurationReached;
    let mut total_bytes = 0u64;
    let mut transport_errors = 0u64;
    let mut last_xds_check = Instant::now();
    let mut xds_prev_counts: HashMap<u16, u64> = HashMap::new();
    let mut xds_last_alive: HashMap<u16, Instant> = HashMap::new();
    let mut xds_silence_emitted: HashMap<u16, bool> = HashMap::new();
    let mut pkt_buf = vec![0u8; 65536];
    let mut consecutive_udp_timeouts = 0u32;
    let mut warned_udp_stall = false;

    while Instant::now() < deadline {
        if shutdown.load(Ordering::SeqCst) {
            end_reason = SessionEndReason::SignalShutdown;
            break;
        }

        match &mut source {
            LiveSource::Udp(udp) => match udp.recv(&mut pkt_buf) {
                Ok(n) if n > 0 => {
                    consecutive_udp_timeouts = 0;
                    total_bytes += n as u64;
                    let now_ms = now_utc_ms();
                    demuxer.push_bytes(&pkt_buf[..n], &mut wire_events);
                    for rec in wire_events.drain(..) {
                        if matches!(
                            rec.event,
                            WireEvent::Discontinuity {
                                kind: DiscontinuityKind::TransportError,
                                ..
                            }
                        ) {
                            transport_errors += 1;
                        }
                        let cr = CorpusRecord::from_wire(session_id.clone(), seq, Some(now_ms), rec);
                        sink.write_record(&cr).map_err(TunerError::Io)?;
                        seq += 1;
                    }
                }
                Ok(_) => {}
                Err(e)
                    if e.kind() == io::ErrorKind::WouldBlock
                        || e.kind() == io::ErrorKind::TimedOut =>
                {
                    consecutive_udp_timeouts += 1;
                    match udp.still_owns_target() {
                        Ok(false) => {
                            end_reason = SessionEndReason::TunerPreempted;
                            break;
                        }
                        Ok(true) => {
                            if total_bytes == 0
                                && consecutive_udp_timeouts >= 7
                                && !warned_udp_stall
                            {
                                warned_udp_stall = true;
                                eprintln!(
                                    "Warning: tuner{tuner_index} still targets {}, but 0 UDP bytes arrived for ~14s (check host firewall / routing)",
                                    udp.target_uri()
                                );
                            }
                        }
                        Err(ctrl_err) => {
                            eprintln!(
                                "Control check failed during UDP timeout ({ctrl_err}); marking stream interrupted."
                            );
                            end_reason = SessionEndReason::StreamInterrupted;
                            break;
                        }
                    }
                }
                Err(e) => {
                    eprintln!("UDP stream error on tuner{tuner_index}: {e}");
                    end_reason = SessionEndReason::StreamInterrupted;
                    break;
                }
            },
            LiveSource::Http(stream) => match stream.read(&mut pkt_buf) {
                Ok(0) => {
                    eprintln!("HTTP stream closed unexpectedly (EOF).");
                    end_reason = SessionEndReason::StreamInterrupted;
                    break;
                }
                Ok(n) => {
                    total_bytes += n as u64;
                    let now_ms = now_utc_ms();
                    demuxer.push_bytes(&pkt_buf[..n], &mut wire_events);
                    for rec in wire_events.drain(..) {
                        if matches!(
                            rec.event,
                            WireEvent::Discontinuity {
                                kind: DiscontinuityKind::TransportError,
                                ..
                            }
                        ) {
                            transport_errors += 1;
                        }
                        let cr = CorpusRecord::from_wire(session_id.clone(), seq, Some(now_ms), rec);
                        sink.write_record(&cr).map_err(TunerError::Io)?;
                        seq += 1;
                    }
                }
                Err(e) => {
                    eprintln!("HTTP stream read error: {e}");
                    end_reason = SessionEndReason::StreamInterrupted;
                    break;
                }
            },
        }

        // Drain any background telemetry samples non-blockingly.
        if let Some(ref poller) = telemetry_poller {
            for sample in poller.try_drain() {
                sink.write_record(&CorpusRecord {
                    session_id: session_id.clone(),
                    seq,
                    observed_at_utc_ms: Some(sample.observed_at_utc_ms),
                    byte_offset: demuxer.byte_offset(),
                    stream_time: StreamTime::default(),
                    stt_utc_ms: None,
                    program: None,
                    pid: None,
                    event: CorpusEvent::TunerTelemetry {
                        signal_strength: sample.signal_strength,
                        signal_quality: sample.signal_quality,
                        symbol_quality: sample.symbol_quality,
                        raw_status: sample.raw_status,
                    },
                })
                .map_err(TunerError::Io)?;
                seq += 1;
            }
        }

        // Periodic XDS liveness check + crash-safe zstd frame flush every 15s.
        if last_xds_check.elapsed() >= Duration::from_secs(15) {
            let now = Instant::now();
            last_xds_check = now;
            let now_ms = now_utc_ms();

            for (prog, cnt) in demuxer.xds_valid_counts() {
                let prev = xds_prev_counts.insert(prog, cnt).unwrap_or(0);
                if cnt > prev {
                    xds_last_alive.insert(prog, now);
                    xds_silence_emitted.insert(prog, false);
                } else if let Some(&alive_at) = xds_last_alive.get(&prog) {
                    let silent_secs = now.duration_since(alive_at).as_secs();
                    if silent_secs >= 30 && !xds_silence_emitted.get(&prog).copied().unwrap_or(false)
                    {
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
                        })
                        .map_err(TunerError::Io)?;
                        seq += 1;
                    }
                }
            }
            sink.flush().map_err(TunerError::Io)?;
        }
    }

    // Stop background poller before shutdown.
    if let Some(ref mut poller) = telemetry_poller {
        poller.stop();
    }

    // CRITICAL CRASH-SAFETY ORDER:
    // Always flush & finalize the corpus sink and manifest BEFORE calling `udp.release()`,
    // so a slow/unreachable tuner during SIGTERM can NEVER prevent clean disk finalization.
    let end_ms = now_utc_ms();
    let elapsed = session_start.elapsed();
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
    })
    .map_err(TunerError::Io)?;
    seq += 1;

    if applied_filter.is_none() && capture_scope == CaptureScope::Multiplex && !demuxer.saw_psip() {
        capture_scope = if demuxer.program_count() == 1 {
            CaptureScope::SingleProgram
        } else {
            capture_scope
        };
    }

    manifest.capture_scope = capture_scope;
    manifest.ended_at_utc_ms = Some(end_ms);
    manifest.end_reason = Some(end_reason);
    manifest.packets_seen = demuxer.packets_seen();
    manifest.events_written = seq;
    sink.finish(&manifest).map_err(TunerError::Io)?;

    // Release hardware tuner after data is safely on disk.
    if let LiveSource::Udp(ref mut udp) = source {
        udp.release();
    }

    let out_size = std::fs::metadata(session_dir.join(&manifest.events_file))
        .map(|m| m.len())
        .unwrap_or(0);
    println!(
        "Captured {:.2} MB ({} packets, reason={:?}) -> {} events ({:.1} KB compressed) at {}",
        total_bytes as f64 / 1e6,
        manifest.packets_seen,
        end_reason,
        manifest.events_written,
        out_size as f64 / 1024.0,
        session_dir.display()
    );

    Ok(SessionOutcome {
        end_reason,
        session_dir: session_dir.to_path_buf(),
        elapsed,
        packets_seen: manifest.packets_seen,
        events_written: manifest.events_written,
        transport_errors,
        applied_filter: applied_filter.take(),
    })
}
