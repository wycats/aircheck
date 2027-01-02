//! Pure standard 3-column MPlayer / Kodi / Plex / Channels `.edl` formatter.

use crate::types::ProgramTruthTimeline;

/// Formats a program's commercial breaks (and, when `include_non_target` is true and
/// `target_window` resolved, pre-show overrun lead-in and trailing post-show padding)
/// as standard 3-column tab-separated `.edl` rows (`<start>\t<end>\t0`).
///
/// By RFC 0003 default, breaks end at their wire splice (`BreakSpan.end_secs`) so
/// uncaptioned return bumpers (`FALSIFIED-001`) are preserved without clipping speech.
pub fn format_edl(program: &ProgramTruthTimeline, include_non_target: bool) -> String {
    let mut intervals: Vec<(f64, f64)> = program
        .breaks
        .iter()
        .filter(|b| b.end_secs > b.start_secs)
        .map(|b| (b.start_secs.max(0.0), b.end_secs.max(0.0)))
        .collect();

    if include_non_target {
        if let Some(tw) = &program.target_window {
            let start = tw.start_secs.max(0.0);
            if start > 1.0 {
                intervals.push((0.0, start));
            }
            let session_end = program
                .segments
                .last()
                .map(|s| s.end_secs)
                .unwrap_or(tw.end_secs);
            if session_end - tw.end_secs > 1.0 {
                intervals.push((tw.end_secs.max(0.0), session_end.max(0.0)));
            }
        }
    }

    let merged = merge_intervals(intervals, 0.5);
    let mut out = String::new();
    for (s, e) in merged {
        if e - s >= 0.5 {
            out.push_str(&format!("{s:.2}\t{e:.2}\t0\n"));
        }
    }
    out
}

fn merge_intervals(mut intervals: Vec<(f64, f64)>, gap_tol_secs: f64) -> Vec<(f64, f64)> {
    if intervals.is_empty() {
        return intervals;
    }
    intervals.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
    let mut merged: Vec<(f64, f64)> = Vec::with_capacity(intervals.len());
    for (s, e) in intervals {
        if e <= s {
            continue;
        }
        if let Some(last) = merged.last_mut() {
            if s <= last.1 + gap_tol_secs {
                if e > last.1 {
                    last.1 = e;
                }
                continue;
            }
        }
        merged.push((s, e));
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{
        BreakSpan, BroadcastRegime, Confidence, CoverageAssessment, CoverageClass, ProgramSegment,
        TargetAiringWindow,
    };

    #[test]
    fn edl_formats_breaks_and_optional_non_target_trims() {
        let timeline = ProgramTruthTimeline {
            program: 3,
            virtual_channel: Some("10.1".to_string()),
            matched_profile_id: None,
            origin_pts_90khz: Some(0),
            coverage: CoverageAssessment {
                class: CoverageClass::Full,
                observed_xds_ad_bus: None,
                observed_signals: vec![],
                blind_spots: vec![],
                recommend_comskip_fallback: false,
            },
            segments: vec![ProgramSegment {
                start_pts_90khz: 0,
                end_pts_90khz: 4680 * 90_000,
                start_secs: 0.0,
                end_secs: 4680.0,
                regime: BroadcastRegime::ProgramActive,
                confidence: Confidence::High,
                observed_xds_rating: None,
                observed_xds_title: None,
                scheduled_title: None,
            }],
            breaks: vec![BreakSpan {
                start_pts_90khz: 1400 * 90_000,
                end_pts_90khz: 1550 * 90_000,
                start_secs: 1400.0,
                end_secs: 1550.0,
                duration_secs: 150.0,
                confidence: Confidence::High,
                entry_evidence: vec![],
                exit_evidence: vec![],
                exit_clamped: false,
                raw_exit_pts_90khz: None,
                first_post_break_caption_pts_90khz: None,
                unverified_tail: None,
            }],
            unverified_windows: vec![],
            target_window: Some(TargetAiringWindow {
                title: "Quiz Show".to_string(),
                start_pts_90khz: 1084 * 90_000,
                end_pts_90khz: 2884 * 90_000,
                start_secs: 1084.0,
                end_secs: 2884.0,
                confidence: Confidence::High,
                complete: true,
            }),
            overruns: vec![],
            preemptions: vec![],
        };

        assert_eq!(format_edl(&timeline, false), "1400.00\t1550.00\t0\n");
        assert_eq!(
            format_edl(&timeline, true),
            "0.00\t1084.00\t0\n1400.00\t1550.00\t0\n2884.00\t4680.00\t0\n"
        );
    }
}
