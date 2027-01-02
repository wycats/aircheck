//! Unified executable canon `Invariant` trait, complete 15-invariant registry
//! (`INV-101..104`, `INV-201..204`, `INV-302..306`, `INV-308`, `INV-309`),
//! `ContextSuspect` guard, and multi-session Active Falsification Queue accumulators.

use std::collections::{BTreeMap, BTreeSet};

use aircheck_corpus::CaptureScope;
use aircheck_wire::{Cea608Mode, pts_delta_secs};
use serde_json::json;

use crate::context::{AiringPrior, SchedulePriors, session_broadcast_window_utc_s};
use crate::facts::{ProgramFacts, SessionFacts};
use crate::profile::{
    AfdMode, Cea708Mode, ClwProfile, ResolvedProfiles, StationProfileSet, XdsAdBusMode,
    compare_profile_drift, has_explicit_none_transition, has_sustained_xds_silence,
    infer_observed_xds_ad_bus, is_program_level_native_42col,
};
use crate::types::{
    AuditOptions, BatchAuditReport, EpistemicTier, InvariantOutcome, QueueProgressItem, RfGate,
    SessionAuditReport, TriageBand, Verdict,
};

/// Clean multi-network commercial `PaintOn -> PopOn` ceiling verified in `PER 0004` / `PER 0005` (`INV-202`).
pub const INV_202_CLEAN_CEILING_SECS: f64 = 4.50;
/// Nominal `PaintOn -> PopOn` reversion-pairing window (`INV-202`); longer spans are Act-end cues.
pub const INV_202_PAIRING_WINDOW_SECS: f64 = 5.50;

/// Uniform predicate contract executed identically over synthetic `proptest` timelines
/// and real archived `aircheck-corpus` sessions.
pub trait Invariant: Send + Sync {
    fn id(&self) -> &'static str;
    fn tier(&self) -> EpistemicTier;
    fn rf_gate(&self) -> RfGate;

    fn evaluate(
        &self,
        facts: &SessionFacts,
        priors: &SchedulePriors,
        profiles: &ResolvedProfiles<'_>,
        options: &AuditOptions,
    ) -> Vec<InvariantOutcome>;
}

/// Checks a session against an invariant's `RfGate`, returning an `UnverifiedRf` reason on failure.
pub fn check_rf_gate(facts: &SessionFacts, gate: RfGate) -> Option<String> {
    if gate.require_complete_session && !facts.session_complete {
        return Some(format!(
            "incomplete or truncated session (truncated={}, end_reason={:?}, packets_seen={})",
            facts.truncated_input, facts.manifest.end_reason, facts.rf.packets_seen
        ));
    }
    if gate.require_zero_gop_overflow && facts.rf.gop_buffer_overflows > 0 {
        return Some(format!(
            "GopBufferOverflow count={} (> 0)",
            facts.rf.gop_buffer_overflows
        ));
    }
    if let Some(max_te) = gate.max_session_te_rate {
        match facts.rf.te_rate() {
            None => return Some("packets_seen == 0; cannot verify TE rate".to_string()),
            Some(rate) if rate > max_te => {
                return Some(format!(
                    "TE rate {:.4}% exceeds clean RF gate {:.2}% ({} / {} pkts)",
                    rate * 100.0,
                    max_te * 100.0,
                    facts.rf.transport_errors,
                    facts.rf.packets_seen
                ));
            }
            Some(_) => {}
        }
    }
    None
}

/// Evaluates RFC 0002's settled `ContextSuspect` positive live-regime contradiction rule.
///
/// Downgrades a failing pre-scheduled (`ExternalEpg` or `PsipOnly`) rating/genre assertion ONLY
/// when the wire exhibits a positive live-regime contradiction (`RollUp` + `XDS = None`/absent,
/// or a mid-session `RollUp -> PopOn` overrun handoff) that is NOT already explained by a
/// scheduled live/news/sports airing covering the start of the capture window. Never fires under
/// `ManualCurated` and never fires when sustained `PopOn` confirms the expected scripted/syndicated regime.
pub fn has_live_overrun_contradiction(
    facts: &SessionFacts,
    pf: &ProgramFacts,
    priors: &SchedulePriors,
    airings: &[&AiringPrior],
) -> bool {
    if !priors.primary_source().is_prescheduled_prior() {
        return false;
    }
    let expected_non_live_rated = airings
        .iter()
        .any(|a| a.is_rated_entertainment() && !a.is_live);
    if !expected_non_live_rated {
        return false;
    }

    // If a scheduled live/news/sports airing in EITHER external EPG or on-wire PSIP already covers
    // the start of this session window (e.g., an hourly capture straddling 45m of scheduled local
    // news + 15m of a game show), initial RollUp and a RollUp -> PopOn handoff are expected.
    let all_airings = priors.all_overlapping_airings(facts, pf.program_number);
    let scheduled_live_at_start = if let Some((win_start, win_end)) =
        session_broadcast_window_utc_s(facts, Some(priors.primary_context()))
    {
        let win_len = (win_end - win_start).max(1);
        airings.iter().chain(all_airings.iter()).any(|a| {
            let is_live_genre = a.is_live || a.is_news_genre() || a.is_sports_genre();
            if !is_live_genre {
                return false;
            }
            let overlap = (a.end_utc_s().min(win_end) - a.start_utc_s.max(win_start)).max(0);
            let covers_start = a.start_utc_s <= win_start + 300 && a.end_utc_s() > win_start + 300;
            covers_start || overlap >= 600 || (overlap * 5 >= win_len)
        })
    } else {
        airings
            .iter()
            .chain(all_airings.iter())
            .any(|a| a.is_live || a.is_news_genre() || a.is_sports_genre())
    };
    if scheduled_live_at_start {
        return false;
    }

    let has_rated_xds = pf
        .xds_ratings
        .iter()
        .any(|r| r.rating != "None" && !r.rating.is_empty())
        || !pf.xds_mpaa_ratings.is_empty();

    // Positive contradiction B: initial RollUp overrun handing off to PopOn mid-session.
    if pf.c608_rollup_to_popon_handoffs > 0 {
        return true;
    }
    // Never downgrade if sustained PopOn confirms the scripted/syndicated regime.
    if pf.has_sustained_popon() {
        return false;
    }
    // Positive contradiction A: sustained RollUp captions (>= 60% over >= 180s) with no rated XDS.
    pf.has_sustained_rollup() && !has_rated_xds
}

fn fmt_opt_secs(val: Option<f64>) -> String {
    match val {
        Some(v) => format!("{v:.2}s"),
        None => "n/a".to_string(),
    }
}

fn fmt_ad_bus(mode: Option<XdsAdBusMode>) -> &'static str {
    match mode {
        Some(XdsAdBusMode::InjectsNone) => "injects_none",
        Some(XdsAdBusMode::SilentVanc) => "silent_vanc",
        Some(XdsAdBusMode::UpstreamAbsent) => "upstream_absent",
        None => "none",
    }
}

fn outcome(
    inv: &dyn Invariant,
    program: Option<u16>,
    verdict: Verdict,
    summary: impl Into<String>,
    evidence: serde_json::Value,
) -> InvariantOutcome {
    InvariantOutcome {
        invariant_id: inv.id().to_string(),
        tier: inv.tier(),
        program,
        verdict,
        summary: summary.into(),
        evidence,
    }
}

/// Returns the complete default 15-invariant canon registry matching `docs/canon/broadcast-signal-invariants.md`.
pub fn default_registry() -> Vec<Box<dyn Invariant>> {
    vec![
        Box::new(Inv101Cea608Framing),
        Box::new(Inv102PmtVsXdsObservation),
        Box::new(Inv103UncaptionedBreakCoverage),
        Box::new(Inv104ClockAndParserIntegrity),
        Box::new(Inv201MgtDiscovery),
        Box::new(Inv202PaintOnPopOn),
        Box::new(Inv203Cea708AndAc3Stability),
        Box::new(Inv204XdsVancSpliceModel),
        Box::new(Inv302SyndicatedXdsPrecision),
        Box::new(Inv303TwoHalfAdArchitecture),
        Box::new(Inv304LiveNewsRollUpBreaks),
        Box::new(Inv305MultiServiceClwFlush),
        Box::new(Inv306BackToBackSyndication),
        Box::new(Inv308AfdLocalInsertToggles),
        Box::new(Inv309VchipSilenceAndSpanishTrack),
    ]
}

