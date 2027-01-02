//! Tool-agnostic `SessionContext` schedule/genre prior sidecar (`context.json`, schema v1)
//! and deterministic `PsipOnly` synthesis from on-wire PSIP `TVCT`/`EIT`/`ETT`/`STT`.

use std::collections::{BTreeSet, HashMap};

use aircheck_corpus::SourceKind;
use aircheck_wire::psip::GPS_EPOCH_UNIX_SECS;
use serde::{Deserialize, Serialize};

use crate::facts::{PsipMultiplexFacts, SessionFacts};

pub const CONTEXT_SCHEMA_VERSION: u32 = 1;

/// Provenance of schedule/genre priors inside a `SessionContext`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuideSource {
    /// Synthesized solely from on-wire PSIP TVCT/EIT/ETT/STT tables; like cloud
    /// EPG feeds, North American PSIP EIT is statically pre-scheduled and
    /// therefore shares the `ContextSuspect` overrun guard.
    PsipOnly,
    /// Populated by an external schedule feed (XMLTV, Gracenote, DVR API);
    /// treated as a fallible prior subject to `ContextSuspect` downgrades.
    ExternalEpg,
    /// Human-verified ground truth (e.g., visually spot-checked calibration clip);
    /// never downgraded to `ContextSuspect`.
    ManualCurated,
}

impl GuideSource {
    /// Returns `true` for pre-scheduled traffic priors subject to live-overrun `ContextSuspect` guards.
    pub fn is_prescheduled_prior(self) -> bool {
        matches!(self, Self::ExternalEpg | Self::PsipOnly)
    }
}

/// Optional schedule/genre prior sidecar stored as `<session-dir>/context.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionContext {
    pub schema_version: u32,
    pub captured_at_utc_ms: i64,
    pub guide_source: GuideSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Optional broadcast-start UTC anchor for offline single-program recordings
    /// whose `SessionManifest.started_at_utc_ms` records ingest time and which lack
    /// `PID 0x1FFB` `PsipStt` timestamps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub broadcast_start_utc_s: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rf_channel: Option<u16>,
    #[serde(default)]
    pub channels: Vec<ChannelContext>,
}

/// Prior schedule entries for one virtual channel inside `SessionContext`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelContext {
    pub virtual_channel: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program_number: Option<u16>,
    #[serde(default)]
    pub airings: Vec<AiringPrior>,
}

/// One scheduled airing overlapping a capture session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiringPrior {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub start_utc_s: i64,
    pub duration_s: u32,
    #[serde(default)]
    pub categories: Vec<String>,
    #[serde(default)]
    pub genres: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_rating: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub series_id: Option<String>,
    #[serde(default)]
    pub is_live: bool,
    #[serde(default)]
    pub is_new: bool,
}

impl AiringPrior {
    pub fn end_utc_s(&self) -> i64 {
        self.start_utc_s.saturating_add(i64::from(self.duration_s))
    }

    pub fn is_rated_entertainment(&self) -> bool {
        let Some(r) = self.content_rating.as_deref() else {
            return false;
        };
        let norm = r.trim().to_ascii_uppercase();
        if norm.is_empty() || norm == "NONE" || norm == "TV-NONE" {
            return false;
        }
        !self.is_news_genre() && !self.is_sports_genre()
    }

    pub fn is_news_genre(&self) -> bool {
        if self.genres.iter().any(|g| {
            let l = g.to_ascii_lowercase();
            l.contains("news") || l == "newsmagazine"
        }) {
            return true;
        }
        // Only fall back to title substring matching when structured genres are absent (PsipOnly),
        // avoiding false positives on scripted titles like "The Newsroom" or "NewsRadio".
        self.genres.is_empty() && self.title.to_ascii_lowercase().contains("news")
    }

    pub fn is_sports_genre(&self) -> bool {
        self.genres.iter().any(|g| {
            let l = g.to_ascii_lowercase();
            l.contains("sport")
                || l.contains("football")
                || l.contains("basketball")
                || l.contains("baseball")
                || l.contains("hockey")
                || l.contains("soccer")
        })
    }

    pub fn is_scripted_drama_or_comedy(&self) -> bool {
        self.genres.iter().any(|g| {
            let l = g.to_ascii_lowercase();
            l.contains("drama")
                || l.contains("comedy")
                || l.contains("sitcom")
                || l.contains("crime")
                || l.contains("soap")
                || l.contains("mystery")
        })
    }

    pub fn is_syndicated_game_or_quiz(&self) -> bool {
        self.genres.iter().any(|g| {
            let l = g.to_ascii_lowercase();
            l.contains("game show") || l.contains("quiz")
        })
    }

