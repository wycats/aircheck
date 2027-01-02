//! Pure sans-I/O streaming and retrospective `BroadcastTruthEngine` (`RFC 0003`).

use std::collections::{BTreeMap, BTreeSet};

use aircheck_corpus::{CorpusRecord, SessionManifest, SourceKind};
use aircheck_invariants::{
    AfdMode, AiringPrior, ClwBurst, ClwProfile, GuideSource, INV_202_CLEAN_CEILING_SECS,
    INV_202_PAIRING_WINDOW_SECS, MultiplexProfile, PaintOnPulse, PriorDisagreement, ProgramFacts,
    ProgramProfile, SchedulePriors, SessionContext, SessionFacts, SessionFactsAccumulator,
    SignalDelta, XdsAdBusMode, find_window_disagreement, infer_observed_xds_ad_bus,
    resolve_profiles_scoped, resolve_program_profile_live, session_broadcast_window_utc_s,
    synthesize_psip_context, synthesize_psip_context_from_psip, titles_compatible,
};
use aircheck_wire::{Cea608Mode, DiscontinuityKind, pts_delta_90khz, pts_delta_secs};

use crate::types::{
    BlindSpot, BreakSpan, BroadcastRegime, ClwBurstRole, Confidence, CoverageAssessment,
    CoverageClass, EvidenceRef, OverrunWindow, PreemptionNotice, ProgramSegment,
    ProgramTruthTimeline, TargetAiringWindow, TruthConfig, TruthEvent, TruthEventKind,
    TruthTimeline, UnverifiedWindow,
};

const PTS_MASK: u64 = (1u64 << 33) - 1;
const STREAMING_PRUNE_INTERVAL: u64 = 2_000;
const STREAMING_KEEP_SECS: f64 = 600.0;

fn add_secs_to_pts(pts: u64, secs: f64) -> u64 {
    let ticks = (secs * 90_000.0).round() as i64;
    pts.wrapping_add(ticks as u64) & PTS_MASK
}

fn is_rated_string(r: &str) -> bool {
    let t = r.trim();
    !t.is_empty() && !t.eq_ignore_ascii_case("None") && !t.eq_ignore_ascii_case("TV-None")
}

/// Monotonically extends a `PaintOn` suppression window so a shorter suppression
/// (e.g., `XdsResumed +5s`) can never overwrite a longer active window (`SyncDotWake +20s`).
fn extend_painton_suppression(slot: &mut Option<u64>, candidate_pts: u64) {
    match *slot {
        None => *slot = Some(candidate_pts),
        Some(existing) => {
            if pts_delta_90khz(existing, candidate_pts) > 0 {
                *slot = Some(candidate_pts);
            }
        }
    }
}

fn pick_channel_airings<'a>(
    ctx: &'a SessionContext,
    program: u16,
    vch: Option<&str>,
    sole: bool,
    window: Option<(i64, i64)>,
) -> Vec<&'a AiringPrior> {
    let ch = ctx
        .channels
        .iter()
        .find(|c| c.program_number == Some(program))
        .or_else(|| {
            vch.and_then(|v| {
                ctx.channels
                    .iter()
                    .find(|c| c.virtual_channel.trim() == v)
            })
        })
        .or_else(|| {
            if ctx.channels.len() == 1 && sole {
                ctx.channels.first()
            } else {
                None
            }
        });
    let Some(c) = ch else { return Vec::new() };
    match window {
        Some((ws, we)) => c
            .airings
            .iter()
            .filter(|a| a.end_utc_s().min(we) - a.start_utc_s.max(ws) >= 30)
            .collect(),
        None => c.airings.iter().collect(),
    }
}

#[derive(Debug, Clone)]
struct CaptionCue {
    pts_90khz: u64,
    mode: Option<Cea608Mode>,
    text: String,
    end_of_caption: bool,
}

#[derive(Debug, Clone)]
struct RowSample {
    pts_90khz: u64,
    row: u8,
}

#[derive(Debug, Clone)]
struct LiveOverrunState {
    scheduled_title: String,
    scheduled_start_utc_s: i64,
    detected_pts_90khz: u64,
    handoff_pts_90khz: Option<u64>,
    overrun_secs: Option<f64>,
    evidence: Vec<EvidenceRef>,
}

#[derive(Debug, Default)]
struct ProgramLiveState {
    regime: BroadcastRegimeDefault,
    confidence: ConfidenceDefault,
    last_xds_rating: Option<String>,
    last_xds_subrating: Option<(String, String)>,
    last_xds_title: Option<String>,
    last_pts_90khz: Option<u64>,
    last_obs_utc_ms: Option<i64>,
    last_stt_utc_ms: Option<i64>,

    // Live RollUp / PopOn continuity tracking
    rollup_frames_in_run: usize,
    rollup_rows: u8,
    rollup_since_pts: Option<u64>,
    rollup_since_utc_s: Option<i64>,
    popon_frames_in_run: usize,
    popon_since_pts: Option<u64>,
    popon_since_utc_s: Option<i64>,
    /// Start UTC timestamp of the scheduled airing that already reached sustained PopOn
    /// (prevents a mid-show RollUp(2) commercial from falsely triggering LiveOverrun).
    sustained_popon_airing_start: Option<i64>,
    /// Recent PaintOn pulse PTS timestamps (rolling window for UpstreamAbsent overrun exit).
    recent_painton_pts: Vec<u64>,

    // Act-return wake suppression & CLW wipe-train guard
    last_xds_none_pts: Option<u64>,
    suppress_painton_until_pts: Option<u64>,
    recent_clw_pts: Vec<u64>,
    active_break_start_pts: Option<u64>,
    active_break_confidence: Option<Confidence>,

    // Live overrun & preemption records
    active_overrun: Option<LiveOverrunState>,
    completed_overruns: Vec<LiveOverrunState>,
    emitted_disagreements: Vec<(Vec<String>, Vec<String>)>,
    preemption_pts: Vec<(Option<u64>, PriorDisagreement, Option<String>)>,
    last_preemption_check_bucket: Option<i64>,

    // Detailed caption/row history kept for offline retrospective clamping & INV-306 handoffs
    caption_cues: Vec<CaptionCue>,
    row_samples: Vec<RowSample>,
    service_resumes_708: Vec<(u8, u64, f64)>,
    /// Pending Service 2/3 >=60s silence resume waiting up to 2.0s for a DefineWindow
    /// (tolerating a preceding DLW/CLW frame right before DefineWindow).
    pending_service_resume_708: BTreeMap<u8, (u64, f64)>,
}

#[derive(Debug, Clone, Copy)]
struct BroadcastRegimeDefault(BroadcastRegime);
impl Default for BroadcastRegimeDefault {
    fn default() -> Self {
        Self(BroadcastRegime::Uncertain)
    }
}

#[derive(Debug, Clone, Copy)]
struct ConfidenceDefault(Confidence);
impl Default for ConfidenceDefault {
    fn default() -> Self {
        Self(Confidence::Low)
    }
}

/// Pure sans-I/O streaming and retrospective broadcast-truth engine (`RFC 0003`).
pub struct BroadcastTruthEngine {
    acc: SessionFactsAccumulator,
    config: TruthConfig,
    program_origins: BTreeMap<u16, u64>,
    seq: u64,
    records_pushed: u64,
    programs: BTreeMap<u16, ProgramLiveState>,
    consecutive_zero_seq: usize,
    last_step_drop_utc_ms: Option<i64>,
    cached_psip_ctx: Option<SessionContext>,
    psip_dirty: bool,
}

impl BroadcastTruthEngine {
    pub fn new(manifest: SessionManifest, config: TruthConfig) -> Self {
        Self {
            acc: SessionFactsAccumulator::new(manifest),
            config,
            program_origins: BTreeMap::new(),
            seq: 0,
            records_pushed: 0,
            programs: BTreeMap::new(),
            consecutive_zero_seq: 0,
            last_step_drop_utc_ms: None,
            cached_psip_ctx: None,
            psip_dirty: true,
        }
    }

    /// Anchors a program's container media origin (`t = 0`, e.g., initial video PES or PCR PTS
    /// from `WireDemuxer::program_origin_pts`) so `.edl` timestamps align with frame 0.
    pub fn set_program_origin_pts(&mut self, program: u16, origin_pts_90khz: u64) {
        self.program_origins.insert(program, origin_pts_90khz);
    }

    /// Bulk-registers (or upgrades, e.g. PCR fallback -> video PES PTS) container media origin
    /// PTS anchors across programs.
    pub fn set_program_origins(&mut self, origins: BTreeMap<u16, u64>) {
        for (prog, pts) in origins {
            self.program_origins.insert(prog, pts);
        }
    }

    /// Read current per-program state without consuming the engine.
    pub fn current_regime(&self, program: u16) -> BroadcastRegime {
        self.programs
            .get(&program)
            .map_or(BroadcastRegime::Uncertain, |s| s.regime.0)
    }

    /// Refresh external EPG context mid-stream during multi-hour live watches and immediately
    /// evaluate any schedule preemptions (or clearances) against observed on-wire `PSIP EIT`.
    pub fn update_external_context(&mut self, ctx: SessionContext) -> Vec<TruthEvent> {
        self.config.external_context = Some(ctx);
        let mut events = Vec::new();
        let progs: Vec<u16> = self.programs.keys().copied().collect();
        for prog in progs {
            let lp = self.programs.get(&prog).and_then(|s| s.last_pts_90khz);
            self.check_live_preemption(prog, lp, None, &mut events);
        }
        events
    }

    /// Advance the streaming broadcast-truth state machine by one `CorpusRecord` and return
    /// zero or more zero-latency append-only `TruthEvent`s.
    pub fn push_record(&mut self, rec: &CorpusRecord) -> Vec<TruthEvent> {
        self.records_pushed += 1;
        let mut deltas = Vec::new();
        self.acc.push_record_with_deltas(rec, &mut deltas);

        if let Some(prog) = rec.program {
            let st = self.programs.entry(prog).or_default();
            if let Some(pts) = rec.stream_time.pts_90khz {
                st.last_pts_90khz = Some(pts);
            }
            if let Some(obs) = rec.observed_at_utc_ms {
                st.last_obs_utc_ms = Some(obs);
            }
            if let Some(stt) = rec.stt_utc_ms {
                st.last_stt_utc_ms = Some(stt);
            }
        }

        let mut events = Vec::new();
        for delta in deltas {
            self.handle_delta(rec, delta, &mut events);
        }

        // Periodically re-check active SchedulePreempted programs as time crosses 5-minute buckets
        // so a finished special returns cleanly to ProgramActive once schedules agree again.
        if let Some(prog) = rec.program {
            if self.current_regime(prog) == BroadcastRegime::SchedulePreempted {
                if let Some(pts) = rec.stream_time.pts_90khz {
                    if let Some(now_s) = self.estimate_record_utc_s(
                        prog,
                        rec.observed_at_utc_ms,
                        rec.stt_utc_ms,
                        pts,
                    ) {
                        let bucket = now_s / 300;
                        let changed = self
                            .programs
                            .get(&prog)
                            .and_then(|s| s.last_preemption_check_bucket)
                            != Some(bucket);
                        if changed {
                            self.programs
                                .entry(prog)
                                .or_default()
                                .last_preemption_check_bucket = Some(bucket);
                            self.check_live_preemption(prog, Some(pts), Some(rec), &mut events);
                        }
                    }
                }
            }
        }

        // Bound long-running streaming memory and prevent 26.5h 33-bit PTS wraparound aliasing.
        if self.config.live_streaming_mode
            && self.records_pushed.is_multiple_of(STREAMING_PRUNE_INTERVAL)
        {
            self.acc.prune_streaming_history(STREAMING_KEEP_SECS);
            for st in self.programs.values_mut() {
                if let Some(now_pts) = st.last_pts_90khz {
                    st.recent_clw_pts
                        .retain(|&p| pts_delta_secs(p, now_pts).abs() <= 10.0);
                    st.recent_painton_pts
                        .retain(|&p| (0.0..=STREAMING_KEEP_SECS).contains(&pts_delta_secs(p, now_pts)));
                }
                if st.emitted_disagreements.len() > 64 {
                    let drop_n = st.emitted_disagreements.len() - 64;
                    st.emitted_disagreements.drain(..drop_n);
                }
                if st.completed_overruns.len() > 32 {
                    let drop_n = st.completed_overruns.len() - 32;
                    st.completed_overruns.drain(..drop_n);
                }
            }
        }

        events
    }

    fn is_offline_source(&self) -> bool {
        matches!(
            self.acc.manifest().source_kind,
            SourceKind::OfflineFile | SourceKind::OfflineHttp
        )
    }

    fn origin_pts(&self, program: u16) -> Option<u64> {
        self.program_origins
            .get(&program)
            .copied()
            .or_else(|| self.acc.program_first_pts(program))
    }

    fn rel_secs(&self, program: u16, pts: Option<u64>) -> Option<f64> {
        let p = pts?;
        let o = self.origin_pts(program)?;
        Some(pts_delta_secs(o, p))
    }

    fn virtual_channel(&self, program: u16) -> Option<String> {
        self.acc
            .psip()
            .tvct_by_program
            .get(&program)
            .map(|c| format!("{}.{}", c.major_channel, c.minor_channel))
    }

    fn resolve_live_profiles(
        &self,
        program: u16,
    ) -> (Option<&MultiplexProfile>, Option<&ProgramProfile>) {
        let Some(catalog) = self.config.profiles.as_ref() else {
            return (None, None);
        };
        let sole = self.acc.observed_programs().len() == 1;
        let tvct = self.acc.psip().tvct_by_program.get(&program);
        let override_ref = self
            .config
            .explicit_profile_override
            .as_ref()
            .map(|(p, id)| (*p, id.as_str()));
        resolve_program_profile_live(
            catalog,
            self.acc.manifest().rf_channel,
            self.acc.psip().transport_stream_id,
            program,
            tvct,
            override_ref,
            sole,
        )
    }