// ---------------------------------------------------------------------------
// Tier 1 — Physical, Wire & Regulatory Invariants
// ---------------------------------------------------------------------------

struct Inv101Cea608Framing;
impl Invariant for Inv101Cea608Framing {
    fn id(&self) -> &'static str {
        "INV-101"
    }
    fn tier(&self) -> EpistemicTier {
        EpistemicTier::Tier1
    }
    fn rf_gate(&self) -> RfGate {
        RfGate::PARSER_ONLY
    }
    fn evaluate(
        &self,
        facts: &SessionFacts,
        _: &SchedulePriors,
        _: &ResolvedProfiles<'_>,
        _: &AuditOptions,
    ) -> Vec<InvariantOutcome> {
        let mut out = Vec::new();
        for (&prog, pf) in &facts.programs {
            if pf.c608_frames_total == 0 {
                continue;
            }
            if pf.c608_control_leak_count > 0 {
                out.push(outcome(
                    self,
                    Some(prog),
                    Verdict::Violated,
                    format!(
                        "EIA-608 control byte (<0x20) leaked into decoded text on {} / {} frames",
                        pf.c608_control_leak_count, pf.c608_frames_total
                    ),
                    json!({
                        "leaks": pf.c608_control_leak_count,
                        "frames": pf.c608_frames_total
                    }),
                ));
            } else {
                out.push(outcome(
                    self,
                    Some(prog),
                    Verdict::Pass,
                    format!("0 control leaks across {} EIA-608 frames", pf.c608_frames_total),
                    json!({ "frames": pf.c608_frames_total }),
                ));
            }
        }
        out
    }
}

struct Inv102PmtVsXdsObservation;
impl Invariant for Inv102PmtVsXdsObservation {
    fn id(&self) -> &'static str {
        "INV-102"
    }
    fn tier(&self) -> EpistemicTier {
        EpistemicTier::Tier1
    }
    fn rf_gate(&self) -> RfGate {
        RfGate::OBSERVATIONAL
    }
    fn evaluate(
        &self,
        facts: &SessionFacts,
        priors: &SchedulePriors,
        _: &ResolvedProfiles<'_>,
        _: &AuditOptions,
    ) -> Vec<InvariantOutcome> {
        // Purely observational per RFC 0002: preserves PMT 0x87, full XDS provenance (TV + D/L/S/V
        // sub-ratings, MPAA, NetworkName, CallLetters), and external-vs-PSIP schedule disagreements.
        let disagreements = priors.prior_disagreements(facts);
        let mut out = Vec::new();
        for (&prog, pf) in &facts.programs {
            let pmt_rated = pf.pmt_advisories.iter().any(|a| !a.is_empty());
            let xds_rated = pf
                .xds_ratings
                .iter()
                .any(|r| r.rating != "None" && !r.rating.is_empty())
                || !pf.xds_mpaa_ratings.is_empty();
            let rated_events: Vec<_> = pf
                .xds_ratings
                .iter()
                .filter(|r| r.rating != "None" && !r.rating.is_empty())
                .collect();
            let subrating_shifts = rated_events
                .windows(2)
                .filter(|w| {
                    (
                        w[0].suggestive_dialogue,
                        w[0].coarse_language,
                        w[0].sexual_content,
                        w[0].violence,
                    ) != (
                        w[1].suggestive_dialogue,
                        w[1].coarse_language,
                        w[1].sexual_content,
                        w[1].violence,
                    )
                })
                .count();
            let airings = priors.overlapping_airings(facts, prog);
            let overrun = has_live_overrun_contradiction(facts, pf, priors, &airings);
            let prog_disagreements: Vec<_> = disagreements
                .iter()
                .filter(|d| d.program == prog)
                .collect();
            out.push(outcome(
                self,
                Some(prog),
                Verdict::Pass,
                format!(
                    "observational: pmt_rated={pmt_rated}, xds_rated={xds_rated}, subrating_shifts={subrating_shifts}, prior_disagreements={}, live_overrun_signal={overrun}",
                    prog_disagreements.len()
                ),
                json!({
                    "pmt_rated": pmt_rated,
                    "xds_rated": xds_rated,
                    "xds_rating_transitions": pf.xds_ratings.len(),
                    "xds_subrating_shifts": subrating_shifts,
                    "xds_program_names": &pf.xds_program_names,
                    "xds_mpaa_ratings": &pf.xds_mpaa_ratings,
                    "xds_network_names": &pf.xds_network_names,
                    "xds_call_letters": &pf.xds_call_letters,
                    "xds_raw_other_count": pf.xds_raw_other_count,
                    "prior_disagreements": prog_disagreements,
                    "live_overrun_signal": overrun
                }),
            ));
        }
        out
    }
}

struct Inv103UncaptionedBreakCoverage;
impl Invariant for Inv103UncaptionedBreakCoverage {
    fn id(&self) -> &'static str {
        "INV-103"
    }
    fn tier(&self) -> EpistemicTier {
        EpistemicTier::Tier1
    }
    fn rf_gate(&self) -> RfGate {
        RfGate::OBSERVATIONAL
    }
    fn evaluate(
        &self,
        facts: &SessionFacts,
        _: &SchedulePriors,
        _: &ResolvedProfiles<'_>,
        _: &AuditOptions,
    ) -> Vec<InvariantOutcome> {
        let mut out = Vec::new();
        for (&prog, pf) in &facts.programs {
            let uncaptioned_afd = pf
                .afd_toggle_spans
                .iter()
                .filter(|s| !s.had_captions_inside)
                .count();
            out.push(outcome(
                self,
                Some(prog),
                Verdict::Pass,
                format!(
                    "observational: xds_none_transitions={}, uncaptioned_afd_spans={}, multi_clw_bursts={}, clw_wipe_trains={}, scte35_events={}",
                    pf.xds_ratings.iter().filter(|r| r.rating == "None").count(),
                    uncaptioned_afd,
                    pf.multi_service_clw_bursts.len(),
                    pf.clw_wipe_trains.len(),
                    pf.scte35_events.len()
                ),
                json!({
                    "xds_none_count": pf.xds_ratings.iter().filter(|r| r.rating == "None").count(),
                    "uncaptioned_afd_spans": uncaptioned_afd,
                    "multi_clw_bursts": pf.multi_service_clw_bursts.len(),
                    "clw_wipe_trains": &pf.clw_wipe_trains,
                    "scte35_events": &pf.scte35_events,
                    "c608_cc2_frames": pf.c608_cc2_frames,
                    "c608_text_mode_frames": pf.c608_text_mode_frames
                }),
            ));
        }
        out
    }
}

struct Inv104ClockAndParserIntegrity;
impl Invariant for Inv104ClockAndParserIntegrity {
    fn id(&self) -> &'static str {
        "INV-104"
    }
    fn tier(&self) -> EpistemicTier {
        EpistemicTier::Tier1
    }
    fn rf_gate(&self) -> RfGate {
        RfGate::PARSER_ONLY
    }
    fn evaluate(
        &self,
        facts: &SessionFacts,
        _: &SchedulePriors,
        _: &ResolvedProfiles<'_>,
        options: &AuditOptions,
    ) -> Vec<InvariantOutcome> {
        let skew = facts.psip.median_stt_skew_ms();
        let tuner_rf = (facts.rf.tuner.samples > 0).then_some(&facts.rf.tuner);
        if facts.rf.gop_buffer_overflows > 0 {
            let verdict = if options.allow_legacy_gop_overflow {
                Verdict::UnverifiedRf
            } else {
                Verdict::Violated
            };
            return vec![outcome(
                self,
                None,
                verdict,
                format!(
                    "GopBufferOverflow={} on session (anchor-interval builds must emit 0)",
                    facts.rf.gop_buffer_overflows
                ),
                json!({
                    "gop_buffer_overflows": facts.rf.gop_buffer_overflows,
                    "stt_skew_ms_median": skew,
                    "tuner_rf": tuner_rf,
                    "legacy_allowed": options.allow_legacy_gop_overflow
                }),
            )];
        }
        let skew_str = skew
            .map(|ms| format!("{ms} ms"))
            .unwrap_or_else(|| "n/a".to_string());
        vec![outcome(
            self,
            None,
            Verdict::Pass,
            format!(
                "0 GopBufferOverflow; median STT skew {skew_str} ({} samples)",
                facts.psip.stt_skews_ms.len()
            ),
            json!({
                "gop_buffer_overflows": 0,
                "stt_skew_ms_median": skew,
                "stt_samples": facts.psip.stt_skews_ms.len(),
                "tuner_rf": tuner_rf
            }),
        )]
    }
}

