//! Market-agnostic `StationProfileSet` (`MultiplexProfile` + per-program `ProgramProfile`),
//! conjunctive `AND` profile resolution, steady-state `compare_profile_drift`, and
//! `--emit-profiles` candidate synthesis.

use std::collections::{BTreeMap, BTreeSet};

use aircheck_wire::pts_delta_secs;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::context::{GuideSource, SessionContext};
use crate::facts::{ProgramFacts, SessionFacts};
use crate::types::DriftFinding;

pub const PROFILE_SCHEMA_VERSION: u32 = 1;

/// Top-level station profile catalog (`profiles.json`, schema v1).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StationProfileSet {
    pub schema_version: u32,
    #[serde(default)]
    pub multiplexes: Vec<MultiplexProfile>,
}

/// Inclusive integer range for steady-state drift checks (e.g., `stt_skew_ms`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RangeI64 {
    pub min: i64,
    pub max: i64,
}

impl RangeI64 {
    pub fn contains(self, val: i64) -> bool {
        val >= self.min && val <= self.max
    }
}

/// Conjunctive (`AND`) matcher for an ATSC 1.0 physical RF multiplex.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MultiplexMatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rf_channel: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport_stream_id: Option<u16>,
}

impl MultiplexMatch {
    pub fn specificity(&self) -> usize {
        usize::from(self.rf_channel.is_some()) + usize::from(self.transport_stream_id.is_some())
    }

    pub fn matches(&self, rf: Option<u16>, tsid: Option<u16>) -> bool {
        if self.specificity() == 0 {
            return false;
        }
        if let Some(expected_rf) = self.rf_channel {
            if rf != Some(expected_rf) {
                return false;
            }
        }
        if let Some(expected_tsid) = self.transport_stream_id {
            if tsid != Some(expected_tsid) {
                return false;
            }
        }
        true
    }
}

/// Expected MGT-declared `EIT` / `ETT` PID sets (expressed as hex PID ranges or single hex PIDs).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MgtGuidePidExpectation {
    #[serde(default)]
    pub eit: Vec<String>,
    #[serde(default)]
    pub ett: Vec<String>,
}

/// Expected capabilities shared across an entire physical RF carrier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MultiplexProfile {
    pub id: String,
    #[serde(rename = "match")]
    pub matcher: MultiplexMatch,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stt_skew_ms: Option<RangeI64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mgt_guide_pids: Option<MgtGuidePidExpectation>,
    #[serde(default)]
    pub programs: Vec<ProgramProfile>,
}

/// Conjunctive (`AND`) matcher for one program/virtual channel inside a multiplex.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramMatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program_number: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub virtual_channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_name: Option<String>,
}

impl ProgramMatch {
    pub fn specificity(&self) -> usize {
        usize::from(self.program_number.is_some())
            + usize::from(self.source_id.is_some())
            + usize::from(self.virtual_channel.is_some())
            + usize::from(self.short_name.is_some())
    }

    pub fn matches(
        &self,
        program_number: u16,
        source_id: Option<u16>,
        virtual_channel: Option<&str>,
        short_name: Option<&str>,
    ) -> bool {
        if self.specificity() == 0 {
            return false;
        }
        if let Some(p) = self.program_number {
            if p != program_number {
                return false;
            }
        }
        if let Some(s) = self.source_id {
            if source_id != Some(s) {
                return false;
            }
        }
        if let Some(v) = &self.virtual_channel {
            if virtual_channel.map(str::trim) != Some(v.trim()) {
                return false;
            }
        }
        if let Some(n) = &self.short_name {
            if short_name.map(str::trim) != Some(n.trim()) {
                return false;
            }
        }
        true
    }
}

/// Expected `PMT 0x87` Content Advisory behavior on a program.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PmtAdvisoryExpectation {
    Present,
    Absent,
    ProgramDependent,
}

/// Three-archetype `XDS 0x01:0x05` primetime rating architecture (`INV-204`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum XdsArchetype {
    /// Archetype A (ABC, FOX): rated across national pods, explicit `None` on local avails.
    ExplicitNone,
    /// Archetype B (NBC): never emits `None`; halts `0x01:0x05` at national pod entry.
    VchipSilence,
    /// Archetype C (CBS, ION): zero valid `0x01:0x05` packets even in clean rated primetime.
    Absent,
}

/// Expected `DTG1` Active Format Description behavior on a program.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AfdMode {
    Locked { code: u8 },
    Absent,
    LocalInsertToggles { nominal: u8, insert: u8 },
}

