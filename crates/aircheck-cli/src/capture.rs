use std::collections::BTreeMap;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use aircheck_corpus::{
    CaptureScope, CorpusEvent, CorpusRecord, CorpusSink, JsonlZstdSink, SCHEMA_VERSION,
    SessionEndReason, SessionManifest, SourceKind, VchipSilenceTracker,
};
use aircheck_tuner::{
    AutoFilterMode, FULL_MUX_FILTER, HdHomeRunClient, TelemetryPoller, TunerError,
    UnlockedUdpCapture,
};
use aircheck_wire::{
    DiscontinuityKind, StreamTime, WireDemuxer, WireEvent, XdsDecoded, pts_delta_90khz,
};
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

enum CaptureSinkPlan<'a> {
    /// Fixed-duration single session writing to `session_dir` (used by `capture` and `survey`).
    SingleSession {
        session_dir: &'a Path,
        duration_secs: u64,
        overwrite: bool,
    },
    /// Continuous streaming capture (used by `aircheck watch`).
    /// Never tears down the tuner, `WireDemuxer`, or `VchipSilenceTracker` on disk rotation.
    /// When `out_root` is `None`, runs indefinitely with no disk sink and zero rotation.
    /// When `out_root` is `Some(root)`, rotates only the `JsonlZstdSink` every `rotate_secs`,
    /// writing `SessionEnded`/`SessionStarted` and cached structural tables ONLY to disk.
    Continuous {
        out_root: Option<&'a Path>,
        rotate_secs: u64,
    },
}

struct ActiveDiskSlice {
    session_id: String,
    dir: PathBuf,
    manifest: SessionManifest,
    sink: Box<dyn CorpusSink>,
    seq: u64,
    start_packets: u64,
    start_bytes: u64,
    started_at: Instant,
}

#[derive(Default)]
struct SliceBootstrapCache {
    pat: Option<CorpusRecord>,
    pmts: BTreeMap<u16, CorpusRecord>,
    tvct: Option<CorpusRecord>,
    mgt: Option<CorpusRecord>,
    eits: BTreeMap<(u16, u16, u8), CorpusRecord>,
    etts: BTreeMap<(u16, u32), CorpusRecord>,
    ac3: BTreeMap<(u16, u16), CorpusRecord>,
    afds: BTreeMap<(u16, u16), CorpusRecord>,
    xds_ratings: BTreeMap<(u16, u16), CorpusRecord>,
}

impl SliceBootstrapCache {
    fn observe(&mut self, rec: &CorpusRecord) {
        let CorpusEvent::Wire(ref we) = rec.event else {
            return;
        };
        match we {
            WireEvent::PatChanged { .. } => self.pat = Some(rec.clone()),
            WireEvent::PmtChanged { .. } => {
                if let Some(p) = rec.program {
                    self.pmts.insert(p, rec.clone());
                }
            }
            WireEvent::PsipTvctChanged { .. } => self.tvct = Some(rec.clone()),
            WireEvent::PsipMgtChanged { .. } => self.mgt = Some(rec.clone()),
            WireEvent::PsipEitChanged { table, .. } => {
                self.eits.insert(
                    (rec.pid.unwrap_or(0), table.source_id, table.section_number),
                    rec.clone(),
                );
            }
            WireEvent::PsipEttChanged { table, .. } => {
                let key = (rec.pid.unwrap_or(0), table.etm_id);
                if self.etts.len() >= 128 && !self.etts.contains_key(&key) {
                    if let Some(oldest_key) = self
                        .etts
                        .iter()
                        .min_by_key(|(_, r)| r.observed_at_utc_ms.unwrap_or(0))
                        .map(|(&k, _)| k)
                    {
                        self.etts.remove(&oldest_key);
                    }
                }
                self.etts.insert(key, rec.clone());
            }
            WireEvent::Ac3HeaderChanged { .. } => {
                if let (Some(p), Some(pid)) = (rec.program, rec.pid) {
                    self.ac3.insert((p, pid), rec.clone());
                }
            }
            WireEvent::AfdChanged { .. } => {
                if let (Some(p), Some(pid)) = (rec.program, rec.pid) {
                    self.afds.insert((p, pid), rec.clone());
                }
            }
            WireEvent::XdsPacket(pkt)
                if matches!(
                    pkt.decoded,
                    XdsDecoded::UsTvRating { .. } | XdsDecoded::MpaaRating { .. }
                ) =>
            {
                if let (Some(p), Some(pid)) = (rec.program, rec.pid) {
                    self.xds_ratings.insert((p, pid), rec.clone());
                }
            }
            _ => {}
        }
    }

