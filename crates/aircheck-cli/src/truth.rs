use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::path::PathBuf;

use aircheck_corpus::{
    CaptureScope, CorpusEvent, CorpusRecord, SCHEMA_VERSION, SessionEndReason, SessionManifest,
    SourceKind, VchipSilenceTracker, read_manifest, read_records_tolerant,
};
use aircheck_invariants::{CONTEXT_SCHEMA_VERSION, SessionContext, load_profiles};
use aircheck_truth::{
    BroadcastTruthEngine, CoverageClass, TruthConfig, TruthTimeline, format_edl,
};
use aircheck_wire::{StreamTime, WireDemuxer};
use clap::ValueEnum;

use crate::common::{make_session_id, now_utc_ms, parser_version};

/// Exit code when `--format edl` fails `--min-coverage` (RFC 0003).
pub const EXIT_COVERAGE_BELOW_THRESHOLD: i32 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum TruthFormat {
    Json,
    Edl,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum MinCoverage {
    Full,
    Partial,
}

impl From<MinCoverage> for CoverageClass {
    fn from(m: MinCoverage) -> Self {
        match m {
            MinCoverage::Full => CoverageClass::Full,
            MinCoverage::Partial => CoverageClass::Partial,
        }
    }
}

fn coverage_label(class: CoverageClass) -> &'static str {
    match class {
        CoverageClass::Full => "full",
        CoverageClass::Partial => "partial",
        CoverageClass::Unsupported => "unsupported",
    }
}

fn load_context_file(path: &std::path::Path) -> io::Result<SessionContext> {
    let raw = fs::read_to_string(path)?;
    let ctx: SessionContext = serde_json::from_str(&raw).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid context JSON at {}: {e}", path.display()),
        )
    })?;
    if ctx.schema_version != CONTEXT_SCHEMA_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "unsupported context schema_version {} at {} (expected {})",
                ctx.schema_version,
                path.display(),
                CONTEXT_SCHEMA_VERSION
            ),
        ));
    }
    Ok(ctx)
}

#[allow(clippy::too_many_arguments)]
pub fn run_truth(
    source: PathBuf,
    profiles_path: Option<PathBuf>,
    profile_id: Option<String>,
    context_path: Option<PathBuf>,
    program: Option<u16>,
    target_title: Option<String>,
    include_non_target: bool,
    format: TruthFormat,
    min_coverage: MinCoverage,
) -> io::Result<i32> {
    if !source.exists() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("truth source does not exist: {}", source.display()),
        ));
    }

    let profiles = match profiles_path {
        Some(p) => Some(load_profiles(p)?),
        None => None,
    };

    if let Some(ref pid) = profile_id {
        let Some(ref cat) = profiles else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("--profile '{pid}' requires --profiles <FILE>"),
            ));
        };
        let exists = cat
            .multiplexes
            .iter()
            .any(|m| m.programs.iter().any(|p| p.id == *pid));
        if !exists {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("--profile '{pid}' does not match any program profile id in --profiles"),
            ));
        }
    }

    let external_context = match context_path {
        Some(p) => Some(load_context_file(&p)?),
        None if source.is_dir() => {
            let sibling = source.join("context.json");
            if sibling.exists() {
                Some(load_context_file(&sibling)?)
            } else {
                None
            }
        }
        None => None,
    };

    let has_explicit_profile = profile_id.is_some();
    let config = TruthConfig {
        external_context,
        profiles,
        explicit_profile_override: profile_id.clone().map(|id| (program, id)),
        target_title,
        ..Default::default()
    };

    let mut timeline = if source.is_dir() {
        evaluate_session_dir(&source, config)?
    } else {
        evaluate_mpeg_ts_file(&source, config)?
    };

    if has_explicit_profile && program.is_none() && timeline.programs.len() > 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "--profile '{}' on a multi-program capture requires --program <NUM>",
                profile_id.as_deref().unwrap_or("")
            ),
        ));
    }

    match format {
        TruthFormat::Json => {
            if let Some(target_prog) = program {
                if !timeline.programs.contains_key(&target_prog) {
                    return Err(missing_program_error(&timeline, Some(target_prog)));
                }
                timeline.programs.retain(|&p, _| p == target_prog);
            }
            let rendered = serde_json::to_string_pretty(&timeline)
                .map_err(|e| io::Error::other(e.to_string()))?;
            let mut stdout = io::stdout().lock();
            writeln!(stdout, "{rendered}")?;
            Ok(0)
        }
        TruthFormat::Edl => {
            let selected_prog = match program {
                Some(p) => {
                    if !timeline.programs.contains_key(&p) {
                        return Err(missing_program_error(&timeline, Some(p)));
                    }
                    p
                }
                None => match timeline.programs.len() {
                    0 => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "no MPEG programs observed in input",
                        ));
                    }
                    1 => *timeline.programs.keys().next().unwrap(),
                    _ => return Err(missing_program_error(&timeline, None)),
                },
            };

            let pt = &timeline.programs[&selected_prog];
            eprintln!(
                "coverage: {} (program={}, vch={}, breaks={}, unverified_windows={}, signals={:?}, blind_spots={:?})",
                coverage_label(pt.coverage.class),
                pt.program,
                pt.virtual_channel.as_deref().unwrap_or("-"),
                pt.breaks.len(),
                pt.unverified_windows.len(),
                pt.coverage.observed_signals,
                pt.coverage.blind_spots,
            );

            let required: CoverageClass = min_coverage.into();
            if pt.coverage.class < required {
                eprintln!(
                    "aircheck truth: coverage {} is below required --min-coverage {}; refusing EDL export (exit {EXIT_COVERAGE_BELOW_THRESHOLD})",
                    coverage_label(pt.coverage.class),
                    coverage_label(required)
                );
                return Ok(EXIT_COVERAGE_BELOW_THRESHOLD);
            }

            let edl = format_edl(pt, include_non_target);
            let mut stdout = io::stdout().lock();
            stdout.write_all(edl.as_bytes())?;
            stdout.flush()?;
            Ok(0)
        }
    }
}