    /// Coarse genre bucket used for Active Falsification Queue distinct-genre accumulation.
    pub fn primary_genre_key(&self) -> String {
        if let Some(g) = self.genres.first() {
            g.trim().to_ascii_lowercase()
        } else if self.is_news_genre() {
            "news".to_string()
        } else if self.is_sports_genre() {
            "sports".to_string()
        } else if let Some(c) = self.categories.first() {
            c.trim().to_ascii_lowercase()
        } else {
            "unknown".to_string()
        }
    }
}

impl SessionContext {
    /// Resolves matching `ChannelContext` airings for an observed MPEG `program_number`.
    ///
    /// Binding order per RFC 0002:
    /// 1. Explicit `ChannelContext.program_number == Some(program)`
    /// 2. Matching `TVCT` `major.minor` virtual channel string for `program`
    /// 3. Direct bind when `channels.len() == 1` and the session observed exactly one program
    ///    (offline `SingleProgram` recordings lacking `TVCT`).
    pub fn channel_for_program<'a>(
        &'a self,
        facts: &SessionFacts,
        program: u16,
    ) -> Option<&'a ChannelContext> {
        if let Some(ch) = self
            .channels
            .iter()
            .find(|c| c.program_number == Some(program))
        {
            return Some(ch);
        }
        if let Some(tvct) = facts.psip.tvct_by_program.get(&program) {
            let vch = format!("{}.{}", tvct.major_channel, tvct.minor_channel);
            if let Some(ch) = self
                .channels
                .iter()
                .find(|c| c.virtual_channel.trim() == vch)
            {
                return Some(ch);
            }
        }
        if self.channels.len() == 1 && facts.programs.len() == 1 {
            return self.channels.first();
        }
        None
    }

    /// Returns airings for `program` that substantially overlap the session's broadcast window
    /// (requiring `>= 30s` overlap on sessions `>= 120s` so `3,600.2s` captures do not bleed 1s
    /// into the next hour; or all channel airings only when no broadcast wall-clock bounds exist).
    pub fn overlapping_airings<'a>(
        &'a self,
        facts: &SessionFacts,
        program: u16,
    ) -> Vec<&'a AiringPrior> {
        let Some(ch) = self.channel_for_program(facts, program) else {
            return Vec::new();
        };
        let window = session_broadcast_window_utc_s(facts, Some(self));
        match window {
            Some((win_start, win_end)) => {
                let win_len = (win_end - win_start).max(1);
                let min_overlap = if win_len >= 120 { 30 } else { 1 };
                ch.airings
                    .iter()
                    .filter(|a| {
                        let ov = a.end_utc_s().min(win_end) - a.start_utc_s.max(win_start);
                        ov >= min_overlap
                    })
                    .collect()
            }
            None => ch.airings.iter().collect(),
        }
    }
}

/// Computes the session's `(start_utc_s, end_utc_s)` broadcast window.
///
/// For offline `OfflineFile`/`OfflineHttp` captures, `SessionManifest.started_at_utc_ms` records
/// ingest wall-clock time rather than broadcast airtime, so observed `PsipStt.utc_ms` bounds (or
/// `SessionContext.broadcast_start_utc_s` + observed `pts_90khz` span) take strict precedence.
pub fn session_broadcast_window_utc_s(
    facts: &SessionFacts,
    ctx: Option<&SessionContext>,
) -> Option<(i64, i64)> {
    let is_offline = matches!(
        facts.manifest.source_kind,
        SourceKind::OfflineFile | SourceKind::OfflineHttp
    );
    let media_span_s = facts
        .max_media_duration_secs()
        .map(|s| s.ceil() as i64)
        .unwrap_or(0)
        .max(1);

    if is_offline {
        if let (Some(min_stt), Some(max_stt)) = (facts.psip.min_stt_utc_ms, facts.psip.max_stt_utc_ms)
        {
            let start = min_stt / 1000;
            let end = (max_stt / 1000).max(start + media_span_s);
            return Some((start, end));
        }
        if let Some(anchor) = ctx.and_then(|c| c.broadcast_start_utc_s) {
            return Some((anchor, anchor + media_span_s));
        }
        return None;
    }

    let start_s = facts.manifest.started_at_utc_ms / 1000;
    let end_s = facts
        .manifest
        .ended_at_utc_ms
        .map(|ms| ms / 1000)
        .unwrap_or(start_s + media_span_s)
        .max(start_s + media_span_s);
    Some((start_s, end_s))
}

