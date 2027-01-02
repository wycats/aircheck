//! `aircheck-truth`: pure sans-I/O ATSC 1.0 streaming and retrospective broadcast-truth engine (`RFC 0003`).
//!
//! Consumes the exact same `CorpusRecord` stream produced offline by `aircheck ingest` and live
//! by `aircheck capture`, keeping fallible `SchedulePriors`, `StationProfileSet` baselines, and
//! observed wire signals strictly decoupled.

pub mod edl;
pub mod engine;
pub mod types;

pub use edl::format_edl;
pub use engine::BroadcastTruthEngine;
pub use types::{
    BlindSpot, BreakSpan, BroadcastRegime, ClwBurstRole, Confidence, CoverageAssessment,
    CoverageClass, EvidenceRef, OverrunWindow, PreemptionNotice, ProgramSegment,
    ProgramTruthTimeline, TargetAiringWindow, TruthConfig, TruthEvent, TruthEventKind,
    TruthTimeline, UnverifiedWindow,
};