// ---------------------------------------------------------------------------
// Tier 2 — Multi-Network Industry Conventions
// ---------------------------------------------------------------------------

struct Inv201MgtDiscovery;
impl Invariant for Inv201MgtDiscovery {
    fn id(&self) -> &'static str {
        "INV-201"
    }
    fn tier(&self) -> EpistemicTier {
        EpistemicTier::Tier2
    }
    fn rf_gate(&self) -> RfGate {
        RfGate::CLEAN_RF
    }
    fn evaluate(
        &self,
        facts: &SessionFacts,
        _: &SchedulePriors,
        _: &ResolvedProfiles<'_>,
        _: &AuditOptions,
    ) -> Vec<InvariantOutcome> {
        if facts.manifest.capture_scope == CaptureScope::SingleProgram {
            return vec![outcome(
                self,
                None,
                Verdict::Inapplicable,
                "single-program capture omits PID 0x1FFB PSIP MGT/EIT/ETT",
                json!({ "capture_scope": "single_program" }),
            )];
        }
        if let Some(reason) = check_rf_gate(facts, self.rf_gate()) {
            return vec![outcome(self, None, Verdict::UnverifiedRf, reason, json!({}))];
        }
        let media_s = facts.max_media_duration_secs().unwrap_or(0.0);
        if media_s < 30.0 {
            return vec![outcome(
                self,
                None,
                Verdict::Inapplicable,
                format!("capture duration {media_s:.1}s < 30s ETT carousel dwell floor"),
                json!({ "media_duration_secs": media_s }),
            )];
        }
        let mgt_declared_ett = !facts.psip.mgt_ett_pids.is_empty();
        let verdict = if mgt_declared_ett && facts.psip.ett_count == 0 {
            Verdict::Violated
        } else {
            Verdict::Pass
        };
        vec![outcome(
            self,
            None,
            verdict,
            format!(
                "MGT declared {} EIT / {} ETT PIDs; observed {} EIT / {} ETT events",
                facts.psip.mgt_eit_pids.len(),
                facts.psip.mgt_ett_pids.len(),
                facts.psip.eit_count,
                facts.psip.ett_count
            ),
            json!({
                "mgt_eit_pids": facts.psip.mgt_eit_pids.len(),
                "mgt_ett_pids": facts.psip.mgt_ett_pids.len(),
                "eit_count": facts.psip.eit_count,
                "ett_count": facts.psip.ett_count
            }),
        )]
    }
}

struct Inv202PaintOnPopOn;
impl Invariant for Inv202PaintOnPopOn {
    fn id(&self) -> &'static str {
        "INV-202"
    }
    fn tier(&self) -> EpistemicTier {
        EpistemicTier::Tier2
    }
    fn rf_gate(&self) -> RfGate {
        RfGate::CLEAN_RF
    }
    fn evaluate(
        &self,
        facts: &SessionFacts,
        _: &SchedulePriors,
        _: &ResolvedProfiles<'_>,
        _: &AuditOptions,
    ) -> Vec<InvariantOutcome> {
        if let Some(reason) = check_rf_gate(facts, self.rf_gate()) {
            return vec![outcome(self, None, Verdict::UnverifiedRf, reason, json!({}))];
        }
        let mut out = Vec::new();
        for (&prog, pf) in &facts.programs {
            if pf.is_continuous_painton_stream() {
                out.push(outcome(
                    self,
                    Some(prog),
                    Verdict::Inapplicable,
                    "continuous-PaintOn stream excluded per FALSIFIED-002 / INV-202",
                    json!({ "painton_frames": pf.c608_painton_frames }),
                ));
                continue;
            }
            if pf.painton_pulses.is_empty() {
                out.push(outcome(
                    self,
                    Some(prog),
                    Verdict::Inapplicable,
                    "0 EIA-608 CC1 PaintOn pulses observed",
                    json!({ "total_painton": 0 }),
                ));
                continue;
            }

            let mut clean_revs = Vec::new();
            let mut clean_violations = Vec::new();
            let mut rf_hit_outliers = Vec::new();
            let mut sync_dots = 0usize;
            let mut non_reverting_act_ends = 0usize;
            let mut non_popon_transitions = 0usize;

            for pulse in &pf.painton_pulses {
                if pulse.is_sync_dot_wake {
                    sync_dots += 1;
                    continue;
                }
                match pulse.next_mode {
                    None => {
                        non_reverting_act_ends += 1;
                        continue;
                    }
                    Some(Cea608Mode::RollUp(_) | Cea608Mode::PaintOn) => {
                        non_popon_transitions += 1;
                        continue;
                    }
                    Some(Cea608Mode::PopOn) => {}
                }
                match pulse.reversion_secs {
                    None => non_reverting_act_ends += 1,
                    Some(rev) if rev < 0.0 => {
                        // Negative PTS delta (edit/splice inversion): do not misclassify as >4.50s violation.
                        non_popon_transitions += 1;
                    }
                    Some(rev) if rev > INV_202_PAIRING_WINDOW_SECS => {
                        if !pulse.is_locally_clean() {
                            rf_hit_outliers.push((pulse.start_rel_secs, rev, pulse.local_video_te, pulse.local_video_cg));
                        } else {
                            non_reverting_act_ends += 1;
                        }
                    }
                    Some(rev) => {
                        // Inside [0.0, INV_202_PAIRING_WINDOW_SECS] (<= 5.50s): enforce 4.50s clean ceiling.
                        if pulse.is_locally_clean() {
                            clean_revs.push(rev);
                            if rev > INV_202_CLEAN_CEILING_SECS {
                                clean_violations.push((pulse.start_rel_secs, rev, pulse.sample_text.clone()));
                            }
                        } else if rev > INV_202_CLEAN_CEILING_SECS {
                            rf_hit_outliers.push((pulse.start_rel_secs, rev, pulse.local_video_te, pulse.local_video_cg));
                        }
                    }
                }
            }

            clean_revs.sort_by(|a, b| a.total_cmp(b));
            let min_rev = clean_revs.first().copied();
            let med_rev = if clean_revs.is_empty() {
                None
            } else {
                Some(clean_revs[clean_revs.len() / 2])
            };
            let max_rev = clean_revs.last().copied();

            let (verdict, summary) = if !clean_violations.is_empty() {
                (
                    Verdict::Violated,
                    format!(
                        "{} clean (0-TE) PaintOn->PopOn pulse(s) exceeded {:.2}s ceiling (max {:.2}s)",
                        clean_violations.len(),
                        INV_202_CLEAN_CEILING_SECS,
                        max_rev.unwrap_or(0.0)
                    ),
                )
            } else if !rf_hit_outliers.is_empty() && clean_revs.is_empty() {
                (
                    Verdict::UnverifiedRf,
                    format!(
                        "{} PaintOn outlier(s) coincided with local video-PID TE/CG bursts",
                        rf_hit_outliers.len()
                    ),
                )
            } else {
                (
                    Verdict::Pass,
                    format!(
                        "{} clean PaintOn->PopOn pulses within {:.2}s ceiling (min={}, med={}, max={}; sync_dots={}, rf_outliers={}, act_ends={})",
                        clean_revs.len(),
                        INV_202_CLEAN_CEILING_SECS,
                        fmt_opt_secs(min_rev),
                        fmt_opt_secs(med_rev),
                        fmt_opt_secs(max_rev),
                        sync_dots,
                        rf_hit_outliers.len(),
                        non_reverting_act_ends
                    ),
                )
            };

            out.push(outcome(
                self,
                Some(prog),
                verdict,
                summary,
                json!({
                    "total_painton": pf.painton_pulses.len(),
                    "clean_paired_count": clean_revs.len(),
                    "clean_min_secs": min_rev,
                    "clean_med_secs": med_rev,
                    "clean_max_secs": max_rev,
                    "sync_dot_wakes": sync_dots,
                    "non_reverting_act_ends": non_reverting_act_ends,
                    "non_popon_transitions": non_popon_transitions,
                    "rf_hit_outliers": rf_hit_outliers,
                    "clean_violations": clean_violations,
                    "rollup2_mid_popon": pf.rollup2_mid_popon_count
                }),
            ));
        }
        out
    }
}