    fn build_replay_records(
        &self,
        session_id: &str,
        start_seq: u64,
        byte_offset: u64,
        demuxer: &WireDemuxer,
        now_ms: i64,
    ) -> Vec<CorpusRecord> {
        let mut out = Vec::new();
        let mut seq = start_seq;
        let current_stt = demuxer.latest_stt_utc_ms();

        // Always rewrite `stream_time` and `stt_utc_ms` so Hour-1 timestamps can NEVER leak
        // into Hours 2..N and corrupt `first_pts_90khz` or `.edl` offsets.
        let mut push =
            |template: &CorpusRecord, st_override: Option<StreamTime>, stt_override: Option<i64>| {
                let mut r = template.clone();
                r.session_id = session_id.to_string();
                r.seq = seq;
                r.observed_at_utc_ms = Some(now_ms);
                r.byte_offset = byte_offset;
                r.stream_time = st_override.unwrap_or_default();
                r.stt_utc_ms = stt_override;
                out.push(r);
                seq += 1;
            };

        if let Some(ref pat) = self.pat {
            push(pat, None, current_stt);
        }
        for pmt in self.pmts.values() {
            push(pmt, None, current_stt);
        }
        if let Some(ref tvct) = self.tvct {
            push(tvct, None, current_stt);
        }
        if let Some(ref mgt) = self.mgt {
            push(mgt, None, current_stt);
        }
        for eit in self.eits.values() {
            push(eit, None, current_stt);
        }
        for ett in self.etts.values() {
            push(ett, None, current_stt);
        }
        for ac3 in self.ac3.values() {
            push(ac3, None, current_stt);
        }
        for ((prog, _pid), afd) in &self.afds {
            let st = demuxer.program_stream_time(*prog);
            if st.pts_90khz.is_some() {
                push(afd, Some(st), current_stt);
            }
        }
        // Only replay latest XDS rating into a newly rotated disk slice if V-chip is actively
        // transmitting right now (bounded [-5s, +15s] delta so >13.25h wraparound can never
        // falsely replay a stale rating), never during SilentVanc breaks.
        let liveness = demuxer.vchip_liveness();
        for ((prog, pid), xds) in &self.xds_ratings {
            if let Some(v) = liveness.iter().find(|v| v.program == *prog && v.pid == *pid) {
                let dt = pts_delta_90khz(v.last_vchip_pts, v.latest_video_pts);
                if (-5 * 90_000..15 * 90_000).contains(&dt) {
                    push(
                        xds,
                        Some(StreamTime {
                            pcr_90khz: v.pcr_90khz,
                            pts_90khz: Some(v.latest_video_pts),
                        }),
                        v.stt_utc_ms,
                    );
                }
            }
        }
        out
    }

