//! Typed broadcast-truth data model (`RFC 0003`).

use std::collections::BTreeMap;

use aircheck_invariants::{PriorDisagreement, SessionContext, StationProfileSet, XdsAdBusMode};
use aircheck_wire::Cea608Mode;
use serde::{Deserialize, Serialize};

/// High-level broadcast state classified for one MPEG program.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BroadcastRegime {
    /// Target or scheduled program content is actively airing.
    ProgramActive,
    /// Commercial break (national pod, syndicator barter pod, or local affiliate avail).
    CommercialBreak,
    /// Live programming (typically sports or live event) continues past a scheduled
    /// non-live program boundary while static guides / PMT 0x87 claim the next show began.
    LiveOverrun,
    /// Independent schedule or upstream metadata indicates the scheduled airing was
    /// replaced by breaking news, a holiday special, or an alternate program.
    SchedulePreempted,
    /// Insufficient clean wire evidence (cold start, RF corruption, parser overflow,
    /// tuner lock loss, or ambiguous unprofiled feed) to assert a concrete regime.
    Uncertain,
}

/// Discrete confidence tier grounded in signal corroboration and RF cleanliness.
/// Ordered lowest to highest so `observed >= required` holds directly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    /// Degraded by partial station capability, local RF noise, or unprofiled fallback.
    Low,
    /// Single-signal onset awaiting confirmation (e.g., initial PaintOn before XdsSilence,
    /// or isolated CLW barter-pod entry awaiting PaintOn / XDS -> None).
    Medium,
    /// Corroborated by >= 2 independent signals (or a single profiled high-precision boundary)
    /// under clean local RF.
    High,
}

/// Role played by an isolated synchronized `s1..s6 CLW(0xFF)` burst (`INV-305`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClwBurstRole {
    LocalAvailEdge,
    BarterPodEntry,
    LiveRollUpClear,
}

/// Exact provenance tag identifying which wire or schedule mechanism contributed to a decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EvidenceRef {
    XdsRatingTransition {
        from: Option<String>,
        to: String,
    },
    XdsRatingState {
        rating: Option<String>,
    },
    XdsSubratingShift {
        rating: String,
        flags: String,
    },
    XdsProgramName {
        name: String,
    },
    XdsMicroBlink {
        duration_ms: u32,
    },
    XdsSilence {
        silent_seconds: u64,
        last_vchip_pts_90khz: Option<u64>,
    },
    XdsResumed {
        silent_seconds: u64,
    },
    PaintOnPulse {
        reversion_ms: Option<u32>,
        is_sync_dot_wake: bool,
    },
    RollUpTransition {
        from_rows: u8,
        to_mode: Cea608Mode,
    },
    SustainedRollUp {
        rows: u8,
        duration_secs: u32,
    },
    MultiServiceClwBurst {
        role: ClwBurstRole,
    },
    AfdToggle {
        from: u8,
        to: u8,
        duration_ms: Option<u32>,
    },
    Cea708ServiceSilence {
        service: u8,
        gap_secs: u32,
    },
    Cea708ServiceResumed {
        service: u8,
    },
    PriorDisagreement {
        external_titles: Vec<String>,
        psip_titles: Vec<String>,
    },
    SyndicatedHandoffCue {
        cue: String,
    },
    RfDegradation {
        detail: String,
    },
}

/// Category of real-time incremental `TruthEvent`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TruthEventKind {
    RegimeEntered,
    ConfidenceUpgraded,
    AnchorRefined,
    PriorDisagreementDetected,
}

/// Zero-latency append-only real-time broadcast-truth event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TruthEvent {
    pub seq: u64,
    pub program: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_channel: Option<String>,
    pub kind: TruthEventKind,
    pub regime: BroadcastRegime,
    pub confidence: Confidence,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pts_90khz: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rel_secs: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at_utc_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stt_utc_ms: Option<i64>,
    /// Optional earlier anchor when a delayed confirmation (such as 30s XdsSilence or
    /// `UpstreamAbsent` >300s `PopOn` overrun handoff) pinpoints the true boundary ahead
    /// of detection time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchored_pts_90khz: Option<u64>,
    #[serde(default)]
    pub evidence: Vec<EvidenceRef>,
}

/// Ordered from lowest to highest cut-replacement actionability so `observed >= required` holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoverageClass {
    /// Continuous-PaintOn stream (`FALSIFIED-002`), zero usable structural signals, severe RF
    /// loss, `GopBufferOverflow > 0`, or truncated/incomplete capture.
    Unsupported,
    /// Clean RF where captioned national/network pods are detectable or only a subset of breaks
    /// has non-caption boundaries (`UpstreamAbsent`, AFD-only partial recall, or `InjectsNone`
    /// network-only promo tails). Safe for slice-only fallback; full replacement defers.
    Partial,
    /// Clean RF with verified non-caption boundary coverage across breaks (`InjectsNone` +
    /// `CLW`/`PaintOn`, clean `SilentVanc` `XdsSilence`/`XdsResumed`, or spotless non-commercial
    /// continuous-`XDS` programming with `0` breaks). Safe to replace video Comskip.
    Full,
}

/// Typed structural blind spot recorded alongside `CoverageClass`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlindSpot {
    NoLocalAvailBoundary,
    UncaptionedNetworkPromoTail,
    DegradedRf,
    TruncatedCapture,
    ContinuousPaintOnStream,
}

/// Honest coverage report deciding whether commercial cuts can safely replace full-file Comskip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoverageAssessment {
    pub class: CoverageClass,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_xds_ad_bus: Option<XdsAdBusMode>,
    #[serde(default)]
    pub observed_signals: Vec<String>,
    #[serde(default)]
    pub blind_spots: Vec<BlindSpot>,
    pub recommend_comskip_fallback: bool,
}

