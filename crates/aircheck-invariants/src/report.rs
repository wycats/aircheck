//! Markdown and JSON audit report renderers plus RFC 0002 exit-code precedence (`1 > 2 > 3 > 4 > 0`).

use std::fmt::Write;

use crate::types::{AuditOptions, BatchAuditReport, TriageBand, exit_codes};

/// Computes the process exit code enforcing RFC 0002 strict precedence (`1 > 2 > 3 > 4 > 0`).
///
/// - `2`: one or more `FAIL` (Tier-1 invariant or parser/clock integrity violation).
/// - `3`: zero `FAIL`, one or more `ANOMALY` (clean Tier-2 / Tier-2-Candidate / profile-scoped Tier-3 violation).
/// - `4`: zero `FAIL`/`ANOMALY`, one or more `DRIFT` findings — or, under `--strict`, one or more
///   `CONTEXT_SUSPECT` / `UNVERIFIED_RF` diagnostic callouts.
/// - `0`: clean run (`QUEUE_PROGRESS` never triggers a non-zero exit code).
pub fn compute_exit_code(report: &BatchAuditReport, options: &AuditOptions) -> i32 {
    if report.fail_count > 0 {
        exit_codes::FAIL
    } else if report.anomaly_count > 0 {
        exit_codes::ANOMALY
    } else if report.drift_count > 0
        || (options.strict
            && (report.context_suspect_count > 0 || report.unverified_rf_count > 0))
    {
        exit_codes::DRIFT
    } else {
        exit_codes::CLEAN
    }
}

/// Renders a concise Markdown report adhering to RFC 0002's `--only-exceptions` contract:
/// omits all-green sessions and partial `QUEUE_PROGRESS` (`< target`), retaining reached milestones.
pub fn render_markdown(report: &BatchAuditReport, options: &AuditOptions) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "## Audit Summary: {} session(s) | {} FAIL | {} ANOMALY | {} DRIFT | {} CONTEXT_SUSPECT | {} UNVERIFIED_RF",
        report.sessions.len(),
        report.fail_count,
        report.anomaly_count,
        report.drift_count,
        report.context_suspect_count,
        report.unverified_rf_count,
    );

    let mut emitted_any_bullet = false;

    for s in &report.sessions {
        let label = s
            .matched_multiplex_profile
            .as_deref()
            .unwrap_or(&s.source_label);

        let session_has_items = s.has_exceptions_or_diagnostics();
        if options.only_exceptions && !session_has_items {
            continue;
        }

        if !options.only_exceptions {
            let rf_str = s
                .rf_channel
                .map(|r| format!("rf={r}"))
                .unwrap_or_else(|| "rf=none".to_string());
            let telem_str = s
                .tuner_rf
                .as_ref()
                .and_then(|t| match (t.ss_median, t.snq_median) {
                    (Some(ss), Some(snq)) => Some(format!(", SS={ss}, SNQ={snq}")),
                    _ => None,
                })
                .unwrap_or_default();
            let _ = writeln!(
                out,
                "\n### `{}` ({label}, {rf_str}, pkts={}, TE={:.4}%{telem_str}, source={:?})",
                s.session_id,
                s.packets_seen,
                s.te_rate * 100.0,
                s.guide_source,
            );
        }

        for o in &s.outcomes {
            let band = o.triage_band();
            if options.only_exceptions && band.is_none() {
                continue;
            }
            if !emitted_any_bullet && options.only_exceptions {
                out.push('\n');
            }
            emitted_any_bullet = true;
            let tag = match band {
                Some(TriageBand::Fail) => "FAIL",
                Some(TriageBand::Anomaly) => "ANOMALY",
                Some(TriageBand::ContextSuspect) => "CONTEXT_SUSPECT",
                Some(TriageBand::UnverifiedRf) => "UNVERIFIED_RF",
                _ => match o.verdict {
                    crate::types::Verdict::Pass => "PASS",
                    crate::types::Verdict::Inapplicable => "INAPPLICABLE",
                    _ => "INFO",
                },
            };
            let subject_label = match o.program {
                Some(p) => match s.matched_program_profiles.get(&p) {
                    Some(pid) => format!("`{pid}`"),
                    None => format!("`{label}` prog {p}"),
                },
                None => format!("`{label}`"),
            };
            let _ = writeln!(
                out,
                "- **{tag}** `{}` ({subject_label}): {}",
                o.invariant_id, o.summary
            );
        }

        for pd in &s.prior_disagreements {
            if !emitted_any_bullet && options.only_exceptions {
                out.push('\n');
            }
            emitted_any_bullet = true;
            let subj = s
                .matched_program_profiles
                .get(&pd.program)
                .map(|id| format!("`{id}`"))
                .unwrap_or_else(|| format!("`{label}` prog {}", pd.program));
            let _ = writeln!(out, "- **PRIOR_DISAGREEMENT** ({subj}): {}", pd.summary);
        }

        for d in &s.drift {
            if !emitted_any_bullet && options.only_exceptions {
                out.push('\n');
            }
            emitted_any_bullet = true;
            if d.field == "unprofiled_multiplex" {
                let _ = writeln!(out, "- **DRIFT** `unprofiled_multiplex`: {}", d.summary);
            } else {
                let prog_str = d
                    .program
                    .map(|p| format!(" prog {p}"))
                    .unwrap_or_default();
                let _ = writeln!(
                    out,
                    "- **DRIFT** `profile:{}` (`{}`{prog_str}): {}",
                    d.profile_id, d.field, d.summary
                );
            }
        }
    }

    // Active Falsification Queue progress (milestone-only under --only-exceptions).
    let visible_queue: Vec<_> = report
        .queue_progress
        .iter()
        .filter(|q| !options.only_exceptions || q.reached)
        .collect();
    if !visible_queue.is_empty() {
        out.push('\n');
        for q in visible_queue {
            let _ = writeln!(
                out,
                "- **QUEUE_PROGRESS** `{}`: {}",
                q.invariant_id, q.summary
            );
        }
    }

    out
}

/// Renders the full structured JSON report (always retaining all sessions and queue counters).
pub fn render_json(report: &BatchAuditReport) -> Result<String, serde_json::Error> {
    serde_json::to_string_pretty(report)
}