    fn write_to_slice(
        &self,
        slice: &mut ActiveDiskSlice,
        demuxer: &WireDemuxer,
        now_ms: i64,
    ) -> Result<(), TunerError> {
        let byte_offset = demuxer.byte_offset().saturating_sub(slice.start_bytes);
        for rec in self.build_replay_records(&slice.session_id, slice.seq, byte_offset, demuxer, now_ms)
        {
            slice.sink.write_record(&rec).map_err(TunerError::Io)?;
            slice.seq += 1;
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn open_disk_slice(
    dir: &Path,
    overwrite: bool,
    source_kind: SourceKind,
    source_label: &str,
    capture_scope: CaptureScope,
    rf: Option<u16>,
    channel: Option<&str>,
    applied_filter: Option<&str>,
    used_tuner_idx: Option<u8>,
    pver: &str,
    started_ms: i64,
    start_packets: u64,
    start_bytes: u64,
) -> Result<(ActiveDiskSlice, CorpusRecord), TunerError> {
    let session_id = make_session_id("live");
    let manifest = SessionManifest {
        session_id: session_id.clone(),
        schema_version: SCHEMA_VERSION,
        parser_version: pver.to_string(),
        source_kind,
        source_label: source_label.to_string(),
        capture_scope,
        rf_channel: rf,
        virtual_channel: channel.map(str::to_string),
        pid_filter: applied_filter.map(str::to_string),
        tuner_index: used_tuner_idx,
        started_at_utc_ms: started_ms,
        ended_at_utc_ms: None,
        end_reason: None,
        packets_seen: 0,
        events_written: 0,
        events_file: "events.jsonl.zst".to_string(),
    };
    let mut sink: Box<dyn CorpusSink> = Box::new(
        JsonlZstdSink::create_with_options(dir, &manifest, overwrite).map_err(TunerError::Io)?,
    );
    let start_rec = CorpusRecord {
        session_id: session_id.clone(),
        seq: 0,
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
            pid_filter: applied_filter.map(str::to_string),
            tuner_index: used_tuner_idx,
            schema_version: SCHEMA_VERSION,
            parser_version: pver.to_string(),
        },
    };
    sink.write_record(&start_rec).map_err(TunerError::Io)?;
    Ok((
        ActiveDiskSlice {
            session_id,
            dir: dir.to_path_buf(),
            manifest,
            sink,
            seq: 1,
            start_packets,
            start_bytes,
            started_at: Instant::now(),
        },
        start_rec,
    ))
}

fn finalize_disk_slice(
    mut slice: ActiveDiskSlice,
    end_reason: SessionEndReason,
    demuxer: &WireDemuxer,
    applied_filter: Option<&str>,
    end_ms: i64,
    quiet_stdout: bool,
) -> Result<(SessionManifest, CorpusRecord), TunerError> {
    let slice_packets = demuxer.packets_seen().saturating_sub(slice.start_packets);
    let slice_bytes = demuxer.byte_offset().saturating_sub(slice.start_bytes);
    let end_rec = CorpusRecord {
        session_id: slice.session_id.clone(),
        seq: slice.seq,
        observed_at_utc_ms: Some(end_ms),
        byte_offset: slice_bytes,
        stream_time: StreamTime::default(),
        stt_utc_ms: None,
        program: None,
        pid: None,
        event: CorpusEvent::SessionEnded {
            reason: end_reason,
            packets_seen: slice_packets,
            events_written: slice.seq + 1,
        },
    };
    slice.sink.write_record(&end_rec).map_err(TunerError::Io)?;
    slice.seq += 1;

    if applied_filter.is_none()
        && slice.manifest.capture_scope == CaptureScope::Multiplex
        && !demuxer.saw_psip()
        && demuxer.program_count() == 1
    {
        slice.manifest.capture_scope = CaptureScope::SingleProgram;
    }

    slice.manifest.ended_at_utc_ms = Some(end_ms);
    slice.manifest.end_reason = Some(end_reason);
    slice.manifest.packets_seen = slice_packets;
    slice.manifest.events_written = slice.seq;
    slice.sink.finish(&slice.manifest).map_err(TunerError::Io)?;

    let out_size = std::fs::metadata(slice.dir.join(&slice.manifest.events_file))
        .map(|m| m.len())
        .unwrap_or(0);
    if quiet_stdout {
        eprintln!(
            "Captured {:.2} MB ({} packets, reason={:?}) -> {} events ({:.1} KB compressed) at {}",
            slice_bytes as f64 / 1e6,
            slice.manifest.packets_seen,
            end_reason,
            slice.manifest.events_written,
            out_size as f64 / 1024.0,
            slice.dir.display()
        );
    } else {
        println!(
            "Captured {:.2} MB ({} packets, reason={:?}) -> {} events ({:.1} KB compressed) at {}",
            slice_bytes as f64 / 1e6,
            slice.manifest.packets_seen,
            end_reason,
            slice.manifest.events_written,
            out_size as f64 / 1024.0,
            slice.dir.display()
        );
    }

    Ok((slice.manifest, end_rec))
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
    run_live_stream(
        client,
        rf,
        channel,
        chosen_transport,
        filter_spec,
        tuner_index,
        udp_port,
        CaptureSinkPlan::SingleSession {
            session_dir,
            duration_secs,
            overwrite,
        },
        false,
        shutdown,
        &mut |_| {},
    )
}

#[allow(clippy::too_many_arguments)]
pub fn run_watch_stream(
    client: &HdHomeRunClient,
    rf: u16,
    filter_spec: &FilterSpec,
    tuner_index: u8,
    udp_port: u16,
    out_root: Option<&Path>,
    rotate_secs: u64,
    shutdown: &AtomicBool,
    on_record: &mut dyn FnMut(&CorpusRecord),
) -> Result<SessionOutcome, TunerError> {
    run_live_stream(
        client,
        Some(rf),
        None,
        LiveTransport::Port65001,
        filter_spec,
        tuner_index,
        udp_port,
        CaptureSinkPlan::Continuous {
            out_root,
            rotate_secs,
        },
        true,
        shutdown,
        on_record,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_live_stream(
    client: &HdHomeRunClient,
    rf: Option<u16>,
    channel: Option<&str>,
    chosen_transport: LiveTransport,
    filter_spec: &FilterSpec,
    tuner_index: u8,
    udp_port: u16,
    sink_plan: CaptureSinkPlan<'_>,
    quiet_stdout: bool,
    shutdown: &AtomicBool,
    on_record: &mut dyn FnMut(&CorpusRecord),
) -> Result<SessionOutcome, TunerError> {
    enum LiveSource {
        Udp(UnlockedUdpCapture),
        Http(Box<dyn Read + Send>),
    }

    let duration_desc = match sink_plan {
        CaptureSinkPlan::SingleSession { duration_secs, .. } => format!("for {duration_secs}s"),
        CaptureSinkPlan::Continuous {
            out_root: Some(_),
            rotate_secs,
        } => format!("continuously (rotating --out every {rotate_secs}s)"),
        CaptureSinkPlan::Continuous { out_root: None, .. } => "continuously".to_string(),
    };

    let (source_kind, mut applied_filter, capture_scope, mut source) = match chosen_transport {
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
                    } else if quiet_stdout {
                        eprintln!(
                            "Auto-discovered RF {rf_num} filter (progs {:?}, {} guide PIDs): {}",
                            res.selected_programs,
                            res.psip_guide_pids.len(),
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

            if quiet_stdout {
                eprintln!(
                    "Capturing unlocked port 65001 RF {rf_num} on tuner{tuner_index} -> {} {duration_desc} (filter: {applied})...",
                    udp.target_uri()
                );
            } else {
                println!(
                    "Capturing unlocked port 65001 RF {rf_num} on tuner{tuner_index} -> {} {duration_desc} (filter: {applied})...",
                    udp.target_uri()
                );
            }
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
            if quiet_stdout {
                eprintln!("Capturing HTTP :5004/{path} {duration_desc}...");
            } else {
                println!("Capturing HTTP :5004/{path} {duration_desc}...");
            }
            (kind, None, scope, LiveSource::Http(stream))
        }
    };

    let source_label = match (rf, channel) {
        (Some(r), _) => format!("rf{r}"),
        (None, Some(c)) => format!("v{c}"),
        _ => "live".to_string(),
    };
    let started_ms = now_utc_ms();
    let pver = parser_version().to_string();
    let used_tuner_idx = match chosen_transport {
        LiveTransport::Port65001 => Some(tuner_index),
        LiveTransport::Http => None,
    };

    let stream_session_id = make_session_id("live");
    let mut stream_seq = 0u64;
    let stream_start_rec = CorpusRecord {
        session_id: stream_session_id.clone(),
        seq: stream_seq,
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
            parser_version: pver.clone(),
        },
    };
    on_record(&stream_start_rec);
    stream_seq += 1;

    let mut active_slice: Option<ActiveDiskSlice> = match sink_plan {
        CaptureSinkPlan::SingleSession {
            session_dir,
            overwrite,
            ..
        } => {
            let (slice, _) = open_disk_slice(
                session_dir,
                overwrite,
                source_kind,
                &source_label,
                capture_scope,
                rf,
                channel,
                applied_filter.as_deref(),
                used_tuner_idx,
                &pver,
                started_ms,
                0,
                0,
            )?;
            Some(slice)
        }
        CaptureSinkPlan::Continuous {
            out_root: Some(root),
            ..
        } => {
            let dir = root.join(format!("{source_label}-{started_ms}"));
            let (slice, _) = open_disk_slice(
                &dir,
                false,
                source_kind,
                &source_label,
                capture_scope,
                rf,
                channel,
                applied_filter.as_deref(),
                used_tuner_idx,
                &pver,
                started_ms,
                0,
                0,
            )?;
            Some(slice)
        }
        CaptureSinkPlan::Continuous { out_root: None, .. } => None,
    };

    let mut bootstrap_cache = match sink_plan {
        CaptureSinkPlan::Continuous {
            out_root: Some(_), ..
        } => Some(SliceBootstrapCache::default()),
        _ => None,
    };

    // Decoupled background telemetry polling so the hot UDP recv loop never stalls on TCP I/O.
    let mut telemetry_poller: Option<TelemetryPoller> = match &source {
        LiveSource::Udp(udp) => Some(udp.spawn_telemetry_poller(Duration::from_secs(15))),
        LiveSource::Http(_) => None,
    };

    let mut demuxer = WireDemuxer::new();
    let mut vchip_tracker = VchipSilenceTracker::default();
    let mut wire_events = Vec::new();
    let session_start = Instant::now();
    let deadline = match sink_plan {
        CaptureSinkPlan::SingleSession { duration_secs, .. } => {
            Some(session_start + Duration::from_secs(duration_secs))
        }
        CaptureSinkPlan::Continuous { .. } => None,
    };
    let mut end_reason = SessionEndReason::DurationReached;
    let mut total_bytes = 0u64;
    let mut transport_errors = 0u64;
    let mut last_flush = Instant::now();
    let mut pkt_buf = vec![0u8; 65536];
    let mut consecutive_udp_timeouts = 0u32;
    let mut warned_udp_stall = false;

    let emit_to_disk = |slice: &mut Option<ActiveDiskSlice>,
                        cache: &mut Option<SliceBootstrapCache>,
                        rec: &CorpusRecord|
     -> Result<(), TunerError> {
        if let Some(ref mut c) = *cache {
            c.observe(rec);
        }
        if let Some(ref mut sl) = *slice {
            let mut disk_rec = rec.clone();
            disk_rec.session_id = sl.session_id.clone();
            disk_rec.seq = sl.seq;
            disk_rec.byte_offset = rec.byte_offset.saturating_sub(sl.start_bytes);
            sl.sink.write_record(&disk_rec).map_err(TunerError::Io)?;
            sl.seq += 1;
        }
        Ok(())
    };

    while deadline.is_none_or(|d| Instant::now() < d) {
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
                        let cr = CorpusRecord::from_wire(
                            stream_session_id.clone(),
                            stream_seq,
                            Some(now_ms),
                            rec,
                        );
                        emit_to_disk(&mut active_slice, &mut bootstrap_cache, &cr)?;
                        on_record(&cr);
                        stream_seq += 1;
                    }
                    for srec in
                        vchip_tracker.poll(&demuxer, &stream_session_id, &mut stream_seq, Some(now_ms))
                    {
                        emit_to_disk(&mut active_slice, &mut bootstrap_cache, &srec)?;
                        on_record(&srec);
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
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                    if shutdown.load(Ordering::SeqCst) {
                        end_reason = SessionEndReason::SignalShutdown;
                        break;
                    }
                    continue;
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
                        let cr = CorpusRecord::from_wire(
                            stream_session_id.clone(),
                            stream_seq,
                            Some(now_ms),
                            rec,
                        );
                        emit_to_disk(&mut active_slice, &mut bootstrap_cache, &cr)?;
                        on_record(&cr);
                        stream_seq += 1;
                    }
                    for srec in
                        vchip_tracker.poll(&demuxer, &stream_session_id, &mut stream_seq, Some(now_ms))
                    {
                        emit_to_disk(&mut active_slice, &mut bootstrap_cache, &srec)?;
                        on_record(&srec);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                    if shutdown.load(Ordering::SeqCst) {
                        end_reason = SessionEndReason::SignalShutdown;
                        break;
                    }
                    continue;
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
                let trec = CorpusRecord {
                    session_id: stream_session_id.clone(),
                    seq: stream_seq,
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
                };
                emit_to_disk(&mut active_slice, &mut bootstrap_cache, &trec)?;
                on_record(&trec);
                stream_seq += 1;
            }
        }

        // Seamless in-loop disk rotation for `aircheck watch --out`: rotate ONLY the disk sink
        // without releasing the tuner, resetting `WireDemuxer` / `VchipSilenceTracker`, or feeding
        // synthetic `SessionEnded` / XDS-replay spikes into `on_record`.
        if let CaptureSinkPlan::Continuous {
            out_root: Some(root),
            rotate_secs,
        } = sink_plan
        {
            if rotate_secs > 0
                && active_slice
                    .as_ref()
                    .is_some_and(|sl| sl.started_at.elapsed() >= Duration::from_secs(rotate_secs))
            {
                let rot_ms = now_utc_ms();
                if let Some(closing) = active_slice.take() {
                    let _ = finalize_disk_slice(
                        closing,
                        SessionEndReason::DurationReached,
                        &demuxer,
                        applied_filter.as_deref(),
                        rot_ms,
                        quiet_stdout,
                    )?;
                }
                let next_dir = root.join(format!("{source_label}-{rot_ms}"));
                let (mut next_slice, _) = open_disk_slice(
                    &next_dir,
                    false,
                    source_kind,
                    &source_label,
                    capture_scope,
                    rf,
                    channel,
                    applied_filter.as_deref(),
                    used_tuner_idx,
                    &pver,
                    rot_ms,
                    demuxer.packets_seen(),
                    demuxer.byte_offset(),
                )?;
                if let Some(ref cache) = bootstrap_cache {
                    cache.write_to_slice(&mut next_slice, &demuxer, rot_ms)?;
                }
                active_slice = Some(next_slice);
                last_flush = Instant::now();
            }
        }

        // Periodic crash-safe zstd frame flush every 15s (even during quiet periods).
        if last_flush.elapsed() >= Duration::from_secs(15) {
            last_flush = Instant::now();
            if let Some(ref mut sl) = active_slice {
                sl.sink.flush().map_err(TunerError::Io)?;
            }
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
    let mut final_dir = PathBuf::new();
    let mut final_packets = demuxer.packets_seen();
    let mut final_events = stream_seq;
    if let Some(closing) = active_slice.take() {
        final_dir = closing.dir.clone();
        let (manifest, end_rec) = finalize_disk_slice(
            closing,
            end_reason,
            &demuxer,
            applied_filter.as_deref(),
            end_ms,
            quiet_stdout,
        )?;
        final_packets = manifest.packets_seen;
        final_events = manifest.events_written;
        if matches!(sink_plan, CaptureSinkPlan::SingleSession { .. }) {
            on_record(&end_rec);
        }
    }

    // Release hardware tuner after data is safely on disk.
    if let LiveSource::Udp(ref mut udp) = source {
        udp.release();
    }

    Ok(SessionOutcome {
        end_reason,
        session_dir: final_dir,
        elapsed,
        packets_seen: final_packets,
        events_written: final_events,
        transport_errors,
        applied_filter: applied_filter.take(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use aircheck_wire::{
        Ac3AudioCodingMode, Ac3Header, EitEvent, PmtTable, PsipEit, PsipEtt, RawBytes,
    };

    #[test]
    fn slice_bootstrap_cache_clears_stale_pts_preserves_eit_pids_and_replays_ett() {
        let mut cache = SliceBootstrapCache::default();
        let hour1_pts = 90_000 * 10;
        let hour1_stt = 1_798_800_000_000i64;

        let mk = |seq: u64, prog: Option<u16>, pid: Option<u16>, event: WireEvent| CorpusRecord {
            session_id: "hour-1".to_string(),
            seq,
            observed_at_utc_ms: Some(hour1_stt),
            byte_offset: seq * 188,
            stream_time: StreamTime {
                pcr_90khz: Some(hour1_pts),
                pts_90khz: Some(hour1_pts),
            },
            stt_utc_ms: Some(hour1_stt),
            program: prog,
            pid,
            event: CorpusEvent::Wire(event),
        };

        cache.observe(&mk(
            1,
            Some(3),
            Some(0x0030),
            WireEvent::PmtChanged {
                table: PmtTable {
                    program_number: 3,
                    version_number: 1,
                    pcr_pid: 0x0031,
                    registration: Some("GA94".to_string()),
                    advisories: vec![],
                    streams: vec![],
                },
                raw: RawBytes::default(),
            },
        ));
        cache.observe(&mk(
            2,
            Some(3),
            Some(0x0034),
            WireEvent::Ac3HeaderChanged {
                header: Ac3Header {
                    fscod: 0,
                    sample_rate_hz: Some(48_000),
                    frmsizecod: 20,
                    bitrate_kbps: Some(384),
                    bsid: 8,
                    bsmod: 0,
                    acmod: Ac3AudioCodingMode::Mono,
                    lfeon: false,
                    layout: "1.0".to_string(),
                    dialnorm: 24,
                    dialnorm2: None,
                },
                raw: RawBytes::default(),
            },
        ));
        // Two different EIT PIDs with identical (source_id=1, section_number=0) must BOTH survive!
        for (idx, pid) in [(3, 0x1D00u16), (4, 0x1D01u16)] {
            cache.observe(&mk(
                idx,
                None,
                Some(pid),
                WireEvent::PsipEitChanged {
                    table: PsipEit {
                        source_id: 1,
                        version_number: 1,
                        section_number: 0,
                        events: vec![EitEvent {
                            event_id: idx as u16,
                            start_time_gps: 1000,
                            length_seconds: 1800,
                            etm_location: 1,
                            title: Some(format!("EIT PID {pid:#x}")),
                            advisories: vec![],
                        }],
                    },
                    raw: RawBytes::default(),
                },
            ));
        }
        cache.observe(&mk(
            5,
            None,
            Some(0x1E00),
            WireEvent::PsipEttChanged {
                table: PsipEtt {
                    etm_id: 0x0001_0003,
                    source_id: 1,
                    event_id: Some(3),
                    version_number: 1,
                    text: Some("Program description".to_string()),
                },
                raw: RawBytes::default(),
            },
        ));

        let demuxer = WireDemuxer::new();
        let hour2_ms = hour1_stt + 3_600_000;
        let replayed = cache.build_replay_records("hour-2", 1, 0, &demuxer, hour2_ms);

        // Must replay PMT + 2 distinct EITs + ETT + AC3 = 5 records.
        assert_eq!(replayed.len(), 5);
        for rec in &replayed {
            assert_eq!(rec.session_id, "hour-2");
            assert_eq!(rec.observed_at_utc_ms, Some(hour2_ms));
            // Hour-1 PTS & STT MUST NOT leak into Hour 2!
            assert_eq!(rec.stream_time.pts_90khz, None);
            assert_eq!(rec.stream_time.pcr_90khz, None);
            assert_eq!(rec.stt_utc_ms, None);
        }
        let eit_count = replayed
            .iter()
            .filter(|r| matches!(r.event, CorpusEvent::Wire(WireEvent::PsipEitChanged { .. })))
            .count();
        assert_eq!(eit_count, 2, "EIT-0 and EIT-1 on distinct PIDs must not clobber each other");
        assert!(
            replayed
                .iter()
                .any(|r| matches!(r.event, CorpusEvent::Wire(WireEvent::PsipEttChanged { .. }))),
            "ETT must be replayed so rotated slices do not trip INV-201"
        );
    }
}