/// Explicit divergence between an external schedule prior (`context.json`) and on-wire `PSIP EIT`
/// for the same program and broadcast window (e.g., holiday special preemption missed by cloud EPG).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PriorDisagreement {
    pub program: u16,
    pub external_titles: Vec<String>,
    pub psip_titles: Vec<String>,
    pub summary: String,
}

/// Dual-provenance schedule priors preserving BOTH any external `context.json` feed and the
/// on-wire `PSIP` (`TVCT`/`EIT`/`ETT`/`STT`) schedule simultaneously so neither source shadows the other.
#[derive(Debug, Clone)]
pub struct SchedulePriors {
    /// Optional external or manually curated schedule prior loaded from `<session-dir>/context.json`.
    pub external: Option<SessionContext>,
    /// Always-synthesized on-wire PSIP schedule prior (empty channels when `SingleProgram` lacks `0x1FFB`).
    pub psip: SessionContext,
}

impl SchedulePriors {
    pub fn from_parts(external: Option<SessionContext>, psip: SessionContext) -> Self {
        Self { external, psip }
    }

    pub fn psip_only(psip: SessionContext) -> Self {
        Self {
            external: None,
            psip,
        }
    }

    /// Constructs dual priors from a single context (useful in synthetic unit/property tests):
    /// `PsipOnly` populates `psip`; `ExternalEpg` / `ManualCurated` populates `external` alongside
    /// an empty `psip` context (or supply both via `from_parts`).
    pub fn from_single(ctx: SessionContext) -> Self {
        if ctx.guide_source == GuideSource::PsipOnly {
            Self::psip_only(ctx)
        } else {
            let empty_psip = SessionContext {
                schema_version: CONTEXT_SCHEMA_VERSION,
                captured_at_utc_ms: ctx.captured_at_utc_ms,
                guide_source: GuideSource::PsipOnly,
                provider: None,
                broadcast_start_utc_s: ctx.broadcast_start_utc_s,
                rf_channel: ctx.rf_channel,
                channels: Vec::new(),
            };
            Self {
                external: Some(ctx),
                psip: empty_psip,
            }
        }
    }

    /// Primary guide provenance (`ExternalEpg` / `ManualCurated` when `context.json` is loaded,
    /// otherwise `PsipOnly`).
    pub fn primary_source(&self) -> GuideSource {
        self.external
            .as_ref()
            .map_or(GuideSource::PsipOnly, |c| c.guide_source)
    }

    /// Returns the primary `SessionContext` reference for window/anchor lookup.
    pub fn primary_context(&self) -> &SessionContext {
        self.external.as_ref().unwrap_or(&self.psip)
    }

    /// Overlapping airings from `context.json` (`ExternalEpg` / `ManualCurated`), if loaded.
    pub fn external_airings<'a>(
        &'a self,
        facts: &SessionFacts,
        program: u16,
    ) -> Vec<&'a AiringPrior> {
        self.external
            .as_ref()
            .map(|c| c.overlapping_airings(facts, program))
            .unwrap_or_default()
    }

    /// Overlapping airings synthesized directly from on-wire `PSIP EIT/ETT`.
    pub fn psip_airings<'a>(&'a self, facts: &SessionFacts, program: u16) -> Vec<&'a AiringPrior> {
        self.psip.overlapping_airings(facts, program)
    }

    /// Returns overlapping airings for `program` without shadowing on-wire `PSIP`:
    /// prefers `external` when present and non-empty, falling back to `psip` whenever `external`
    /// has no overlapping entry for that program/window.
    pub fn overlapping_airings<'a>(
        &'a self,
        facts: &SessionFacts,
        program: u16,
    ) -> Vec<&'a AiringPrior> {
        let ext = self.external_airings(facts, program);
        if !ext.is_empty() {
            ext
        } else {
            self.psip_airings(facts, program)
        }
    }

    /// Returns overlapping airings across BOTH `external` and on-wire `psip` (for union checks
    /// such as whether either source scheduled live/news/sports or a rated entertainment show).
    pub fn all_overlapping_airings<'a>(
        &'a self,
        facts: &SessionFacts,
        program: u16,
    ) -> Vec<&'a AiringPrior> {
        let mut out = self.external_airings(facts, program);
        out.extend(self.psip_airings(facts, program));
        out
    }

    /// Detects concrete title disagreements between time-overlapping `ExternalEpg` and on-wire
    /// `PSIP EIT` airings for every observed program in `facts` (never fires for `ManualCurated`
    /// or `PsipOnly`). Comparing time-aligned pairs with substantial mutual overlap (`>= 300s`,
    /// or half the session window on shorter clips) prevents an agreeing adjacent half-hour or
    /// 1-second boundary spillover from hiding a real preemption.
    pub fn prior_disagreements(&self, facts: &SessionFacts) -> Vec<PriorDisagreement> {
        let Some(ext_ctx) = &self.external else {
            return Vec::new();
        };
        if ext_ctx.guide_source == GuideSource::ManualCurated {
            return Vec::new();
        }
        let window = session_broadcast_window_utc_s(facts, Some(self.primary_context()));
        let mut out = Vec::new();
        for &prog in facts.programs.keys() {
            let ext = self.external_airings(facts, prog);
            let psip = self.psip_airings(facts, prog);
            if ext.is_empty() || psip.is_empty() {
                continue;
            }
            if let Some(dis) = find_window_disagreement(prog, &ext, &psip, window) {
                out.push(dis);
            }
        }
        out
    }
}

