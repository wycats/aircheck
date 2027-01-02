//! Single-pass, pure incremental `SessionFactsAccumulator` and `SessionFacts` data model.
//!
//! Enforces all four RFC 0002 measurement invariants centrally:
//! 1. Exact signed 33-bit `pts_90khz` arithmetic (`pts_delta_90khz` / `pts_delta_secs`).
//! 2. Session-wide RF cleanliness + per-PID local `TE`/`CG` correlation windows.
//! 3. Full-population `EIA-608`, `CEA-708` (all service blocks, not merely `DLW`), `DTG1`, `AC-3`, and `XDS` tracking.
//! 4. Crash & truncation completeness (`!truncated_input && (end_reason.is_some() || SessionEnded)`).
//!
//! Designed as an incremental `push_record` accumulator so future `RFC 0003` (`broadcast-truth-signals`)
//! can drive the same state extractors over live streams without rewriting them.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use aircheck_corpus::{CorpusEvent, CorpusRecord, SessionManifest, SourceKind};
use aircheck_wire::{
    Ac3Header, Cea608Channel, Cea608Mode, Cea608Op, Cea708Command, DiscontinuityKind, EitEvent,
    PsipEtt, TvctChannel, WireEvent, XdsDecoded, pts_delta_90khz, pts_delta_secs,
};
use serde::{Deserialize, Serialize};

/// Sustained RF telemetry step-drop (e.g. physical antenna fall or sudden path blockage)
/// detected by comparing adjacent 4-sample rolling medians of `TunerTelemetry`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunerStepDrop {
    pub observed_at_utc_ms: i64,
    pub ss_before: u8,
    pub ss_after: u8,
    pub snq_before: u8,
    pub snq_after: u8,
}

/// Summary of `CorpusEvent::TunerTelemetry` (`ss`, `snq`, `seq`) over a capture session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunerRfStats {
    pub samples: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ss_min: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ss_median: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ss_max: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snq_min: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snq_median: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snq_max: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq_min: Option<u8>,
    pub zero_seq_samples: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub step_drops: Vec<TunerStepDrop>,
}

/// Session-wide RF health and discontinuity metrics.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RfHealthFacts {
    pub packets_seen: u64,
    pub transport_errors: u64,
    pub continuity_gaps: u64,
    pub section_crc_errors: u64,
    pub ts_sync_losses: u64,
    pub gop_buffer_overflows: u64,
    pub cea708_sequence_gaps: u64,
    pub cea708_truncated_packets: u64,
    /// Summarized demodulator telemetry (`ss`, `snq`, `seq`, and sustained step drops).
    #[serde(default)]
    pub tuner: TunerRfStats,
    /// Per-PID sorted `pts_90khz` timestamps of `TransportError` discontinuities.
    #[serde(skip)]
    pub te_pts_by_pid: HashMap<u16, Vec<u64>>,
    /// Per-PID sorted `pts_90khz` timestamps of `ContinuityGap` discontinuities.
    #[serde(skip)]
    pub cg_pts_by_pid: HashMap<u16, Vec<u64>>,
}

impl RfHealthFacts {
    pub fn te_rate(&self) -> Option<f64> {
        if self.packets_seen == 0 {
            None
        } else {
            Some(self.transport_errors as f64 / self.packets_seen as f64)
        }
    }

    /// Counts `(te, cg)` on `pid` within signed `[window_lo_s, window_hi_s]` of `center_pts`.
    pub fn count_pid_errors_in_window(
        &self,
        pid: u16,
        center_pts: u64,
        window_lo_s: f64,
        window_hi_s: f64,
    ) -> (usize, usize) {
        let count_in = |map: &HashMap<u16, Vec<u64>>| -> usize {
            map.get(&pid)
                .map(|v| {
                    v.iter()
                        .filter(|&&p| {
                            let dt = pts_delta_secs(center_pts, p);
                            dt >= window_lo_s && dt <= window_hi_s
                        })
                        .count()
                })
                .unwrap_or(0)
        };
        (
            count_in(&self.te_pts_by_pid),
            count_in(&self.cg_pts_by_pid),
        )
    }
}

/// Multiplex-wide PSIP/PAT observations (`PID 0x0000`, `PID 0x1FFB`, `EIT`/`ETT`).
#[derive(Debug, Clone, Default)]
pub struct PsipMultiplexFacts {
    pub transport_stream_id: Option<u16>,
    pub gps_utc_offset: Option<u8>,
    pub min_stt_utc_ms: Option<i64>,
    pub max_stt_utc_ms: Option<i64>,
    /// Observed `(observed_at_utc_ms - table.utc_ms)` samples in milliseconds.
    pub stt_skews_ms: Vec<i64>,
    pub tvct_by_program: BTreeMap<u16, TvctChannel>,
    pub mgt_eit_pids: BTreeSet<u16>,
    pub mgt_ett_pids: BTreeSet<u16>,
    pub eit_count: usize,
    pub ett_count: usize,
    /// Deduplicated EIT events keyed by `source_id -> event_id`.
    pub eit_by_source: BTreeMap<u16, BTreeMap<u16, EitEvent>>,
    /// Deduplicated ETT entries keyed by `(pid, etm_id)`.
    pub ett_by_key: BTreeMap<(u16, u32), PsipEtt>,
}

impl PsipMultiplexFacts {
    pub fn median_stt_skew_ms(&self) -> Option<i64> {
        if self.stt_skews_ms.is_empty() {
            return None;
        }
        let mut sorted = self.stt_skews_ms.clone();
        sorted.sort_unstable();
        Some(sorted[sorted.len() / 2])
    }
}

/// One audited `EIA-608 CC1 PaintOn` pulse with exact `pts_90khz` reversion and local RF counts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PaintOnPulse {
    pub start_pts_90khz: u64,
    pub start_rel_secs: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_mode: Option<Cea608Mode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reversion_secs: Option<f64>,
    /// `true` when this pulse matches the 5-frame (`<= 250 ms`) `PaintOn -> "." -> EDM` wake dot.
    pub is_sync_dot_wake: bool,
    pub sample_text: String,
    pub local_video_te: usize,
    pub local_video_cg: usize,
}

impl PaintOnPulse {
    pub fn is_locally_clean(&self) -> bool {
        self.local_video_te == 0 && self.local_video_cg == 0
    }
}

/// One valid `XDS 0x01:0x05` US TV rating transition (including D/L/S/V content descriptors).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct XdsRatingEvent {
    pub pts_90khz: u64,
    pub rel_secs: f64,
    pub rating: String,
    #[serde(default)]
    pub suggestive_dialogue: bool,
    #[serde(default)]
    pub coarse_language: bool,
    #[serde(default)]
    pub sexual_content: bool,
    #[serde(default)]
    pub violence: bool,
    pub local_video_te: usize,
    pub local_video_cg: usize,
}

/// One valid `XDS 0x01:0x03` program name / traffic slate transition.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct XdsProgramNameEvent {
    pub pts_90khz: u64,
    pub rel_secs: f64,
    pub name: String,
}

/// One valid XDS text/identifier transition (`MpaaRating`, `NetworkName`, `CallLetters`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct XdsTextEvent {
    pub pts_90khz: u64,
    pub rel_secs: f64,
    pub value: String,
}

/// One observed `SCTE-35` splice info section (`WireEvent::Scte35Section`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Scte35Fact {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pts_90khz: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rel_secs: Option<f64>,
    pub splice_command_type: u8,
    pub command_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub splice_event_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub out_of_network: Option<bool>,
}

/// One rapid-fire (`< 2.0s` spacing, `>= 3` bursts) `s1..s6 CLW(0xFF)` screen-wipe train
/// (e.g., delayed-live music/special caption clears) kept separate from isolated local splice-flushes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClwWipeTrain {
    pub start_pts_90khz: u64,
    pub start_rel_secs: f64,
    pub end_rel_secs: f64,
    pub burst_count: usize,
}

/// One `XdsSilence` or `XdsResumed` liveness event.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct XdsLivenessEvent {
    pub pts_90khz: Option<u64>,
    pub rel_secs: Option<f64>,
    pub silent_seconds: u64,
    pub last_vchip_pts_90khz: Option<u64>,
}

/// One `DTG1` AFD transition.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AfdTransition {
    pub pts_90khz: u64,
    pub rel_secs: f64,
    pub flag: bool,
    pub code: Option<u8>,
}

/// One `DTG1` AFD `8 -> 0 -> 8` toggle span (`INV-308`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AfdToggleSpan {
    #[serde(default)]
    pub start_pts_90khz: u64,
    #[serde(default)]
    pub end_pts_90khz: u64,
    pub start_rel_secs: f64,
    pub end_rel_secs: f64,
    pub duration_secs: f64,
    pub code: u8,
    pub had_captions_inside: bool,
}

/// One synchronized multi-service `CEA-708 ClearWindows(0xFF)` burst (`INV-305`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClwBurst {
    pub pts_90khz: u64,
    pub rel_secs: f64,
    pub services: Vec<u8>,
    /// `true` when EIA-608 CC1 was actively in `RollUp` mode at the moment this burst started
    /// (distinguishing live `RollUp` caption clears from scripted `PopOn` splice-flushes).
    #[serde(default)]
    pub in_rollup_mode: bool,
}