    fn ensure_psip_cache(&mut self) {
        if self.psip_dirty || self.cached_psip_ctx.is_none() {
            self.cached_psip_ctx = Some(synthesize_psip_context_from_psip(
                self.acc.psip(),
                None,
                self.acc.manifest().started_at_utc_ms,
                self.acc.manifest().rf_channel,
            ));
            self.psip_dirty = false;
        }
    }

    /// Explicit clock-domain precedence per RFC 0003 (`INV-104`):
    /// - Live captures: `observed_at_utc_ms`, falling back to skew-adjusted `stt_utc_ms`
    ///   (using observed median skew or `MultiplexProfile.stt_skew_ms` midpoint).
    /// - Offline files: `stt_utc_ms`, falling back to `SessionContext.broadcast_start_utc_s + rel_secs`.
    fn estimate_record_utc_s(
        &self,
        program: u16,
        obs_ms: Option<i64>,
        stt_ms: Option<i64>,
        pts: u64,
    ) -> Option<i64> {
        if !self.is_offline_source() {
            if let Some(o) = obs_ms {
                return Some(o / 1000);
            }
            if let Some(s) = stt_ms {
                let skew = self.acc.psip().median_stt_skew_ms().unwrap_or_else(|| {
                    self.resolve_live_profiles(program)
                        .0
                        .and_then(|m| m.stt_skew_ms)
                        .map_or(0, |r| (r.min + r.max) / 2)
                });
                return Some((s + skew) / 1000);
            }
            return None;
        }
        if let Some(s) = stt_ms {
            return Some(s / 1000);
        }
        if let Some(anchor_s) = self
            .config
            .external_context
            .as_ref()
            .and_then(|c| c.broadcast_start_utc_s)
        {
            let rel = self.rel_secs(program, Some(pts)).unwrap_or(0.0).max(0.0);
            return Some(anchor_s + rel.round() as i64);
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_event(
        &mut self,
        program: u16,
        kind: TruthEventKind,
        regime: BroadcastRegime,
        confidence: Confidence,
        pts_90khz: Option<u64>,
        observed_at_utc_ms: Option<i64>,
        stt_utc_ms: Option<i64>,
        anchored_pts_90khz: Option<u64>,
        evidence: Vec<EvidenceRef>,
        out: &mut Vec<TruthEvent>,
    ) {
        self.seq += 1;
        let rel = self.rel_secs(program, pts_90khz);
        let vch = self.virtual_channel(program);
        out.push(TruthEvent {
            seq: self.seq,
            program,
            virtual_channel: vch,
            kind,
            regime,
            confidence,
            pts_90khz,
            rel_secs: rel,
            observed_at_utc_ms,
            stt_utc_ms,
            anchored_pts_90khz,
            evidence,
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn transition_regime(
        &mut self,
        program: u16,
        new_regime: BroadcastRegime,
        confidence: Confidence,
        pts_90khz: Option<u64>,
        obs_ms: Option<i64>,
        stt_ms: Option<i64>,
        anchored_pts_90khz: Option<u64>,
        evidence: Vec<EvidenceRef>,
        out: &mut Vec<TruthEvent>,
    ) {
        let (cur_regime, cur_conf) = {
            let st = self.programs.entry(program).or_default();
            (st.regime.0, st.confidence.0)
        };
        if cur_regime != new_regime {
            let st = self.programs.entry(program).or_default();
            st.regime.0 = new_regime;
            st.confidence.0 = confidence;
            if new_regime == BroadcastRegime::CommercialBreak {
                st.active_break_start_pts = anchored_pts_90khz.or(pts_90khz);
                st.active_break_confidence = Some(confidence);
            } else {
                st.active_break_start_pts = None;
                st.active_break_confidence = None;
            }
            self.emit_event(
                program,
                TruthEventKind::RegimeEntered,
                new_regime,
                confidence,
                pts_90khz,
                obs_ms,
                stt_ms,
                anchored_pts_90khz,
                evidence,
                out,
            );
        } else if confidence > cur_conf {
            let st = self.programs.entry(program).or_default();
            st.confidence.0 = confidence;
            if new_regime == BroadcastRegime::CommercialBreak {
                st.active_break_confidence = Some(confidence);
            }
            self.emit_event(
                program,
                TruthEventKind::ConfidenceUpgraded,
                new_regime,
                confidence,
                pts_90khz,
                obs_ms,
                stt_ms,
                anchored_pts_90khz,
                evidence,
                out,
            );
        } else if anchored_pts_90khz.is_some() {
            self.emit_event(
                program,
                TruthEventKind::AnchorRefined,
                new_regime,
                confidence,
                pts_90khz,
                obs_ms,
                stt_ms,
                anchored_pts_90khz,
                evidence,
                out,
            );
        }
    }

    fn is_locally_rf_dirty(&self, program: u16, pts: u64, lo: f64, hi: f64) -> bool {
        let Some(vpid) = self.acc.video_pid(program) else {
            return false;
        };
        let (te, cg) = self.acc.rf().count_pid_errors_in_window(vpid, pts, lo, hi);
        te > 0 || cg > 0
    }

    fn live_scheduled_airings(
        &mut self,
        program: u16,
        now_utc_s: i64,
    ) -> (Vec<AiringPrior>, Vec<AiringPrior>) {
        self.ensure_psip_cache();
        let vch = self.virtual_channel(program);
        let sole = self.acc.observed_programs().len() == 1;

        let match_ctx = |ctx: &SessionContext| -> Vec<AiringPrior> {
            let ch = ctx
                .channels
                .iter()
                .find(|c| c.program_number == Some(program))
                .or_else(|| {
                    vch.as_deref().and_then(|v| {
                        ctx.channels
                            .iter()
                            .find(|c| c.virtual_channel.trim() == v)
                    })
                })
                .or_else(|| {
                    if ctx.channels.len() == 1 && sole {
                        ctx.channels.first()
                    } else {
                        None
                    }
                });
            match ch {
                Some(c) => c
                    .airings
                    .iter()
                    .filter(|a| now_utc_s >= a.start_utc_s && now_utc_s < a.end_utc_s())
                    .cloned()
                    .collect(),
                None => Vec::new(),
            }
        };

        let ext = self
            .config
            .external_context
            .as_ref()
            .map(match_ctx)
            .unwrap_or_default();
        let psip = self
            .cached_psip_ctx
            .as_ref()
            .map(match_ctx)
            .unwrap_or_default();
        (ext, psip)
    }

    fn check_live_preemption(
        &mut self,
        program: u16,
        pts: Option<u64>,
        rec: Option<&CorpusRecord>,
        out: &mut Vec<TruthEvent>,
    ) {
        let Some(ext_ctx) = self.config.external_context.clone() else {
            return;
        };
        if ext_ctx.guide_source == GuideSource::ManualCurated {
            return;
        }
        self.ensure_psip_cache();
        let Some(psip_ctx) = self.cached_psip_ctx.clone() else {
            return;
        };

        let now_utc_s = match (pts, rec) {
            (Some(p), Some(r)) => {
                self.estimate_record_utc_s(program, r.observed_at_utc_ms, r.stt_utc_ms, p)
            }
            _ => self
                .programs
                .get(&program)
                .and_then(|s| s.last_obs_utc_ms.or(s.last_stt_utc_ms))
                .map(|ms| ms / 1000)
                .or(ext_ctx.broadcast_start_utc_s),
        };
        let window = now_utc_s.map(|t| (t - 900, t + 900));

        let vch = self.virtual_channel(program);
        let sole = self.acc.observed_programs().len() == 1;
        let ext_refs = pick_channel_airings(&ext_ctx, program, vch.as_deref(), sole, window);
        let psip_refs = pick_channel_airings(&psip_ctx, program, vch.as_deref(), sole, window);

        match find_window_disagreement(program, &ext_refs, &psip_refs, window) {
            Some(dis) => {
                let key = (dis.external_titles.clone(), dis.psip_titles.clone());
                let (already, xds_title) = {
                    let st = self.programs.entry(program).or_default();
                    (
                        st.emitted_disagreements.contains(&key),
                        st.last_xds_title.clone(),
                    )
                };
                if already {
                    return;
                }
                {
                    let st = self.programs.entry(program).or_default();
                    st.emitted_disagreements.push(key);
                    st.preemption_pts.push((pts, dis.clone(), xds_title.clone()));
                    st.regime.0 = BroadcastRegime::SchedulePreempted;
                    st.confidence.0 = Confidence::High;
                }
                let mut evidence = vec![EvidenceRef::PriorDisagreement {
                    external_titles: dis.external_titles,
                    psip_titles: dis.psip_titles,
                }];
                if let Some(title) = xds_title {
                    evidence.push(EvidenceRef::XdsProgramName { name: title });
                }
                self.emit_event(
                    program,
                    TruthEventKind::PriorDisagreementDetected,
                    BroadcastRegime::SchedulePreempted,
                    Confidence::High,
                    pts,
                    rec.and_then(|r| r.observed_at_utc_ms),
                    rec.and_then(|r| r.stt_utc_ms),
                    None,
                    evidence,
                    out,
                );
            }
            None => {
                // Clear SchedulePreempted once both external EPG and on-wire PSIP EIT exist
                // and agree again in the current window (e.g., holiday special ended or EPG updated).
                if self.current_regime(program) == BroadcastRegime::SchedulePreempted
                    && !ext_refs.is_empty()
                    && !psip_refs.is_empty()
                {
                    let has_positive_wire = self
                        .programs
                        .get(&program)
                        .is_some_and(|s| {
                            s.last_xds_rating.as_deref().is_some_and(is_rated_string)
                                || s.popon_frames_in_run >= 5
                                || s.rollup_frames_in_run >= 5
                        });
                    let (next_regime, next_conf) = if has_positive_wire {
                        (BroadcastRegime::ProgramActive, Confidence::High)
                    } else {
                        (BroadcastRegime::Uncertain, Confidence::Low)
                    };
                    self.transition_regime(
                        program,
                        next_regime,
                        next_conf,
                        pts,
                        rec.and_then(|r| r.observed_at_utc_ms),
                        rec.and_then(|r| r.stt_utc_ms),
                        None,
                        vec![],
                        out,
                    );
                }
            }
        }
    }

    fn check_live_overrun(
        &mut self,
        program: u16,
        pts: u64,
        rec: &CorpusRecord,
        out: &mut Vec<TruthEvent>,
    ) {
        let Some(now_utc_s) =
            self.estimate_record_utc_s(program, rec.observed_at_utc_ms, rec.stt_utc_ms, pts)
        else {
            return;
        };

        let cur = self.current_regime(program);
        if cur == BroadcastRegime::SchedulePreempted {
            return;
        }

        let (ext_airings, psip_airings) = self.live_scheduled_airings(program, now_utc_s);
        let any_live_scheduled = ext_airings
            .iter()
            .chain(psip_airings.iter())
            .any(|a| a.is_live || a.is_news_genre() || a.is_sports_genre());
        if any_live_scheduled {
            return;
        }

        let target_prior = ext_airings
            .iter()
            .chain(psip_airings.iter())
            .find(|a| a.is_rated_entertainment() && !a.is_live);
        let Some(prior) = target_prior else {
            return;
        };

        let is_rollup = matches!(self.acc.current_cc1_mode(program), Some(Cea608Mode::RollUp(_)));
        let (
            frames_in_run,
            rows,
            rollup_since_utc_s,
            last_xds,
            has_active_overrun,
            rollup_since_pts,
            already_had_popon_in_airing,
        ) = {
            let st = self.programs.entry(program).or_default();
            (
                st.rollup_frames_in_run,
                st.rollup_rows,
                st.rollup_since_utc_s,
                st.last_xds_rating.clone(),
                st.active_overrun.is_some(),
                st.rollup_since_pts,
                st.sustained_popon_airing_start == Some(prior.start_utc_s),
            )
        };
        let xds_is_rated = last_xds.as_deref().is_some_and(is_rated_string);
        if has_active_overrun
            || already_had_popon_in_airing
            || !is_rollup
            || xds_is_rated
            || frames_in_run < 3
        {
            return;
        }

        let continuous_across_boundary =
            rollup_since_utc_s.is_some_and(|t| t < prior.start_utc_s);
        let confirm_secs = if continuous_across_boundary {
            self.config.overrun_confirm_secs.min(30.0)
        } else {
            self.config.overrun_confirm_secs
        };
        let past_start = (now_utc_s - prior.start_utc_s) as f64;
        // Require BOTH wall-clock past scheduled start AND actual sustained RollUp duration
        // so 3 frames (~0.1s) of a mid-show RollUp(2) commercial can never trigger LiveOverrun.
        let rollup_run_secs = rollup_since_pts
            .map(|p0| pts_delta_secs(p0, pts).max(0.0))
            .unwrap_or(0.0);
        if past_start < confirm_secs || rollup_run_secs < confirm_secs {
            return;
        }

        let dur_secs = rollup_run_secs.round() as u32;
        let evidence = vec![
            EvidenceRef::SustainedRollUp {
                rows: rows.max(2),
                duration_secs: dur_secs,
            },
            EvidenceRef::XdsRatingState { rating: last_xds },
        ];
        {
            let st = self.programs.entry(program).or_default();
            st.active_overrun = Some(LiveOverrunState {
                scheduled_title: prior.title.clone(),
                scheduled_start_utc_s: prior.start_utc_s,
                detected_pts_90khz: pts,
                handoff_pts_90khz: None,
                overrun_secs: None,
                evidence: evidence.clone(),
            });
        }
        self.transition_regime(
            program,
            BroadcastRegime::LiveOverrun,
            Confidence::High,
            Some(pts),
            rec.observed_at_utc_ms,
            rec.stt_utc_ms,
            None,
            evidence,
            out,
        );
    }

    fn maybe_end_overrun_on_upstream_absent(
        &mut self,
        program: u16,
        pts: u64,
        rec: &CorpusRecord,
        out: &mut Vec<TruthEvent>,
    ) {
        let (has_overrun, popon_since, popon_since_utc_s, recent_paintons, from_rows, xds_now_rated) = {
            let Some(st) = self.programs.get(&program) else {
                return;
            };
            (
                st.active_overrun.is_some(),
                st.popon_since_pts,
                st.popon_since_utc_s,
                st.recent_painton_pts.clone(),
                st.rollup_rows,
                st.last_xds_rating.as_deref().is_some_and(is_rated_string),
            )
        };
        if !has_overrun || xds_now_rated {
            return;
        }
        let Some(p0) = popon_since else {
            return;
        };
        let sustained = pts_delta_secs(p0, pts);
        let window_secs = self.config.max_local_avail_secs;
        let paintons_in_window: Vec<u64> = recent_paintons
            .into_iter()
            .filter(|&pp| {
                let age = pts_delta_secs(pp, pts);
                age >= 0.0 && age <= window_secs
            })
            .collect();
        let since_last_painton = paintons_in_window
            .last()
            .map(|&lp| pts_delta_secs(lp, pts))
            .unwrap_or(sustained);

        // INV-304: on feeds without rated XDS, require sustained PopOn > max_local_avail_secs (300s)
        // with < 2 PaintOn pulses in the rolling 300s window (or >300s clean PopOn since the last
        // PaintOn, so a short cold open + Break 1 never wedges LiveOverrun).
        if sustained <= window_secs
            || (paintons_in_window.len() >= 2 && since_last_painton <= window_secs)
        {
            return;
        }

        // Compute handoff UTC at `p0` (NOT confirmation time `pts`), avoiding +300s clock-domain drift.
        let handoff_utc_s = popon_since_utc_s.or_else(|| {
            self.estimate_record_utc_s(program, rec.observed_at_utc_ms, rec.stt_utc_ms, pts)
                .map(|now_s| now_s - sustained.round() as i64)
        });
        if let Some(st) = self.programs.get_mut(&program) {
            if let Some(mut ov) = st.active_overrun.take() {
                ov.handoff_pts_90khz = Some(p0);
                ov.overrun_secs =
                    handoff_utc_s.map(|t| (t - ov.scheduled_start_utc_s).max(0) as f64);
                st.completed_overruns.push(ov);
            }
        }
        self.transition_regime(
            program,
            BroadcastRegime::ProgramActive,
            Confidence::High,
            Some(pts),
            rec.observed_at_utc_ms,
            rec.stt_utc_ms,
            Some(p0),
            vec![EvidenceRef::RollUpTransition {
                from_rows: from_rows.max(2),
                to_mode: Cea608Mode::PopOn,
            }],
            out,
        );
    }

    fn handle_delta(
        &mut self,
        rec: &CorpusRecord,
        delta: SignalDelta,
        out: &mut Vec<TruthEvent>,
    ) {
        match delta {
            SignalDelta::RfDiscontinuityObserved { kind, pts_90khz, .. } => {
                if kind == DiscontinuityKind::GopBufferOverflow {
                    let progs: Vec<u16> = self.programs.keys().copied().collect();
                    for p in progs {
                        self.transition_regime(
                            p,
                            BroadcastRegime::Uncertain,
                            Confidence::Low,
                            pts_90khz,
                            rec.observed_at_utc_ms,
                            rec.stt_utc_ms,
                            None,
                            vec![EvidenceRef::RfDegradation {
                                detail: "gop_buffer_overflow".to_string(),
                            }],
                            out,
                        );
                    }
                }
            }
            SignalDelta::TunerTelemetryObserved {
                observed_at_utc_ms,
                symbol_quality,
                ..
            } => {
                if symbol_quality == Some(0) {
                    self.consecutive_zero_seq += 1;
                } else {
                    self.consecutive_zero_seq = 0;
                }
                let stats = self.acc.current_tuner_rf_stats();
                let latest_drop = stats.step_drops.last();
                let new_drop = latest_drop.is_some_and(|d| {
                    self.last_step_drop_utc_ms
                        .is_none_or(|prev| d.observed_at_utc_ms > prev)
                });
                if let Some(d) = latest_drop.filter(|_| new_drop) {
                    self.last_step_drop_utc_ms = Some(d.observed_at_utc_ms);
                }
                if self.consecutive_zero_seq >= 2 || new_drop {
                    let detail = if self.consecutive_zero_seq >= 2 {
                        "tuner_lock_loss_symbol_quality_zero".to_string()
                    } else {
                        let d = stats.step_drops.last().unwrap();
                        format!(
                            "tuner_step_drop_ss_{}_to_{}_snq_{}_to_{}",
                            d.ss_before, d.ss_after, d.snq_before, d.snq_after
                        )
                    };
                    let progs: Vec<u16> = self.programs.keys().copied().collect();
                    for p in progs {
                        let lp = self.programs.get(&p).and_then(|s| s.last_pts_90khz);
                        self.transition_regime(
                            p,
                            BroadcastRegime::Uncertain,
                            Confidence::Low,
                            lp,
                            Some(observed_at_utc_ms),
                            rec.stt_utc_ms,
                            None,
                            vec![EvidenceRef::RfDegradation {
                                detail: detail.clone(),
                            }],
                            out,
                        );
                    }
                }
            }
            SignalDelta::PsipTvctUpdated { program, .. } => {
                self.psip_dirty = true;
                self.programs.entry(program).or_default();
                self.check_live_preemption(program, rec.stream_time.pts_90khz, Some(rec), out);
            }
            SignalDelta::PsipEitUpdated { source_id } => {
                self.psip_dirty = true;
                let matching_progs: Vec<u16> = self
                    .acc
                    .psip()
                    .tvct_by_program
                    .iter()
                    .filter(|(_, tvct)| tvct.source_id == source_id)
                    .map(|(&p, _)| p)
                    .collect();
                for prog in matching_progs {
                    self.check_live_preemption(prog, rec.stream_time.pts_90khz, Some(rec), out);
                }
            }
            SignalDelta::PsipSttObserved { .. } => {}
            SignalDelta::XdsProgramNameObserved { program, name, .. } => {
                let st = self.programs.entry(program).or_default();
                st.last_xds_title = Some(name);
            }
            SignalDelta::XdsRatingObserved {
                program,
                pts_90khz,
                rating,
                suggestive_dialogue,
                coarse_language,
                sexual_content,
                violence,
            } => {
                let dirty = self.is_locally_rf_dirty(program, pts_90khz, -3.0, 3.0);
                let mut flags = String::new();
                if suggestive_dialogue {
                    flags.push('D');
                }
                if coarse_language {
                    flags.push('L');
                }
                if sexual_content {
                    flags.push('S');
                }
                if violence {
                    flags.push('V');
                }
                let (prev_rating, none_dur_secs) = {
                    let st = self.programs.entry(program).or_default();
                    let prev = st.last_xds_rating.clone();
                    let none_dur = if is_rated_string(&rating) {
                        st.last_xds_none_pts
                            .take()
                            .map(|np| pts_delta_secs(np, pts_90khz).max(0.0))
                    } else {
                        if rating.eq_ignore_ascii_case("None") && st.last_xds_none_pts.is_none() {
                            st.last_xds_none_pts = Some(pts_90khz);
                        }
                        None
                    };
                    st.last_xds_rating = Some(rating.clone());
                    st.last_xds_subrating = Some((rating.clone(), flags));
                    (prev, none_dur)
                };

                let now_rated = is_rated_string(&rating);
                let prev_was_rated = prev_rating.as_deref().is_some_and(is_rated_string);

                if now_rated {
                    if !prev_was_rated && none_dur_secs.is_some_and(|d| d >= 15.0) {
                        // Suppress Act-return PaintOn Cue #1 within 5s after a real >= 15s
                        // None -> Rated break exit (never after a < 15s INV-302 micro-blink!).
                        let st = self.programs.entry(program).or_default();
                        extend_painton_suppression(
                            &mut st.suppress_painton_until_pts,
                            add_secs_to_pts(pts_90khz, 5.0),
                        );
                    }
                    let had_overrun = self
                        .programs
                        .get(&program)
                        .is_some_and(|s| s.active_overrun.is_some());
                    if had_overrun {
                        let now_utc_s = self.estimate_record_utc_s(
                            program,
                            rec.observed_at_utc_ms,
                            rec.stt_utc_ms,
                            pts_90khz,
                        );
                        let from_rows = self
                            .programs
                            .get(&program)
                            .map_or(3, |s| s.rollup_rows.max(2));
                        if let Some(st) = self.programs.get_mut(&program) {
                            if let Some(mut ov) = st.active_overrun.take() {
                                ov.handoff_pts_90khz = Some(pts_90khz);
                                ov.overrun_secs = now_utc_s
                                    .map(|t| (t - ov.scheduled_start_utc_s).max(0) as f64);
                                st.completed_overruns.push(ov);
                            }
                        }
                        let mut evs = vec![EvidenceRef::XdsRatingTransition {
                            from: prev_rating,
                            to: rating,
                        }];
                        if matches!(
                            self.acc.current_cc1_mode(program),
                            Some(Cea608Mode::PopOn)
                        ) {
                            evs.push(EvidenceRef::RollUpTransition {
                                from_rows,
                                to_mode: Cea608Mode::PopOn,
                            });
                        }
                        self.transition_regime(
                            program,
                            BroadcastRegime::ProgramActive,
                            if dirty { Confidence::Low } else { Confidence::High },
                            Some(pts_90khz),
                            rec.observed_at_utc_ms,
                            rec.stt_utc_ms,
                            None,
                            evs,
                            out,
                        );
                    } else if self.current_regime(program) != BroadcastRegime::SchedulePreempted
                        && (!prev_was_rated
                            || self.current_regime(program) == BroadcastRegime::Uncertain)
                    {
                        // Note: repeated identical rated XDS while already in CommercialBreak
                        // (e.g., national barter pod) does NOT falsely exit CommercialBreak.
                        self.transition_regime(
                            program,
                            BroadcastRegime::ProgramActive,
                            if dirty { Confidence::Low } else { Confidence::High },
                            Some(pts_90khz),
                            rec.observed_at_utc_ms,
                            rec.stt_utc_ms,
                            None,
                            vec![EvidenceRef::XdsRatingTransition {
                                from: prev_rating,
                                to: rating,
                            }],
                            out,
                        );
                    }
                } else if prev_was_rated && rating.eq_ignore_ascii_case("None") {
                    if self.current_regime(program) != BroadcastRegime::LiveOverrun
                        && self.current_regime(program) != BroadcastRegime::SchedulePreempted
                    {
                        self.transition_regime(
                            program,
                            BroadcastRegime::CommercialBreak,
                            if dirty { Confidence::Low } else { Confidence::High },
                            Some(pts_90khz),
                            rec.observed_at_utc_ms,
                            rec.stt_utc_ms,
                            None,
                            vec![EvidenceRef::XdsRatingTransition {
                                from: prev_rating,
                                to: rating,
                            }],
                            out,
                        );
                    }
                }
            }
            SignalDelta::XdsSilenceObserved {
                program,
                pts_90khz,
                silent_seconds,
                last_vchip_pts_90khz,
            } => {
                if silent_seconds > 7_200 {
                    return;
                }
                if matches!(
                    self.current_regime(program),
                    BroadcastRegime::LiveOverrun | BroadcastRegime::SchedulePreempted
                ) {
                    return;
                }
                self.transition_regime(
                    program,
                    BroadcastRegime::CommercialBreak,
                    Confidence::High,
                    pts_90khz,
                    rec.observed_at_utc_ms,
                    rec.stt_utc_ms,
                    last_vchip_pts_90khz,
                    vec![EvidenceRef::XdsSilence {
                        silent_seconds,
                        last_vchip_pts_90khz,
                    }],
                    out,
                );
            }
            SignalDelta::XdsResumedObserved {
                program,
                pts_90khz,
                silent_seconds,
                ..
            } => {
                if silent_seconds > 7_200 {
                    return;
                }
                if let Some(p) = pts_90khz {
                    let st = self.programs.entry(program).or_default();
                    extend_painton_suppression(
                        &mut st.suppress_painton_until_pts,
                        add_secs_to_pts(p, 5.0),
                    );
                }
                if self.current_regime(program) != BroadcastRegime::SchedulePreempted {
                    self.transition_regime(
                        program,
                        BroadcastRegime::ProgramActive,
                        Confidence::High,
                        pts_90khz,
                        rec.observed_at_utc_ms,
                        rec.stt_utc_ms,
                        None,
                        vec![EvidenceRef::XdsResumed { silent_seconds }],
                        out,
                    );
                }
            }
            SignalDelta::SyncDotWakeObserved {
                program,
                start_pts_90khz,
                edm_pts_90khz,
            } => {
                {
                    let st = self.programs.entry(program).or_default();
                    extend_painton_suppression(
                        &mut st.suppress_painton_until_pts,
                        add_secs_to_pts(edm_pts_90khz, 20.0),
                    );
                }
                if self.current_regime(program) == BroadcastRegime::CommercialBreak {
                    let rev_ms =
                        (pts_delta_secs(start_pts_90khz, edm_pts_90khz).max(0.0) * 1000.0).round()
                            as u32;
                    self.transition_regime(
                        program,
                        BroadcastRegime::ProgramActive,
                        Confidence::Medium,
                        Some(start_pts_90khz),
                        rec.observed_at_utc_ms,
                        rec.stt_utc_ms,
                        None,
                        vec![EvidenceRef::PaintOnPulse {
                            reversion_ms: Some(rev_ms),
                            is_sync_dot_wake: true,
                        }],
                        out,
                    );
                }
            }
            SignalDelta::PaintOnOpened { .. } => {}
            SignalDelta::PaintOnClosed { program, pulse } => {
                if pulse.is_sync_dot_wake {
                    return;
                }
                let Some(rev) = pulse.reversion_secs else {
                    return;
                };
                if rev < 0.0 || rev > INV_202_PAIRING_WINDOW_SECS {
                    return;
                }
                let dirty = self.is_locally_rf_dirty(program, pulse.start_pts_90khz, -1.5, 6.0);
                if dirty && rev > INV_202_CLEAN_CEILING_SECS {
                    return;
                }
                let suppressed = self
                    .programs
                    .get(&program)
                    .and_then(|s| s.suppress_painton_until_pts)
                    .is_some_and(|until| pts_delta_90khz(pulse.start_pts_90khz, until) >= 0);
                if suppressed {
                    return;
                }
                let window_secs = self.config.max_local_avail_secs;
                if let Some(st) = self.programs.get_mut(&program) {
                    st.recent_painton_pts.push(pulse.start_pts_90khz);
                    st.recent_painton_pts.retain(|&p| {
                        let age = pts_delta_secs(p, pulse.start_pts_90khz);
                        age >= 0.0 && age <= window_secs
                    });
                }
                if self.current_regime(program) == BroadcastRegime::ProgramActive {
                    self.transition_regime(
                        program,
                        BroadcastRegime::CommercialBreak,
                        if dirty { Confidence::Low } else { Confidence::Medium },
                        Some(pulse.start_pts_90khz),
                        rec.observed_at_utc_ms,
                        rec.stt_utc_ms,
                        None,
                        vec![EvidenceRef::PaintOnPulse {
                            reversion_ms: Some((rev * 1000.0).round() as u32),
                            is_sync_dot_wake: false,
                        }],
                        out,
                    );
                }
            }
            SignalDelta::ClwBurstCompleted { program, burst } => {
                let has_multi_clw = self
                    .resolve_live_profiles(program)
                    .1
                    .and_then(|p| p.clw_profile)
                    == Some(ClwProfile::MultiServiceSpliceFlush);
                if !has_multi_clw || burst.in_rollup_mode {
                    return;
                }
                let is_wipe_train = {
                    let st = self.programs.entry(program).or_default();
                    st.recent_clw_pts
                        .retain(|&p| pts_delta_secs(p, burst.pts_90khz).abs() <= 4.0);
                    st.recent_clw_pts.push(burst.pts_90khz);
                    st.recent_clw_pts.len() >= 3
                };
                if is_wipe_train {
                    return;
                }
                if self.current_regime(program) == BroadcastRegime::ProgramActive {
                    self.transition_regime(
                        program,
                        BroadcastRegime::CommercialBreak,
                        Confidence::Medium,
                        Some(burst.pts_90khz),
                        rec.observed_at_utc_ms,
                        rec.stt_utc_ms,
                        None,
                        vec![EvidenceRef::MultiServiceClwBurst {
                            role: ClwBurstRole::BarterPodEntry,
                        }],
                        out,
                    );
                }
            }
            SignalDelta::RollUpEntered {
                program,
                pts_90khz,
                rows,
                ..
            } => {
                let utc_s = self.estimate_record_utc_s(
                    program,
                    rec.observed_at_utc_ms,
                    rec.stt_utc_ms,
                    pts_90khz,
                );
                {
                    let st = self.programs.entry(program).or_default();
                    st.rollup_rows = rows;
                    st.rollup_since_pts = Some(pts_90khz);
                    st.rollup_since_utc_s = utc_s;
                    st.rollup_frames_in_run = 1;
                    st.popon_since_pts = None;
                    st.popon_since_utc_s = None;
                    st.popon_frames_in_run = 0;
                    st.recent_painton_pts.clear();
                }
                self.check_live_overrun(program, pts_90khz, rec, out);
            }
            SignalDelta::RollUpExited {
                program,
                pts_90khz,
                from_rows,
                to_mode,
            } => {
                let now_utc_s = self.estimate_record_utc_s(
                    program,
                    rec.observed_at_utc_ms,
                    rec.stt_utc_ms,
                    pts_90khz,
                );
                let (was_active_overrun, currently_rated) = {
                    let st = self.programs.entry(program).or_default();
                    st.rollup_frames_in_run = 0;
                    st.rollup_since_pts = None;
                    st.rollup_since_utc_s = None;
                    if matches!(to_mode, Cea608Mode::PopOn | Cea608Mode::PaintOn) {
                        st.popon_since_pts = Some(pts_90khz);
                        st.popon_since_utc_s = now_utc_s;
                        st.popon_frames_in_run = usize::from(to_mode == Cea608Mode::PopOn);
                        st.recent_painton_pts.clear();
                    }
                    (
                        st.active_overrun.is_some(),
                        st.last_xds_rating.as_deref().is_some_and(is_rated_string),
                    )
                };
                if was_active_overrun && to_mode == Cea608Mode::PopOn && currently_rated {
                    if let Some(st) = self.programs.get_mut(&program) {
                        if let Some(mut ov) = st.active_overrun.take() {
                            ov.handoff_pts_90khz = Some(pts_90khz);
                            ov.overrun_secs =
                                now_utc_s.map(|t| (t - ov.scheduled_start_utc_s).max(0) as f64);
                            st.completed_overruns.push(ov);
                        }
                    }
                    self.transition_regime(
                        program,
                        BroadcastRegime::ProgramActive,
                        Confidence::High,
                        Some(pts_90khz),
                        rec.observed_at_utc_ms,
                        rec.stt_utc_ms,
                        None,
                        vec![EvidenceRef::RollUpTransition {
                            from_rows,
                            to_mode,
                        }],
                        out,
                    );
                }
            }
            SignalDelta::CaptionTextObserved {
                program,
                pts_90khz,
                mode,
                text,
                end_of_caption,
            } => {
                let utc_s = self.estimate_record_utc_s(
                    program,
                    rec.observed_at_utc_ms,
                    rec.stt_utc_ms,
                    pts_90khz,
                );
                let live_streaming = self.config.live_streaming_mode;
                let popon_count = {
                    let st = self.programs.entry(program).or_default();
                    if !live_streaming {
                        st.caption_cues.push(CaptionCue {
                            pts_90khz,
                            mode,
                            text,
                            end_of_caption,
                        });
                    }
                    match mode {
                        Some(Cea608Mode::RollUp(r)) => {
                            st.rollup_rows = r;
                            st.rollup_frames_in_run += 1;
                            if st.rollup_since_pts.is_none() {
                                st.rollup_since_pts = Some(pts_90khz);
                                st.rollup_since_utc_s = utc_s;
                            }
                        }
                        Some(Cea608Mode::PopOn) => {
                            st.popon_frames_in_run += 1;
                            if st.popon_since_pts.is_none() {
                                st.popon_since_pts = Some(pts_90khz);
                                st.popon_since_utc_s = utc_s;
                            }
                        }
                        _ => {}
                    }
                    st.popon_frames_in_run
                };

                if matches!(mode, Some(Cea608Mode::RollUp(_))) {
                    self.check_live_overrun(program, pts_90khz, rec, out);
                    if self.current_regime(program) == BroadcastRegime::Uncertain
                        && self
                            .programs
                            .get(&program)
                            .is_some_and(|s| s.rollup_frames_in_run >= 5)
                    {
                        let rows = self.programs.get(&program).map_or(3, |s| s.rollup_rows);
                        self.transition_regime(
                            program,
                            BroadcastRegime::ProgramActive,
                            Confidence::Medium,
                            Some(pts_90khz),
                            rec.observed_at_utc_ms,
                            rec.stt_utc_ms,
                            None,
                            vec![EvidenceRef::SustainedRollUp {
                                rows,
                                duration_secs: 0,
                            }],
                            out,
                        );
                    }
                } else if matches!(mode, Some(Cea608Mode::PopOn)) {
                    // Mark sustained PopOn for the active scheduled airing so a later mid-show
                    // RollUp(2) commercial can never falsely trigger LiveOverrun.
                    if popon_count == 20 {
                        if let Some(now_s) = utc_s {
                            let (ext, psip) = self.live_scheduled_airings(program, now_s);
                            if let Some(a) = ext.iter().chain(psip.iter()).next() {
                                self.programs
                                    .entry(program)
                                    .or_default()
                                    .sustained_popon_airing_start = Some(a.start_utc_s);
                            }
                        }
                    }
                    self.maybe_end_overrun_on_upstream_absent(program, pts_90khz, rec, out);
                    if self.current_regime(program) == BroadcastRegime::Uncertain
                        && popon_count >= 5
                    {
                        self.transition_regime(
                            program,
                            BroadcastRegime::ProgramActive,
                            Confidence::Medium,
                            Some(pts_90khz),
                            rec.observed_at_utc_ms,
                            rec.stt_utc_ms,
                            None,
                            vec![],
                            out,
                        );
                    }
                }
            }
            SignalDelta::CaptionRowObserved {
                program,
                pts_90khz,
                row,
            } => {
                if !self.config.live_streaming_mode {
                    self.programs
                        .entry(program)
                        .or_default()
                        .row_samples
                        .push(RowSample { pts_90khz, row });
                }
            }
            SignalDelta::AfdTransitionObserved { .. } => {}
            SignalDelta::Cea708ServiceBlockObserved {
                program,
                pts_90khz,
                service,
                has_define_window,
                prev_gap_secs,
                ..
            } => {
                if service == 2 || service == 3 {
                    // Latch >= 60s silence on ANY returning service block so a preceding DLW/CLW
                    // frame 1 frame ahead of DefineWindow does not erase the gap.
                    if let Some(gap) = prev_gap_secs {
                        if gap >= 60.0 {
                            self.programs
                                .entry(program)
                                .or_default()
                                .pending_service_resume_708
                                .insert(service, (pts_90khz, gap));
                        }
                    }
                    let matched_gap = if has_define_window {
                        let st = self.programs.entry(program).or_default();
                        match st.pending_service_resume_708.get(&service).copied() {
                            Some((first_pts, gap))
                                if pts_delta_secs(first_pts, pts_90khz).abs() <= 2.0 =>
                            {
                                st.pending_service_resume_708.remove(&service);
                                Some(gap)
                            }
                            _ => None,
                        }
                    } else {
                        None
                    };
                    if let Some(gap) = matched_gap {
                        if !self.config.live_streaming_mode {
                            self.programs
                                .entry(program)
                                .or_default()
                                .service_resumes_708
                                .push((service, pts_90khz, gap));
                        }
                        if self.current_regime(program) == BroadcastRegime::CommercialBreak {
                            self.transition_regime(
                                program,
                                BroadcastRegime::ProgramActive,
                                Confidence::High,
                                Some(pts_90khz),
                                rec.observed_at_utc_ms,
                                rec.stt_utc_ms,
                                None,
                                vec![
                                    EvidenceRef::Cea708ServiceSilence {
                                        service,
                                        gap_secs: gap.round() as u32,
                                    },
                                    EvidenceRef::Cea708ServiceResumed { service },
                                ],
                                out,
                            );
                        }
                    }
                }
            }
        }
    }

    /// Runs retrospective lookahead, back-dating, clamping, coverage classification, and
    /// target-airing resolution passes, returning the complete finalized `TruthTimeline`.
    pub fn finalize(self, truncated_input: bool) -> TruthTimeline {
        let BroadcastTruthEngine {
            acc,
            config,
            program_origins,
            programs: live_programs,
            ..
        } = self;

        let facts = acc.finish(truncated_input);
        let psip_ctx = synthesize_psip_context(&facts);
        let priors = SchedulePriors::from_parts(config.external_context.clone(), psip_ctx);
        let override_ref = config
            .explicit_profile_override
            .as_ref()
            .map(|(p, id)| (*p, id.as_str()));
        let resolved =
            resolve_profiles_scoped(config.profiles.as_ref(), &facts, override_ref);
        let batch_disagreements = priors.prior_disagreements(&facts);

        let mut out_programs = BTreeMap::new();
        for (&prog_num, pf) in &facts.programs {
            let live = live_programs.get(&prog_num);
            let pp = resolved.program(prog_num);
            let origin_pts = program_origins
                .get(&prog_num)
                .copied()
                .or(pf.first_pts_90khz);
            let timeline = build_program_timeline(
                prog_num,
                pf,
                live,
                pp,
                &facts,
                &priors,
                &batch_disagreements,
                &config,
                origin_pts,
                truncated_input,
            );
            out_programs.insert(prog_num, timeline);
        }

        TruthTimeline {
            session_id: facts.manifest.session_id.clone(),
            source_label: facts.manifest.source_label.clone(),
            programs: out_programs,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_program_timeline(
    prog_num: u16,
    pf: &ProgramFacts,
    live: Option<&ProgramLiveState>,
    pp: Option<&ProgramProfile>,
    facts: &SessionFacts,
    priors: &SchedulePriors,
    batch_disagreements: &[PriorDisagreement],
    config: &TruthConfig,
    origin_pts: Option<u64>,
    truncated_input: bool,
) -> ProgramTruthTimeline {
    let vch = facts
        .psip
        .tvct_by_program
        .get(&prog_num)
        .map(|c| format!("{}.{}", c.major_channel, c.minor_channel));
    let matched_profile_id = pp.map(|p| p.id.clone());

    let to_secs = |pts: u64| -> f64 {
        origin_pts
            .map(|o| pts_delta_secs(o, pts).max(0.0))
            .unwrap_or(0.0)
    };
    let last_pts = pf.last_pts_90khz.or(origin_pts);

    let caption_cues: &[CaptionCue] = live.map_or(&[], |l| l.caption_cues.as_slice());
    let row_samples: &[RowSample] = live.map_or(&[], |l| l.row_samples.as_slice());
    let service_resumes: &[(u8, u64, f64)] = live.map_or(&[], |l| l.service_resumes_708.as_slice());

    // 1. Preemptions (merging live-observed PTS anchors with batch-confirmed disagreements).
    let mut preemptions: Vec<PreemptionNotice> = Vec::new();
    for d in batch_disagreements.iter().filter(|d| d.program == prog_num) {
        let live_match = live.and_then(|l| {
            l.preemption_pts.iter().find(|(_, ld, _)| {
                ld.external_titles == d.external_titles && ld.psip_titles == d.psip_titles
            })
        });
        preemptions.push(PreemptionNotice {
            observed_at_pts_90khz: live_match.and_then(|(p, _, _)| *p),
            disagreement: d.clone(),
            observed_xds_title: live_match
                .and_then(|(_, _, t)| t.clone())
                .or_else(|| pf.xds_program_names.first().map(|x| x.name.clone())),
        });
    }

    // 2. Overruns (completed + still-active live overruns).
    let mut overruns: Vec<OverrunWindow> = Vec::new();
    if let Some(l) = live {
        for ov in l
            .completed_overruns
            .iter()
            .chain(l.active_overrun.iter())
        {
            overruns.push(OverrunWindow {
                scheduled_title: ov.scheduled_title.clone(),
                scheduled_start_utc_s: ov.scheduled_start_utc_s,
                detected_pts_90khz: ov.detected_pts_90khz,
                handoff_pts_90khz: ov.handoff_pts_90khz,
                overrun_secs: ov.overrun_secs,
                evidence: ov.evidence.clone(),
            });
        }
    }

    // 3. Determine effective XDS ad-bus mode under the two-layer VANC splice model (INV-204).
    let observed_bus = infer_observed_xds_ad_bus(pf);
    let profile_bus = pp.and_then(|p| p.xds_ad_bus);
    let effective_bus = observed_bus.or(profile_bus);
    let is_continuous_painton = pf.is_continuous_painton_stream();
    let has_multi_clw = pp.and_then(|p| p.clw_profile) == Some(ClwProfile::MultiServiceSpliceFlush);
    let has_afd_toggles = matches!(
        pp.and_then(|p| p.afd_mode),
        Some(AfdMode::LocalInsertToggles { .. })
    );

    // 4. Filter commercial PaintOn pulses vs. Act-return SyncDotWake anchors and break-exit cues.
    let wake_pulses: Vec<&PaintOnPulse> = pf
        .painton_pulses
        .iter()
        .filter(|p| p.is_sync_dot_wake)
        .collect();

    // Collect real XDS None -> Rated break-exit PTS points (preceded by an actual >= 15s
    // None span, NEVER a < 15s INV-302 barter-pod micro-blink!) to suppress Act-head Cue #1.
    let xds_none_to_rated_pts: Vec<u64> = pf
        .xds_ratings
        .windows(2)
        .filter(|w| {
            w[0].rating.eq_ignore_ascii_case("None")
                && is_rated_string(&w[1].rating)
                && pts_delta_secs(w[0].pts_90khz, w[1].pts_90khz) >= 15.0
        })
        .map(|w| w[1].pts_90khz)
        .collect();

    let clean_commercial_paintons: Vec<&PaintOnPulse> = if is_continuous_painton {
        Vec::new()
    } else {
        pf.painton_pulses
            .iter()
            .filter(|p| {
                if p.is_sync_dot_wake {
                    return false;
                }
                let Some(rev) = p.reversion_secs else {
                    return false;
                };
                if rev < 0.0 || rev > INV_202_PAIRING_WINDOW_SECS {
                    return false;
                }
                if !p.is_locally_clean() && rev > INV_202_CLEAN_CEILING_SECS {
                    return false;
                }
                // Suppress Act-head Cue #1 PaintOn within 20s after a SyncDotWake pulse.
                let suppressed_by_wake = wake_pulses.iter().any(|w| {
                    let dt = pts_delta_secs(w.start_pts_90khz, p.start_pts_90khz);
                    dt > 0.0 && dt <= 20.0
                });
                if suppressed_by_wake {
                    return false;
                }
                // Suppress Act-head Cue #1 PaintOn within 5s after XdsResumed, 708 s2/3 resume,
                // or InjectsNone None -> Rated exit.
                let suppressed_by_resume = pf.xds_resumes.iter().any(|r| {
                    r.pts_90khz.is_some_and(|rp| {
                        let dt = pts_delta_secs(rp, p.start_pts_90khz);
                        dt > 0.0 && dt <= 5.0
                    })
                }) || service_resumes.iter().any(|&(_, rp, _)| {
                    let dt = pts_delta_secs(rp, p.start_pts_90khz);
                    dt > 0.0 && dt <= 5.0
                }) || xds_none_to_rated_pts.iter().any(|&ep| {
                    let dt = pts_delta_secs(ep, p.start_pts_90khz);
                    dt > 0.0 && dt <= 5.0
                });
                !suppressed_by_resume
            })
            .collect()
    };

    // Non-RollUp isolated multi-service CLW(0xFF) bursts (INV-305).
    let scripted_clws: Vec<&ClwBurst> = if has_multi_clw {
        pf.multi_service_clw_bursts
            .iter()
            .filter(|b| !b.in_rollup_mode)
            .collect()
    } else {
        Vec::new()
    };

    // 5. Assemble retrospective BreakSpans & UnverifiedWindows by physical signal mechanism.
    let mut breaks: Vec<BreakSpan> = Vec::new();
    let mut unverified_windows: Vec<UnverifiedWindow> = Vec::new();
    let mut short_xds_drops: Vec<(u64, u64)> = Vec::new();
    let mut live_unrated_spans: Vec<(u64, u64)> = Vec::new();

    match effective_bus {
        Some(XdsAdBusMode::InjectsNone) => {
            assemble_injects_none_breaks(
                pf,
                caption_cues,
                &clean_commercial_paintons,
                &scripted_clws,
                config.max_local_avail_secs,
                last_pts,
                &to_secs,
                &mut breaks,
                &mut unverified_windows,
                &mut short_xds_drops,
                &mut live_unrated_spans,
            );
        }
        Some(XdsAdBusMode::SilentVanc) => {
            assemble_silent_vanc_breaks(
                pf,
                caption_cues,
                &clean_commercial_paintons,
                &wake_pulses,
                service_resumes,
                has_afd_toggles,
                config.max_local_avail_secs.max(420.0),
                last_pts,
                &to_secs,
                &mut breaks,
                &mut live_unrated_spans,
            );
        }
        Some(XdsAdBusMode::UpstreamAbsent) | None => {
            if pf.has_sustained_rollup() && !pf.rollup_exits.is_empty() {
                assemble_live_rollup_breaks(
                    pf,
                    config.max_local_avail_secs,
                    &to_secs,
                    &mut breaks,
                );
            } else if !clean_commercial_paintons.is_empty() {
                assemble_upstream_absent_breaks(
                    pf,
                    caption_cues,
                    &clean_commercial_paintons,
                    last_pts,
                    &to_secs,
                    &mut breaks,
                    &mut unverified_windows,
                );
            }
        }
    }

    // Fallback for live-news sessions where an unrated newscast carries zero break-scale XDS
    // transitions, so RollUp -> PopOn|PaintOn (INV-304) is the operative commercial signal.
    let used_rollup_fallback = if breaks.is_empty()
        && pf.has_sustained_rollup()
        && !pf.rollup_exits.is_empty()
    {
        assemble_live_rollup_breaks(pf, config.max_local_avail_secs, &to_secs, &mut breaks);
        !breaks.is_empty()
    } else {
        false
    };

    if let Some(o) = origin_pts {
        breaks.sort_by_key(|b| pts_delta_90khz(o, b.start_pts_90khz));
    }
    let breaks = merge_overlapping_breaks(breaks, &to_secs);

    // 6. Compute honest 3-tier CoverageAssessment (Unsupported < Partial < Full).
    let coverage = assess_coverage(
        pf,
        facts,
        observed_bus,
        is_continuous_painton,
        has_multi_clw,
        has_afd_toggles,
        used_rollup_fallback,
        &breaks,
        &unverified_windows,
        truncated_input,
    );

    // 7. Build contiguous ProgramSegment partition.
    let segments = build_segments(
        origin_pts,
        last_pts,
        pf,
        priors,
        facts,
        prog_num,
        &breaks,
        &overruns,
        &preemptions,
        &live_unrated_spans,
        coverage.class,
        &to_secs,
    );

    // 8. Resolve optional TargetAiringWindow for padded / multi-show recordings.
    let target_window = resolve_target_airing_window(
        prog_num,
        pf,
        facts,
        priors,
        config,
        origin_pts,
        last_pts,
        &breaks,
        &overruns,
        &short_xds_drops,
        caption_cues,
        row_samples,
        &to_secs,
    );

    ProgramTruthTimeline {
        program: prog_num,
        virtual_channel: vch,
        matched_profile_id,
        origin_pts_90khz: origin_pts,
        coverage,
        segments,
        breaks,
        unverified_windows,
        target_window,
        overruns,
        preemptions,
    }
}

#[allow(clippy::too_many_arguments)]
fn assemble_injects_none_breaks(
    pf: &ProgramFacts,
    caption_cues: &[CaptionCue],
    clean_paintons: &[&PaintOnPulse],
    scripted_clws: &[&ClwBurst],
    max_local_avail_secs: f64,
    last_pts: Option<u64>,
    to_secs: &impl Fn(u64) -> f64,
    breaks: &mut Vec<BreakSpan>,
    unverified_windows: &mut Vec<UnverifiedWindow>,
    short_xds_drops: &mut Vec<(u64, u64)>,
    live_unrated_spans: &mut Vec<(u64, u64)>,
) {
    #[derive(Clone)]
    struct RawAvail {
        start_pts: u64,
        end_pts: u64,
        from_rating: Option<String>,
        to_rating: Option<String>,
        dirty: bool,
    }

    let mut raw_spans: Vec<RawAvail> = Vec::new();
    let mut micro_blinks: Vec<(u64, u32)> = Vec::new();
    let mut open_none: Option<(u64, Option<String>, bool)> = None;
    let mut prev_rating: Option<String> = None;

    for xr in &pf.xds_ratings {
        let now_rated = is_rated_string(&xr.rating);
        let dirty = xr.local_video_te > 0 || xr.local_video_cg > 0;
        if !now_rated && xr.rating.eq_ignore_ascii_case("None") {
            if open_none.is_none() && prev_rating.as_deref().is_some_and(is_rated_string) {
                open_none = Some((xr.pts_90khz, prev_rating.clone(), dirty));
            }
        } else if now_rated {
            if let Some((start_pts, from_r, start_dirty)) = open_none.take() {
                let dur = pts_delta_secs(start_pts, xr.pts_90khz);
                if (0.0..1.0).contains(&dur) {
                    micro_blinks.push((start_pts, (dur * 1000.0).round() as u32));
                } else if dur >= 1.0 {
                    raw_spans.push(RawAvail {
                        start_pts,
                        end_pts: xr.pts_90khz,
                        from_rating: from_r,
                        to_rating: Some(xr.rating.clone()),
                        dirty: start_dirty || dirty,
                    });
                }
            }
        }
        prev_rating = Some(xr.rating.clone());
    }
    if let (Some((start_pts, from_r, start_dirty)), Some(end_pts)) = (open_none, last_pts) {
        let dur = pts_delta_secs(start_pts, end_pts);
        if dur >= 15.0 {
            raw_spans.push(RawAvail {
                start_pts,
                end_pts,
                from_rating: from_r,
                to_rating: None,
                dirty: start_dirty,
            });
        }
    }

    // Merge uncaptioned <= 25s rated promo islands between adjacent None spans (INV-302).
    let mut merged_avails: Vec<RawAvail> = Vec::new();
    for sp in raw_spans {
        if let Some(prev) = merged_avails.last_mut() {
            let island_secs = pts_delta_secs(prev.end_pts, sp.start_pts);
            if (0.0..=25.0).contains(&island_secs) {
                let has_island_caps = pf.caption_text_pts.iter().any(|&cp| {
                    pts_delta_90khz(prev.end_pts, cp) >= 0 && pts_delta_90khz(cp, sp.start_pts) >= 0
                });
                if !has_island_caps {
                    prev.end_pts = sp.end_pts;
                    prev.to_rating = sp.to_rating;
                    prev.dirty = prev.dirty || sp.dirty;
                    continue;
                }
            }
        }
        merged_avails.push(sp);
    }

    let mut valid_avails: Vec<RawAvail> = Vec::new();
    for sp in merged_avails {
        let dur = pts_delta_secs(sp.start_pts, sp.end_pts);
        if dur < 15.0 {
            short_xds_drops.push((sp.start_pts, sp.end_pts));
        } else if dur > max_local_avail_secs {
            live_unrated_spans.push((sp.start_pts, sp.end_pts));
        } else {
            valid_avails.push(sp);
        }
    }

    let mut used_painton: BTreeSet<usize> = BTreeSet::new();

    for av in &valid_avails {
        let mut break_start = av.start_pts;
        let mut entry_ev = vec![EvidenceRef::XdsRatingTransition {
            from: av.from_rating.clone(),
            to: "None".to_string(),
        }];

        // Pull in preceding national/barter PaintOn pod up to 185s before local avail (INV-303).
        let mut pod_indices: Vec<usize> = Vec::new();
        for (idx, p) in clean_paintons.iter().enumerate().rev() {
            if used_painton.contains(&idx) {
                continue;
            }
            let dt_before_avail = pts_delta_secs(p.start_pts_90khz, av.start_pts);
            if dt_before_avail < -1.0 || dt_before_avail > 185.0 {
                continue;
            }
            let anchor_pts = pod_indices
                .last()
                .map(|&i| clean_paintons[i].start_pts_90khz)
                .unwrap_or(av.start_pts);
            let gap = pts_delta_secs(p.start_pts_90khz, anchor_pts);
            if gap <= 65.0 {
                pod_indices.push(idx);
            } else {
                break;
            }
        }
        if let Some(&earliest_idx) = pod_indices.last() {
            let earliest = clean_paintons[earliest_idx];
            if pts_delta_90khz(earliest.start_pts_90khz, break_start) > 0 {
                break_start = earliest.start_pts_90khz;
            }
            entry_ev.push(EvidenceRef::PaintOnPulse {
                reversion_ms: earliest.reversion_secs.map(|s| (s * 1000.0).round() as u32),
                is_sync_dot_wake: false,
            });
            for idx in pod_indices {
                used_painton.insert(idx);
            }
        }

        // Check isolated multi-service CLW(0xFF) bursts for exact splice snapping & 30s-multiple
        // barter-pod entries (INV-305), strictly excluding CLW bursts within ±5s of any XDS edge
        // or within <= 5s after a prior break's exit so a prior break's exit CLW can never swallow an Act.
        for b in scripted_clws {
            let dt_to_start = pts_delta_secs(b.pts_90khz, break_start);
            if (-1.5..=2.5).contains(&dt_to_start) {
                if dt_to_start > 0.0 {
                    break_start = b.pts_90khz;
                }
                let role = if pts_delta_secs(b.pts_90khz, av.start_pts).abs() <= 5.0 {
                    ClwBurstRole::LocalAvailEdge
                } else {
                    ClwBurstRole::BarterPodEntry
                };
                if !entry_ev
                    .iter()
                    .any(|e| matches!(e, EvidenceRef::MultiServiceClwBurst { .. }))
                {
                    entry_ev.push(EvidenceRef::MultiServiceClwBurst { role });
                }
            } else {
                let near_any_xds_edge = pf
                    .xds_ratings
                    .iter()
                    .any(|xr| pts_delta_secs(b.pts_90khz, xr.pts_90khz).abs() <= 5.0);
                let near_prior_break_exit = breaks.iter().any(|prev| {
                    let past_end = pts_delta_secs(prev.end_pts_90khz, b.pts_90khz);
                    let past_raw = prev
                        .raw_exit_pts_90khz
                        .map(|rp| pts_delta_secs(rp, b.pts_90khz));
                    past_end <= 5.0 || past_raw.is_some_and(|d| d <= 5.0)
                });
                let ahead = pts_delta_secs(b.pts_90khz, av.start_pts);
                let rem = ahead.rem_euclid(30.0);
                let is_30s_multiple =
                    (27.5..=182.5).contains(&ahead) && (rem <= 2.5 || rem >= 27.5);
                if is_30s_multiple
                    && !near_any_xds_edge
                    && !near_prior_break_exit
                    && pts_delta_90khz(b.pts_90khz, break_start) > 0
                {
                    break_start = b.pts_90khz;
                    entry_ev.push(EvidenceRef::MultiServiceClwBurst {
                        role: ClwBurstRole::BarterPodEntry,
                    });
                }
            }
        }

        // Retain and optionally anchor on a corroborated < 1s micro-blink (INV-302).
        for &(mb_pts, mb_ms) in &micro_blinks {
            let clw_corroborated = scripted_clws
                .iter()
                .any(|b| pts_delta_secs(b.pts_90khz, mb_pts).abs() <= 1.5);
            let near_start = pts_delta_secs(mb_pts, break_start);
            let near_avail = pts_delta_secs(mb_pts, av.start_pts);
            let crosses_prior = breaks.iter().any(|prev| {
                pts_delta_secs(prev.end_pts_90khz, mb_pts) <= 5.0
            });
            if !crosses_prior
                && ((near_start.abs() <= 2.5 || near_avail.abs() <= 2.5)
                    || (clw_corroborated && (0.0..=12.0).contains(&near_start)))
            {
                if clw_corroborated && (0.0..=12.0).contains(&near_start) {
                    break_start = mb_pts;
                }
                entry_ev.push(EvidenceRef::XdsMicroBlink { duration_ms: mb_ms });
                break;
            }
        }

        // Production-card exit clamping (INV-303, FOX +4.86s lag).
        let (final_end_pts, exit_clamped, first_post_cap) =
            compute_clamped_exit(av.end_pts, caption_cues, clean_paintons);

        let mut exit_ev = Vec::new();
        if let Some(to_r) = &av.to_rating {
            exit_ev.push(EvidenceRef::XdsRatingTransition {
                from: Some("None".to_string()),
                to: to_r.clone(),
            });
        }
        for b in scripted_clws {
            if pts_delta_secs(b.pts_90khz, av.end_pts).abs() <= 2.5 {
                exit_ev.push(EvidenceRef::MultiServiceClwBurst {
                    role: ClwBurstRole::LocalAvailEdge,
                });
                break;
            }
        }

        let start_secs = to_secs(break_start);
        let end_secs = to_secs(final_end_pts);
        if end_secs > start_secs {
            breaks.push(BreakSpan {
                start_pts_90khz: break_start,
                end_pts_90khz: final_end_pts,
                start_secs,
                end_secs,
                duration_secs: end_secs - start_secs,
                confidence: if av.dirty {
                    Confidence::Low
                } else {
                    Confidence::High
                },
                entry_evidence: entry_ev,
                exit_evidence: exit_ev,
                exit_clamped,
                raw_exit_pts_90khz: Some(av.end_pts),
                first_post_break_caption_pts_90khz: first_post_cap,
                unverified_tail: None,
            });
        }
    }

    // Step D: Remaining clean PaintOn clusters not paired with any local avail (e.g. FOX
    // network-only primetime breaks with 63–79s uncaptioned network promo tails, INV-303).
    // Require either a multi-spot pod (>= 2 PaintOn pulses) OR an observed >= 30s uncaptioned
    // promo tail so isolated mid-scene/Act-return PaintOn cues never fabricate false cuts.
    let unused_paintons: Vec<&PaintOnPulse> = clean_paintons
        .iter()
        .enumerate()
        .filter(|(i, p)| {
            !used_painton.contains(i)
                && !breaks.iter().any(|b| {
                    pts_delta_90khz(b.start_pts_90khz, p.start_pts_90khz) >= -90_000
                        && pts_delta_90khz(p.start_pts_90khz, b.end_pts_90khz) >= -450_000
                })
        })
        .map(|(_, p)| *p)
        .collect();

    if !unused_paintons.is_empty() && pf.has_sustained_popon() {
        assemble_captioned_pod_breaks(
            &unused_paintons,
            caption_cues,
            last_pts,
            BlindSpot::UncaptionedNetworkPromoTail,
            30.0,
            180.0,
            true,
            to_secs,
            breaks,
            unverified_windows,
        );
    }
}

fn compute_clamped_exit(
    avail_end_pts: u64,
    caption_cues: &[CaptionCue],
    clean_paintons: &[&PaintOnPulse],
) -> (u64, bool, Option<u64>) {
    let has_painton_near_exit = clean_paintons.iter().any(|p| {
        let dt = pts_delta_secs(p.start_pts_90khz, avail_end_pts);
        (0.0..=10.0).contains(&dt)
    });

    if !has_painton_near_exit {
        let early_popon: Vec<&CaptionCue> = caption_cues
            .iter()
            .filter(|c| {
                c.mode == Some(Cea608Mode::PopOn)
                    && (!c.text.trim().is_empty() || c.end_of_caption)
                    && {
                        let dt = pts_delta_secs(c.pts_90khz, avail_end_pts);
                        (0.5..=10.0).contains(&dt)
                    }
            })
            .collect();
        let continues_after = caption_cues.iter().any(|c| {
            c.mode == Some(Cea608Mode::PopOn)
                && (!c.text.trim().is_empty() || c.end_of_caption)
                && {
                    let dt = pts_delta_secs(avail_end_pts, c.pts_90khz);
                    (0.0..=10.0).contains(&dt)
                }
        });
        if let Some(first_early) = early_popon.first() {
            let prior_gap_is_silent = !caption_cues.iter().any(|c| {
                !c.text.trim().is_empty() && {
                    let dt = pts_delta_secs(c.pts_90khz, first_early.pts_90khz);
                    (0.2..=5.0).contains(&dt)
                }
            });
            if early_popon.len() >= 2 && continues_after && prior_gap_is_silent {
                let clamp_pts = early_popon
                    .iter()
                    .find(|c| c.end_of_caption)
                    .unwrap_or(first_early)
                    .pts_90khz;
                return (clamp_pts, true, Some(clamp_pts));
            }
        }
    }

    let first_post_cap = caption_cues
        .iter()
        .find(|c| {
            (!c.text.trim().is_empty() || c.end_of_caption) && {
                let dt = pts_delta_secs(avail_end_pts, c.pts_90khz);
                (0.0..=30.0).contains(&dt)
            }
        })
        .map(|c| c.pts_90khz);
    (avail_end_pts, false, first_post_cap)
}

#[allow(clippy::too_many_arguments)]
fn assemble_silent_vanc_breaks(
    pf: &ProgramFacts,
    caption_cues: &[CaptionCue],
    clean_paintons: &[&PaintOnPulse],
    wake_pulses: &[&PaintOnPulse],
    service_resumes: &[(u8, u64, f64)],
    has_afd_toggles: bool,
    max_break_secs: f64,
    last_pts: Option<u64>,
    to_secs: &impl Fn(u64) -> f64,
    breaks: &mut Vec<BreakSpan>,
    live_unrated_spans: &mut Vec<(u64, u64)>,
) {
    let max_plausible_secs = if pf.media_duration_secs > 0.0 {
        (pf.media_duration_secs.ceil() as u64).saturating_add(120)
    } else {
        7_200
    };

    let silences: Vec<_> = pf
        .xds_silences
        .iter()
        .filter(|s| s.silent_seconds <= max_plausible_secs)
        .collect();
    let resumes: Vec<_> = pf
        .xds_resumes
        .iter()
        .filter(|r| r.silent_seconds <= max_plausible_secs)
        .collect();

    for (idx, sil) in silences.iter().enumerate() {
        let Some(anchor_start) = sil.last_vchip_pts_90khz.or(sil.pts_90khz) else {
            continue;
        };
        let next_sil_pts = silences
            .get(idx + 1)
            .and_then(|ns| ns.last_vchip_pts_90khz.or(ns.pts_90khz));

        let matched_resume = resumes.iter().find(|r| {
            let Some(rp) = r.pts_90khz else { return false };
            let after_start = pts_delta_secs(anchor_start, rp) > 10.0;
            let before_next = next_sil_pts.is_none_or(|np| pts_delta_secs(rp, np) >= -5.0);
            after_start && before_next
        });

        let Some(mut end_pts) = matched_resume.and_then(|r| r.pts_90khz).or(last_pts) else {
            continue;
        };

        let mut start_pts = anchor_start;
        let mut entry_ev = vec![EvidenceRef::XdsSilence {
            silent_seconds: sil.silent_seconds,
            last_vchip_pts_90khz: sil.last_vchip_pts_90khz,
        }];
        if let Some(p) = clean_paintons.iter().find(|p| {
            let dt = pts_delta_secs(p.start_pts_90khz, anchor_start);
            (-2.0..=5.0).contains(&dt)
        }) {
            if pts_delta_90khz(p.start_pts_90khz, start_pts) > 0 {
                start_pts = p.start_pts_90khz;
            }
            entry_ev.push(EvidenceRef::PaintOnPulse {
                reversion_ms: p.reversion_secs.map(|s| (s * 1000.0).round() as u32),
                is_sync_dot_wake: false,
            });
        }

        // Corroborate with AFD 8 -> 0 -> 8 local inserts using exact 33-bit PTS (INV-308).
        if has_afd_toggles {
            for afd in &pf.afd_toggle_spans {
                if pts_delta_secs(start_pts, afd.start_pts_90khz) >= -5.0
                    && pts_delta_secs(afd.end_pts_90khz, end_pts) >= -5.0
                {
                    entry_ev.push(EvidenceRef::AfdToggle {
                        from: 8,
                        to: afd.code,
                        duration_ms: Some((afd.duration_secs * 1000.0).round() as u32),
                    });
                    break;
                }
            }
        }

        let mut exit_ev = Vec::new();
        let raw_exit = matched_resume.and_then(|r| r.pts_90khz);
        if let Some(r) = matched_resume {
            exit_ev.push(EvidenceRef::XdsResumed {
                silent_seconds: r.silent_seconds,
            });
        }

        if let Some(w) = wake_pulses
            .iter()
            .find(|w| pts_delta_secs(w.start_pts_90khz, end_pts).abs() <= 3.0)
        {
            end_pts = w.start_pts_90khz;
            exit_ev.push(EvidenceRef::PaintOnPulse {
                reversion_ms: w.reversion_secs.map(|s| (s * 1000.0).round() as u32),
                is_sync_dot_wake: true,
            });
        }
        if let Some(&(svc, sp, gap)) = service_resumes
            .iter()
            .find(|&&(_, sp, _)| pts_delta_secs(sp, end_pts).abs() <= 3.0)
        {
            exit_ev.push(EvidenceRef::Cea708ServiceSilence {
                service: svc,
                gap_secs: gap.round() as u32,
            });
            exit_ev.push(EvidenceRef::Cea708ServiceResumed { service: svc });
            if raw_exit.is_none() {
                end_pts = sp;
            }
        }

        let first_post_cap = caption_cues
            .iter()
            .find(|c| {
                (!c.text.trim().is_empty() || c.end_of_caption) && {
                    let dt = pts_delta_secs(end_pts, c.pts_90khz);
                    (0.0..=30.0).contains(&dt)
                }
            })
            .map(|c| c.pts_90khz);

        let start_secs = to_secs(start_pts);
        let end_secs = to_secs(end_pts);
        let dur_secs = end_secs - start_secs;
        if dur_secs > max_break_secs {
            live_unrated_spans.push((start_pts, end_pts));
            continue;
        }
        if dur_secs >= 15.0 {
            breaks.push(BreakSpan {
                start_pts_90khz: start_pts,
                end_pts_90khz: end_pts,
                start_secs,
                end_secs,
                duration_secs: dur_secs,
                confidence: if matched_resume.is_some() {
                    Confidence::High
                } else {
                    Confidence::Medium
                },
                entry_evidence: entry_ev,
                exit_evidence: exit_ev,
                exit_clamped: false,
                raw_exit_pts_90khz: raw_exit,
                first_post_break_caption_pts_90khz: first_post_cap,
                unverified_tail: None,
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn assemble_upstream_absent_breaks(
    _pf: &ProgramFacts,
    caption_cues: &[CaptionCue],
    clean_paintons: &[&PaintOnPulse],
    last_pts: Option<u64>,
    to_secs: &impl Fn(u64) -> f64,
    breaks: &mut Vec<BreakSpan>,
    unverified_windows: &mut Vec<UnverifiedWindow>,
) {
    assemble_captioned_pod_breaks(
        clean_paintons,
        caption_cues,
        last_pts,
        BlindSpot::NoLocalAvailBoundary,
        15.0,
        210.0,
        false,
        to_secs,
        breaks,
        unverified_windows,
    );
}

#[allow(clippy::too_many_arguments)]
fn assemble_captioned_pod_breaks(
    paintons: &[&PaintOnPulse],
    caption_cues: &[CaptionCue],
    last_pts: Option<u64>,
    tail_reason: BlindSpot,
    min_tail_secs: f64,
    max_tail_secs: f64,
    require_multi_or_tail: bool,
    to_secs: &impl Fn(u64) -> f64,
    breaks: &mut Vec<BreakSpan>,
    unverified_windows: &mut Vec<UnverifiedWindow>,
) {
    if paintons.is_empty() {
        return;
    }
    let mut clusters: Vec<Vec<&PaintOnPulse>> = Vec::new();
    for &p in paintons {
        let joins = clusters.last().and_then(|c| c.last()).is_some_and(|prev| {
            let dt = pts_delta_secs(prev.start_pts_90khz, p.start_pts_90khz);
            (0.0..=65.0).contains(&dt)
        });
        if joins {
            clusters.last_mut().unwrap().push(p);
        } else {
            clusters.push(vec![p]);
        }
    }

    for (ci, cluster) in clusters.iter().enumerate() {
        let first = cluster[0];
        let last = cluster[cluster.len() - 1];
        let next_cluster_pts = clusters.get(ci + 1).map(|c| c[0].start_pts_90khz);

        let mut last_spot_cap_pts = add_secs_to_pts(last.start_pts_90khz, 15.0);
        let mut prev_cap = last.start_pts_90khz;
        for (idx, c) in caption_cues.iter().enumerate() {
            let dt = pts_delta_secs(last.start_pts_90khz, c.pts_90khz);
            if dt < 0.0 || dt > 35.0 {
                continue;
            }
            if pts_delta_secs(prev_cap, c.pts_90khz) >= min_tail_secs {
                let starts_sustained_popon = c.mode == Some(Cea608Mode::PopOn)
                    && !c.text.trim().is_empty()
                    && caption_cues[idx + 1..].iter().any(|c2| {
                        c2.mode == Some(Cea608Mode::PopOn)
                            && !c2.text.trim().is_empty()
                            && (0.1..=12.0).contains(&pts_delta_secs(c.pts_90khz, c2.pts_90khz))
                    });
                if starts_sustained_popon {
                    break;
                }
            }
            if !c.text.trim().is_empty() || c.end_of_caption {
                last_spot_cap_pts = c.pts_90khz;
                prev_cap = c.pts_90khz;
            }
        }
        if let Some(lp) = last_pts {
            if pts_delta_90khz(lp, last_spot_cap_pts) > 0 {
                last_spot_cap_pts = lp;
            }
        }

        // Inspect the FIRST non-empty caption cue strictly after `last_spot_cap_pts`.
        // An uncaptioned promo/avail tail exists ONLY if there is an actual silent gap
        // of `min_tail_secs..=max_tail_secs` before that very first post-spot caption
        // (never skip over active continuous dialogue to match a cue 30s further ahead!).
        let first_after = caption_cues.iter().enumerate().find(|(_, c)| {
            !c.text.trim().is_empty() && pts_delta_secs(last_spot_cap_pts, c.pts_90khz) > 0.5
        });
        let next_dialogue_pts = first_after.and_then(|(idx, c)| {
            if c.mode != Some(Cea608Mode::PopOn) {
                return None;
            }
            let gap = pts_delta_secs(last_spot_cap_pts, c.pts_90khz);
            if gap < min_tail_secs || gap > max_tail_secs {
                return None;
            }
            if next_cluster_pts.is_some_and(|nc| pts_delta_90khz(nc, c.pts_90khz) >= 0) {
                return None;
            }
            let sustained = caption_cues[idx + 1..].iter().any(|c2| {
                c2.mode == Some(Cea608Mode::PopOn)
                    && !c2.text.trim().is_empty()
                    && (0.1..=12.0).contains(&pts_delta_secs(c.pts_90khz, c2.pts_90khz))
            });
            sustained.then_some(c.pts_90khz)
        });

        if require_multi_or_tail && cluster.len() < 2 && next_dialogue_pts.is_none() {
            continue;
        }

        let unverified_tail = next_dialogue_pts.map(|ndp| {
            let uw = UnverifiedWindow {
                start_pts_90khz: last_spot_cap_pts,
                end_pts_90khz: ndp,
                start_secs: to_secs(last_spot_cap_pts),
                end_secs: to_secs(ndp),
                reason: tail_reason,
            };
            unverified_windows.push(uw.clone());
            uw
        });

        let start_secs = to_secs(first.start_pts_90khz);
        let end_secs = to_secs(last_spot_cap_pts);
        if end_secs > start_secs {
            breaks.push(BreakSpan {
                start_pts_90khz: first.start_pts_90khz,
                end_pts_90khz: last_spot_cap_pts,
                start_secs,
                end_secs,
                duration_secs: end_secs - start_secs,
                confidence: Confidence::Medium,
                entry_evidence: vec![EvidenceRef::PaintOnPulse {
                    reversion_ms: first.reversion_secs.map(|s| (s * 1000.0).round() as u32),
                    is_sync_dot_wake: false,
                }],
                exit_evidence: vec![],
                exit_clamped: false,
                raw_exit_pts_90khz: None,
                first_post_break_caption_pts_90khz: next_dialogue_pts,
                unverified_tail,
            });
        }
    }
}

fn assemble_live_rollup_breaks(
    pf: &ProgramFacts,
    max_local_avail_secs: f64,
    to_secs: &impl Fn(u64) -> f64,
    breaks: &mut Vec<BreakSpan>,
) {
    let mut merged: Vec<(u64, u64, Cea608Mode)> = Vec::new();
    for ex in &pf.rollup_exits {
        let end_pts = add_secs_to_pts(ex.pts_90khz, ex.sustained_non_rollup_secs);
        if let Some(prev) = merged.last_mut() {
            let rollup_gap = pts_delta_secs(prev.1, ex.pts_90khz);
            if (0.0..=35.0).contains(&rollup_gap) {
                prev.1 = end_pts;
                continue;
            }
        }
        merged.push((ex.pts_90khz, end_pts, ex.target_mode));
    }

    for (start_pts, end_pts, target_mode) in merged {
        let dur = pts_delta_secs(start_pts, end_pts);
        if dur < 15.0 || dur > max_local_avail_secs {
            continue;
        }
        let start_secs = to_secs(start_pts);
        let end_secs = to_secs(end_pts);
        if end_secs > start_secs {
            breaks.push(BreakSpan {
                start_pts_90khz: start_pts,
                end_pts_90khz: end_pts,
                start_secs,
                end_secs,
                duration_secs: end_secs - start_secs,
                confidence: Confidence::Medium,
                entry_evidence: vec![EvidenceRef::RollUpTransition {
                    from_rows: 3,
                    to_mode: target_mode,
                }],
                exit_evidence: vec![],
                exit_clamped: false,
                raw_exit_pts_90khz: None,
                first_post_break_caption_pts_90khz: None,
                unverified_tail: None,
            });
        }
    }
}

fn merge_overlapping_breaks(
    breaks: Vec<BreakSpan>,
    to_secs: &impl Fn(u64) -> f64,
) -> Vec<BreakSpan> {
    let mut out: Vec<BreakSpan> = Vec::new();
    for b in breaks {
        if let Some(prev) = out.last_mut() {
            let gap = pts_delta_secs(prev.end_pts_90khz, b.start_pts_90khz);
            if gap <= 2.0 {
                if pts_delta_90khz(prev.end_pts_90khz, b.end_pts_90khz) > 0 {
                    prev.end_pts_90khz = b.end_pts_90khz;
                    prev.end_secs = to_secs(prev.end_pts_90khz);
                    prev.duration_secs = (prev.end_secs - prev.start_secs).max(0.0);
                    prev.exit_evidence.extend(b.exit_evidence);
                    prev.exit_clamped = b.exit_clamped;
                    prev.raw_exit_pts_90khz = b.raw_exit_pts_90khz;
                    prev.first_post_break_caption_pts_90khz = b.first_post_break_caption_pts_90khz;
                    prev.unverified_tail = b.unverified_tail;
                }
                if b.confidence > prev.confidence {
                    prev.confidence = b.confidence;
                }
                continue;
            }
        }
        out.push(b);
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn assess_coverage(
    pf: &ProgramFacts,
    facts: &SessionFacts,
    observed_bus: Option<XdsAdBusMode>,
    is_continuous_painton: bool,
    has_multi_clw: bool,
    has_afd_toggles: bool,
    used_rollup_fallback: bool,
    breaks: &[BreakSpan],
    unverified_windows: &[UnverifiedWindow],
    truncated_input: bool,
) -> CoverageAssessment {
    let mut observed_signals = Vec::new();
    let mut blind_spots = Vec::new();
    let mut push_spot = |bs: BlindSpot| {
        if !blind_spots.contains(&bs) {
            blind_spots.push(bs);
        }
    };

    if let Some(bus) = observed_bus {
        observed_signals.push(format!("xds_ad_bus:{bus:?}").to_ascii_lowercase());
    }
    if pf.xds_ratings.iter().any(|r| is_rated_string(&r.rating)) {
        observed_signals.push("xds_vchip_rated".to_string());
    }
    if !pf.xds_silences.is_empty() {
        observed_signals.push("xds_silence".to_string());
    }
    if !pf.painton_pulses.is_empty() && !is_continuous_painton {
        observed_signals.push("painton_pulses".to_string());
    }
    if has_multi_clw && !pf.multi_service_clw_bursts.is_empty() {
        observed_signals.push("multi_service_clw".to_string());
    }
    if has_afd_toggles && !pf.afd_toggle_spans.is_empty() {
        observed_signals.push("afd_local_toggles".to_string());
    }
    if pf
        .cea708_service_stats
        .iter()
        .any(|(&svc, s)| (svc == 2 || svc == 3) && !s.block_gaps_ge_60s.is_empty())
    {
        observed_signals.push("cea708_service_2_3_silence".to_string());
    }

    if truncated_input || !facts.session_complete {
        push_spot(BlindSpot::TruncatedCapture);
        return CoverageAssessment {
            class: CoverageClass::Unsupported,
            observed_xds_ad_bus: observed_bus,
            observed_signals,
            blind_spots,
            recommend_comskip_fallback: true,
        };
    }

    if is_continuous_painton {
        push_spot(BlindSpot::ContinuousPaintOnStream);
        return CoverageAssessment {
            class: CoverageClass::Unsupported,
            observed_xds_ad_bus: observed_bus,
            observed_signals,
            blind_spots,
            recommend_comskip_fallback: true,
        };
    }

    let severe_rf = facts.rf.gop_buffer_overflows > 0
        || facts.rf.tuner.zero_seq_samples >= 2
        || facts.rf.te_rate().is_some_and(|r| r > 0.01);
    let mild_rf = !facts.is_clean_rf(0.0015, true, false) || !facts.rf.tuner.step_drops.is_empty();
    if severe_rf {
        push_spot(BlindSpot::DegradedRf);
        return CoverageAssessment {
            class: CoverageClass::Unsupported,
            observed_xds_ad_bus: observed_bus,
            observed_signals,
            blind_spots,
            recommend_comskip_fallback: true,
        };
    }
    if mild_rf {
        push_spot(BlindSpot::DegradedRf);
    }

    for uw in unverified_windows {
        push_spot(uw.reason);
    }

    // Spotless non-commercial continuous-XDS public television (0 breaks, continuous rated XDS).
    let has_rated_xds = pf.xds_ratings.iter().any(|r| is_rated_string(&r.rating));
    let non_commercial_continuous = breaks.is_empty()
        && unverified_windows.is_empty()
        && has_rated_xds
        && pf.xds_silences.is_empty()
        && !pf
            .xds_ratings
            .iter()
            .any(|r| r.rating.eq_ignore_ascii_case("None"));
    if non_commercial_continuous {
        observed_signals.push("non_commercial_continuous".to_string());
    }

    // Require *observed* session-level non-caption boundary evidence (never static profile_bus
    // alone when observed_bus is None) before awarding CoverageClass::Full.
    let class = if mild_rf {
        if observed_signals.is_empty() {
            CoverageClass::Unsupported
        } else {
            CoverageClass::Partial
        }
    } else if used_rollup_fallback {
        push_spot(BlindSpot::NoLocalAvailBoundary);
        CoverageClass::Partial
    } else if !unverified_windows.is_empty() {
        CoverageClass::Partial
    } else if non_commercial_continuous {
        CoverageClass::Full
    } else {
        match observed_bus {
            Some(XdsAdBusMode::InjectsNone) | Some(XdsAdBusMode::SilentVanc) => CoverageClass::Full,
            Some(XdsAdBusMode::UpstreamAbsent) | None => {
                push_spot(BlindSpot::NoLocalAvailBoundary);
                if observed_signals.is_empty() && breaks.is_empty() {
                    CoverageClass::Unsupported
                } else {
                    CoverageClass::Partial
                }
            }
        }
    };

    CoverageAssessment {
        class,
        observed_xds_ad_bus: observed_bus,
        observed_signals,
        blind_spots,
        recommend_comskip_fallback: class != CoverageClass::Full,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_segments(
    origin_pts: Option<u64>,
    last_pts: Option<u64>,
    pf: &ProgramFacts,
    priors: &SchedulePriors,
    facts: &SessionFacts,
    prog_num: u16,
    breaks: &[BreakSpan],
    overruns: &[OverrunWindow],
    preemptions: &[PreemptionNotice],
    live_unrated_spans: &[(u64, u64)],
    coverage_class: CoverageClass,
    to_secs: &impl Fn(u64) -> f64,
) -> Vec<ProgramSegment> {
    let (Some(start_pts), Some(end_pts)) = (origin_pts, last_pts) else {
        return Vec::new();
    };
    if pts_delta_90khz(start_pts, end_pts) <= 0 {
        return Vec::new();
    }

    let default_rating = pf
        .xds_ratings
        .iter()
        .find(|r| is_rated_string(&r.rating))
        .map(|r| r.rating.clone());
    let default_xds_title = pf.xds_program_names.first().map(|x| x.name.clone());
    let default_sched_title = priors
        .overlapping_airings(facts, prog_num)
        .first()
        .map(|a| a.title.clone());
    let session_start_utc_s =
        session_broadcast_window_utc_s(facts, Some(priors.primary_context())).map(|(s, _)| s);

    let base_regime = if coverage_class == CoverageClass::Unsupported {
        BroadcastRegime::Uncertain
    } else if !preemptions.is_empty() {
        BroadcastRegime::SchedulePreempted
    } else {
        BroadcastRegime::ProgramActive
    };
    let base_conf = match coverage_class {
        CoverageClass::Full => Confidence::High,
        CoverageClass::Partial => Confidence::Medium,
        CoverageClass::Unsupported => Confidence::Low,
    };

    // Derive each overrun's actual interval [ov_start .. ov_end] so a mid-session overrun
    // does not over-paint earlier programming before the scheduled overrun boundary.
    let overrun_spans: Vec<(u64, u64)> = overruns
        .iter()
        .map(|ov| {
            let ov_start = session_start_utc_s
                .map(|s0| {
                    let offset = (ov.scheduled_start_utc_s - s0) as f64;
                    if offset <= 0.0 {
                        start_pts
                    } else {
                        add_secs_to_pts(start_pts, offset)
                    }
                })
                .unwrap_or(ov.detected_pts_90khz);
            let ov_end = ov.handoff_pts_90khz.unwrap_or(end_pts);
            (ov_start, ov_end)
        })
        .collect();

    // Collect interior cut points strictly within [start_pts, end_pts] BEFORE deduplicating,
    // pinning exact start_pts and end_pts so boundaries can never be clipped.
    let mut interior: Vec<u64> = Vec::new();
    for b in breaks {
        interior.push(b.start_pts_90khz);
        interior.push(b.end_pts_90khz);
    }
    for &(os, oe) in &overrun_spans {
        interior.push(os);
        interior.push(oe);
    }
    for &(ls, le) in live_unrated_spans {
        interior.push(ls);
        interior.push(le);
    }
    interior.retain(|&p| pts_delta_secs(start_pts, p) > 0.05 && pts_delta_secs(p, end_pts) > 0.05);
    interior.sort_by_key(|&p| pts_delta_90khz(start_pts, p));
    interior.dedup_by(|a, b| pts_delta_secs(*b, *a).abs() < 0.05);

    let mut cuts = Vec::with_capacity(interior.len() + 2);
    cuts.push(start_pts);
    cuts.extend(interior);
    cuts.push(end_pts);

    let mut segments = Vec::new();
    for pair in cuts.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        let dur = pts_delta_secs(a, b);
        if dur <= 0.05 {
            continue;
        }
        let mid = add_secs_to_pts(a, dur * 0.5);

        let (regime, conf, obs_rating) = if let Some(br) = breaks.iter().find(|br| {
            pts_delta_90khz(br.start_pts_90khz, mid) >= 0
                && pts_delta_90khz(mid, br.end_pts_90khz) >= 0
        }) {
            (BroadcastRegime::CommercialBreak, br.confidence, None)
        } else if overrun_spans
            .iter()
            .any(|&(os, oe)| pts_delta_90khz(os, mid) >= 0 && pts_delta_90khz(mid, oe) > 0)
        {
            (BroadcastRegime::LiveOverrun, Confidence::High, None)
        } else if live_unrated_spans
            .iter()
            .any(|&(ls, le)| pts_delta_90khz(ls, mid) >= 0 && pts_delta_90khz(mid, le) >= 0)
        {
            (
                BroadcastRegime::ProgramActive,
                Confidence::Medium,
                Some("None".to_string()),
            )
        } else {
            (base_regime, base_conf, default_rating.clone())
        };

        segments.push(ProgramSegment {
            start_pts_90khz: a,
            end_pts_90khz: b,
            start_secs: to_secs(a),
            end_secs: to_secs(b),
            regime,
            confidence: conf,
            observed_xds_rating: obs_rating,
            observed_xds_title: default_xds_title.clone(),
            scheduled_title: default_sched_title.clone(),
        });
    }
    segments
}

#[allow(clippy::too_many_arguments)]
fn resolve_target_airing_window(
    prog_num: u16,
    pf: &ProgramFacts,
    facts: &SessionFacts,
    priors: &SchedulePriors,
    config: &TruthConfig,
    origin_pts: Option<u64>,
    last_pts: Option<u64>,
    breaks: &[BreakSpan],
    overruns: &[OverrunWindow],
    short_xds_drops: &[(u64, u64)],
    caption_cues: &[CaptionCue],
    row_samples: &[RowSample],
    to_secs: &impl Fn(u64) -> f64,
) -> Option<TargetAiringWindow> {
    let (start_pts, end_pts) = (origin_pts?, last_pts?);
    let all_airings = priors.all_overlapping_airings(facts, prog_num);

    let target: &AiringPrior = if let Some(ref wanted) = config.target_title {
        all_airings
            .iter()
            .copied()
            .find(|a| titles_compatible(&a.title, wanted))?
    } else {
        let ext = priors.external_airings(facts, prog_num);
        if ext.len() == 1 {
            ext[0]
        } else {
            return None;
        }
    };

    let session_win = session_broadcast_window_utc_s(facts, Some(priors.primary_context()));
    let session_start_utc_s = session_win.map(|(s, _)| s);

    // Collect INV-306 syndicated handoff cues ("captioned by", 2-10s XDS drops, row jumps
    // >=12 -> <=3, and actual rating-value changes — NOT routine same-rating break exits!).
    let mut handoff_cues: Vec<u64> = Vec::new();
    for &(ds, de) in short_xds_drops {
        let d = pts_delta_secs(ds, de);
        if (2.0..=10.0).contains(&d) {
            handoff_cues.push(de);
        }
    }
    let mut rolling_txt = String::new();
    for c in caption_cues {
        if !c.text.is_empty() {
            rolling_txt.push_str(&c.text);
            if rolling_txt.len() > 120 {
                let drop_n = rolling_txt.len() - 120;
                rolling_txt = rolling_txt.chars().skip(drop_n).collect();
            }
            if rolling_txt.to_ascii_lowercase().contains("captioned by") {
                handoff_cues.push(c.pts_90khz);
                rolling_txt.clear();
            }
        }
    }
    for pair in row_samples.windows(2) {
        let (r0, r1) = (&pair[0], &pair[1]);
        if r0.row >= 12
            && r1.row <= 3
            && (0.0..=10.0).contains(&pts_delta_secs(r0.pts_90khz, r1.pts_90khz))
        {
            handoff_cues.push(r1.pts_90khz);
        }
    }
    let mut last_rated_val: Option<&str> = None;
    for xr in &pf.xds_ratings {
        if is_rated_string(&xr.rating) {
            if let Some(prev) = last_rated_val {
                if !prev.eq_ignore_ascii_case(&xr.rating) {
                    handoff_cues.push(xr.pts_90khz);
                }
            }
            last_rated_val = Some(&xr.rating);
        }
    }

    let snap_near = |approx_pts: u64| -> (u64, bool) {
        if let Some(&best) = handoff_cues
            .iter()
            .filter(|&&p| pts_delta_secs(approx_pts, p).abs() <= 120.0)
            .min_by(|&&a, &&b| {
                pts_delta_secs(approx_pts, a)
                    .abs()
                    .total_cmp(&pts_delta_secs(approx_pts, b).abs())
            })
        {
            (best, true)
        } else {
            (approx_pts, false)
        }
    };

    let matched_overrun = overruns
        .iter()
        .find(|ov| titles_compatible(&ov.scheduled_title, &target.title));

    let (target_start_pts, start_snapped, started_mid_show) =
        if let Some(hp) = matched_overrun.and_then(|o| o.handoff_pts_90khz) {
            (hp, true, false)
        } else if let Some(s0) = session_start_utc_s {
            let offset_s = (target.start_utc_s - s0) as f64;
            if offset_s <= 0.0 {
                (start_pts, false, offset_s < -30.0)
            } else {
                let approx = add_secs_to_pts(start_pts, offset_s);
                let (mut snapped, mut ok) = snap_near(approx);
                if !ok {
                    // If approx falls inside or near the exit of a station-break pod, snap to its exit.
                    if let Some(br) = breaks.iter().find(|b| {
                        pts_delta_secs(b.start_pts_90khz, approx) >= -5.0
                            && pts_delta_secs(approx, b.end_pts_90khz) >= -30.0
                    }) {
                        snapped = br.end_pts_90khz;
                        ok = true;
                    } else if offset_s <= 120.0
                        && !breaks.iter().any(|b| {
                            pts_delta_90khz(start_pts, b.end_pts_90khz) >= 0
                                && pts_delta_90khz(b.start_pts_90khz, approx) >= 0
                        })
                    {
                        // Small pre-roll (< 2m) with zero intervening break or handoff cue:
                        // the target show already started slightly ahead of wall-clock schedule,
                        // so anchor at t = 0 rather than slicing through the opening monologue.
                        snapped = start_pts;
                    }
                }
                let clamped = if pts_delta_90khz(start_pts, snapped) < 0 {
                    start_pts
                } else if pts_delta_90khz(snapped, end_pts) < 0 {
                    end_pts
                } else {
                    snapped
                };
                (clamped, ok, false)
            }
        } else {
            (start_pts, false, false)
        };

    let full_dur_s = f64::from(target.duration_s.max(60));
    let expected_remaining_s = if started_mid_show {
        session_start_utc_s
            .map(|s0| (target.end_utc_s() - s0).max(60) as f64)
            .unwrap_or(full_dur_s)
    } else {
        full_dur_s
    };

    let approx_end_pts = add_secs_to_pts(target_start_pts, expected_remaining_s);
    let (target_end_pts, end_snapped) = if pts_delta_90khz(approx_end_pts, end_pts) <= 0 {
        (end_pts, false)
    } else {
        let (mut snapped, mut ok) = snap_near(approx_end_pts);
        if !ok {
            // If approx_end falls inside (or within ±30s of) the inter-show station-break pod,
            // snap to that break's exact exit (start of the next show) without ever snapping
            // > 30s backward into an in-show finale Act.
            if let Some(br) = breaks.iter().find(|b| {
                pts_delta_secs(b.start_pts_90khz, approx_end_pts) >= -30.0
                    && pts_delta_secs(approx_end_pts, b.end_pts_90khz) >= -30.0
            }) {
                snapped = br.end_pts_90khz;
                ok = true;
            }
        }
        let clamped = if pts_delta_90khz(target_start_pts, snapped) <= 0 {
            approx_end_pts
        } else if pts_delta_90khz(snapped, end_pts) < 0 {
            end_pts
        } else {
            snapped
        };
        (clamped, ok)
    };

    let actual_dur = pts_delta_secs(target_start_pts, target_end_pts).max(0.0);
    let complete = !started_mid_show && actual_dur >= full_dur_s * 0.80;
    let confidence = if matched_overrun.is_some() || (start_snapped && end_snapped) {
        Confidence::High
    } else if start_snapped || end_snapped {
        Confidence::Medium
    } else {
        Confidence::Low
    };

    Some(TargetAiringWindow {
        title: target.title.clone(),
        start_pts_90khz: target_start_pts,
        end_pts_90khz: target_end_pts,
        start_secs: to_secs(target_start_pts),
        end_secs: to_secs(target_end_pts),
        confidence,
        complete,
    })
}