/// Checks whether time-overlapping external EPG and on-wire PSIP EIT airings for `program`
/// have a material title disagreement within `window` (used both in batch `SchedulePriors`
/// evaluation and incrementally in `aircheck-truth`).
pub fn find_window_disagreement(
    program: u16,
    ext: &[&AiringPrior],
    psip: &[&AiringPrior],
    window: Option<(i64, i64)>,
) -> Option<PriorDisagreement> {
    if ext.is_empty() || psip.is_empty() {
        return None;
    }
    let mut disagree_ext = Vec::new();
    let mut disagree_psip = Vec::new();
    let push_unique = |vec: &mut Vec<String>, val: &str| {
        if !vec.iter().any(|x| x == val) {
            vec.push(val.to_string());
        }
    };

    if let Some((win_start, win_end)) = window {
        let win_len = (win_end - win_start).max(1);
        let min_pair_ov = (win_len / 2).clamp(1, 300);
        for ea in ext {
            let et = ea.title.trim();
            if et.is_empty() {
                continue;
            }
            let ea_s = ea.start_utc_s.max(win_start);
            let ea_e = ea.end_utc_s().min(win_end);
            for pa in psip {
                let pt = pa.title.trim();
                if pt.is_empty() {
                    continue;
                }
                let pa_s = pa.start_utc_s.max(win_start);
                let pa_e = pa.end_utc_s().min(win_end);
                let pair_ov = ea_e.min(pa_e) - ea_s.max(pa_s);
                if pair_ov >= min_pair_ov && !titles_compatible(et, pt) {
                    push_unique(&mut disagree_ext, et);
                    push_unique(&mut disagree_psip, pt);
                }
            }
        }
    } else {
        let ext_titles: Vec<String> = ext
            .iter()
            .map(|a| a.title.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect();
        let psip_titles: Vec<String> = psip
            .iter()
            .map(|a| a.title.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect();
        if !ext_titles.is_empty()
            && !psip_titles.is_empty()
            && !ext_titles
                .iter()
                .any(|et| psip_titles.iter().any(|pt| titles_compatible(et, pt)))
        {
            disagree_ext = ext_titles;
            disagree_psip = psip_titles;
        }
    }

    if disagree_ext.is_empty() {
        return None;
    }
    Some(PriorDisagreement {
        program,
        summary: format!(
            "external EPG ({:?}) disagrees with on-wire PSIP EIT ({:?})",
            disagree_ext, disagree_psip
        ),
        external_titles: disagree_ext,
        psip_titles: disagree_psip,
    })
}

/// Checks whether two broadcast program titles describe the same program (ignoring spacing,
/// punctuation, leading articles, and generic boilerplate so `"PBS News Hour"` matches
/// `"PBS NewsHour"`, `"CBS News"` matches `"CBS News Overnight"`, `"9-1-1"` matches
/// `"9-1-1: Lone Star"`, and `"Action News at 6"` matches `"Action News"`, while
/// `"Today 3rd Hour"` cleanly diverges from `"NBC Special: 138th Rose Parade"`).
pub fn titles_compatible(a: &str, b: &str) -> bool {
    let strip_leading_article = |s: &str| -> String {
        let lower = s.trim().to_ascii_lowercase();
        for art in ["the ", "an ", "a "] {
            if let Some(rest) = lower.strip_prefix(art) {
                return rest.to_string();
            }
        }
        lower
    };
    let collapse = |s: &str| -> String {
        strip_leading_article(s)
            .chars()
            .filter(|c| c.is_ascii_alphanumeric())
            .collect()
    };
    let ca = collapse(a);
    let cb = collapse(b);
    if ca.is_empty() || cb.is_empty() {
        return a.trim().eq_ignore_ascii_case(b.trim());
    }
    if ca == cb {
        return true;
    }
    let (shorter, longer) = if ca.len() <= cb.len() {
        (&ca, &cb)
    } else {
        (&cb, &ca)
    };
    let numeric_prefix_ok = shorter.len() >= 3 && shorter.chars().all(|c| c.is_ascii_digit());
    if (shorter.len() >= 4 || numeric_prefix_ok) && longer.starts_with(shorter.as_str()) {
        return true;
    }

    let tokens = |s: &str| -> BTreeSet<String> {
        const STOP: &[&str] = &[
            "the", "and", "for", "with", "from", "special", "live", "new", "show", "hour", "nbc",
            "abc", "cbs", "fox", "pbs", "presented",
        ];
        s.split(|c: char| !c.is_ascii_alphanumeric())
            .map(|w| w.to_ascii_lowercase())
            .filter(|w| w.len() >= 3 && !STOP.contains(&w.as_str()))
            .collect()
    };
    let ta = tokens(a);
    let tb = tokens(b);
    if ta.is_empty() || tb.is_empty() {
        return ca == cb;
    }
    ta.intersection(&tb).next().is_some()
}

/// Synthesizes a deterministic `GuideSource::PsipOnly` `SessionContext` directly from on-wire
/// PSIP `TVCT`, `EIT`, `ETT`, and `STT` facts when no external `context.json` sidecar exists.
pub fn synthesize_psip_context(facts: &SessionFacts) -> SessionContext {
    let window = session_broadcast_window_utc_s(facts, None);
    synthesize_psip_context_from_psip(
        &facts.psip,
        window,
        facts.manifest.started_at_utc_ms,
        facts.manifest.rf_channel,
    )
}

/// Synthesizes a deterministic `GuideSource::PsipOnly` `SessionContext` directly from a live or
/// completed `PsipMultiplexFacts` snapshot without requiring a finalized `SessionFacts`.
pub fn synthesize_psip_context_from_psip(
    psip: &PsipMultiplexFacts,
    window: Option<(i64, i64)>,
    started_at_utc_ms: i64,
    rf_channel: Option<u16>,
) -> SessionContext {
    let gps_utc_offset = psip.gps_utc_offset.unwrap_or(18);

    // Index ETT descriptions by `(source_id, event_id)`.
    let mut ett_by_event: HashMap<(u16, u16), String> = HashMap::new();
    for ett in psip.ett_by_key.values() {
        if let (Some(ev_id), Some(txt)) = (ett.event_id, &ett.text) {
            let trimmed = txt.trim();
            if !trimmed.is_empty() {
                ett_by_event
                    .entry((ett.source_id, ev_id))
                    .or_insert_with(|| trimmed.to_string());
            }
        }
    }

    let mut channels = Vec::new();
    for (&prog, tvct) in &psip.tvct_by_program {
        let mut airings = Vec::new();
        if let Some(events) = psip.eit_by_source.get(&tvct.source_id) {
            let mut sorted: Vec<_> = events.values().collect();
            sorted.sort_by_key(|e| (e.start_time_gps, e.event_id));
            for ev in sorted {
                let start_utc_s = i64::from(ev.start_time_gps) + GPS_EPOCH_UNIX_SECS
                    - i64::from(gps_utc_offset);
                let end_utc_s = start_utc_s.saturating_add(i64::from(ev.length_seconds));
                if let Some((win_start, win_end)) = window {
                    if end_utc_s <= win_start || start_utc_s >= win_end {
                        continue;
                    }
                }
                let rating = ev.advisories.iter().find_map(|a| {
                    a.description
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string)
                });
                let description = ett_by_event.get(&(tvct.source_id, ev.event_id)).cloned();
                airings.push(AiringPrior {
                    title: ev.title.clone().unwrap_or_default(),
                    episode_title: None,
                    description,
                    start_utc_s,
                    duration_s: ev.length_seconds,
                    categories: Vec::new(),
                    genres: Vec::new(),
                    tags: Vec::new(),
                    content_rating: rating,
                    series_id: None,
                    is_live: false,
                    is_new: false,
                });
            }
        }
        channels.push(ChannelContext {
            virtual_channel: format!("{}.{}", tvct.major_channel, tvct.minor_channel),
            program_number: Some(prog),
            airings,
        });
    }

    let captured_at_utc_ms = psip.min_stt_utc_ms.unwrap_or(started_at_utc_ms);

    SessionContext {
        schema_version: CONTEXT_SCHEMA_VERSION,
        captured_at_utc_ms,
        guide_source: GuideSource::PsipOnly,
        provider: None,
        broadcast_start_utc_s: window.map(|(s, _)| s),
        rf_channel,
        channels,
    }
}