/// One `RollUp -> (PopOn | PaintOn)` live transition (`INV-304`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RollUpExitEvent {
    pub pts_90khz: u64,
    pub rel_secs: f64,
    pub target_mode: Cea608Mode,
    /// Duration of sustained non-`RollUp` mode following this exit (seconds).
    pub sustained_non_rollup_secs: f64,
}

/// Full-block silence statistics for one `CEA-708` service (`INV-309`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ServiceSilenceStats {
    pub total_blocks: usize,
    pub text_blocks: usize,
    pub max_block_gap_secs: f64,
    pub max_text_gap_secs: f64,
    /// All inter-block gaps `>= 60.0s`: `(start_rel_s, end_rel_s, duration_s)`.
    pub block_gaps_ge_60s: Vec<(f64, f64, f64)>,
}

/// All extracted invariants-ready facts for a single MPEG program inside a session.
#[derive(Debug, Clone, Default)]
pub struct ProgramFacts {
    pub program_number: u16,
    pub video_pid: Option<u16>,
    pub audio_lang_by_pid: BTreeMap<u16, String>,
    pub first_pts_90khz: Option<u64>,
    pub last_pts_90khz: Option<u64>,
    pub media_duration_secs: f64,

    // PMT 0x87 advisories (one entry per PmtChanged: empty vec means ABSENT).
    pub pmt_advisories: Vec<Vec<String>>,
    pub pmt_advisory_timeline: Vec<(Option<f64>, Vec<String>)>,

    // AC-3 structural headers
    pub ac3_initial_by_pid: BTreeMap<u16, Ac3Header>,
    pub ac3_last_by_pid: BTreeMap<u16, Ac3Header>,
    pub ac3_post_lock_changes: usize,

    // DTG1 AFD
    pub afd_events: Vec<AfdTransition>,
    pub afd_toggle_spans: Vec<AfdToggleSpan>,

    // EIA-608 CC1/CC2 framing & modes
    pub c608_frames_total: usize,
    pub c608_cc2_frames: usize,
    pub c608_text_mode_frames: usize,
    pub c608_control_leak_count: usize,
    pub c608_mode_counts: BTreeMap<String, usize>,
    pub c608_rollup_frames: usize,
    pub c608_popon_frames: usize,
    pub c608_painton_frames: usize,
    pub c608_rollup_span_secs: f64,
    pub c608_popon_span_secs: f64,
    pub c608_rollup_to_popon_handoffs: usize,
    pub painton_pulses: Vec<PaintOnPulse>,
    pub rollup_exits: Vec<RollUpExitEvent>,
    pub rollup2_mid_popon_count: usize,
    pub caption_text_pts: Vec<u64>,
    pub caption_rows_cc1: BTreeMap<u8, usize>,

    // CEA-708
    pub cea708_dw_total: usize,
    pub cea708_dw_cols: BTreeMap<u8, usize>,
    pub cea708_dw_relative_count: usize,
    pub cea708_dw_anchor_v_99_count: usize,
    pub cea708_reset_count: usize,
    pub clw_all_counts_by_service: BTreeMap<u8, usize>,
    pub dlw_all_counts_by_service: BTreeMap<u8, usize>,
    /// Isolated synchronized `s1..s6 CLW(0xFF)` local splice-flushes (excluding rapid `<2s` wipe trains).
    pub multi_service_clw_bursts: Vec<ClwBurst>,
    /// Rapid `<2.0s` (`>= 3` burst) `s1..s6 CLW(0xFF)` screen-wipe trains preserved separately.
    pub clw_wipe_trains: Vec<ClwWipeTrain>,
    pub cea708_service_stats: BTreeMap<u8, ServiceSilenceStats>,
    /// Block counts for CEA-708 extended services (`service_number > 6`, e.g. ad-verification beacons).
    pub cea708_extended_services: BTreeMap<u8, usize>,

    // XDS (all decoded Field-2 packet classes preserved)
    pub xds_ratings: Vec<XdsRatingEvent>,
    pub xds_mpaa_ratings: Vec<XdsTextEvent>,
    pub xds_program_names: Vec<XdsProgramNameEvent>,
    pub xds_network_names: Vec<XdsTextEvent>,
    pub xds_call_letters: Vec<XdsTextEvent>,
    pub xds_raw_other_count: usize,
    pub xds_silences: Vec<XdsLivenessEvent>,
    pub xds_resumes: Vec<XdsLivenessEvent>,
    pub xds_valid_total: usize,
    pub xds_invalid_total: usize,
    pub xds_invalid_near_rf_burst: usize,

    // SCTE-35 splice sections (preserved whenever observed on wire)
    pub scte35_events: Vec<Scte35Fact>,
}

impl ProgramFacts {
    pub fn active_caption_mode_frames(&self) -> usize {
        self.c608_rollup_frames + self.c608_popon_frames + self.c608_painton_frames
    }

    pub fn rollup_ratio(&self) -> f64 {
        let total = self.active_caption_mode_frames();
        if total == 0 {
            0.0
        } else {
            self.c608_rollup_frames as f64 / total as f64
        }
    }

    pub fn popon_ratio(&self) -> f64 {
        let total = self.active_caption_mode_frames();
        if total == 0 {
            0.0
        } else {
            self.c608_popon_frames as f64 / total as f64
        }
    }

    /// Returns `true` when sustained `PopOn` captions confirm scripted/syndicated programming.
    pub fn has_sustained_popon(&self) -> bool {
        self.c608_popon_frames >= 20 && self.popon_ratio() >= 0.60 && self.c608_popon_span_secs >= 180.0
    }

    /// Returns `true` when sustained `RollUp` captions indicate live news/sports programming.
    pub fn has_sustained_rollup(&self) -> bool {
        self.c608_rollup_frames >= 20
            && self.rollup_ratio() >= 0.60
            && self.c608_rollup_span_secs >= 180.0
    }

    /// Returns `true` if continuous `PaintOn` (classic-TV diginet pattern, `FALSIFIED-002`) dominates.
    pub fn is_continuous_painton_stream(&self) -> bool {
        let total = self.active_caption_mode_frames();
        total >= 10 && (self.c608_painton_frames as f64 / total as f64) >= 0.50 && self.c608_popon_frames < 5
    }
}

/// Complete extracted facts for one session, usable identically by `proptest` and `aircheck audit`.
#[derive(Debug, Clone)]
pub struct SessionFacts {
    pub manifest: SessionManifest,
    pub truncated_input: bool,
    pub observed_session_ended: bool,
    pub session_complete: bool,
    pub total_records: u64,
    pub rf: RfHealthFacts,
    pub psip: PsipMultiplexFacts,
    pub programs: BTreeMap<u16, ProgramFacts>,
}

impl SessionFacts {
    /// Single-pass deterministic extraction over any `CorpusRecord` stream.
    pub fn from_records<I>(manifest: SessionManifest, records: I, truncated_input: bool) -> Self
    where
        I: IntoIterator<Item = CorpusRecord>,
    {
        let mut acc = SessionFactsAccumulator::new(manifest);
        for rec in records {
            acc.push_record(&rec);
        }
        acc.finish(truncated_input)
    }

    pub fn max_media_duration_secs(&self) -> Option<f64> {
        self.programs
            .values()
            .map(|p| p.media_duration_secs)
            .filter(|&d| d > 0.0)
            .fold(None, |acc, d| Some(acc.map_or(d, |a: f64| a.max(d))))
    }

    /// Enforces RFC 0002's `RfGate` contract cleanly.
    pub fn is_clean_rf(
        &self,
        max_te_rate: f64,
        require_zero_gop_overflow: bool,
        require_complete_session: bool,
    ) -> bool {
        if require_complete_session && !self.session_complete {
            return false;
        }
        if require_zero_gop_overflow && self.rf.gop_buffer_overflows > 0 {
            return false;
        }
        match self.rf.te_rate() {
            Some(r) => r <= max_te_rate,
            None => false,
        }
    }
}

/// Internal per-program incremental state during single-pass extraction.
#[derive(Default)]
struct ProgramAccState {
    facts: ProgramFacts,
    current_cc1_mode: Option<Cea608Mode>,
    first_rollup_pts: Option<u64>,
    last_rollup_pts: Option<u64>,
    first_popon_pts: Option<u64>,
    last_popon_pts: Option<u64>,
    saw_initial_rollup_phase: bool,
    pending_paintons: Vec<PendingPaintOn>,
    pending_rollup_exit: Option<(u64, Cea608Mode)>,
    pending_clw_burst: Option<(u64, BTreeSet<u8>, bool)>,
    last_block_pts_by_svc: HashMap<u8, u64>,
    last_text_pts_by_svc: HashMap<u8, u64>,
    invalid_xds_pts: Vec<u64>,
    latest_pts: Option<u64>,
}