fn missing_program_error(timeline: &TruthTimeline, requested: Option<u16>) -> io::Error {
    let available: Vec<String> = timeline
        .programs
        .values()
        .map(|p| match &p.virtual_channel {
            Some(v) => format!("{} ({v})", p.program),
            None => format!("{}", p.program),
        })
        .collect();
    let msg = match requested {
        Some(p) => format!(
            "program {p} not observed in input; observed programs: [{}]",
            available.join(", ")
        ),
        None => format!(
            "multiple programs observed [{}]; pass --program <NUM> for --format edl",
            available.join(", ")
        ),
    };
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

fn evaluate_session_dir(dir: &std::path::Path, config: TruthConfig) -> io::Result<TruthTimeline> {
    let manifest = read_manifest(dir)?;
    let (records, truncated) = read_records_tolerant(dir)?;
    let mut engine = BroadcastTruthEngine::new(manifest, config);
    for rec in &records {
        let _ = engine.push_record(rec);
    }
    Ok(engine.finalize(truncated))
}

fn evaluate_mpeg_ts_file(path: &std::path::Path, config: TruthConfig) -> io::Result<TruthTimeline> {
    let mut reader = BufReader::with_capacity(256 * 1024, File::open(path)?);
    let session_id = make_session_id("truth");
    let started_ms = now_utc_ms();
    let source_label = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "offline.ts".to_string());

    let manifest = SessionManifest {
        session_id: session_id.clone(),
        schema_version: SCHEMA_VERSION,
        parser_version: parser_version().to_string(),
        source_kind: SourceKind::OfflineFile,
        source_label,
        capture_scope: CaptureScope::Unknown,
        rf_channel: None,
        virtual_channel: None,
        pid_filter: None,
        tuner_index: None,
        started_at_utc_ms: started_ms,
        ended_at_utc_ms: None,
        end_reason: Some(SessionEndReason::Eof),
        packets_seen: 0,
        events_written: 0,
        events_file: String::new(),
    };

    let mut engine = BroadcastTruthEngine::new(manifest, config);
    let mut demuxer = WireDemuxer::new();
    let mut vchip_tracker = VchipSilenceTracker::default();
    let mut wire_events = Vec::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut seq = 0u64;
    let mut last_origins = std::collections::BTreeMap::new();

    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        demuxer.push_bytes(&buf[..n], &mut wire_events);
        let origins = demuxer.program_origin_pts();
        if origins != last_origins {
            last_origins = origins.clone();
            engine.set_program_origins(origins);
        }
        for rec in wire_events.drain(..) {
            let cr = CorpusRecord::from_wire(session_id.clone(), seq, None, rec);
            let _ = engine.push_record(&cr);
            seq += 1;
        }
        for srec in vchip_tracker.poll(&demuxer, &session_id, &mut seq, None) {
            let _ = engine.push_record(&srec);
        }
    }

    demuxer.finish(&mut wire_events);
    for rec in wire_events.drain(..) {
        let cr = CorpusRecord::from_wire(session_id.clone(), seq, None, rec);
        let _ = engine.push_record(&cr);
        seq += 1;
    }
    for srec in vchip_tracker.poll(&demuxer, &session_id, &mut seq, None) {
        let _ = engine.push_record(&srec);
    }

    let ended = CorpusRecord {
        session_id,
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
    };
    let _ = engine.push_record(&ended);

    // Anchor each program's container t = 0 to its initial video/PCR PTS so .edl aligns with frame 0.
    engine.set_program_origins(demuxer.program_origin_pts());
    Ok(engine.finalize(false))
}