struct Inv203Cea708AndAc3Stability;
impl Invariant for Inv203Cea708AndAc3Stability {
    fn id(&self) -> &'static str {
        "INV-203"
    }
    fn tier(&self) -> EpistemicTier {
        EpistemicTier::Tier2
    }
    fn rf_gate(&self) -> RfGate {
        RfGate::CLEAN_RF
    }
    fn evaluate(
        &self,
        facts: &SessionFacts,
        _: &SchedulePriors,
        profiles: &ResolvedProfiles<'_>,
        _: &AuditOptions,
    ) -> Vec<InvariantOutcome> {
        if let Some(reason) = check_rf_gate(facts, self.rf_gate()) {
            return vec![outcome(self, None, Verdict::UnverifiedRf, reason, json!({}))];
        }
        let mut out = Vec::new();
        for (&prog, pf) in &facts.programs {
            let pp = profiles.program(prog);
            let baseline_expects_native = pp
                .and_then(|p| p.cea708_profile.as_ref())
                .is_some_and(|c| c.mode == Cea708Mode::Native42col);

            let dw32 = *pf.cea708_dw_cols.get(&32).unwrap_or(&0);
            let non_32_dw = pf.cea708_dw_total.saturating_sub(dw32);
            let non_32_ratio = if pf.cea708_dw_total == 0 {
                0.0
            } else {
                non_32_dw as f64 / pf.cea708_dw_total as f64
            };
            let program_level_non32 =
                is_program_level_native_42col(pf) || (non_32_dw >= 3 && non_32_ratio >= 0.05);
            let commercial_shrink_wrapped_dw = if non_32_dw > 0 && !program_level_non32 {
                non_32_dw
            } else {
                0
            };

            let mut anomaly_reasons = Vec::new();
            if program_level_non32 && !baseline_expects_native {
                anomaly_reasons.push(format!(
                    "program-level non-32-col CEA-708 DefineWindow sighted ({non_32_dw}/{} windows; col_histogram={:?}, rel_pos={}, v99={})",
                    pf.cea708_dw_total,
                    pf.cea708_dw_cols,
                    pf.cea708_dw_relative_count,
                    pf.cea708_dw_anchor_v_99_count
                ));
            }
            if pf.cea708_reset_count > 0 {
                anomaly_reasons.push(format!(
                    "CEA-708 Reset (0x8F) observed {} time(s)",
                    pf.cea708_reset_count
                ));
            }
            if pf.ac3_post_lock_changes > 0 {
                anomaly_reasons.push(format!(
                    "{} post-lock AC-3 structural header shift(s)",
                    pf.ac3_post_lock_changes
                ));
            }

            let verdict = if anomaly_reasons.is_empty() {
                Verdict::Pass
            } else {
                Verdict::Violated
            };
            let summary = if anomaly_reasons.is_empty() {
                if commercial_shrink_wrapped_dw > 0 {
                    format!(
                        "708 DW32={dw32}/{} (commercial_shrink_wrapped={commercial_shrink_wrapped_dw}), Reset=0, post-lock AC-3 shifts=0",
                        pf.cea708_dw_total
                    )
                } else {
                    format!(
                        "708 DW32={dw32}/{}, Reset=0, post-lock AC-3 shifts=0",
                        pf.cea708_dw_total
                    )
                }
            } else {
                anomaly_reasons.join("; ")
            };

            let extended_services: Vec<u8> = pf.cea708_extended_services.keys().copied().collect();

            out.push(outcome(
                self,
                Some(prog),
                verdict,
                summary,
                json!({
                    "dw_total": pf.cea708_dw_total,
                    "dw_col_histogram": pf.cea708_dw_cols,
                    "commercial_shrink_wrapped_dw": commercial_shrink_wrapped_dw,
                    "dw_relative_count": pf.cea708_dw_relative_count,
                    "dw_anchor_v_99_count": pf.cea708_dw_anchor_v_99_count,
                    "cea708_reset_count": pf.cea708_reset_count,
                    "extended_services": extended_services,
                    "extended_service_blocks": &pf.cea708_extended_services,
                    "ac3_post_lock_changes": pf.ac3_post_lock_changes,
                    "ac3_tracks": pf.ac3_initial_by_pid.iter().map(|(pid, h)| json!({
                        "pid": format!("0x{pid:04x}"),
                        "pmt_lang": pf.audio_lang_by_pid.get(pid),
                        "layout": h.layout,
                        "bitrate_kbps": h.bitrate_kbps,
                        "dialnorm": h.dialnorm,
                        "bsmod": h.bsmod,
                        "bsmod_label": h.bsmod_label()
                    })).collect::<Vec<_>>()
                }),
            ));
        }
        out
    }
}