struct PendingPaintOn {
    start_pts: u64,
    start_rel_secs: f64,
    text: String,
    saw_edm_quickly: bool,
    is_sync_dot_wake: bool,
}

#[derive(Debug, Clone, Copy)]
struct RawTunerSample {
    observed_at_utc_ms: i64,
    ss: Option<u8>,
    snq: Option<u8>,
    seq: Option<u8>,
}

/// Typed incremental wire-signal delta emitted by `SessionFactsAccumulator::push_record_with_deltas`
/// so streaming consumers (`aircheck-truth`) share the exact same `EIA-608`/`CEA-708`/`XDS`/`PSIP`
/// extractors without duplicating low-level parser state.
#[derive(Debug, Clone)]
pub enum SignalDelta {
    XdsRatingObserved {
        program: u16,
        pts_90khz: u64,
        rating: String,
        suggestive_dialogue: bool,
        coarse_language: bool,
        sexual_content: bool,
        violence: bool,
    },
    XdsProgramNameObserved {
        program: u16,
        pts_90khz: u64,
        name: String,
    },
    XdsSilenceObserved {
        program: u16,
        pts_90khz: Option<u64>,
        silent_seconds: u64,
        last_vchip_pts_90khz: Option<u64>,
    },
    XdsResumedObserved {
        program: u16,
        pts_90khz: Option<u64>,
        silent_seconds: u64,
        last_vchip_pts_90khz: Option<u64>,
    },
    PaintOnOpened {
        program: u16,
        pts_90khz: u64,
    },
    /// Emitted immediately on the `EDM` frame completing a 5-frame (`<= 250ms`) `PaintOn -> "." -> EDM`
    /// Act-return wake pulse without waiting for a subsequent mode transition.
    SyncDotWakeObserved {
        program: u16,
        start_pts_90khz: u64,
        edm_pts_90khz: u64,
    },
    PaintOnClosed {
        program: u16,
        pulse: PaintOnPulse,
    },
    RollUpEntered {
        program: u16,
        pts_90khz: u64,
        rows: u8,
        from_mode: Option<Cea608Mode>,
    },
    RollUpExited {
        program: u16,
        pts_90khz: u64,
        from_rows: u8,
        to_mode: Cea608Mode,
    },
    CaptionTextObserved {
        program: u16,
        pts_90khz: u64,
        mode: Option<Cea608Mode>,
        text: String,
        end_of_caption: bool,
    },
    CaptionRowObserved {
        program: u16,
        pts_90khz: u64,
        row: u8,
    },
    ClwBurstCompleted {
        program: u16,
        burst: ClwBurst,
    },
    AfdTransitionObserved {
        program: u16,
        pts_90khz: u64,
        flag: bool,
        code: Option<u8>,
    },
    Cea708ServiceBlockObserved {
        program: u16,
        pts_90khz: u64,
        service: u8,
        has_define_window: bool,
        has_text: bool,
        prev_gap_secs: Option<f64>,
    },
    PsipTvctUpdated {
        program: u16,
        source_id: u16,
        virtual_channel: String,
        short_name: String,
    },
    PsipEitUpdated {
        source_id: u16,
    },
    PsipSttObserved {
        stt_utc_ms: i64,
        observed_at_utc_ms: Option<i64>,
    },
    TunerTelemetryObserved {
        observed_at_utc_ms: i64,
        signal_strength: Option<u8>,
        signal_quality: Option<u8>,
        symbol_quality: Option<u8>,
    },
    RfDiscontinuityObserved {
        program: Option<u16>,
        pid: Option<u16>,
        pts_90khz: Option<u64>,
        kind: DiscontinuityKind,
    },
}

/// Incremental `push_record` accumulator powering both offline `SessionFacts::from_records`
/// and streaming reuse in `aircheck-truth` (`RFC 0003`).
pub struct SessionFactsAccumulator {
    manifest: SessionManifest,
    total_records: u64,
    observed_session_ended: bool,
    session_ended_packets: Option<u64>,
    rf: RfHealthFacts,
    tuner_samples: Vec<RawTunerSample>,
    psip: PsipMultiplexFacts,
    programs: BTreeMap<u16, ProgramAccState>,
    program_by_pid: HashMap<u16, u16>,
}

impl SessionFactsAccumulator {
    pub fn new(manifest: SessionManifest) -> Self {
        let rf = RfHealthFacts {
            packets_seen: manifest.packets_seen,
            ..Default::default()
        };
        Self {
            manifest,
            total_records: 0,
            observed_session_ended: false,
            session_ended_packets: None,
            rf,
            tuner_samples: Vec::new(),
            psip: PsipMultiplexFacts::default(),
            programs: BTreeMap::new(),
            program_by_pid: HashMap::new(),
        }
    }

    pub fn push_record(&mut self, rec: &CorpusRecord) {
        self.push_record_inner(rec, None);
    }

    /// Pushes one `CorpusRecord` and appends typed live `SignalDelta` items to `deltas`.
    pub fn push_record_with_deltas(&mut self, rec: &CorpusRecord, deltas: &mut Vec<SignalDelta>) {
        self.push_record_inner(rec, Some(deltas));
    }

    pub fn manifest(&self) -> &SessionManifest {
        &self.manifest
    }

    pub fn rf(&self) -> &RfHealthFacts {
        &self.rf
    }

    pub fn psip(&self) -> &PsipMultiplexFacts {
        &self.psip
    }

    pub fn observed_programs(&self) -> Vec<u16> {
        self.programs.keys().copied().collect()
    }

    pub fn current_cc1_mode(&self, program: u16) -> Option<Cea608Mode> {
        self.programs.get(&program).and_then(|s| s.current_cc1_mode)
    }

    pub fn video_pid(&self, program: u16) -> Option<u16> {
        self.programs.get(&program).and_then(|s| s.facts.video_pid)
    }

    pub fn program_first_pts(&self, program: u16) -> Option<u64> {
        self.programs
            .get(&program)
            .and_then(|s| s.facts.first_pts_90khz)
    }

    pub fn program_latest_pts(&self, program: u16) -> Option<u64> {
        self.programs.get(&program).and_then(|s| s.latest_pts)
    }

    /// Returns how many seconds have elapsed since the last observed `CEA-708` block on
    /// `(program, service)` relative to `now_pts_90khz`, or `None` if that service has never been seen.
    pub fn active_service_silence_secs(
        &self,
        program: u16,
        service: u8,
        now_pts_90khz: u64,
    ) -> Option<f64> {
        let prev = self
            .programs
            .get(&program)?
            .last_block_pts_by_svc
            .get(&service)
            .copied()?;
        Some(pts_delta_secs(prev, now_pts_90khz).max(0.0))
    }

    /// Evaluates sustained `TunerTelemetry` step drops on all samples received so far.
    pub fn current_tuner_rf_stats(&self) -> TunerRfStats {
        summarize_tuner_telemetry(&self.tuner_samples)
    }

    /// Prunes long-lived per-record history vectors for continuous 24/7 streaming consumers
    /// (`aircheck watch`), preventing unbounded memory growth and 26.5-hour 33-bit PTS
    /// wraparound aliasing in `te_pts_by_pid`/`cg_pts_by_pid` (`INV-104`).
    pub fn prune_streaming_history(&mut self, keep_secs: f64) {
        let mut pid_latest_pts: BTreeMap<u16, u64> = BTreeMap::new();
        let mut global_latest_pts: Option<u64> = None;

        for st in self.programs.values_mut() {
            let Some(now_pts) = st.latest_pts else {
                continue;
            };
            global_latest_pts = Some(now_pts);
            if let Some(vpid) = st.facts.video_pid {
                pid_latest_pts.insert(vpid, now_pts);
            }
            for &apid in st.facts.audio_lang_by_pid.keys() {
                pid_latest_pts.insert(apid, now_pts);
            }
            let within = |p: u64| {
                let age = pts_delta_secs(p, now_pts);
                age >= -60.0 && age <= keep_secs
            };
            st.facts.caption_text_pts.retain(|&p| within(p));
            st.facts.painton_pulses.retain(|p| within(p.start_pts_90khz));
            st.facts.xds_ratings.retain(|r| within(r.pts_90khz));
            st.facts.xds_silences.retain(|s| s.pts_90khz.is_none_or(&within));
            st.facts.xds_resumes.retain(|r| r.pts_90khz.is_none_or(&within));
            st.facts.afd_events.retain(|a| within(a.pts_90khz));
            st.facts.multi_service_clw_bursts.retain(|b| within(b.pts_90khz));
            st.facts.rollup_exits.retain(|r| within(r.pts_90khz));
            st.invalid_xds_pts.retain(|&p| within(p));
            if st.facts.pmt_advisories.len() > 128 {
                let drop_n = st.facts.pmt_advisories.len() - 128;
                st.facts.pmt_advisories.drain(..drop_n);
            }
            if st.facts.pmt_advisory_timeline.len() > 256 {
                let drop_n = st.facts.pmt_advisory_timeline.len() - 256;
                st.facts.pmt_advisory_timeline.drain(..drop_n);
            }
            if st.facts.xds_program_names.len() > 128 {
                let drop_n = st.facts.xds_program_names.len() - 128;
                st.facts.xds_program_names.drain(..drop_n);
            }
            for sstat in st.facts.cea708_service_stats.values_mut() {
                if sstat.block_gaps_ge_60s.len() > 128 {
                    let drop_n = sstat.block_gaps_ge_60s.len() - 128;
                    sstat.block_gaps_ge_60s.drain(..drop_n);
                }
            }
        }
        // Prune ALL PIDs (video, audio, PSIP) in te_pts_by_pid / cg_pts_by_pid.
        for (&pid, pts_vec) in &mut self.rf.te_pts_by_pid {
            if let Some(now_pts) = pid_latest_pts.get(&pid).copied().or(global_latest_pts) {
                pts_vec.retain(|&p| {
                    let age = pts_delta_secs(p, now_pts);
                    age >= -60.0 && age <= keep_secs
                });
            }
            if pts_vec.len() > 2048 {
                let drop_n = pts_vec.len() - 2048;
                pts_vec.drain(..drop_n);
            }
        }
        for (&pid, pts_vec) in &mut self.rf.cg_pts_by_pid {
            if let Some(now_pts) = pid_latest_pts.get(&pid).copied().or(global_latest_pts) {
                pts_vec.retain(|&p| {
                    let age = pts_delta_secs(p, now_pts);
                    age >= -60.0 && age <= keep_secs
                });
            }
            if pts_vec.len() > 2048 {
                let drop_n = pts_vec.len() - 2048;
                pts_vec.drain(..drop_n);
            }
        }
        if self.tuner_samples.len() > 64 {
            let drop_n = self.tuner_samples.len() - 64;
            self.tuner_samples.drain(..drop_n);
        }
        if self.psip.stt_skews_ms.len() > 256 {
            let drop_n = self.psip.stt_skews_ms.len() - 256;
            self.psip.stt_skews_ms.drain(..drop_n);
        }
    }