/// Expected steady-state AC-3 elementary stream profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ac3TrackExpectation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pmt_lang: Option<String>,
    pub layout: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bitrate_kbps: Option<u16>,
    pub dialnorm: u8,
    pub bsmod: u8,
}

/// Expected `CEA-708` caption geometry profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cea708Mode {
    Upconverted32col,
    Native42col,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cea708Profile {
    pub mode: Cea708Mode,
    #[serde(default)]
    pub active_services: Vec<u8>,
}

/// Expected `CEA-708 ClearWindows(0xFF)` behavior (`INV-305`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClwProfile {
    MultiServiceSpliceFlush,
    SingleServiceIdleClear,
    Absent,
}

/// Expected per-program wire capabilities.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramProfile {
    pub id: String,
    #[serde(rename = "match")]
    pub matcher: ProgramMatch,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pmt_advisory: Option<PmtAdvisoryExpectation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xds_archetype: Option<XdsArchetype>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub afd_mode: Option<AfdMode>,
    #[serde(default)]
    pub ac3_tracks: Vec<Ac3TrackExpectation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cea708_profile: Option<Cea708Profile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clw_profile: Option<ClwProfile>,
}

/// Resolved multiplex and per-program profile bindings passed to `Invariant::evaluate`
/// and `compare_profile_drift`.
#[derive(Debug, Clone, Default)]
pub struct ResolvedProfiles<'a> {
    pub multiplex: Option<&'a MultiplexProfile>,
    pub programs: BTreeMap<u16, &'a ProgramProfile>,
}

impl<'a> ResolvedProfiles<'a> {
    pub fn program(&self, program: u16) -> Option<&'a ProgramProfile> {
        self.programs.get(&program).copied()
    }
}

/// Resolves matching `MultiplexProfile` and per-program `ProgramProfile` entries using
/// conjunctive `AND` semantics (most specific match wins). When `explicit_profile_id` is
/// provided (for offline `SingleProgram` recordings), binds that `ProgramProfile` directly
/// to the sole observed program.
pub fn resolve_profiles<'a>(
    catalog: Option<&'a StationProfileSet>,
    facts: &SessionFacts,
    explicit_profile_id: Option<&str>,
) -> ResolvedProfiles<'a> {
    let Some(cat) = catalog else {
        return ResolvedProfiles::default();
    };

    let mut resolved = ResolvedProfiles::default();

    // Explicit `--profile <ID>` override for offline SingleProgram files.
    if let Some(target_id) = explicit_profile_id {
        for mux in &cat.multiplexes {
            if let Some(pp) = mux.programs.iter().find(|p| p.id == target_id) {
                resolved.multiplex = Some(mux);
                if let Some(&only_prog) = facts.programs.keys().next() {
                    if facts.programs.len() == 1 {
                        resolved.programs.insert(only_prog, pp);
                    }
                }
                return resolved;
            }
        }
    }

    let rf = facts.manifest.rf_channel;
    let tsid = facts.psip.transport_stream_id;

    let best_mux = cat
        .multiplexes
        .iter()
        .filter(|m| m.matcher.matches(rf, tsid))
        .max_by_key(|m| m.matcher.specificity());

    let Some(mux) = best_mux else {
        return resolved;
    };
    resolved.multiplex = Some(mux);

    for &prog_num in facts.programs.keys() {
        let tvct = facts.psip.tvct_by_program.get(&prog_num);
        let source_id = tvct.map(|c| c.source_id);
        let vch = tvct.map(|c| format!("{}.{}", c.major_channel, c.minor_channel));
        let short = tvct.map(|c| c.short_name.as_str());

        let best_prog = mux
            .programs
            .iter()
            .filter(|p| p.matcher.matches(prog_num, source_id, vch.as_deref(), short))
            .max_by_key(|p| p.matcher.specificity());
        if let Some(pp) = best_prog {
            resolved.programs.insert(prog_num, pp);
        }
    }

    resolved
}

/// Parses a list of hex PID ranges (e.g. `["0x1d00-0x1d07", "0x1e80"]`) into a sorted `BTreeSet<u16>`.
pub fn parse_hex_pid_ranges(specs: &[String]) -> BTreeSet<u16> {
    let mut out = BTreeSet::new();
    for spec in specs {
        let s = spec.trim();
        if s.is_empty() {
            continue;
        }
        if let Some((a, b)) = s.split_once('-') {
            if let (Some(lo), Some(hi)) = (parse_hex_u16(a), parse_hex_u16(b)) {
                for pid in lo..=hi {
                    out.insert(pid);
                }
            }
        } else if let Some(pid) = parse_hex_u16(s) {
            out.insert(pid);
        }
    }
    out
}