struct Inv204XdsVancSpliceModel;
impl Invariant for Inv204XdsVancSpliceModel {
    fn id(&self) -> &'static str {
        "INV-204"
    }
    fn tier(&self) -> EpistemicTier {
        EpistemicTier::Tier2
    }
    fn rf_gate(&self) -> RfGate {
        RfGate::CLEAN_RF
    }
    fn evaluate(
        &self,
        facts: &SessionFacts,
        priors: &SchedulePriors,
        profiles: &ResolvedProfiles<'_>,
        _: &AuditOptions,
    ) -> Vec<InvariantOutcome> {
        if let Some(reason) = check_rf_gate(facts, self.rf_gate()) {
            return vec![outcome(self, None, Verdict::UnverifiedRf, reason, json!({}))];
        }
        let mut out = Vec::new();
        for (&prog, pf) in &facts.programs {
            let airings = priors.overlapping_airings(facts, prog);
            let rated_prior = airings.iter().any(|a| a.is_rated_entertainment());
            let observed = infer_observed_xds_ad_bus(pf);
            let expected_bus = profiles.program(prog).and_then(|p| p.xds_ad_bus);

            if !rated_prior
                && pf.xds_ratings.is_empty()
                && pf.xds_mpaa_ratings.is_empty()
                && pf.xds_silences.is_empty()
                && pf.xds_resumes.is_empty()
            {
                out.push(outcome(
                    self,
                    Some(prog),
                    Verdict::Inapplicable,
                    "no rated airing prior or XDS rating traffic observed",
                    json!({ "observed_ad_bus": observed }),
                ));
                continue;
            }

            // Check for live-overrun contradiction when a rated non-live prior expected XDS on active ad-bus stations.
            let expected_xds_present = matches!(
                expected_bus,
                Some(XdsAdBusMode::InjectsNone | XdsAdBusMode::SilentVanc)
            );
            let has_rated_xds = pf
                .xds_ratings
                .iter()
                .any(|r| r.rating != "None" && !r.rating.is_empty())
                || !pf.xds_mpaa_ratings.is_empty();

            if expected_xds_present && rated_prior && !has_rated_xds {
                if has_live_overrun_contradiction(facts, pf, priors, &airings) {
                    out.push(outcome(
                        self,
                        Some(prog),
                        Verdict::ContextSuspect,
                        format!(
                            "{:?} prior expected rated show, but wire carried RollUp ({:.0}%) with 0 rated XDS (likely live overrun)",
                            priors.primary_source(),
                            pf.rollup_ratio() * 100.0
                        ),
                        json!({
                            "guide_source": priors.primary_source(),
                            "expected_ad_bus": expected_bus,
                            "observed_ad_bus": observed,
                            "rollup_ratio": pf.rollup_ratio(),
                            "xds_ratings": pf.xds_ratings.len()
                        }),
                    ));
                    continue;
                }
            }

            // Behavioral inconsistency inside a single session: mixing explicit rated<->None local
            // avail injection AND sustained break-level V-Chip silence. Unrated tapes carrying only
            // `XDS = None` in acts that cut to XDS-free commercials (`SilentVanc`) pass cleanly.
            let has_explicit_none = has_explicit_none_transition(pf);
            let has_sustained_silence = has_sustained_xds_silence(pf);
            let verdict = if has_explicit_none && has_sustained_silence {
                Verdict::Violated
            } else {
                Verdict::Pass
            };
            let exp_str = expected_bus
                .map(|m| fmt_ad_bus(Some(m)))
                .unwrap_or("unprofiled");
            out.push(outcome(
                self,
                Some(prog),
                verdict,
                format!(
                    "XDS ad-bus observed={} (expected={exp_str}, valid_ratings={}, silences={}, resumes={}, invalid_near_rf={}/{})",
                    fmt_ad_bus(observed),
                    pf.xds_ratings.len(),
                    pf.xds_silences.len(),
                    pf.xds_resumes.len(),
                    pf.xds_invalid_near_rf_burst,
                    pf.xds_invalid_total
                ),
                json!({
                    "observed_ad_bus": observed,
                    "expected_ad_bus": expected_bus,
                    "xds_ratings": pf.xds_ratings.len(),
                    "xds_mpaa_ratings": pf.xds_mpaa_ratings.len(),
                    "xds_silences": pf.xds_silences.len(),
                    "xds_resumes": pf.xds_resumes.len(),
                    "xds_invalid_total": pf.xds_invalid_total,
                    "xds_invalid_near_rf_burst": pf.xds_invalid_near_rf_burst
                }),
            ));
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Tier-2 Candidates & Tier 3 — Station-Specific / Genre-Scoped Invariants
// ---------------------------------------------------------------------------

struct Inv302SyndicatedXdsPrecision;
impl Invariant for Inv302SyndicatedXdsPrecision {
    fn id(&self) -> &'static str {
        "INV-302"
    }
    fn tier(&self) -> EpistemicTier {
        EpistemicTier::Tier3
    }
    fn rf_gate(&self) -> RfGate {
        RfGate::CLEAN_RF
    }
    fn evaluate(
        &self,
        facts: &SessionFacts,
        priors: &SchedulePriors,
        profiles: &ResolvedProfiles<'_>,
        _: &AuditOptions,
    ) -> Vec<InvariantOutcome> {
        if let Some(reason) = check_rf_gate(facts, self.rf_gate()) {
            return vec![outcome(self, None, Verdict::UnverifiedRf, reason, json!({}))];
        }
        let mut out = Vec::new();
        for (&prog, pf) in &facts.programs {
            let airings = priors.overlapping_airings(facts, prog);
            let is_synd = airings.iter().any(|a| a.is_syndicated_game_or_quiz())
                || pf.xds_ratings.iter().any(|r| r.rating == "TV-G");
            let is_injects_none = profiles
                .program(prog)
                .and_then(|p| p.xds_ad_bus)
                .is_none_or(|a| a == XdsAdBusMode::InjectsNone);

            if !is_synd || !is_injects_none {
                continue;
            }
            if has_live_overrun_contradiction(facts, pf, priors, &airings) {
                out.push(outcome(
                    self,
                    Some(prog),
                    Verdict::ContextSuspect,
                    format!(
                        "{:?} prior expected TV-G syndicated show, but wire carried RollUp ({:.0}%) + XDS=None (likely live overrun)",
                        priors.primary_source(),
                        pf.rollup_ratio() * 100.0
                    ),
                    json!({
                        "rollup_ratio": pf.rollup_ratio(),
                        "rollup_span_secs": pf.c608_rollup_span_secs,
                        "handoffs": pf.c608_rollup_to_popon_handoffs
                    }),
                ));
                continue;
            }

            // Detect < 1.0s XDS None micro-blinks using exact signed 33-bit PTS deltas.
            let mut micro_blinks = 0usize;
            let mut corroborated = 0usize;
            for w in pf.xds_ratings.windows(2) {
                if w[0].rating == "None" && w[1].rating != "None" {
                    let dt = pts_delta_secs(w[0].pts_90khz, w[1].pts_90khz);
                    if (0.0..1.0).contains(&dt) {
                        micro_blinks += 1;
                        let near_clw = pf
                            .multi_service_clw_bursts
                            .iter()
                            .any(|b| pts_delta_secs(w[0].pts_90khz, b.pts_90khz).abs() <= 1.0);
                        let near_paint = pf.painton_pulses.iter().any(|p| {
                            let dp = pts_delta_secs(w[0].pts_90khz, p.start_pts_90khz);
                            (0.0..=30.0).contains(&dp)
                        });
                        if near_clw || near_paint {
                            corroborated += 1;
                        }
                    }
                }
            }
            out.push(outcome(
                self,
                Some(prog),
                Verdict::Pass,
                format!(
                    "syndicated XDS transitions={}, <1s micro_blinks={micro_blinks} (corroborated={corroborated})",
                    pf.xds_ratings.len()
                ),
                json!({
                    "xds_transitions": pf.xds_ratings.len(),
                    "micro_blinks": micro_blinks,
                    "corroborated_micro_blinks": corroborated
                }),
            ));
        }
        out
    }
}

struct Inv303TwoHalfAdArchitecture;
impl Invariant for Inv303TwoHalfAdArchitecture {
    fn id(&self) -> &'static str {
        "INV-303"
    }
    fn tier(&self) -> EpistemicTier {
        EpistemicTier::Tier2Candidate
    }
    fn rf_gate(&self) -> RfGate {
        RfGate::CLEAN_RF
    }
    fn evaluate(
        &self,
        facts: &SessionFacts,
        priors: &SchedulePriors,
        profiles: &ResolvedProfiles<'_>,
        _: &AuditOptions,
    ) -> Vec<InvariantOutcome> {
        if let Some(reason) = check_rf_gate(facts, self.rf_gate()) {
            return vec![outcome(self, None, Verdict::UnverifiedRf, reason, json!({}))];
        }
        let mut out = Vec::new();
        for (&prog, pf) in &facts.programs {
            let obs_bus = infer_observed_xds_ad_bus(pf);
            let exp_bus = profiles.program(prog).and_then(|p| p.xds_ad_bus);
            let is_injects_none =
                exp_bus == Some(XdsAdBusMode::InjectsNone) || obs_bus == Some(XdsAdBusMode::InjectsNone);
            if !is_injects_none {
                continue;
            }
            let mut local_avails = 0usize;
            let mut linked_to_national_pod = 0usize;
            let mut unrated_long_spans_gt_300s = Vec::new();
            for i in 0..pf.xds_ratings.len().saturating_sub(1) {
                let (w0, w1) = (&pf.xds_ratings[i], &pf.xds_ratings[i + 1]);
                if w0.rating != "None" && w1.rating == "None" {
                    // Check span in [15s, 300s] using exact 33-bit PTS (never fabricate duration at EOF;
                    // >300s unrated live segments such as countdowns are preserved separately).
                    let next_rated = pf.xds_ratings[i + 2..]
                        .iter()
                        .find(|r| r.rating != "None");
                    let dur = next_rated
                        .map(|nr| pts_delta_secs(w1.pts_90khz, nr.pts_90khz))
                        .or_else(|| {
                            pf.last_pts_90khz
                                .map(|end| pts_delta_secs(w1.pts_90khz, end))
                        })
                        .unwrap_or(0.0);
                    if (15.0..=300.0).contains(&dur) {
                        local_avails += 1;
                        let has_prev_pod = pf.painton_pulses.iter().any(|p| {
                            let lookback = pts_delta_secs(p.start_pts_90khz, w1.pts_90khz);
                            (0.0..=180.0).contains(&lookback)
                        });
                        if has_prev_pod {
                            linked_to_national_pod += 1;
                        }
                    } else if dur > 300.0 {
                        unrated_long_spans_gt_300s.push((w1.rel_secs, dur));
                    }
                }
            }
            let traffic_slates: Vec<&str> = pf
                .xds_program_names
                .iter()
                .map(|p| p.name.as_str())
                .filter(|n| !n.is_empty())
                .collect();
            let airings = priors.overlapping_airings(facts, prog);
            let genres: Vec<String> = airings.iter().map(|a| a.primary_genre_key()).collect();
            out.push(outcome(
                self,
                Some(prog),
                Verdict::Pass,
                format!(
                    "InjectsNone local_avails={local_avails} (linked_to_180s_national_pod={linked_to_national_pod}), long_unrated_spans_gt_300s={}, program_name_slates={}",
                    unrated_long_spans_gt_300s.len(),
                    traffic_slates.len()
                ),
                json!({
                    "local_avails": local_avails,
                    "linked_to_national_pod": linked_to_national_pod,
                    "unrated_long_spans_gt_300s": unrated_long_spans_gt_300s,
                    "program_name_slates": traffic_slates.len(),
                    "genres": genres
                }),
            ));
        }
        out
    }
}

