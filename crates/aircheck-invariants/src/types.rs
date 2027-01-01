//! Core verdict, epistemic-tier, triage, and audit-report types for `aircheck-invariants`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Epistemic maturity tier mirroring `docs/canon/broadcast-signal-invariants.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EpistemicTier {
    Tier1,
    Tier2,
    Tier2Candidate,
    Tier3,
}

/// Outcome of evaluating a single canon invariant over a session/program.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    /// Preconditions verified, RF gate passed, invariant holds.
    Pass,
    /// Preconditions verified, RF gate passed, invariant broken.
    Violated,
    /// Assertion failed under a pre-scheduled prior (`external_epg` or `psip_only`)
    /// that conflicts with a positive live-regime wire contradiction (likely overrun,
    /// preemption, or stale guide). Never emitted under `manual_curated` or when
    /// `PopOn` captions confirm the expected scripted/syndicated regime.
    ContextSuspect,
    /// Session or local event window failed the invariant's RF/parser cleanliness
    /// gate (TE% threshold, local video-PID TE/CG burst, `GopBufferOverflow > 0`,
    /// incomplete/crashed session, or truncated `events.jsonl.zst` tail).
    UnverifiedRf,
    /// Session genre, capture scope, or station ad-bus mode lies outside the
    /// invariant's documented scope.
    Inapplicable,
}

/// Operator-facing output categorization matching RFC 0002.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriageBand {
    Fail,
    Anomaly,
    Drift,
    ContextSuspect,
    UnverifiedRf,
    QueueProgress,
}

/// Structured evaluation outcome for one canon invariant on one session or program.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InvariantOutcome {
    pub invariant_id: String,
    pub tier: EpistemicTier,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<u16>,
    pub verdict: Verdict,
    pub summary: String,
    /// Structured numerator/denominator counts and exact `pts_90khz` witnesses.
    pub evidence: serde_json::Value,
}

impl InvariantOutcome {
    /// Maps this invariant verdict to its operator triage band (or `None` for clean `Pass`/`Inapplicable`).
    pub fn triage_band(&self) -> Option<TriageBand> {
        match (self.tier, self.verdict) {
            (_, Verdict::Pass | Verdict::Inapplicable) => None,
            (_, Verdict::ContextSuspect) => Some(TriageBand::ContextSuspect),
            (_, Verdict::UnverifiedRf) => Some(TriageBand::UnverifiedRf),
            (EpistemicTier::Tier1, Verdict::Violated) => Some(TriageBand::Fail),
            (
                EpistemicTier::Tier2 | EpistemicTier::Tier2Candidate | EpistemicTier::Tier3,
                Verdict::Violated,
            ) => Some(TriageBand::Anomaly),
        }
    }
}

/// Steady-state capability divergence against a local `StationProfile` baseline.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DriftFinding {
    pub profile_id: String,
    pub field: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<u16>,
    pub expected: serde_json::Value,
    pub observed: serde_json::Value,
    pub summary: String,
}

/// RF and completeness gate enforced uniformly by every invariant predicate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RfGate {
    /// Maximum acceptable session-wide `transport_errors / packets_seen` rate (e.g., `0.0015` = `0.15%`).
    pub max_session_te_rate: Option<f64>,
    /// Require zero `DiscontinuityKind::GopBufferOverflow` events.
    pub require_zero_gop_overflow: bool,
    /// Require non-truncated input and clean session completion (`end_reason.is_some()` or `SessionEnded` with packets).
    pub require_complete_session: bool,
}

impl RfGate {
    pub const PARSER_ONLY: Self = Self {
        max_session_te_rate: None,
        require_zero_gop_overflow: false,
        require_complete_session: false,
    };

    pub const CLEAN_RF: Self = Self {
        max_session_te_rate: Some(0.0015),
        require_zero_gop_overflow: true,
        require_complete_session: true,
    };

    pub const OBSERVATIONAL: Self = Self {
        max_session_te_rate: None,
        require_zero_gop_overflow: false,
        require_complete_session: false,
    };
}

/// Runtime options governing audit evaluation and exit codes.
#[derive(Debug, Clone, Default)]
pub struct AuditOptions {
    /// Optional explicit `ProgramProfile.id` binding for offline `SingleProgram` recordings.
    pub explicit_profile_id: Option<String>,
    /// Treat `GopBufferOverflow` in pre-anchor-interval legacy archives as `UnverifiedRf` instead of `INV-104` `FAIL`.
    pub allow_legacy_gop_overflow: bool,
    /// Elevate `CONTEXT_SUSPECT` and `UNVERIFIED_RF` diagnostic callouts to exit code `4`.
    pub strict: bool,
    /// Omit all-green sessions and partial `QUEUE_PROGRESS` (`< target`) from Markdown output.
    pub only_exceptions: bool,
}

/// Progress counter for one Active Falsification Queue replication gate.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueueProgressItem {
    pub queue_item: String,
    pub invariant_id: String,
    pub subject: String,
    pub observed: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<usize>,
    pub reached: bool,
    pub summary: String,
}

/// Complete audit output for a single corpus session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionAuditReport {
    pub session_id: String,
    pub source_label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rf_channel: Option<u16>,
    pub started_at_utc_ms: i64,
    pub packets_seen: u64,
    pub te_rate: f64,
    pub gop_buffer_overflows: u64,
    pub session_complete: bool,
    pub guide_source: crate::context::GuideSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_multiplex_profile: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub matched_program_profiles: BTreeMap<u16, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tuner_rf: Option<crate::facts::TunerRfStats>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prior_disagreements: Vec<crate::context::PriorDisagreement>,
    pub outcomes: Vec<InvariantOutcome>,
    pub drift: Vec<DriftFinding>,
}

impl SessionAuditReport {
    pub fn count_band(&self, band: TriageBand) -> usize {
        match band {
            TriageBand::Drift => self.drift.len(),
            TriageBand::QueueProgress => 0,
            other => self
                .outcomes
                .iter()
                .filter(|o| o.triage_band() == Some(other))
                .count(),
        }
    }

    pub fn has_exceptions_or_diagnostics(&self) -> bool {
        !self.drift.is_empty()
            || !self.prior_disagreements.is_empty()
            || self.outcomes.iter().any(|o| o.triage_band().is_some())
    }
}

/// Aggregate multi-session audit report returned by `aircheck audit`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchAuditReport {
    pub sessions: Vec<SessionAuditReport>,
    pub fail_count: usize,
    pub anomaly_count: usize,
    pub drift_count: usize,
    pub context_suspect_count: usize,
    pub unverified_rf_count: usize,
    pub queue_progress: Vec<QueueProgressItem>,
    pub exit_code: i32,
}

/// Process exit codes conforming to RFC 0002 strict precedence (`1 > 2 > 3 > 4 > 0`).
pub mod exit_codes {
    pub const CLEAN: i32 = 0;
    pub const RUNTIME_ERROR: i32 = 1;
    pub const FAIL: i32 = 2;
    pub const ANOMALY: i32 = 3;
    pub const DRIFT: i32 = 4;
}