fn parse_hex_u16(s: &str) -> Option<u16> {
    let clean = s.trim().trim_start_matches("0x").trim_start_matches("0X");
    u16::from_str_radix(clean, 16).ok()
}

/// Formats a sorted set of PIDs into compact contiguous hex ranges (`["0x1d00-0x1d07"]`).
pub fn format_hex_pid_ranges(pids: &BTreeSet<u16>) -> Vec<String> {
    let mut out = Vec::new();
    let mut iter = pids.iter().copied();
    let Some(mut start) = iter.next() else {
        return out;
    };
    let mut end = start;
    for p in iter {
        if p == end.saturating_add(1) {
            end = p;
        } else {
            out.push(format_range(start, end));
            start = p;
            end = p;
        }
    }
    out.push(format_range(start, end));
    out
}

fn format_range(start: u16, end: u16) -> String {
    if start == end {
        format!("0x{start:04x}")
    } else {
        format!("0x{start:04x}-0x{end:04x}")
    }
}

/// Returns `true` when `pf` exhibits sustained in-session break-level `XdsSilence` (Archetype B)
/// rather than a single grazing show-boundary cadence pause (`<= 25s`) or an implausible
/// multi-hour PTS-splice discontinuity artifact (`> media_duration + 120s`).
pub fn has_sustained_xds_silence(pf: &ProgramFacts) -> bool {
    let has_explicit_none = pf.xds_ratings.iter().any(|r| r.rating == "None");
    let max_plausible_secs = if pf.media_duration_secs > 0.0 {
        (pf.media_duration_secs.ceil() as u64).saturating_add(120)
    } else {
        7_200
    };
    let plausible_resumes: Vec<_> = pf
        .xds_resumes
        .iter()
        .filter(|r| r.silent_seconds <= max_plausible_secs)
        .collect();
    let plausible_silences: Vec<_> = pf
        .xds_silences
        .iter()
        .filter(|s| s.silent_seconds <= max_plausible_secs)
        .collect();

    if plausible_resumes.iter().any(|r| r.silent_seconds >= 28) {
        return true;
    }
    if plausible_silences.len() >= 2 {
        return true;
    }
    // Single unresumed silence on a station with zero explicit `None` traffic still counts as Archetype B
    // (including pre-`XdsResumed` legacy archives).
    !has_explicit_none && !plausible_silences.is_empty()
}

/// Infers a program's observed `XdsArchetype` when rated programming was observed.
pub fn infer_observed_xds_archetype(pf: &ProgramFacts) -> Option<XdsArchetype> {
    let has_rated = pf
        .xds_ratings
        .iter()
        .any(|r| r.rating != "None" && !r.rating.is_empty());
    let has_explicit_none = pf.xds_ratings.iter().any(|r| r.rating == "None");
    let has_silence = has_sustained_xds_silence(pf);

    if has_rated && has_explicit_none && !has_silence {
        Some(XdsArchetype::ExplicitNone)
    } else if has_rated && has_silence && !has_explicit_none {
        Some(XdsArchetype::VchipSilence)
    } else if !has_rated && !has_explicit_none && !has_silence {
        Some(XdsArchetype::Absent)
    } else {
        // Rated without observed break transition yet, or contradictory A+B signals.
        None
    }
}