struct Inv304LiveNewsRollUpBreaks;
impl Invariant for Inv304LiveNewsRollUpBreaks {
    fn id(&self) -> &'static str {
        "INV-304"
    }
    fn tier(&self) -> EpistemicTier {
        EpistemicTier::Tier2Candidate
    }
    fn rf_gate(&self) -> RfGate {
        RfGate::CLEAN_RF
    }
    fn evaluate(
        &self,
        facts: &SessionFacts,
        priors: &SchedulePriors,
        _: &ResolvedProfiles<'_>,
        _: &AuditOptions,
    ) -> Vec<InvariantOutcome> {
        if let Some(reason) = check_rf_gate(facts, self.rf_gate()) {
            return vec![outcome(self, None, Verdict::UnverifiedRf, reason, json!({}))];
        }
        let mut out = Vec::new();
        for (&prog, pf) in &facts.programs {
            let airings = priors.overlapping_airings(facts, prog);
            let news_prior = airings.iter().any(|a| a.is_news_genre());
            if !news_prior && !pf.has_sustained_rollup() {
                continue;
            }
            // Group RollUp exits >= 10s as caught commercial break blocks; any sustained >300s
            // non-RollUp span (whether PopOn or PaintOn-headed syndicated show) is a genre transition.
            let mut caught_breaks = 0usize;
            let mut genre_transitions = 0usize;
            let mut last_break_end_pts: Option<u64> = None;
            for ex in &pf.rollup_exits {
                if ex.sustained_non_rollup_secs > 300.0 {
                    genre_transitions += 1;
                } else if ex.sustained_non_rollup_secs >= 10.0 {
                    // Merge RollUp(2) mid-pod splits within 35s of previous block end using exact PTS.
                    let is_new_break = match last_break_end_pts {
                        Some(prev_end) => pts_delta_secs(prev_end, ex.pts_90khz) > 35.0,
                        None => true,
                    };
                    if is_new_break {
                        caught_breaks += 1;
                    }
                    let end_ticks = (ex.sustained_non_rollup_secs * 90_000.0).round() as u64;
                    last_break_end_pts =
                        Some(ex.pts_90khz.wrapping_add(end_ticks) & ((1u64 << 33) - 1));
                }
            }
            out.push(outcome(
                self,
                Some(prog),
                Verdict::Pass,
                format!(
                    "live-news RollUp->(PopOn|PaintOn): caught_breaks={caught_breaks}, raw_exits={}, genre_transitions={genre_transitions}",
                    pf.rollup_exits.len()
                ),
                json!({
                    "caught_breaks": caught_breaks,
                    "raw_exits": pf.rollup_exits.len(),
                    "genre_transitions": genre_transitions,
                    "news_prior": news_prior
                }),
            ));
        }
        out
    }
}

struct Inv305MultiServiceClwFlush;
impl Invariant for Inv305MultiServiceClwFlush {
    fn id(&self) -> &'static str {
        "INV-305"
    }
    fn tier(&self) -> EpistemicTier {
        EpistemicTier::Tier3
    }
    fn rf_gate(&self) -> RfGate {
        RfGate::CLEAN_RF
    }
    fn evaluate(
        &self,
        facts: &SessionFacts,
        _: &SchedulePriors,
        profiles: &ResolvedProfiles<'_>,
        _: &AuditOptions,
    ) -> Vec<InvariantOutcome> {
        if let Some(reason) = check_rf_gate(facts, self.rf_gate()) {
            return vec![outcome(self, None, Verdict::UnverifiedRf, reason, json!({}))];
        }
        let mut out = Vec::new();
        for (&prog, pf) in &facts.programs {
            let expects_multi = profiles
                .program(prog)
                .and_then(|p| p.clw_profile)
                == Some(ClwProfile::MultiServiceSpliceFlush);
            if !expects_multi
                && pf.multi_service_clw_bursts.is_empty()
                && pf.clw_wipe_trains.is_empty()
            {
                continue;
            }
            // On profiled MultiServiceSpliceFlush stations carrying XDS ratings, classify every
            // isolated burst outside `±5.0s` of XDS edges into its physical origin:
            //   1. `live_rollup_clear_bursts`: live `RollUp` caption clear (e.g., live music/specials)
            //   2. `barter_pod_entry_bursts`: national/syndicator barter commercial pod entry while
            //      `XDS` stays rated (corroborated by a following `PaintOn` commercial within 20s or
            //      an `XDS -> None` local avail at a 30s pod multiple `30..180s ± 2.5s`)
            //   3. `mid_act_false_positives`: unexplained bursts inside rated scripted acts.
            let mut mid_act_bursts = Vec::new();
            let mut barter_pod_entry_bursts = Vec::new();
            let mut live_rollup_clear_bursts = Vec::new();
            if !pf.xds_ratings.is_empty() {
                for b in &pf.multi_service_clw_bursts {
                    let active_rating = pf
                        .xds_ratings
                        .iter()
                        .rev()
                        .find(|xr| pts_delta_secs(xr.pts_90khz, b.pts_90khz) >= 0.0)
                        .map(|xr| xr.rating.as_str());
                    let near_xds_edge = pf
                        .xds_ratings
                        .iter()
                        .any(|xr| pts_delta_secs(xr.pts_90khz, b.pts_90khz).abs() <= 5.0);
                    if active_rating.is_some_and(|r| r != "None" && !r.is_empty()) && !near_xds_edge
                    {
                        if b.in_rollup_mode {
                            live_rollup_clear_bursts.push(b.rel_secs);
                        } else {
                            let near_painton = pf.painton_pulses.iter().any(|p| {
                                !p.is_sync_dot_wake
                                    && (-1.0..=20.0)
                                        .contains(&pts_delta_secs(b.pts_90khz, p.start_pts_90khz))
                            });
                            let precedes_local_avail_multiple = pf.xds_ratings.iter().any(|xr| {
                                if xr.rating != "None" {
                                    return false;
                                }
                                let dt = pts_delta_secs(b.pts_90khz, xr.pts_90khz);
                                if !(27.5..=182.5).contains(&dt) {
                                    return false;
                                }
                                let rem = dt % 30.0;
                                rem <= 2.5 || (30.0 - rem) <= 2.5
                            });
                            if near_painton || precedes_local_avail_multiple {
                                barter_pod_entry_bursts.push(b.rel_secs);
                            } else {
                                mid_act_bursts.push(b.rel_secs);
                            }
                        }
                    }
                }
            }

            let verdict = if expects_multi && !mid_act_bursts.is_empty() {
                Verdict::Violated
            } else {
                Verdict::Pass
            };
            let summary = if verdict == Verdict::Violated {
                format!(
                    "{} isolated mid-act s1..s6 CLW(0xFF) burst(s) outside XDS/barter/live-RollUp edges ({} isolated bursts, {} barter_pod_entries, {} live_rollup_clears, {} wipe_trains)",
                    mid_act_bursts.len(),
                    pf.multi_service_clw_bursts.len(),
                    barter_pod_entry_bursts.len(),
                    live_rollup_clear_bursts.len(),
                    pf.clw_wipe_trains.len()
                )
            } else if !pf.clw_wipe_trains.is_empty()
                || !barter_pod_entry_bursts.is_empty()
                || !live_rollup_clear_bursts.is_empty()
            {
                format!(
                    "isolated s1..s6 CLW(0xFF) bursts={} (mid_act_false_positives={}, barter_pod_entries={}, live_rollup_clears={}, wipe_trains={})",
                    pf.multi_service_clw_bursts.len(),
                    mid_act_bursts.len(),
                    barter_pod_entry_bursts.len(),
                    live_rollup_clear_bursts.len(),
                    pf.clw_wipe_trains.len()
                )
            } else {
                format!(
                    "synchronized s1..s6 CLW(0xFF) bursts={} (mid_act_false_positives={})",
                    pf.multi_service_clw_bursts.len(),
                    mid_act_bursts.len()
                )
            };

            out.push(outcome(
                self,
                Some(prog),
                verdict,
                summary,
                json!({
                    "multi_service_bursts": pf.multi_service_clw_bursts.len(),
                    "barter_pod_entry_bursts": barter_pod_entry_bursts,
                    "live_rollup_clear_bursts": live_rollup_clear_bursts,
                    "clw_wipe_trains": &pf.clw_wipe_trains,
                    "mid_act_false_positives": mid_act_bursts,
                    "per_service_clw_all": pf.clw_all_counts_by_service
                }),
            ));
        }
        out
    }
}

