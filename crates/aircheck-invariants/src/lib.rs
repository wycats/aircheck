//! `aircheck-invariants`: executable North American ATSC 1.0 broadcast canon.
//!
//! Evaluates one unified set of typed invariant predicates over both synthetic `proptest`
//! streams and real archived `aircheck-corpus` sessions, mediated by decoupled
//! `SessionContext` schedule priors (`context.json`) and optional local `StationProfileSet`
//! capability baselines (`profiles.json`).

pub mod context;
pub mod facts;
pub mod invariants;
pub mod profile;
pub mod report;
pub mod types;

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use aircheck_corpus::{SessionManifest, read_manifest, read_records_tolerant};

pub use context::{
    AiringPrior, CONTEXT_SCHEMA_VERSION, ChannelContext, GuideSource, PriorDisagreement,
    SchedulePriors, SessionContext, find_window_disagreement, session_broadcast_window_utc_s,
    synthesize_psip_context, synthesize_psip_context_from_psip, titles_compatible,
};
pub use facts::{
    ClwBurst, ClwWipeTrain, PaintOnPulse, ProgramFacts, PsipMultiplexFacts, RfHealthFacts,
    RollUpExitEvent, Scte35Fact, SessionFacts, SessionFactsAccumulator, SignalDelta, TunerRfStats,
    TunerStepDrop, XdsLivenessEvent, XdsProgramNameEvent, XdsRatingEvent, XdsTextEvent,
};
pub use invariants::{
    INV_202_CLEAN_CEILING_SECS, INV_202_PAIRING_WINDOW_SECS, Invariant, default_registry,
    evaluate_batch, evaluate_session,
};
pub use profile::{
    Ac3TrackExpectation, AfdMode, Cea708Mode, Cea708Profile, ClwProfile, MgtGuidePidExpectation,
    MultiplexMatch, MultiplexProfile, PROFILE_SCHEMA_VERSION, PmtAdvisoryExpectation, ProgramMatch,
    ProgramProfile, RangeI64, ResolvedProfiles, StationProfileSet, XdsAdBusMode, XdsArchetype,
    compare_profile_drift, has_explicit_none_transition, has_rated_to_none_transition,
    has_sustained_xds_silence, infer_observed_xds_ad_bus, infer_observed_xds_archetype,
    is_program_level_native_42col, merge_candidate_profile, resolve_profiles,
    resolve_profiles_scoped, resolve_program_profile_live, synthesize_candidate_profile,
};
pub use report::{compute_exit_code, render_json, render_markdown};
pub use types::{
    AuditOptions, BatchAuditReport, DriftFinding, EpistemicTier, InvariantOutcome,
    QueueProgressItem, RfGate, SessionAuditReport, TriageBand, Verdict, exit_codes,
};

/// Loads a `StationProfileSet` JSON file (`profiles.json`).
pub fn load_profiles(path: impl AsRef<Path>) -> io::Result<StationProfileSet> {
    let raw = fs::read_to_string(path.as_ref())?;
    let set: StationProfileSet = serde_json::from_str(&raw)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("invalid profiles JSON: {e}")))?;
    if set.schema_version != PROFILE_SCHEMA_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "unsupported profiles schema_version {} (expected {})",
                set.schema_version, PROFILE_SCHEMA_VERSION
            ),
        ));
    }
    Ok(set)
}

/// Loads sibling `<session-dir>/context.json` if present AND always synthesizes the on-wire
/// `PsipOnly` context alongside it so external EPG feeds never shadow on-wire PSIP `EIT`/`ETT`.
pub fn load_schedule_priors(
    session_dir: impl AsRef<Path>,
    facts: &SessionFacts,
) -> io::Result<SchedulePriors> {
    let psip = synthesize_psip_context(facts);
    let ctx_path = session_dir.as_ref().join("context.json");
    let external = if ctx_path.exists() {
        let raw = fs::read_to_string(&ctx_path)?;
        let ctx: SessionContext = serde_json::from_str(&raw).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid context.json at {}: {e}", ctx_path.display()),
            )
        })?;
        if ctx.schema_version != CONTEXT_SCHEMA_VERSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "unsupported context.json schema_version {} at {} (expected {})",
                    ctx.schema_version,
                    ctx_path.display(),
                    CONTEXT_SCHEMA_VERSION
                ),
            ));
        }
        Some(ctx)
    } else {
        None
    };
    Ok(SchedulePriors::from_parts(external, psip))
}

/// Loads sibling `<session-dir>/context.json` if present, otherwise synthesizes a `PsipOnly` context.
pub fn load_or_synthesize_context(
    session_dir: impl AsRef<Path>,
    facts: &SessionFacts,
) -> io::Result<SessionContext> {
    let priors = load_schedule_priors(session_dir, facts)?;
    Ok(priors.external.unwrap_or(priors.psip))
}