/// Compares a clean session's observed steady-state capabilities against its resolved
/// `StationProfile` baselines. Emits zero findings when `catalog` is `None`.
pub fn compare_profile_drift(
    facts: &SessionFacts,
    context: &SessionContext,
    catalog: Option<&StationProfileSet>,
    resolved: &ResolvedProfiles<'_>,
) -> Vec<DriftFinding> {
    if catalog.is_none() {
        return Vec::new();
    }
    // Only emit drift on clean, complete sessions so RF bursts don't create phantom drift.
    if !facts.is_clean_rf(0.0015, true, true) {
        return Vec::new();
    }

    let mut findings = Vec::new();

    let Some(mux) = resolved.multiplex else {
        // Unprofiled multiplex when `--profiles` IS supplied and RF is clean.
        if facts.manifest.rf_channel.is_some() || facts.psip.transport_stream_id.is_some() {
            findings.push(DriftFinding {
                profile_id: "unprofiled_multiplex".to_string(),
                field: "unprofiled_multiplex".to_string(),
                program: facts.programs.keys().next().copied(),
                expected: json!(null),
                observed: json!({
                    "rf_channel": facts.manifest.rf_channel,
                    "transport_stream_id": facts.psip.transport_stream_id,
                    "programs": facts.programs.keys().collect::<Vec<_>>(),
                }),
                summary: format!(
                    "no matching multiplex profile for rf={:?} tsid={:?} ({} program(s)); run with --emit-profiles to export a candidate stub",
                    facts.manifest.rf_channel,
                    facts.psip.transport_stream_id,
                    facts.programs.len()
                ),
            });
        }
        return findings;
    };

    // 1. Multiplex-level STT clock skew envelope.
    if let (Some(expected_range), Some(obs_skew)) = (mux.stt_skew_ms, facts.psip.median_stt_skew_ms())
    {
        if !expected_range.contains(obs_skew) {
            findings.push(DriftFinding {
                profile_id: mux.id.clone(),
                field: "stt_skew_ms".to_string(),
                program: None,
                expected: json!({ "min": expected_range.min, "max": expected_range.max }),
                observed: json!(obs_skew),
                summary: format!(
                    "observed median STT skew {:+} ms outside baseline [{:+}, {:+}] ms",
                    obs_skew, expected_range.min, expected_range.max
                ),
            });
        }
    }

    // 2. Multiplex-level MGT guide PID ranges.
    if let Some(expected_mgt) = &mux.mgt_guide_pids {
        let saw_mgt = !facts.psip.mgt_eit_pids.is_empty() || !facts.psip.mgt_ett_pids.is_empty();
        if saw_mgt && !expected_mgt.eit.is_empty() {
            let exp_eit = parse_hex_pid_ranges(&expected_mgt.eit);
            if exp_eit != facts.psip.mgt_eit_pids {
                findings.push(DriftFinding {
                    profile_id: mux.id.clone(),
                    field: "mgt_guide_pids.eit".to_string(),
                    program: None,
                    expected: json!(expected_mgt.eit),
                    observed: json!(format_hex_pid_ranges(&facts.psip.mgt_eit_pids)),
                    summary: format!(
                        "MGT EIT PIDs changed: expected {:?}, observed {:?}",
                        expected_mgt.eit,
                        format_hex_pid_ranges(&facts.psip.mgt_eit_pids)
                    ),
                });
            }
        }
        if saw_mgt && !expected_mgt.ett.is_empty() {
            let exp_ett = parse_hex_pid_ranges(&expected_mgt.ett);
            if exp_ett != facts.psip.mgt_ett_pids {
                findings.push(DriftFinding {
                    profile_id: mux.id.clone(),
                    field: "mgt_guide_pids.ett".to_string(),
                    program: None,
                    expected: json!(expected_mgt.ett),
                    observed: json!(format_hex_pid_ranges(&facts.psip.mgt_ett_pids)),
                    summary: format!(
                        "MGT ETT PIDs changed: expected {:?}, observed {:?}",
                        expected_mgt.ett,
                        format_hex_pid_ranges(&facts.psip.mgt_ett_pids)
                    ),
                });
            }
        }
    }

    // 3. Per-program capability drift.
    for (&prog_num, pf) in &facts.programs {
        let Some(pp) = resolved.program(prog_num) else {
            continue;
        };

        // PMT 0x87 advisory expectation.
        if let Some(exp_pmt) = pp.pmt_advisory {
            let ever_present = pf.pmt_advisories.iter().any(|a| !a.is_empty());
            let rated_expected = context
                .overlapping_airings(facts, prog_num)
                .iter()
                .any(|a| a.is_rated_entertainment());
            match exp_pmt {
                PmtAdvisoryExpectation::Absent if ever_present => {
                    findings.push(DriftFinding {
                        profile_id: pp.id.clone(),
                        field: "pmt_advisory".to_string(),
                        program: Some(prog_num),
                        expected: json!("absent"),
                        observed: json!("present"),
                        summary: format!(
                            "program {prog_num} began emitting PMT 0x87 advisories (baseline expected absent)"
                        ),
                    });
                }
                PmtAdvisoryExpectation::Present
                    if !ever_present
                        && rated_expected
                        && (pf.has_sustained_popon()
                            || context.guide_source == GuideSource::ManualCurated) =>
                {
                    findings.push(DriftFinding {
                        profile_id: pp.id.clone(),
                        field: "pmt_advisory".to_string(),
                        program: Some(prog_num),
                        expected: json!("present"),
                        observed: json!("absent"),
                        summary: format!(
                            "program {prog_num} emitted 0 PMT 0x87 advisories during confirmed rated programming"
                        ),
                    });
                }
                _ => {}
            }
        }

        // DTG1 AFD steady-state mode.
        if let Some(exp_afd) = pp.afd_mode {
            let obs_codes: BTreeSet<u8> = pf.afd_events.iter().filter_map(|e| e.code).collect();
            let drifted = match exp_afd {
                AfdMode::Absent => !pf.afd_events.is_empty(),
                AfdMode::Locked { code } => {
                    pf.afd_events.is_empty() || obs_codes.iter().any(|&c| c != code)
                }
                AfdMode::LocalInsertToggles { nominal, insert } => {
                    pf.afd_events.is_empty()
                        || obs_codes.iter().any(|&c| c != nominal && c != insert)
                }
            };
            if drifted {
                findings.push(DriftFinding {
                    profile_id: pp.id.clone(),
                    field: "afd_mode".to_string(),
                    program: Some(prog_num),
                    expected: json!(exp_afd),
                    observed: json!(obs_codes.iter().copied().collect::<Vec<_>>()),
                    summary: format!(
                        "program {prog_num} DTG1 AFD codes {:?} diverged from expected {:?}",
                        obs_codes, exp_afd
                    ),
                });
            }
        }

        // AC-3 steady-state track expectations (layout, bitrate, dialnorm, bsmod).
        if !pp.ac3_tracks.is_empty() && !pf.ac3_initial_by_pid.is_empty() {
            let observed_tracks: Vec<Ac3TrackExpectation> = pf
                .ac3_initial_by_pid
                .iter()
                .map(|(&pid, hdr)| Ac3TrackExpectation {
                    pmt_lang: pf.audio_lang_by_pid.get(&pid).cloned(),
                    layout: hdr.layout.clone(),
                    bitrate_kbps: hdr.bitrate_kbps,
                    dialnorm: hdr.dialnorm,
                    bsmod: hdr.bsmod,
                })
                .collect();
            for exp in &pp.ac3_tracks {
                let matched = observed_tracks.iter().any(|obs| {
                    (exp.pmt_lang.is_none() || obs.pmt_lang == exp.pmt_lang)
                        && obs.layout == exp.layout
                        && (exp.bitrate_kbps.is_none() || obs.bitrate_kbps == exp.bitrate_kbps)
                        && obs.dialnorm == exp.dialnorm
                        && obs.bsmod == exp.bsmod
                });
                if !matched {
                    findings.push(DriftFinding {
                        profile_id: pp.id.clone(),
                        field: "ac3_tracks".to_string(),
                        program: Some(prog_num),
                        expected: json!(exp),
                        observed: json!(observed_tracks),
                        summary: format!(
                            "program {prog_num} AC-3 steady-state track {:?} (bsmod={}, layout={}, dialnorm={}) diverged from baseline",
                            exp.pmt_lang, exp.bsmod, exp.layout, exp.dialnorm
                        ),
                    });
                }
            }
        }

        // CEA-708 mode drift (32-col upconverted vs native 42-col).
        if let Some(exp_708) = &pp.cea708_profile {
            if pf.cea708_dw_total > 0 {
                let obs_native_42 = pf.cea708_dw_cols.keys().any(|&c| c > 32);
                let obs_mode = if obs_native_42 {
                    Cea708Mode::Native42col
                } else {
                    Cea708Mode::Upconverted32col
                };
                if obs_mode != exp_708.mode {
                    findings.push(DriftFinding {
                        profile_id: pp.id.clone(),
                        field: "cea708_profile.mode".to_string(),
                        program: Some(prog_num),
                        expected: json!(exp_708.mode),
                        observed: json!(obs_mode),
                        summary: format!(
                            "program {prog_num} CEA-708 DefineWindow column profile changed from {:?} to {:?} (col histogram {:?})",
                            exp_708.mode, obs_mode, pf.cea708_dw_cols
                        ),
                    });
                }
            }
        }

        // XDS archetype drift on confirmed PopOn (or ManualCurated) rated programming
        // (never when pre-scheduled RollUp live overrun is active!).
        if let Some(exp_arch) = pp.xds_archetype {
            let rated_expected = context
                .overlapping_airings(facts, prog_num)
                .iter()
                .any(|a| a.is_rated_entertainment() && !a.is_live);
            let confirmed_regime =
                pf.has_sustained_popon() || context.guide_source == GuideSource::ManualCurated;
            if rated_expected && confirmed_regime {
                let has_rated = pf
                    .xds_ratings
                    .iter()
                    .any(|r| r.rating != "None" && !r.rating.is_empty());
                let has_explicit_none = pf.xds_ratings.iter().any(|r| r.rating == "None");
                if matches!(
                    exp_arch,
                    XdsArchetype::ExplicitNone | XdsArchetype::VchipSilence
                ) && !has_rated
                {
                    let obs_label = if has_explicit_none {
                        "none_only"
                    } else {
                        "absent"
                    };
                    findings.push(DriftFinding {
                        profile_id: pp.id.clone(),
                        field: "xds_archetype".to_string(),
                        program: Some(prog_num),
                        expected: json!(exp_arch),
                        observed: json!(obs_label),
                        summary: format!(
                            "program {prog_num} emitted 0 rated XDS packets (observed {obs_label}, baseline expected {exp_arch:?}) during confirmed rated programming"
                        ),
                    });
                } else if let Some(obs_arch) = infer_observed_xds_archetype(pf) {
                    if obs_arch != exp_arch {
                        findings.push(DriftFinding {
                            profile_id: pp.id.clone(),
                            field: "xds_archetype".to_string(),
                            program: Some(prog_num),
                            expected: json!(exp_arch),
                            observed: json!(obs_arch),
                            summary: format!(
                                "program {prog_num} XDS archetype shifted from {:?} to {:?} during confirmed rated programming",
                                exp_arch, obs_arch
                            ),
                        });
                    }
                }
            }
        }

        // CLW(0xFF) multi-service splice-flush disappearance or sudden appearance.
        if let Some(exp_clw) = pp.clw_profile {
            let has_multi_clw = pf.multi_service_clw_bursts.len() >= 2;
            let has_local_avail = (0..pf.xds_ratings.len().saturating_sub(1)).any(|i| {
                let (a, b) = (&pf.xds_ratings[i], &pf.xds_ratings[i + 1]);
                if a.rating != "None" && b.rating == "None" {
                    let dur = pf.xds_ratings[i + 2..]
                        .iter()
                        .find(|r| r.rating != "None")
                        .map(|nr| pts_delta_secs(b.pts_90khz, nr.pts_90khz))
                        .or_else(|| {
                            pf.last_pts_90khz
                                .map(|end| pts_delta_secs(b.pts_90khz, end))
                        })
                        .unwrap_or(0.0);
                    dur >= 15.0
                } else {
                    false
                }
            });
            match exp_clw {
                ClwProfile::Absent | ClwProfile::SingleServiceIdleClear if has_multi_clw => {
                    findings.push(DriftFinding {
                        profile_id: pp.id.clone(),
                        field: "clw_profile".to_string(),
                        program: Some(prog_num),
                        expected: json!(exp_clw),
                        observed: json!("multi_service_splice_flush"),
                        summary: format!(
                            "program {prog_num} unexpectedly emitted {} synchronized s1..s6 CLW(0xFF) bursts",
                            pf.multi_service_clw_bursts.len()
                        ),
                    });
                }
                ClwProfile::MultiServiceSpliceFlush
                    if has_local_avail && pf.multi_service_clw_bursts.is_empty() =>
                {
                    findings.push(DriftFinding {
                        profile_id: pp.id.clone(),
                        field: "clw_profile".to_string(),
                        program: Some(prog_num),
                        expected: json!(exp_clw),
                        observed: json!("absent"),
                        summary: format!(
                            "program {prog_num} emitted 0 synchronized s1..s6 CLW(0xFF) bursts despite >=1 local XDS=None avail"
                        ),
                    });
                }
                _ => {}
            }
        }
    }

    findings
}