    fn push_record_inner(&mut self, rec: &CorpusRecord, mut deltas: Option<&mut Vec<SignalDelta>>) {
        self.total_records += 1;

        if let Some(prog) = rec.program {
            let st = self.programs.entry(prog).or_insert_with(|| {
                let mut s = ProgramAccState::default();
                s.facts.program_number = prog;
                s
            });
            if let Some(pts) = rec.stream_time.pts_90khz {
                let base = *st.facts.first_pts_90khz.get_or_insert(pts);
                st.facts.last_pts_90khz = Some(pts);
                st.latest_pts = Some(pts);
                let rel = pts_delta_secs(base, pts);
                if rel > st.facts.media_duration_secs {
                    st.facts.media_duration_secs = rel;
                }
            }
        }

        match &rec.event {
            CorpusEvent::SessionStarted { .. } => {}
            CorpusEvent::TunerTelemetry {
                signal_strength,
                signal_quality,
                symbol_quality,
                ..
            } => {
                let ts_ms = rec
                    .observed_at_utc_ms
                    .unwrap_or(self.manifest.started_at_utc_ms);
                self.tuner_samples.push(RawTunerSample {
                    observed_at_utc_ms: ts_ms,
                    ss: *signal_strength,
                    snq: *signal_quality,
                    seq: *symbol_quality,
                });
                if let Some(out) = deltas.as_deref_mut() {
                    out.push(SignalDelta::TunerTelemetryObserved {
                        observed_at_utc_ms: ts_ms,
                        signal_strength: *signal_strength,
                        signal_quality: *signal_quality,
                        symbol_quality: *symbol_quality,
                    });
                }
            }
            CorpusEvent::SessionEnded { packets_seen, .. } => {
                self.observed_session_ended = true;
                self.session_ended_packets = Some(*packets_seen);
                if *packets_seen > 0 {
                    self.rf.packets_seen = *packets_seen;
                }
            }
            CorpusEvent::XdsSilence {
                program,
                silent_seconds,
                last_vchip_pts_90khz,
            } => {
                let st = self.program_state(*program);
                let rel = rec
                    .stream_time
                    .pts_90khz
                    .and_then(|p| st.facts.first_pts_90khz.map(|b| pts_delta_secs(b, p)));
                st.facts.xds_silences.push(XdsLivenessEvent {
                    pts_90khz: rec.stream_time.pts_90khz,
                    rel_secs: rel,
                    silent_seconds: *silent_seconds,
                    last_vchip_pts_90khz: *last_vchip_pts_90khz,
                });
                if let Some(out) = deltas.as_deref_mut() {
                    out.push(SignalDelta::XdsSilenceObserved {
                        program: *program,
                        pts_90khz: rec.stream_time.pts_90khz,
                        silent_seconds: *silent_seconds,
                        last_vchip_pts_90khz: *last_vchip_pts_90khz,
                    });
                }
            }
            CorpusEvent::XdsResumed {
                program,
                silent_seconds,
                last_vchip_pts_90khz,
            } => {
                let st = self.program_state(*program);
                let rel = rec
                    .stream_time
                    .pts_90khz
                    .and_then(|p| st.facts.first_pts_90khz.map(|b| pts_delta_secs(b, p)));
                st.facts.xds_resumes.push(XdsLivenessEvent {
                    pts_90khz: rec.stream_time.pts_90khz,
                    rel_secs: rel,
                    silent_seconds: *silent_seconds,
                    last_vchip_pts_90khz: *last_vchip_pts_90khz,
                });
                if let Some(out) = deltas.as_deref_mut() {
                    out.push(SignalDelta::XdsResumedObserved {
                        program: *program,
                        pts_90khz: rec.stream_time.pts_90khz,
                        silent_seconds: *silent_seconds,
                        last_vchip_pts_90khz: *last_vchip_pts_90khz,
                    });
                }
            }
            CorpusEvent::Wire(we) => self.push_wire_event(rec, we, deltas),
        }
    }

    fn program_state(&mut self, program: u16) -> &mut ProgramAccState {
        self.programs.entry(program).or_insert_with(|| {
            let mut s = ProgramAccState::default();
            s.facts.program_number = program;
            s
        })
    }

