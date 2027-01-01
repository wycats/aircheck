//! Tool-agnostic `SessionContext` schedule/genre prior sidecar (`context.json`, schema v1)
//! and deterministic `PsipOnly` synthesis from on-wire PSIP `TVCT`/`EIT`/`ETT`/`STT`.

use std::collections::HashMap;

use aircheck_corpus::SourceKind;
use aircheck_wire::psip::GPS_EPOCH_UNIX_SECS;
use serde::{Deserialize, Serialize};

use crate::facts::SessionFacts;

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

    /// Returns airings for `program` that truly overlap the session's broadcast window
    /// (or all channel airings only when no broadcast wall-clock bounds are known).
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
            Some((win_start, win_end)) => ch
                .airings
                .iter()
                .filter(|a| a.end_utc_s() > win_start && a.start_utc_s < win_end)
                .collect(),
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

/// Synthesizes a deterministic `GuideSource::PsipOnly` `SessionContext` directly from on-wire
/// PSIP `TVCT`, `EIT`, `ETT`, and `STT` facts when no external `context.json` sidecar exists.
pub fn synthesize_psip_context(facts: &SessionFacts) -> SessionContext {
    let gps_utc_offset = facts.psip.gps_utc_offset.unwrap_or(18);
    let window = session_broadcast_window_utc_s(facts, None);

    // Index ETT descriptions by `(source_id, event_id)`.
    let mut ett_by_event: HashMap<(u16, u16), String> = HashMap::new();
    for ett in facts.psip.ett_by_key.values() {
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
    for (&prog, tvct) in &facts.psip.tvct_by_program {
        let mut airings = Vec::new();
        if let Some(events) = facts.psip.eit_by_source.get(&tvct.source_id) {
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

    let captured_at_utc_ms = facts
        .psip
        .min_stt_utc_ms
        .unwrap_or(facts.manifest.started_at_utc_ms);

    SessionContext {
        schema_version: CONTEXT_SCHEMA_VERSION,
        captured_at_utc_ms,
        guide_source: GuideSource::PsipOnly,
        provider: None,
        broadcast_start_utc_s: window.map(|(s, _)| s),
        rf_channel: facts.manifest.rf_channel,
        channels,
    }
}