struct Inv306BackToBackSyndication;
impl Invariant for Inv306BackToBackSyndication {
    fn id(&self) -> &'static str {
        "INV-306"
    }
    fn tier(&self) -> EpistemicTier {
        EpistemicTier::Tier3
    }
    fn rf_gate(&self) -> RfGate {
        RfGate::OBSERVATIONAL
    }
    fn evaluate(
        &self,
        facts: &SessionFacts,
        _: &SchedulePriors,
        _: &ResolvedProfiles<'_>,
        _: &AuditOptions,
    ) -> Vec<InvariantOutcome> {
        let mut out = Vec::new();
        for (&prog, pf) in &facts.programs {
            let top_rows: usize = pf
                .caption_rows_cc1
                .iter()
                .filter(|&(&r, _)| r <= 3)
                .map(|(_, &c)| c)
                .sum();
            let bot_rows: usize = pf
                .caption_rows_cc1
                .iter()
                .filter(|&(&r, _)| r >= 12)
                .map(|(_, &c)| c)
                .sum();
            if top_rows == 0 && bot_rows == 0 {
                continue;
            }
            out.push(outcome(
                self,
                Some(prog),
                Verdict::Pass,
                format!("observational caption row split: top(1..3)={top_rows}, bottom(12..15)={bot_rows}"),
                json!({ "top_rows": top_rows, "bottom_rows": bot_rows }),
            ));
        }
        out
    }
}

struct Inv308AfdLocalInsertToggles;
impl Invariant for Inv308AfdLocalInsertToggles {
    fn id(&self) -> &'static str {
        "INV-308"
    }
    fn tier(&self) -> EpistemicTier {
        EpistemicTier::Tier3
    }
    fn rf_gate(&self) -> RfGate {
        RfGate::CLEAN_RF
    }
    fn evaluate(
        &self,
        facts: &SessionFacts,
        _: &SchedulePriors,
        profiles: &ResolvedProfiles<'_>,
        _: &AuditOptions,
    ) -> Vec<InvariantOutcome> {
        if let Some(reason) = check_rf_gate(facts, self.rf_gate()) {
            return vec![outcome(self, None, Verdict::UnverifiedRf, reason, json!({}))];
        }
        let mut out = Vec::new();
        for (&prog, pf) in &facts.programs {
            let expects_toggles = matches!(
                profiles.program(prog).and_then(|p| p.afd_mode),
                Some(AfdMode::LocalInsertToggles { .. })
            );
            if !expects_toggles && pf.afd_toggle_spans.is_empty() {
                continue;
            }
            let mut non_spot_spans = Vec::new();
            for s in &pf.afd_toggle_spans {
                if !(13.0..=62.5).contains(&s.duration_secs) {
                    non_spot_spans.push((s.start_rel_secs, s.duration_secs));
                }
            }
            let verdict = if !non_spot_spans.is_empty() && expects_toggles {
                Verdict::Violated
            } else {
                Verdict::Pass
            };
            out.push(outcome(
                self,
                Some(prog),
                verdict,
                format!(
                    "DTG1 AFD 8->0->8 spans={} (non_spot_duration={})",
                    pf.afd_toggle_spans.len(),
                    non_spot_spans.len()
                ),
                json!({
                    "toggle_spans": pf.afd_toggle_spans,
                    "non_spot_spans": non_spot_spans
                }),
            ));
        }
        out
    }
}