    fn push_wire_event(
        &mut self,
        rec: &CorpusRecord,
        we: &WireEvent,
        mut deltas: Option<&mut Vec<SignalDelta>>,
    ) {
        match we {
            WireEvent::Discontinuity { kind, .. } => {
                let resolved_prog = rec.program.or_else(|| {
                    rec.pid
                        .and_then(|pid| self.program_by_pid.get(&pid).copied())
                });
                let resolved_pts = rec.stream_time.pts_90khz.or_else(|| {
                    resolved_prog
                        .and_then(|p| self.programs.get(&p))
                        .and_then(|s| s.latest_pts)
                });
                match kind {
                    DiscontinuityKind::TransportError => {
                        self.rf.transport_errors += 1;
                        if let (Some(pid), Some(p)) = (rec.pid, resolved_pts) {
                            self.rf.te_pts_by_pid.entry(pid).or_default().push(p);
                        }
                    }
                    DiscontinuityKind::ContinuityGap => {
                        self.rf.continuity_gaps += 1;
                        if let (Some(pid), Some(p)) = (rec.pid, resolved_pts) {
                            self.rf.cg_pts_by_pid.entry(pid).or_default().push(p);
                        }
                    }
                    DiscontinuityKind::SectionCrcError => self.rf.section_crc_errors += 1,
                    DiscontinuityKind::TsSyncLoss => self.rf.ts_sync_losses += 1,
                    DiscontinuityKind::GopBufferOverflow => self.rf.gop_buffer_overflows += 1,
                    DiscontinuityKind::Cea708SequenceGap => self.rf.cea708_sequence_gaps += 1,
                    DiscontinuityKind::Cea708TruncatedPacket => {
                        self.rf.cea708_truncated_packets += 1
                    }
                }
                if let Some(out) = deltas.as_deref_mut() {
                    out.push(SignalDelta::RfDiscontinuityObserved {
                        program: resolved_prog,
                        pid: rec.pid,
                        pts_90khz: resolved_pts,
                        kind: *kind,
                    });
                }
            }
            WireEvent::PatChanged { table, .. } => {
                self.psip.transport_stream_id = Some(table.transport_stream_id);
            }
            WireEvent::PmtChanged { table, .. } => {
                let prog = table.program_number;
                let mut vid_pid = None;
                let mut langs = Vec::new();
                for s in &table.streams {
                    self.program_by_pid.insert(s.pid, prog);
                    if s.stream_type == 0x02 && vid_pid.is_none() {
                        vid_pid = Some(s.pid);
                    }
                    if s.stream_type == 0x81 {
                        if let Some(lang) = &s.language {
                            langs.push((s.pid, lang.clone()));
                        }
                    }
                }
                let st = self.program_state(prog);
                if let Some(vp) = vid_pid {
                    st.facts.video_pid = Some(vp);
                }
                for (pid, lang) in langs {
                    st.facts.audio_lang_by_pid.insert(pid, lang);
                }
                let ratings: Vec<String> = table
                    .advisories
                    .iter()
                    .filter_map(|a| a.description.clone())
                    .collect();
                let rel = rec
                    .stream_time
                    .pts_90khz
                    .and_then(|p| st.facts.first_pts_90khz.map(|b| pts_delta_secs(b, p)));
                st.facts.pmt_advisories.push(ratings.clone());
                st.facts.pmt_advisory_timeline.push((rel, ratings));
            }
            WireEvent::PsipStt { table, .. } => {
                self.psip.gps_utc_offset = Some(table.gps_utc_offset);
                self.psip.min_stt_utc_ms = Some(
                    self.psip
                        .min_stt_utc_ms
                        .map_or(table.utc_ms, |m| m.min(table.utc_ms)),
                );
                self.psip.max_stt_utc_ms = Some(
                    self.psip
                        .max_stt_utc_ms
                        .map_or(table.utc_ms, |m| m.max(table.utc_ms)),
                );
                if !matches!(
                    self.manifest.source_kind,
                    SourceKind::OfflineFile | SourceKind::OfflineHttp
                ) {
                    if let Some(obs_ms) = rec.observed_at_utc_ms {
                        self.psip.stt_skews_ms.push(obs_ms - table.utc_ms);
                    }
                }
                if let Some(out) = deltas.as_deref_mut() {
                    out.push(SignalDelta::PsipSttObserved {
                        stt_utc_ms: table.utc_ms,
                        observed_at_utc_ms: rec.observed_at_utc_ms,
                    });
                }
            }
            WireEvent::PsipTvctChanged { table, .. } => {
                self.psip.transport_stream_id = Some(table.transport_stream_id);
                for ch in &table.channels {
                    self.psip.tvct_by_program.insert(ch.program_number, ch.clone());
                    if let Some(out) = deltas.as_deref_mut() {
                        out.push(SignalDelta::PsipTvctUpdated {
                            program: ch.program_number,
                            source_id: ch.source_id,
                            virtual_channel: format!("{}.{}", ch.major_channel, ch.minor_channel),
                            short_name: ch.short_name.clone(),
                        });
                    }
                }
            }
            WireEvent::PsipMgtChanged { table, .. } => {
                for entry in &table.tables {
                    match entry.table_type {
                        0x0100..=0x017F => {
                            self.psip.mgt_eit_pids.insert(entry.pid);
                        }
                        0x0004 | 0x0200..=0x027F => {
                            self.psip.mgt_ett_pids.insert(entry.pid);
                        }
                        _ => {}
                    }
                }
            }
            WireEvent::PsipEitChanged { table, .. } => {
                self.psip.eit_count += 1;
                let map = self.psip.eit_by_source.entry(table.source_id).or_default();
                for ev in &table.events {
                    map.insert(ev.event_id, ev.clone());
                }
                if let Some(out) = deltas.as_deref_mut() {
                    out.push(SignalDelta::PsipEitUpdated {
                        source_id: table.source_id,
                    });
                }
            }
            WireEvent::PsipEttChanged { table, .. } => {
                self.psip.ett_count += 1;
                let pid = rec.pid.unwrap_or(0);
                self.psip.ett_by_key.insert((pid, table.etm_id), table.clone());
            }
            WireEvent::Ac3HeaderChanged { header, .. } => {
                let Some(prog) = rec.program else { return };
                let Some(pid) = rec.pid else { return };
                let st = self.program_state(prog);
                if let Some(prev) = st.facts.ac3_last_by_pid.get(&pid) {
                    if prev != header {
                        st.facts.ac3_post_lock_changes += 1;
                    }
                } else {
                    st.facts.ac3_initial_by_pid.insert(pid, header.clone());
                }
                st.facts.ac3_last_by_pid.insert(pid, header.clone());
            }
            WireEvent::AfdChanged {
                active_format_flag,
                active_format,
                ..
            } => {
                let Some(prog) = rec.program else { return };
                let Some(pts) = rec.stream_time.pts_90khz else { return };
                let st = self.program_state(prog);
                if st.facts.video_pid.is_none() {
                    st.facts.video_pid = rec.pid;
                }
                let base = *st.facts.first_pts_90khz.get_or_insert(pts);
                st.facts.afd_events.push(AfdTransition {
                    pts_90khz: pts,
                    rel_secs: pts_delta_secs(base, pts),
                    flag: *active_format_flag,
                    code: *active_format,
                });
                if let Some(out) = deltas.as_deref_mut() {
                    out.push(SignalDelta::AfdTransitionObserved {
                        program: prog,
                        pts_90khz: pts,
                        flag: *active_format_flag,
                        code: *active_format,
                    });
                }
            }
            WireEvent::XdsPacket(pkt) => {
                let Some(prog) = rec.program else { return };
                let pts = rec.stream_time.pts_90khz;
                let st = self.program_state(prog);
                if st.facts.video_pid.is_none() {
                    st.facts.video_pid = rec.pid;
                }
                if !pkt.checksum_valid {
                    st.facts.xds_invalid_total += 1;
                    if let Some(p) = pts {
                        st.invalid_xds_pts.push(p);
                    }
                    return;
                }
                st.facts.xds_valid_total += 1;
                let Some(p) = pts else { return };
                let base = *st.facts.first_pts_90khz.get_or_insert(p);
                let rel = pts_delta_secs(base, p);
                match &pkt.decoded {
                    XdsDecoded::UsTvRating {
                        rating,
                        suggestive_dialogue,
                        coarse_language,
                        sexual_content,
                        violence,
                    } => {
                        st.facts.xds_ratings.push(XdsRatingEvent {
                            pts_90khz: p,
                            rel_secs: rel,
                            rating: rating.clone(),
                            suggestive_dialogue: *suggestive_dialogue,
                            coarse_language: *coarse_language,
                            sexual_content: *sexual_content,
                            violence: *violence,
                            local_video_te: 0,
                            local_video_cg: 0,
                        });
                        if let Some(out) = deltas.as_deref_mut() {
                            out.push(SignalDelta::XdsRatingObserved {
                                program: prog,
                                pts_90khz: p,
                                rating: rating.clone(),
                                suggestive_dialogue: *suggestive_dialogue,
                                coarse_language: *coarse_language,
                                sexual_content: *sexual_content,
                                violence: *violence,
                            });
                        }
                    }
                    XdsDecoded::MpaaRating { rating } => {
                        st.facts.xds_mpaa_ratings.push(XdsTextEvent {
                            pts_90khz: p,
                            rel_secs: rel,
                            value: rating.clone(),
                        });
                    }
                    XdsDecoded::ProgramName { name } => {
                        st.facts.xds_program_names.push(XdsProgramNameEvent {
                            pts_90khz: p,
                            rel_secs: rel,
                            name: name.clone(),
                        });
                        if let Some(out) = deltas.as_deref_mut() {
                            out.push(SignalDelta::XdsProgramNameObserved {
                                program: prog,
                                pts_90khz: p,
                                name: name.clone(),
                            });
                        }
                    }
                    XdsDecoded::NetworkName { name } => {
                        st.facts.xds_network_names.push(XdsTextEvent {
                            pts_90khz: p,
                            rel_secs: rel,
                            value: name.clone(),
                        });
                    }
                    XdsDecoded::CallLetters { call_sign } => {
                        st.facts.xds_call_letters.push(XdsTextEvent {
                            pts_90khz: p,
                            rel_secs: rel,
                            value: call_sign.clone(),
                        });
                    }
                    XdsDecoded::Raw => {
                        st.facts.xds_raw_other_count += 1;
                    }
                }
            }
            WireEvent::Cea608Frame(frame) => {
                let Some(prog) = rec.program else { return };
                let pts = rec.stream_time.pts_90khz;
                let st = self.program_state(prog);
                if st.facts.video_pid.is_none() {
                    st.facts.video_pid = rec.pid;
                }
                st.facts.c608_frames_total += 1;

                // INV-101 control-leak sanity check: control bytes (<0x20) must never appear
                // in decoded text across CC1 or CC2.
                let has_control_leak = frame.text.bytes().any(|b| b < 0x20)
                    || frame.ops.iter().any(|op| {
                        matches!(op, Cea608Op::Text { text, .. } if text.bytes().any(|b| b < 0x20))
                    });
                if has_control_leak {
                    st.facts.c608_control_leak_count += 1;
                }

                if let Some(p) = pts {
                    if !frame.text.trim().is_empty() {
                        st.facts.caption_text_pts.push(p);
                    }
                }

                if frame.ops.iter().any(|op| match op {
                    Cea608Op::Mode { channel, .. }
                    | Cea608Op::Text { channel, .. }
                    | Cea608Op::EraseDisplayedMemory { channel }
                    | Cea608Op::EraseNonDisplayedMemory { channel }
                    | Cea608Op::EndOfCaption { channel }
                    | Cea608Op::CarriageReturn { channel }
                    | Cea608Op::Backspace { channel }
                    | Cea608Op::TabOffset { channel, .. }
                    | Cea608Op::TextMode { channel } => *channel == Cea608Channel::Cc2,
                    Cea608Op::Pac(pac) => pac.channel == Cea608Channel::Cc2,
                }) {
                    st.facts.c608_cc2_frames += 1;
                }
                if frame
                    .ops
                    .iter()
                    .any(|op| matches!(op, Cea608Op::TextMode { .. }))
                {
                    st.facts.c608_text_mode_frames += 1;
                }

                // Process ops in exact wire order so same-frame `[EDM, PaintOn]` does not blind
                // the subsequent 5-frame `PaintOn(".") -> EDM` sync-dot wake detector.
                let mut saw_eoc_cc1 = false;
                for op in &frame.ops {
                    match op {
                        Cea608Op::Pac(pac) if pac.channel == Cea608Channel::Cc1 => {
                            *st.facts.caption_rows_cc1.entry(pac.row).or_default() += 1;
                            if let (Some(p), Some(out)) = (pts, deltas.as_deref_mut()) {
                                out.push(SignalDelta::CaptionRowObserved {
                                    program: prog,
                                    pts_90khz: p,
                                    row: pac.row,
                                });
                            }
                        }
                        Cea608Op::EndOfCaption { channel } if *channel == Cea608Channel::Cc1 => {
                            saw_eoc_cc1 = true;
                        }
                        Cea608Op::EraseDisplayedMemory { channel }
                            if *channel == Cea608Channel::Cc1 =>
                        {
                            if let Some(p) = pts {
                                for pp in &mut st.pending_paintons {
                                    if !pp.saw_edm_quickly {
                                        let dt = pts_delta_secs(pp.start_pts, p);
                                        if (0.0..=0.25).contains(&dt) {
                                            if pp.text.trim() == "." {
                                                pp.saw_edm_quickly = true;
                                                pp.is_sync_dot_wake = true;
                                                if let Some(out) = deltas.as_deref_mut() {
                                                    out.push(SignalDelta::SyncDotWakeObserved {
                                                        program: prog,
                                                        start_pts_90khz: pp.start_pts,
                                                        edm_pts_90khz: p,
                                                    });
                                                }
                                            } else if !pp.text.trim().is_empty() {
                                                pp.saw_edm_quickly = true;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        Cea608Op::Text { channel, text } if *channel == Cea608Channel::Cc1 => {
                            for pp in &mut st.pending_paintons {
                                if !text.is_empty() && pp.text.len() < 64 {
                                    pp.text.push_str(text);
                                }
                            }
                        }
                        Cea608Op::Mode { channel, mode } if *channel == Cea608Channel::Cc1 => {
                            let label = format!("{mode:?}");
                            *st.facts.c608_mode_counts.entry(label).or_default() += 1;
                            let prev_mode = st.current_cc1_mode;
                            st.current_cc1_mode = Some(*mode);

                            match mode {
                                Cea608Mode::RollUp(rows) => {
                                    if matches!(prev_mode, Some(Cea608Mode::PopOn)) && *rows == 2 {
                                        st.facts.rollup2_mid_popon_count += 1;
                                    }
                                    if let Some(p) = pts {
                                        if !matches!(prev_mode, Some(Cea608Mode::RollUp(_))) {
                                            if let Some(out) = deltas.as_deref_mut() {
                                                out.push(SignalDelta::RollUpEntered {
                                                    program: prog,
                                                    pts_90khz: p,
                                                    rows: *rows,
                                                    from_mode: prev_mode,
                                                });
                                            }
                                        }
                                        if st.first_rollup_pts.is_none() {
                                            st.first_rollup_pts = Some(p);
                                        }
                                        st.last_rollup_pts = Some(p);
                                        // Close pending RollUp exit if returning to RollUp.
                                        if let Some((exit_pts, target)) =
                                            st.pending_rollup_exit.take()
                                        {
                                            let dur = pts_delta_secs(exit_pts, p).max(0.0);
                                            let base = *st.facts.first_pts_90khz.get_or_insert(exit_pts);
                                            st.facts.rollup_exits.push(RollUpExitEvent {
                                                pts_90khz: exit_pts,
                                                rel_secs: pts_delta_secs(base, exit_pts),
                                                target_mode: target,
                                                sustained_non_rollup_secs: dur,
                                            });
                                        }
                                        // Close pending PaintOn pulses reverting into RollUp.
                                        for pp in st.pending_paintons.drain(..) {
                                            let pulse = PaintOnPulse {
                                                start_pts_90khz: pp.start_pts,
                                                start_rel_secs: pp.start_rel_secs,
                                                next_mode: Some(*mode),
                                                reversion_secs: Some(pts_delta_secs(
                                                    pp.start_pts,
                                                    p,
                                                )),
                                                is_sync_dot_wake: pp.is_sync_dot_wake,
                                                sample_text: pp.text,
                                                local_video_te: 0,
                                                local_video_cg: 0,
                                            };
                                            if let Some(out) = deltas.as_deref_mut() {
                                                out.push(SignalDelta::PaintOnClosed {
                                                    program: prog,
                                                    pulse: pulse.clone(),
                                                });
                                            }
                                            st.facts.painton_pulses.push(pulse);
                                        }
                                    }
                                }
                                Cea608Mode::PopOn => {
                                    if let Some(p) = pts {
                                        if st.first_popon_pts.is_none() {
                                            st.first_popon_pts = Some(p);
                                        }
                                        st.last_popon_pts = Some(p);
                                        // Catch both direct RollUp -> PopOn and RollUp -> PaintOn -> PopOn
                                        // live-overrun handoffs after a sustained initial RollUp phase.
                                        if st.saw_initial_rollup_phase {
                                            st.facts.c608_rollup_to_popon_handoffs += 1;
                                            st.saw_initial_rollup_phase = false;
                                        }
                                        if let Some(Cea608Mode::RollUp(rows)) = prev_mode {
                                            if st.pending_rollup_exit.is_none() {
                                                st.pending_rollup_exit = Some((p, *mode));
                                            }
                                            if let Some(out) = deltas.as_deref_mut() {
                                                out.push(SignalDelta::RollUpExited {
                                                    program: prog,
                                                    pts_90khz: p,
                                                    from_rows: rows,
                                                    to_mode: *mode,
                                                });
                                            }
                                        }
                                        for pp in st.pending_paintons.drain(..) {
                                            let pulse = PaintOnPulse {
                                                start_pts_90khz: pp.start_pts,
                                                start_rel_secs: pp.start_rel_secs,
                                                next_mode: Some(Cea608Mode::PopOn),
                                                reversion_secs: Some(pts_delta_secs(
                                                    pp.start_pts,
                                                    p,
                                                )),
                                                is_sync_dot_wake: pp.is_sync_dot_wake,
                                                sample_text: pp.text,
                                                local_video_te: 0,
                                                local_video_cg: 0,
                                            };
                                            if let Some(out) = deltas.as_deref_mut() {
                                                out.push(SignalDelta::PaintOnClosed {
                                                    program: prog,
                                                    pulse: pulse.clone(),
                                                });
                                            }
                                            st.facts.painton_pulses.push(pulse);
                                        }
                                    }
                                }
                                Cea608Mode::PaintOn => {
                                    if let Some(p) = pts {
                                        let base = *st.facts.first_pts_90khz.get_or_insert(p);
                                        if let Some(Cea608Mode::RollUp(rows)) = prev_mode {
                                            if st.pending_rollup_exit.is_none() {
                                                st.pending_rollup_exit = Some((p, *mode));
                                            }
                                            if let Some(out) = deltas.as_deref_mut() {
                                                out.push(SignalDelta::RollUpExited {
                                                    program: prog,
                                                    pts_90khz: p,
                                                    from_rows: rows,
                                                    to_mode: *mode,
                                                });
                                            }
                                        }
                                        // Close any earlier open PaintOn cue so consecutive PaintOn cues
                                        // do not accumulate text or fabricate long spans to a later PopOn.
                                        for pp in st.pending_paintons.drain(..) {
                                            let pulse = PaintOnPulse {
                                                start_pts_90khz: pp.start_pts,
                                                start_rel_secs: pp.start_rel_secs,
                                                next_mode: Some(Cea608Mode::PaintOn),
                                                reversion_secs: Some(pts_delta_secs(
                                                    pp.start_pts,
                                                    p,
                                                )),
                                                is_sync_dot_wake: pp.is_sync_dot_wake,
                                                sample_text: pp.text,
                                                local_video_te: 0,
                                                local_video_cg: 0,
                                            };
                                            if let Some(out) = deltas.as_deref_mut() {
                                                out.push(SignalDelta::PaintOnClosed {
                                                    program: prog,
                                                    pulse: pulse.clone(),
                                                });
                                            }
                                            st.facts.painton_pulses.push(pulse);
                                        }
                                        st.pending_paintons.push(PendingPaintOn {
                                            start_pts: p,
                                            start_rel_secs: pts_delta_secs(base, p),
                                            text: String::new(),
                                            saw_edm_quickly: false,
                                            is_sync_dot_wake: false,
                                        });
                                        if let Some(out) = deltas.as_deref_mut() {
                                            out.push(SignalDelta::PaintOnOpened {
                                                program: prog,
                                                pts_90khz: p,
                                            });
                                        }
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }

                if let (Some(p), Some(out)) = (pts, deltas.as_deref_mut()) {
                    if !frame.text.trim().is_empty() || saw_eoc_cc1 {
                        out.push(SignalDelta::CaptionTextObserved {
                            program: prog,
                            pts_90khz: p,
                            mode: st.current_cc1_mode,
                            text: frame.text.clone(),
                            end_of_caption: saw_eoc_cc1,
                        });
                    }
                }

                // Update frame-level mode counts and arm initial RollUp phase once >=20 frames & >=180s.
                match st.current_cc1_mode {
                    Some(Cea608Mode::RollUp(_)) => {
                        st.facts.c608_rollup_frames += 1;
                        if let (Some(first), Some(cur)) = (st.first_rollup_pts, pts) {
                            let span = pts_delta_secs(first, cur);
                            if st.facts.c608_rollup_frames >= 20
                                && span >= 180.0
                                && st.facts.c608_popon_frames < 5
                            {
                                st.saw_initial_rollup_phase = true;
                            }
                        }
                    }
                    Some(Cea608Mode::PopOn) => st.facts.c608_popon_frames += 1,
                    Some(Cea608Mode::PaintOn) => st.facts.c608_painton_frames += 1,
                    None => {}
                }
            }
            WireEvent::Cea708Packet(pkt) => {
                let Some(prog) = rec.program else { return };
                let pts = rec.stream_time.pts_90khz;
                let st = self.program_state(prog);
                if st.facts.video_pid.is_none() {
                    st.facts.video_pid = rec.pid;
                }
                let base = pts.map(|p| *st.facts.first_pts_90khz.get_or_insert(p));

                for sv in &pkt.services {
                    let svc = sv.service_number;
                    if svc > 6 {
                        *st.facts.cea708_extended_services.entry(svc).or_default() += 1;
                    }
                    let stats = st.facts.cea708_service_stats.entry(svc).or_default();
                    stats.total_blocks += 1;

                    let mut has_non_ws_text = false;
                    let mut has_define_window = false;
                    for cmd in &sv.commands {
                        match cmd {
                            Cea708Command::DefineWindow(w) if (1..=6).contains(&svc) => {
                                has_define_window = true;
                                st.facts.cea708_dw_total += 1;
                                *st.facts.cea708_dw_cols.entry(w.col_count).or_default() += 1;
                                if w.relative_positioning {
                                    st.facts.cea708_dw_relative_count += 1;
                                }
                                if w.anchor_vertical == 99 {
                                    st.facts.cea708_dw_anchor_v_99_count += 1;
                                }
                            }
                            Cea708Command::Reset => {
                                st.facts.cea708_reset_count += 1;
                            }
                            Cea708Command::ClearWindows { mask } if *mask == 0xFF => {
                                *st.facts.clw_all_counts_by_service.entry(svc).or_default() += 1;
                                if let Some(p) = pts {
                                    if (1..=6).contains(&svc) {
                                        // Group s1..s6 CLW(0xFF) within 280ms into one burst (INV-305;
                                        // covers 6 consecutive 1080i frames = 166.8ms + cadence jitter).
                                        // Drop incomplete stale windows or duplicate-service restarts so
                                        // rapid >= 3.6 Hz (<= 280ms) wipe trains never drop bursts.
                                        let flush_prev = st.pending_clw_burst.as_ref().is_some_and(
                                            |(b_pts, svcs, _)| {
                                                pts_delta_secs(*b_pts, p).abs() > 0.28
                                                    || svcs.contains(&svc)
                                            },
                                        );
                                        if flush_prev {
                                            st.pending_clw_burst = None;
                                        }
                                        let is_ru = matches!(
                                            st.current_cc1_mode,
                                            Some(Cea608Mode::RollUp(_))
                                        );
                                        let entry = st
                                            .pending_clw_burst
                                            .get_or_insert_with(|| (p, BTreeSet::new(), is_ru));
                                        entry.1.insert(svc);
                                        // Complete immediately once all 6 services (1..=6) have arrived
                                        // so live consumers get 0ms latency instead of waiting for the next CLW.
                                        if entry.1.len() == 6 {
                                            if let Some((b_pts, svcs, in_ru)) =
                                                st.pending_clw_burst.take()
                                            {
                                                let b = base.unwrap_or(b_pts);
                                                let burst = ClwBurst {
                                                    pts_90khz: b_pts,
                                                    rel_secs: pts_delta_secs(b, b_pts),
                                                    services: svcs.into_iter().collect(),
                                                    in_rollup_mode: in_ru,
                                                };
                                                if let Some(out) = deltas.as_deref_mut() {
                                                    out.push(SignalDelta::ClwBurstCompleted {
                                                        program: prog,
                                                        burst: burst.clone(),
                                                    });
                                                }
                                                st.facts.multi_service_clw_bursts.push(burst);
                                            }
                                        }
                                    }
                                }
                            }
                            Cea708Command::DeleteWindows { mask } if *mask == 0xFF => {
                                *st.facts.dlw_all_counts_by_service.entry(svc).or_default() += 1;
                            }
                            Cea708Command::Text { text } if !text.trim().is_empty() => {
                                has_non_ws_text = true;
                            }
                            _ => {}
                        }
                    }

                    // Full-block silence tracking (all blocks AND non-whitespace text blocks).
                    if let (Some(p), Some(b)) = (pts, base) {
                        let prev_gap_secs = if let Some(prev) = st.last_block_pts_by_svc.insert(svc, p) {
                            let gap = pts_delta_secs(prev, p);
                            if gap > stats.max_block_gap_secs {
                                stats.max_block_gap_secs = gap;
                            }
                            if gap >= 60.0 {
                                stats.block_gaps_ge_60s.push((
                                    pts_delta_secs(b, prev),
                                    pts_delta_secs(b, p),
                                    gap,
                                ));
                            }
                            Some(gap)
                        } else {
                            None
                        };
                        if has_non_ws_text {
                            stats.text_blocks += 1;
                            if let Some(prev) = st.last_text_pts_by_svc.insert(svc, p) {
                                let gap = pts_delta_secs(prev, p);
                                if gap > stats.max_text_gap_secs {
                                    stats.max_text_gap_secs = gap;
                                }
                            }
                        }
                        if let Some(out) = deltas.as_deref_mut() {
                            out.push(SignalDelta::Cea708ServiceBlockObserved {
                                program: prog,
                                pts_90khz: p,
                                service: svc,
                                has_define_window,
                                has_text: has_non_ws_text,
                                prev_gap_secs,
                            });
                        }
                    }
                }
            }
            WireEvent::Scte35Section { info, .. } => {
                let Some(prog) = rec.program else { return };
                let st = self.program_state(prog);
                let pts = rec.stream_time.pts_90khz;
                let rel = pts.and_then(|p| st.facts.first_pts_90khz.map(|b| pts_delta_secs(b, p)));
                let command_name = match info.splice_command_type {
                    0x00 => "splice_null",
                    0x04 => "splice_schedule",
                    0x05 => "splice_insert",
                    0x06 => "time_signal",
                    0x07 => "bandwidth_reservation",
                    0xFF => "private_command",
                    _ => "unknown",
                };
                st.facts.scte35_events.push(Scte35Fact {
                    pts_90khz: pts,
                    rel_secs: rel,
                    splice_command_type: info.splice_command_type,
                    command_name: command_name.to_string(),
                    splice_event_id: info.splice_event_id,
                    out_of_network: info.out_of_network,
                });
            }
        }
    }

    /// Finalizes pending spans, correlates local video-PID `TE`/`CG` windows, and computes
    /// honest session completeness (`!truncated_input && (end_reason.is_some() || SessionEnded)`).
    pub fn finish(self, truncated_input: bool) -> SessionFacts {
        let mut rf = self.rf;
        rf.tuner = summarize_tuner_telemetry(&self.tuner_samples);
        if let Some(p) = self.session_ended_packets {
            if p > 0 {
                rf.packets_seen = p;
            }
        }
        let session_complete = !truncated_input
            && (self.manifest.end_reason.is_some()
                || (self.observed_session_ended && rf.packets_seen > 0));

        let mut programs = BTreeMap::new();
        for (prog_num, mut st) in self.programs {
            // Flush any trailing un-reverted PaintOn pulses.
            for pp in st.pending_paintons.drain(..) {
                st.facts.painton_pulses.push(PaintOnPulse {
                    start_pts_90khz: pp.start_pts,
                    start_rel_secs: pp.start_rel_secs,
                    next_mode: None,
                    reversion_secs: None,
                    is_sync_dot_wake: pp.is_sync_dot_wake,
                    sample_text: pp.text,
                    local_video_te: 0,
                    local_video_cg: 0,
                });
            }
            // Flush trailing RollUp exit.
            if let (Some((exit_pts, target)), Some(last_pts)) =
                (st.pending_rollup_exit.take(), st.facts.last_pts_90khz)
            {
                let base = st.facts.first_pts_90khz.unwrap_or(exit_pts);
                st.facts.rollup_exits.push(RollUpExitEvent {
                    pts_90khz: exit_pts,
                    rel_secs: pts_delta_secs(base, exit_pts),
                    target_mode: target,
                    sustained_non_rollup_secs: pts_delta_secs(exit_pts, last_pts).max(0.0),
                });
            }
            // Discard any incomplete trailing CLW burst (< 6 services).
            st.pending_clw_burst = None;

            // Partition synchronized s1..s6 CLW(0xFF) bursts into isolated local splice-flushes
            // vs. rapid `< 2.0s` (`>= 3` bursts) screen-wipe trains (e.g. delayed-live music specials).
            let raw_bursts = std::mem::take(&mut st.facts.multi_service_clw_bursts);
            let mut groups: Vec<Vec<ClwBurst>> = Vec::new();
            for b in raw_bursts {
                let joins_prev = groups.last().and_then(|g| g.last()).is_some_and(|prev| {
                    let dt = pts_delta_secs(prev.pts_90khz, b.pts_90khz);
                    (0.0..2.0).contains(&dt)
                });
                if joins_prev {
                    groups.last_mut().unwrap().push(b);
                } else {
                    groups.push(vec![b]);
                }
            }
            for g in groups {
                if g.len() >= 3 {
                    let first = &g[0];
                    let last = g.last().unwrap();
                    st.facts.clw_wipe_trains.push(ClwWipeTrain {
                        start_pts_90khz: first.pts_90khz,
                        start_rel_secs: first.rel_secs,
                        end_rel_secs: last.rel_secs,
                        burst_count: g.len(),
                    });
                } else {
                    st.facts.multi_service_clw_bursts.extend(g);
                }
            }

            // Compute RollUp / PopOn active spans using signed 33-bit PTS.
            if let (Some(a), Some(b)) = (st.first_rollup_pts, st.last_rollup_pts) {
                st.facts.c608_rollup_span_secs = pts_delta_secs(a, b).max(0.0);
            }
            if let (Some(a), Some(b)) = (st.first_popon_pts, st.last_popon_pts) {
                st.facts.c608_popon_span_secs = pts_delta_secs(a, b).max(0.0);
            }

            // Build complete AFD toggle spans (e.g., 8 -> 0 -> 8) requiring a leading non-0 state
            // so captures starting mid-insert are not mistaken for short toggle anomalies (INV-308).
            if st.facts.afd_events.len() >= 3 {
                let mut spans = Vec::new();
                for triple in st.facts.afd_events.windows(3) {
                    let (pre, a, b) = (&triple[0], &triple[1], &triple[2]);
                    if pre.code.is_some_and(|c| c != 0)
                        && a.code == Some(0)
                        && b.code.is_some_and(|c| c != 0)
                    {
                        let dur = pts_delta_secs(a.pts_90khz, b.pts_90khz);
                        if dur > 0.0 {
                            let has_caps = st.facts.caption_text_pts.iter().any(|&cp| {
                                pts_delta_90khz(a.pts_90khz, cp) >= 0
                                    && pts_delta_90khz(cp, b.pts_90khz) >= 0
                            });
                            spans.push(AfdToggleSpan {
                                start_pts_90khz: a.pts_90khz,
                                end_pts_90khz: b.pts_90khz,
                                start_rel_secs: a.rel_secs,
                                end_rel_secs: b.rel_secs,
                                duration_secs: dur,
                                code: 0,
                                had_captions_inside: has_caps,
                            });
                        }
                    }
                }
                st.facts.afd_toggle_spans = spans;
            }

            // Correlate local video-PID TE/CG bursts on PaintOn pulses and XDS events.
            if let Some(vpid) = st.facts.video_pid {
                for pulse in &mut st.facts.painton_pulses {
                    let (te, cg) =
                        rf.count_pid_errors_in_window(vpid, pulse.start_pts_90khz, -1.5, 6.0);
                    pulse.local_video_te = te;
                    pulse.local_video_cg = cg;
                }
                for xr in &mut st.facts.xds_ratings {
                    let (te, cg) = rf.count_pid_errors_in_window(vpid, xr.pts_90khz, -3.0, 3.0);
                    xr.local_video_te = te;
                    xr.local_video_cg = cg;
                }
                let mut near = 0usize;
                for &inv_pts in &st.invalid_xds_pts {
                    let (te, cg) = rf.count_pid_errors_in_window(vpid, inv_pts, -3.0, 3.0);
                    if te > 0 || cg > 0 {
                        near += 1;
                    }
                }
                st.facts.xds_invalid_near_rf_burst = near;
            }

            programs.insert(prog_num, st.facts);
        }

        SessionFacts {
            manifest: self.manifest,
            truncated_input,
            observed_session_ended: self.observed_session_ended,
            session_complete,
            total_records: self.total_records,
            rf,
            psip: self.psip,
            programs,
        }
    }
}

/// Summarizes `TunerTelemetry` samples and detects sustained physical RF step-drops
/// (e.g., antenna falling off wall) by comparing adjacent 4-sample rolling medians.
fn summarize_tuner_telemetry(samples: &[RawTunerSample]) -> TunerRfStats {
    if samples.is_empty() {
        return TunerRfStats::default();
    }
    let mut ss_vals: Vec<u8> = samples.iter().filter_map(|s| s.ss).collect();
    let mut snq_vals: Vec<u8> = samples.iter().filter_map(|s| s.snq).collect();
    let seq_vals: Vec<u8> = samples.iter().filter_map(|s| s.seq).collect();
    ss_vals.sort_unstable();
    snq_vals.sort_unstable();

    let med = |sorted: &[u8]| -> Option<u8> {
        let n = sorted.len();
        if n == 0 {
            None
        } else if n % 2 == 1 {
            Some(sorted[n / 2])
        } else {
            Some(((u16::from(sorted[n / 2 - 1]) + u16::from(sorted[n / 2])) / 2) as u8)
        }
    };

    // Detect sustained step drops: compare true symmetric 4-sample rolling medians immediately
    // before index `i` and starting at `i`, paired with 2-sample onset confirmation.
    // Retains `seq == 0` samples so permanent lock-loss falls are caught while single-sample
    // lock transients are rejected by the 4-sample post median and onset check.
    let valid: Vec<(i64, u8, u8)> = samples
        .iter()
        .filter_map(|s| {
            let ss = s.ss?;
            let snq = match (s.snq, s.seq) {
                (Some(q), _) => q,
                (None, Some(0)) => 0,
                (None, _) => return None,
            };
            Some((s.observed_at_utc_ms, ss, snq))
        })
        .collect();

    let mut step_drops = Vec::new();
    let w = 4usize;
    let mut i = w;
    while i + w <= valid.len() {
        let mut pre_ss: Vec<u8> = valid[i - w..i].iter().map(|x| x.1).collect();
        let mut post_ss: Vec<u8> = valid[i..i + w].iter().map(|x| x.1).collect();
        let mut pre_snq: Vec<u8> = valid[i - w..i].iter().map(|x| x.2).collect();
        let mut post_snq: Vec<u8> = valid[i..i + w].iter().map(|x| x.2).collect();
        pre_ss.sort_unstable();
        post_ss.sort_unstable();
        pre_snq.sort_unstable();
        post_snq.sort_unstable();
        let ss_b = med(&pre_ss).unwrap_or(0);
        let ss_a = med(&post_ss).unwrap_or(0);
        let snq_b = med(&pre_snq).unwrap_or(0);
        let snq_a = med(&post_snq).unwrap_or(0);

        let is_drop = |ss_cur: u8, snq_cur: u8| -> bool {
            let ds = ss_b.saturating_sub(ss_cur);
            let dq = snq_b.saturating_sub(snq_cur);
            ds >= 5 || (dq >= 12 && ds >= 2)
        };
        let sustained_drop = is_drop(ss_a, snq_a);
        // Require BOTH `valid[i]` and `valid[i + 1]` to be dropped so a 1-sample glitch just
        // ahead of a real drop does not steal the real transition's timestamp.
        let onset_confirmed = is_drop(valid[i].1, valid[i].2) && is_drop(valid[i + 1].1, valid[i + 1].2);
        if sustained_drop && onset_confirmed {
            step_drops.push(TunerStepDrop {
                observed_at_utc_ms: valid[i].0,
                ss_before: ss_b,
                ss_after: ss_a,
                snq_before: snq_b,
                snq_after: snq_a,
            });
            // Skip past this settled transition window so one physical fall emits one drop.
            i += w;
        } else {
            i += 1;
        }
    }

    TunerRfStats {
        samples: samples.len(),
        ss_min: ss_vals.first().copied(),
        ss_median: med(&ss_vals),
        ss_max: ss_vals.last().copied(),
        snq_min: snq_vals.first().copied(),
        snq_median: med(&snq_vals),
        snq_max: snq_vals.last().copied(),
        seq_min: seq_vals.iter().copied().min(),
        zero_seq_samples: seq_vals.iter().filter(|&&v| v == 0).count(),
        step_drops,
    }
}