/// Returns `true` when `dir` is an actively streaming live session (no `end_reason` yet and
/// its `events.jsonl.zst` file was modified within the last `active_window` seconds).
/// Crashed / `SIGKILL`'d sessions stop writing immediately and are audited once their mtime ages past this window,
/// or immediately whenever passed directly as a session path.
fn is_actively_writing_session(
    dir: &Path,
    manifest: &SessionManifest,
    active_window: Duration,
) -> bool {
    if manifest.end_reason.is_some() {
        return false;
    }
    let events_path = dir.join(&manifest.events_file);
    let mtime = fs::metadata(&events_path)
        .or_else(|_| fs::metadata(dir.join("session.json")))
        .and_then(|m| m.modified())
        .ok();
    match mtime.and_then(|t| SystemTime::now().duration_since(t).ok()) {
        Some(age) => age < active_window,
        None => false,
    }
}

/// Recursively discovers all corpus session directories (containing `session.json`) under `paths`,
/// optionally filtering by `min_started_utc_ms`, sorted chronologically by `started_at_utc_ms`.
///
/// Actively streaming sessions (no `end_reason` and modified within the last 180s) are skipped
/// during recursive parent-directory scans so batch runs do not emit spurious `UNVERIFIED_RF`
/// noise on live in-progress captures; explicitly passed session directories are never skipped.
pub fn discover_session_dirs(
    paths: &[PathBuf],
    min_started_utc_ms: Option<i64>,
) -> io::Result<Vec<PathBuf>> {
    let mut found: Vec<(PathBuf, bool)> = Vec::new();
    for p in paths {
        collect_session_dirs(p, true, &mut found)?;
    }

    let active_window = Duration::from_secs(180);
    let mut keyed: Vec<(i64, PathBuf)> = Vec::new();
    for (dir, is_direct) in found {
        let manifest = read_manifest(&dir)?;
        if !is_direct && is_actively_writing_session(&dir, &manifest, active_window) {
            continue;
        }
        if let Some(cutoff) = min_started_utc_ms {
            if manifest.started_at_utc_ms < cutoff {
                continue;
            }
        }
        keyed.push((manifest.started_at_utc_ms, dir));
    }
    keyed.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    Ok(keyed.into_iter().map(|(_, p)| p).collect())
}

fn collect_session_dirs(
    path: &Path,
    is_root_arg: bool,
    out: &mut Vec<(PathBuf, bool)>,
) -> io::Result<()> {
    if !path.exists() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("audit path does not exist: {}", path.display()),
        ));
    }
    if !path.is_dir() {
        if is_root_arg {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "audit path must be a session or corpus directory: {}",
                    path.display()
                ),
            ));
        }
        return Ok(());
    }
    if path.join("session.json").exists() {
        out.push((path.to_path_buf(), is_root_arg));
        return Ok(());
    }
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if entry.path().is_dir() {
            collect_session_dirs(&entry.path(), false, out)?;
        }
    }
    Ok(())
}

/// Audits one session directory on disk and returns `(report, optional_candidate_profile)`.
pub fn audit_session_dir(
    session_dir: impl AsRef<Path>,
    catalog: Option<&StationProfileSet>,
    options: &AuditOptions,
) -> io::Result<(SessionAuditReport, Option<MultiplexProfile>)> {
    let dir = session_dir.as_ref();
    let manifest = read_manifest(dir)?;
    let (records, truncated) = read_records_tolerant(dir)?;
    let facts = SessionFacts::from_records(manifest, records, truncated);
    let priors = load_schedule_priors(dir, &facts)?;
    let report = evaluate_session(&facts, &priors, catalog, options);

    let candidate = if report.matched_multiplex_profile.is_none() {
        synthesize_candidate_profile(&facts, &priors)
    } else {
        // Also emit a candidate stub if a matched multiplex carries clean unprofiled programs.
        let has_unprofiled_prog = facts
            .programs
            .keys()
            .any(|p| !report.matched_program_profiles.contains_key(p));
        if has_unprofiled_prog {
            synthesize_candidate_profile(&facts, &priors).map(|mut mp| {
                mp.programs.retain(|pp| {
                    pp.matcher
                        .program_number
                        .is_none_or(|n| !report.matched_program_profiles.contains_key(&n))
                });
                mp
            })
        } else {
            None
        }
    };
    Ok((report, candidate))
}

/// Audits all discovered sessions under `paths` and returns `(batch_report, candidate_profiles)`.
pub fn audit_paths(
    paths: &[PathBuf],
    catalog: Option<&StationProfileSet>,
    min_started_utc_ms: Option<i64>,
    options: &AuditOptions,
) -> io::Result<(BatchAuditReport, StationProfileSet)> {
    let dirs = discover_session_dirs(paths, min_started_utc_ms)?;
    let mut reports = Vec::with_capacity(dirs.len());
    let mut candidates = StationProfileSet {
        schema_version: PROFILE_SCHEMA_VERSION,
        multiplexes: Vec::new(),
    };

    for dir in dirs {
        let (rep, cand) = audit_session_dir(&dir, catalog, options)?;
        if let Some(mp) = cand {
            if let Some(existing) = candidates.multiplexes.iter_mut().find(|e| e.id == mp.id) {
                merge_candidate_profile(existing, mp);
            } else {
                candidates.multiplexes.push(mp);
            }
        }
        reports.push(rep);
    }

    Ok((evaluate_batch(reports, options), candidates))
}