struct Inv309VchipSilenceAndSpanishTrack;
impl Invariant for Inv309VchipSilenceAndSpanishTrack {
    fn id(&self) -> &'static str {
        "INV-309"
    }
    fn tier(&self) -> EpistemicTier {
        EpistemicTier::Tier2Candidate
    }
    fn rf_gate(&self) -> RfGate {
        RfGate::CLEAN_RF
    }
    fn evaluate(
        &self,
        facts: &SessionFacts,
        _: &SchedulePriors,
        profiles: &ResolvedProfiles<'_>,
        _: &AuditOptions,
    ) -> Vec<InvariantOutcome> {
        if let Some(reason) = check_rf_gate(facts, self.rf_gate()) {
            return vec![outcome(self, None, Verdict::UnverifiedRf, reason, json!({}))];
        }
        let mut out = Vec::new();
        for (&prog, pf) in &facts.programs {
            let is_silent_vanc = profiles.program(prog).and_then(|p| p.xds_ad_bus)
                == Some(XdsAdBusMode::SilentVanc)
                || !pf.xds_silences.is_empty()
                || !pf.xds_resumes.is_empty();
            let s2 = pf.cea708_service_stats.get(&2);
            let s3 = pf.cea708_service_stats.get(&3);
            let has_spanish_708 = s2.is_some_and(|s| s.total_blocks >= 50);

            if !is_silent_vanc && !has_spanish_708 {
                continue;
            }
            out.push(outcome(
                self,
                Some(prog),
                Verdict::Pass,
                format!(
                    "SilentVanc XdsSilence={}, XdsResumed={}, 708_s2_gaps_ge_60s={}, 708_s3_gaps_ge_60s={}",
                    pf.xds_silences.len(),
                    pf.xds_resumes.len(),
                    s2.map_or(0, |s| s.block_gaps_ge_60s.len()),
                    s3.map_or(0, |s| s.block_gaps_ge_60s.len())
                ),
                json!({
                    "xds_silences": pf.xds_silences,
                    "xds_resumes": pf.xds_resumes,
                    "service_2": s2,
                    "service_3": s3
                }),
            ));
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Session & Multi-Session Batch Orchestration + Active Queue Accumulators
// ---------------------------------------------------------------------------

/// Evaluates all registered invariants + profile drift on a single session.
pub fn evaluate_session(
    facts: &SessionFacts,
    priors: &SchedulePriors,
    catalog: Option<&StationProfileSet>,
    options: &AuditOptions,
) -> SessionAuditReport {
    let resolved = crate::profile::resolve_profiles(
        catalog,
        facts,
        options.explicit_profile_id.as_deref(),
    );
    let registry = default_registry();
    let mut outcomes = Vec::new();
    for inv in &registry {
        outcomes.extend(inv.evaluate(facts, priors, &resolved, options));
    }
    let drift = compare_profile_drift(facts, priors, catalog, &resolved);
    let prior_disagreements = priors.prior_disagreements(facts);

    let matched_program_profiles: BTreeMap<u16, String> = resolved
        .programs
        .iter()
        .map(|(&prog, pp)| (prog, pp.id.clone()))
        .collect();

    SessionAuditReport {
        session_id: facts.manifest.session_id.clone(),
        source_label: facts.manifest.source_label.clone(),
        rf_channel: facts.manifest.rf_channel,
        started_at_utc_ms: facts.manifest.started_at_utc_ms,
        packets_seen: facts.rf.packets_seen,
        te_rate: facts.rf.te_rate().unwrap_or(0.0),
        gop_buffer_overflows: facts.rf.gop_buffer_overflows,
        session_complete: facts.session_complete,
        tuner_rf: (facts.rf.tuner.samples > 0).then(|| facts.rf.tuner.clone()),
        guide_source: priors.primary_source(),
        prior_disagreements,
        matched_multiplex_profile: resolved.multiplex.map(|m| m.id.clone()),
        matched_program_profiles,
        outcomes,
        drift,
    }
}

/// Accumulates Active Falsification Queue progress across clean sessions in a batch.
#[derive(Default)]
struct QueueAccumulator {
    inv303_avails_by_station: BTreeMap<String, (usize, BTreeSet<String>)>,
    inv304_breaks_by_station: BTreeMap<String, usize>,
    inv202_sync_dots_by_station: BTreeMap<String, usize>,
    inv309_resumes_by_station: BTreeMap<String, (usize, usize)>,
    unprofiled_muxes: BTreeSet<String>,
}

impl QueueAccumulator {
    fn ingest(&mut self, report: &SessionAuditReport) {
        // Enforce strict no-contaminated-promotion gate.
        if !report.session_complete
            || report.packets_seen == 0
            || report.gop_buffer_overflows > 0
            || report.te_rate > 0.0015
        {
            return;
        }
        let station = report
            .matched_multiplex_profile
            .clone()
            .or_else(|| report.rf_channel.map(|rf| format!("rf{rf}")))
            .unwrap_or_else(|| report.source_label.clone());

        for d in &report.drift {
            if d.field == "unprofiled_multiplex" {
                self.unprofiled_muxes.insert(station.clone());
            }
        }

        for o in &report.outcomes {
            if o.verdict != Verdict::Pass {
                continue;
            }
            let subject = match o.program {
                Some(p) => report
                    .matched_program_profiles
                    .get(&p)
                    .cloned()
                    .unwrap_or_else(|| format!("{station} prog {p}")),
                None => station.clone(),
            };
            match o.invariant_id.as_str() {
                "INV-303" => {
                    let avails = o.evidence["local_avails"].as_u64().unwrap_or(0) as usize;
                    if avails > 0 {
                        let entry = self
                            .inv303_avails_by_station
                            .entry(subject.clone())
                            .or_default();
                        entry.0 += avails;
                        if let Some(arr) = o.evidence["genres"].as_array() {
                            for g in arr.iter().filter_map(|v| v.as_str()) {
                                if g != "unknown" {
                                    entry.1.insert(g.to_string());
                                }
                            }
                        }
                    }
                }
                "INV-304" => {
                    let caught = o.evidence["caught_breaks"].as_u64().unwrap_or(0) as usize;
                    if caught > 0 {
                        *self.inv304_breaks_by_station.entry(subject.clone()).or_default() += caught;
                    }
                }
                "INV-202" => {
                    let dots = o.evidence["sync_dot_wakes"].as_u64().unwrap_or(0) as usize;
                    if dots > 0 {
                        *self
                            .inv202_sync_dots_by_station
                            .entry(subject.clone())
                            .or_default() += dots;
                    }
                }
                "INV-309" => {
                    let resumes = o.evidence["xds_resumes"]
                        .as_array()
                        .map_or(0, Vec::len);
                    let s2_gaps = o.evidence["service_2"]["block_gaps_ge_60s"]
                        .as_array()
                        .map_or(0, Vec::len);
                    if resumes > 0 || s2_gaps > 0 {
                        let e = self
                            .inv309_resumes_by_station
                            .entry(subject.clone())
                            .or_default();
                        e.0 += resumes;
                        e.1 += s2_gaps;
                    }
                }
                _ => {}
            }
        }
    }

    fn finish(self) -> Vec<QueueProgressItem> {
        let mut items = Vec::new();
        for (station, (avails, genres)) in self.inv303_avails_by_station {
            let reached = avails >= 5;
            items.push(QueueProgressItem {
                queue_item: "Queue Item 1 (INV-303)".to_string(),
                invariant_id: "INV-303".to_string(),
                subject: station.clone(),
                observed: avails,
                target: Some(5),
                reached,
                summary: format!(
                    "InjectsNone clean local avails on `{station}`: {avails} / 5 (genres={:?}){}",
                    genres,
                    if reached { " (gate reached — ready for colleague review)" } else { "" }
                ),
            });
        }
        for (station, breaks) in self.inv304_breaks_by_station {
            let reached = breaks >= 5;
            items.push(QueueProgressItem {
                queue_item: "Queue Item 1 (INV-304)".to_string(),
                invariant_id: "INV-304".to_string(),
                subject: station.clone(),
                observed: breaks,
                target: Some(5),
                reached,
                summary: format!(
                    "Live-news caught breaks on `{station}`: {breaks} / 5{}",
                    if reached { " (gate reached — ready for colleague review)" } else { "" }
                ),
            });
        }
        for (station, dots) in self.inv202_sync_dots_by_station {
            items.push(QueueProgressItem {
                queue_item: "Queue Item 2 (PaintOn sync dots)".to_string(),
                invariant_id: "INV-202".to_string(),
                subject: station.clone(),
                observed: dots,
                target: None,
                reached: false,
                summary: format!("5-frame PaintOn(\".\") wake pulses observed on `{station}`: {dots}"),
            });
        }
        for (station, (resumes, s2_gaps)) in self.inv309_resumes_by_station {
            let reached = resumes >= 4;
            items.push(QueueProgressItem {
                queue_item: "Queue Item 3 (INV-309)".to_string(),
                invariant_id: "INV-309".to_string(),
                subject: station.clone(),
                observed: resumes,
                target: Some(4),
                reached,
                summary: format!(
                    "SilentVanc XdsResumed on `{station}`: {resumes} / 4 (708 s2 break silences={s2_gaps}){}",
                    if reached { " (gate reached — ready for colleague review)" } else { "" }
                ),
            });
        }
        for mux in self.unprofiled_muxes {
            items.push(QueueProgressItem {
                queue_item: "Queue Item 4 (New broadcaster profile)".to_string(),
                invariant_id: "INV-201".to_string(),
                subject: mux.clone(),
                observed: 1,
                target: Some(1),
                reached: true,
                summary: format!("New clean unprofiled multiplex `{mux}` surveyed (ready for profile review)"),
            });
        }
        items
    }
}

/// Evaluates a batch of sessions, rolls up counts and Active Queue counters, and sets exit code.
pub fn evaluate_batch(sessions: Vec<SessionAuditReport>, options: &AuditOptions) -> BatchAuditReport {
    let mut fail_count = 0;
    let mut anomaly_count = 0;
    let mut drift_count = 0;
    let mut context_suspect_count = 0;
    let mut unverified_rf_count = 0;
    let mut queue = QueueAccumulator::default();

    for s in &sessions {
        fail_count += s.count_band(TriageBand::Fail);
        anomaly_count += s.count_band(TriageBand::Anomaly);
        drift_count += s.count_band(TriageBand::Drift);
        context_suspect_count += s.count_band(TriageBand::ContextSuspect);
        unverified_rf_count += s.count_band(TriageBand::UnverifiedRf);
        queue.ingest(s);
    }

    let mut report = BatchAuditReport {
        sessions,
        fail_count,
        anomaly_count,
        drift_count,
        context_suspect_count,
        unverified_rf_count,
        queue_progress: queue.finish(),
        exit_code: 0,
    };
    report.exit_code = crate::report::compute_exit_code(&report, options);
    report
}