/// Explicit unverified inter-caption / blind-spot window (e.g. CBS uncaptioned local avails
/// or FOX 63–79s uncaptioned network promo tails) usable for slice-only fallback.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnverifiedWindow {
    pub start_pts_90khz: u64,
    pub end_pts_90khz: u64,
    pub start_secs: f64,
    pub end_secs: f64,
    pub reason: BlindSpot,
}

/// Resolved bounds of a target airing inside a padded or multi-show recording.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TargetAiringWindow {
    pub title: String,
    pub start_pts_90khz: u64,
    pub end_pts_90khz: u64,
    pub start_secs: f64,
    pub end_secs: f64,
    pub confidence: Confidence,
    pub complete: bool,
}

/// Retrospective finalized commercial break span.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BreakSpan {
    pub start_pts_90khz: u64,
    pub end_pts_90khz: u64,
    pub start_secs: f64,
    pub end_secs: f64,
    pub duration_secs: f64,
    pub confidence: Confidence,
    pub entry_evidence: Vec<EvidenceRef>,
    pub exit_evidence: Vec<EvidenceRef>,
    /// True if `end_pts_90khz` was clamped ahead of raw XDS restoration due to early
    /// returning `PopOn` dialogue captions (e.g. FOX `+4.86s` production-card lag).
    pub exit_clamped: bool,
    /// Unclamped wire splice exit (e.g. raw XDS restoration PTS) when `exit_clamped`
    /// or when a silent return bumper precedes spoken captions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_exit_pts_90khz: Option<u64>,
    /// First post-break program caption EOC/text frame, enabling consumers to preserve or
    /// trim uncaptioned return bumpers (`~19s` syndicated bumper, `FALSIFIED-001`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_post_break_caption_pts_90khz: Option<u64>,
    /// Optional unverified trailing window immediately following the verified captioned
    /// half of this break.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unverified_tail: Option<UnverifiedWindow>,
}

/// Contiguous regime segment partitioning a program's timeline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProgramSegment {
    pub start_pts_90khz: u64,
    pub end_pts_90khz: u64,
    pub start_secs: f64,
    pub end_secs: f64,
    pub regime: BroadcastRegime,
    pub confidence: Confidence,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_xds_rating: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_xds_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled_title: Option<String>,
}

/// Detected live-programming overrun delaying a scheduled non-live program.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OverrunWindow {
    pub scheduled_title: String,
    pub scheduled_start_utc_s: i64,
    pub detected_pts_90khz: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff_pts_90khz: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overrun_secs: Option<f64>,
    pub evidence: Vec<EvidenceRef>,
}

/// Detected material title conflict between `ExternalEpg` and on-wire `PSIP EIT`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreemptionNotice {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at_pts_90khz: Option<u64>,
    pub disagreement: PriorDisagreement,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_xds_title: Option<String>,
}

/// Retrospective finalized broadcast-truth timeline for one MPEG program.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProgramTruthTimeline {
    pub program: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_profile_id: Option<String>,
    /// Container/session time-zero PTS anchor used to compute all `*_secs` fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_pts_90khz: Option<u64>,
    pub coverage: CoverageAssessment,
    /// Complete contiguous regime partition across the session (including `CommercialBreak`).
    pub segments: Vec<ProgramSegment>,
    /// Cut-enriched commercial break list corresponding to `CommercialBreak` intervals.
    pub breaks: Vec<BreakSpan>,
    /// Unverified inter-caption / blind-spot windows available for slice-only fallback.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unverified_windows: Vec<UnverifiedWindow>,
    /// Optional resolved bounds of the target show on padded or multi-show recordings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_window: Option<TargetAiringWindow>,
    pub overruns: Vec<OverrunWindow>,
    pub preemptions: Vec<PreemptionNotice>,
}

/// Retrospective finalized timeline across all observed programs in a session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TruthTimeline {
    pub session_id: String,
    pub source_label: String,
    pub programs: BTreeMap<u16, ProgramTruthTimeline>,
}

/// Configuration for `BroadcastTruthEngine`.
#[derive(Debug, Clone)]
pub struct TruthConfig {
    /// Optional external schedule prior (`context.json`); on-wire PSIP EIT is always
    /// folded in dynamically as records arrive.
    pub external_context: Option<SessionContext>,
    /// Optional local station capability catalog (`profiles.json`).
    pub profiles: Option<StationProfileSet>,
    /// Optional explicit `ProgramProfile` ID binding (`(target_program, profile_id)`),
    /// where `None` targets a sole observed program for offline single-program files.
    pub explicit_profile_override: Option<(Option<u16>, String)>,
    /// Optional target program title used in `finalize()` to resolve `TargetAiringWindow`
    /// on padded recordings without making the streaming state machine show-aware.
    pub target_title: Option<String>,
    /// Minimum sustained contradiction duration before emitting `LiveOverrun` (default: 90s).
    pub overrun_confirm_secs: f64,
    /// Maximum plausible commercial-break duration before treating an unrated span as a
    /// live segment rather than an ad pod (`INV-303`, default: 300s).
    pub max_local_avail_secs: f64,
    /// Enable bounded-memory rolling pruning for continuous 24/7 live watchers (`aircheck watch`),
    /// avoiding unbounded offline history retention and 26.5-hour 33-bit PTS wraparound aliasing.
    pub live_streaming_mode: bool,
}

impl Default for TruthConfig {
    fn default() -> Self {
        Self {
            external_context: None,
            profiles: None,
            explicit_profile_override: None,
            target_title: None,
            overrun_confirm_secs: 90.0,
            max_local_avail_secs: 300.0,
            live_streaming_mode: false,
        }
    }
}