/// Synthesizes candidate `MultiplexProfile` / `ProgramProfile` stubs (`--emit-profiles`) from
/// clean, complete sessions with `>= 300s` of observed `pts_90khz` media duration.
pub fn synthesize_candidate_profile(
    facts: &SessionFacts,
    context: &SessionContext,
) -> Option<MultiplexProfile> {
    if !facts.is_clean_rf(0.0015, true, true) {
        return None;
    }
    let media_s = facts.max_media_duration_secs().unwrap_or(0.0);
    if media_s < 300.0 {
        return None;
    }

    let rf = facts.manifest.rf_channel;
    let tsid = facts.psip.transport_stream_id;
    let mux_id = match (rf, tsid) {
        (Some(r), _) => format!("candidate-rf{r}"),
        (None, Some(t)) => format!("candidate-tsid{t}"),
        (None, None) => format!("candidate-{}", facts.manifest.session_id),
    };

    let stt_skew_ms = facts.psip.median_stt_skew_ms().map(|med| RangeI64 {
        min: med - 2500,
        max: med + 2500,
    });

    let mgt_guide_pids =
        if !facts.psip.mgt_eit_pids.is_empty() || !facts.psip.mgt_ett_pids.is_empty() {
            Some(MgtGuidePidExpectation {
                eit: format_hex_pid_ranges(&facts.psip.mgt_eit_pids),
                ett: format_hex_pid_ranges(&facts.psip.mgt_ett_pids),
            })
        } else {
            None
        };

    let mut programs = Vec::new();
    for (&prog_num, pf) in &facts.programs {
        let tvct = facts.psip.tvct_by_program.get(&prog_num);
        let vch = tvct.map(|c| format!("{}.{}", c.major_channel, c.minor_channel));
        let prog_id = match &vch {
            Some(v) => format!("{mux_id}-v{}", v.replace('.', "_")),
            None => format!("{mux_id}-prog{prog_num}"),
        };

        let pmt_advisory = if pf.pmt_advisories.iter().any(|a| !a.is_empty()) {
            Some(PmtAdvisoryExpectation::Present)
        } else if !pf.pmt_advisories.is_empty() {
            Some(PmtAdvisoryExpectation::Absent)
        } else {
            None
        };

        let rated_airing = context
            .overlapping_airings(facts, prog_num)
            .iter()
            .any(|a| a.is_rated_entertainment());
        let xds_archetype = if rated_airing || !pf.xds_ratings.is_empty() {
            infer_observed_xds_archetype(pf)
        } else {
            None
        };

        let afd_codes: BTreeSet<u8> = pf.afd_events.iter().filter_map(|e| e.code).collect();
        let afd_mode = if pf.afd_events.is_empty() {
            Some(AfdMode::Absent)
        } else if afd_codes.len() == 1 {
            Some(AfdMode::Locked {
                code: *afd_codes.iter().next().unwrap(),
            })
        } else if afd_codes.contains(&8) && afd_codes.contains(&0) {
            Some(AfdMode::LocalInsertToggles {
                nominal: 8,
                insert: 0,
            })
        } else {
            None
        };

        let ac3_tracks: Vec<Ac3TrackExpectation> = pf
            .ac3_initial_by_pid
            .iter()
            .map(|(&pid, hdr)| Ac3TrackExpectation {
                pmt_lang: pf.audio_lang_by_pid.get(&pid).cloned(),
                layout: hdr.layout.clone(),
                bitrate_kbps: hdr.bitrate_kbps,
                dialnorm: hdr.dialnorm,
                bsmod: hdr.bsmod,
            })
            .collect();

        let cea708_profile = if pf.cea708_dw_total > 0 {
            let mode = if pf.cea708_dw_cols.keys().any(|&c| c > 32) {
                Cea708Mode::Native42col
            } else {
                Cea708Mode::Upconverted32col
            };
            let active_services: Vec<u8> = pf
                .cea708_service_stats
                .iter()
                .filter(|(svc, s)| (1..=6).contains(*svc) && s.total_blocks >= 20)
                .map(|(&svc, _)| svc)
                .collect();
            Some(Cea708Profile {
                mode,
                active_services,
            })
        } else {
            None
        };

        let clw_profile = if pf.multi_service_clw_bursts.len() >= 2 {
            Some(ClwProfile::MultiServiceSpliceFlush)
        } else if pf.clw_all_counts_by_service.values().any(|&c| c >= 5) {
            Some(ClwProfile::SingleServiceIdleClear)
        } else {
            Some(ClwProfile::Absent)
        };

        programs.push(ProgramProfile {
            id: prog_id,
            matcher: ProgramMatch {
                program_number: Some(prog_num),
                source_id: tvct.map(|c| c.source_id),
                virtual_channel: vch,
                short_name: None,
            },
            pmt_advisory,
            xds_archetype,
            afd_mode,
            ac3_tracks,
            cea708_profile,
            clw_profile,
        });
    }

    Some(MultiplexProfile {
        id: mux_id,
        matcher: MultiplexMatch {
            rf_channel: rf,
            transport_stream_id: tsid,
        },
        stt_skew_ms,
        mgt_guide_pids,
        programs,
    })
}

