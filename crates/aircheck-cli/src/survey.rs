use std::io;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::Duration;

use aircheck_corpus::SessionEndReason;
use aircheck_tuner::HdHomeRunClient;

use crate::capture::{FilterSpec, LiveTransport, SessionOutcome, run_capture_session};
use crate::common::{
    install_shutdown_flag, now_utc_ms, preflight_writable_dir, sleep_interruptible,
};

#[allow(clippy::too_many_arguments)]
pub fn run_survey(
    tuner: String,
    rf_channels: Vec<u16>,
    each_secs: u64,
    tuner_index: u8,
    filter: Option<String>,
    udp_port: u16,
    max_retries: u32,
    overwrite: bool,
    out_dir: PathBuf,
) -> io::Result<()> {
    if rf_channels.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "provide at least one RF channel via --rf (e.g. --rf 22,25,26,12)",
        ));
    }

    // Preflight corpus root writability BEFORE touching any tuner.
    preflight_writable_dir(&out_dir)?;

    let shutdown = install_shutdown_flag();
    let client = HdHomeRunClient::new(&tuner);
    // Survey defaults to wire-driven `--filter auto` unless user explicitly specifies a filter.
    let filter_spec = match filter.as_deref() {
        Some(f) => FilterSpec::parse(Some(f)),
        None => FilterSpec::parse(Some("auto")),
    };

    let mut summary_rows: Vec<(u16, Result<SessionOutcome, String>)> = Vec::new();
    let mut had_failure = false;

    for &rf in &rf_channels {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }

        let mut remaining = Duration::from_secs(each_secs);
        let mut backoff_secs = 5u64;
        let mut attempts = 0u32;
        let mut last_outcome: Option<SessionOutcome> = None;

        loop {
            if shutdown.load(Ordering::SeqCst) || remaining.as_secs() == 0 {
                break;
            }
            let dir_name = if attempts == 0 {
                format!("rf{rf}")
            } else {
                format!("rf{rf}-retry{attempts}-{}", now_utc_ms())
            };
            let target_dir = out_dir.join(dir_name);
            let session_dir = if !overwrite && target_dir.join("session.json").exists() {
                out_dir.join(format!("rf{rf}-{}", now_utc_ms()))
            } else {
                target_dir
            };

            match run_capture_session(
                &client,
                Some(rf),
                None,
                LiveTransport::Port65001,
                &filter_spec,
                tuner_index,
                udp_port,
                remaining.as_secs(),
                &session_dir,
                overwrite,
                &shutdown,
            ) {
                Ok(outcome) => {
                    remaining = remaining.saturating_sub(outcome.elapsed);
                    let reason = outcome.end_reason;
                    let ran_well = outcome.elapsed >= Duration::from_secs(30);
                    last_outcome = Some(outcome);

                    match reason {
                        SessionEndReason::DurationReached | SessionEndReason::SignalShutdown => {
                            break;
                        }
                        _ => {
                            if attempts >= max_retries || remaining.as_secs() == 0 {
                                break;
                            }
                            if ran_well {
                                backoff_secs = 5;
                            }
                            attempts += 1;
                            eprintln!(
                                "RF {rf} interrupted ({reason:?}, {}s remaining); retry {attempts}/{max_retries} in {backoff_secs}s...",
                                remaining.as_secs()
                            );
                            if sleep_interruptible(Duration::from_secs(backoff_secs), &shutdown) {
                                break;
                            }
                            backoff_secs = (backoff_secs * 2).min(60);
                        }
                    }
                }
                Err(e) if e.is_retryable() && attempts < max_retries => {
                    attempts += 1;
                    eprintln!(
                        "RF {rf} retryable error ({e}); retry {attempts}/{max_retries} in {backoff_secs}s..."
                    );
                    if sleep_interruptible(Duration::from_secs(backoff_secs), &shutdown) {
                        break;
                    }
                    backoff_secs = (backoff_secs * 2).min(60);
                }
                Err(e) => {
                    eprintln!("RF {rf} failed: {e}");
                    had_failure = true;
                    summary_rows.push((rf, Err(e.to_string())));
                    last_outcome = None;
                    break;
                }
            }
        }

        if let Some(outcome) = last_outcome {
            if !matches!(
                outcome.end_reason,
                SessionEndReason::DurationReached | SessionEndReason::SignalShutdown
            ) {
                had_failure = true;
            }
            summary_rows.push((rf, Ok(outcome)));
        }

        if !shutdown.load(Ordering::SeqCst) {
            let _ = sleep_interruptible(Duration::from_secs(2), &shutdown);
        }
    }

    println!("\n=== Multi-RF Survey Summary ({}) ===", out_dir.display());
    for (rf, res) in &summary_rows {
        match res {
            Ok(o) => println!(
                "  RF {rf:<2} | {:<18} | {:>5.1}m | {:>10} pkts | {:>7} evts | {:>6} te | filter={} | {}",
                format!("{:?}", o.end_reason),
                o.elapsed.as_secs_f64() / 60.0,
                o.packets_seen,
                o.events_written,
                o.transport_errors,
                o.applied_filter.as_deref().unwrap_or("-"),
                o.session_dir.display()
            ),
            Err(err) => println!("  RF {rf:<2} | FAILED             | {err}"),
        }
    }

    if had_failure {
        return Err(io::Error::other(
            "one or more RF channels in survey failed or ended incomplete (see summary above)",
        ));
    }
    Ok(())
}