/// Merges a newly synthesized candidate `MultiplexProfile` into an existing candidate for the
/// same RF carrier, unioning newly observed programs and combining richer steady-state signals
/// across sessions (e.g., older single-program + newer `--filter auto:all` multi-program captures).
pub fn merge_candidate_profile(existing: &mut MultiplexProfile, incoming: MultiplexProfile) {
    if existing.matcher.transport_stream_id.is_none() {
        existing.matcher.transport_stream_id = incoming.matcher.transport_stream_id;
    }
    if let (Some(a), Some(b)) = (existing.stt_skew_ms, incoming.stt_skew_ms) {
        existing.stt_skew_ms = Some(RangeI64 {
            min: a.min.min(b.min),
            max: a.max.max(b.max),
        });
    } else if existing.stt_skew_ms.is_none() {
        existing.stt_skew_ms = incoming.stt_skew_ms;
    }
    match (&mut existing.mgt_guide_pids, incoming.mgt_guide_pids) {
        (Some(em), Some(im)) => {
            let mut eits = parse_hex_pid_ranges(&em.eit);
            eits.extend(parse_hex_pid_ranges(&im.eit));
            em.eit = format_hex_pid_ranges(&eits);
            let mut etts = parse_hex_pid_ranges(&em.ett);
            etts.extend(parse_hex_pid_ranges(&im.ett));
            em.ett = format_hex_pid_ranges(&etts);
        }
        (None, Some(im)) => {
            existing.mgt_guide_pids = Some(im);
        }
        _ => {}
    }

    for inc_prog in incoming.programs {
        let found = existing.programs.iter_mut().find(|ep| {
            ep.id == inc_prog.id
                || (ep.matcher.program_number.is_some()
                    && ep.matcher.program_number == inc_prog.matcher.program_number)
        });
        let Some(ep) = found else {
            existing.programs.push(inc_prog);
            continue;
        };
        if ep.matcher.source_id.is_none() {
            ep.matcher.source_id = inc_prog.matcher.source_id;
        }
        if ep.matcher.virtual_channel.is_none() {
            ep.matcher.virtual_channel = inc_prog.matcher.virtual_channel;
        }
        // Upgrade Absent -> Present if rated programming aired in a later session.
        if matches!(inc_prog.pmt_advisory, Some(PmtAdvisoryExpectation::Present))
            || ep.pmt_advisory.is_none()
        {
            ep.pmt_advisory = inc_prog.pmt_advisory;
        }
        // Prefer an observed rated archetype (ExplicitNone / VchipSilence) over None/Absent.
        if matches!(
            inc_prog.xds_archetype,
            Some(XdsArchetype::ExplicitNone | XdsArchetype::VchipSilence)
        ) || ep.xds_archetype.is_none()
        {
            ep.xds_archetype = inc_prog.xds_archetype;
        }
        // Upgrade Absent -> Locked -> LocalInsertToggles across sessions.
        if matches!(inc_prog.afd_mode, Some(AfdMode::LocalInsertToggles { .. }))
            || (matches!(inc_prog.afd_mode, Some(AfdMode::Locked { .. }))
                && matches!(ep.afd_mode, None | Some(AfdMode::Absent)))
            || ep.afd_mode.is_none()
        {
            ep.afd_mode = inc_prog.afd_mode;
        }
        if ep.ac3_tracks.is_empty() && !inc_prog.ac3_tracks.is_empty() {
            ep.ac3_tracks = inc_prog.ac3_tracks;
        }
        match (&mut ep.cea708_profile, inc_prog.cea708_profile) {
            (Some(ec), Some(ic)) => {
                if ic.mode == Cea708Mode::Native42col {
                    ec.mode = Cea708Mode::Native42col;
                }
                let mut svcs: BTreeSet<u8> = ec.active_services.iter().copied().collect();
                svcs.extend(ic.active_services);
                ec.active_services = svcs.into_iter().collect();
            }
            (None, Some(ic)) => {
                ep.cea708_profile = Some(ic);
            }
            _ => {}
        }
        if matches!(inc_prog.clw_profile, Some(ClwProfile::MultiServiceSpliceFlush))
            || (matches!(inc_prog.clw_profile, Some(ClwProfile::SingleServiceIdleClear))
                && matches!(ep.clw_profile, None | Some(ClwProfile::Absent)))
            || ep.clw_profile.is_none()
        {
            ep.clw_profile = inc_prog.clw_profile;
        }
    }
    existing
        .programs
        .sort_by_key(|p| p.matcher.program_number.unwrap_or(u16::MAX));
}
