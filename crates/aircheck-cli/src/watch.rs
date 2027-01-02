use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

use aircheck_corpus::{CaptureScope, SCHEMA_VERSION, SessionEndReason, SessionManifest, SourceKind};
use aircheck_invariants::{CONTEXT_SCHEMA_VERSION, SessionContext, load_profiles};
use aircheck_truth::{
    BroadcastRegime, BroadcastTruthEngine, Confidence, TruthConfig, TruthEvent, TruthEventKind,
};
use aircheck_tuner::{AutoFilterMode, HdHomeRunClient};

use crate::capture::{FilterSpec, run_watch_stream};
use crate::common::{
    install_shutdown_flag, make_session_id, now_utc_ms, parser_version, preflight_writable_dir,
    sleep_interruptible,
};

#[allow(clippy::too_many_arguments)]
pub fn run_watch(
    tuner: String,
    rf: u16,
    tuner_index: u8,
    filter: Option<String>,
    udp_port: u16,
    profiles_path: Option<PathBuf>,
    context_path: Option<PathBuf>,
    programs: Vec<u16>,
    webhook: Option<String>,
    exec_cmd: Option<String>,
    out_dir: Option<PathBuf>,
    rotate_secs: u64,
    auto_resume: bool,
) -> io::Result<()> {
    if let Some(ref url) = webhook {
        let lower = url.to_ascii_lowercase();
        if lower.starts_with("https://") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "https:// webhooks are not supported (ureq is built without TLS); use a LAN http:// endpoint or --exec",
            ));
        }
        if !lower.starts_with("http://") {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "--webhook URL must start with http://",
            ));
        }
    }

    if let Some(ref dir) = out_dir {
        preflight_writable_dir(dir)?;
    }

    let profiles = match profiles_path {
        Some(p) => Some(load_profiles(p)?),
        None => None,
    };

    let external_context = match context_path {
        Some(p) => {
            let raw = fs::read_to_string(&p)?;
            let ctx: SessionContext = serde_json::from_str(&raw).map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("invalid context JSON at {}: {e}", p.display()),
                )
            })?;
            if ctx.schema_version != CONTEXT_SCHEMA_VERSION {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "unsupported context schema_version {} at {} (expected {})",
                        ctx.schema_version,
                        p.display(),
                        CONTEXT_SCHEMA_VERSION
                    ),
                ));
            }
            Some(ctx)
        }
        None => None,
    };

    // RFC 0003: default --filter to auto:all so sibling channel-share programs are never dropped.
    let filter_spec = match filter.as_deref() {
        Some(spec) => FilterSpec::parse(Some(spec)),
        None => FilterSpec::Auto(AutoFilterMode::All),
    };

    let program_filter: BTreeSet<u16> = programs.into_iter().collect();
    let shutdown = install_shutdown_flag();
    let client = HdHomeRunClient::new(&tuner);

    let (dispatch_tx, dispatch_handle) = spawn_dispatcher(webhook, exec_cmd);

    let engine_manifest = SessionManifest {
        session_id: make_session_id("watch"),
        schema_version: SCHEMA_VERSION,
        parser_version: parser_version().to_string(),
        source_kind: SourceKind::LivePort65001Udp,
        source_label: format!("rf{rf}"),
        capture_scope: CaptureScope::FilteredMultiplex,
        rf_channel: Some(rf),
        virtual_channel: None,
        pid_filter: None,
        tuner_index: Some(tuner_index),
        started_at_utc_ms: now_utc_ms(),
        ended_at_utc_ms: None,
        end_reason: None,
        packets_seen: 0,
        events_written: 0,
        events_file: String::new(),
    };
    let mut engine = BroadcastTruthEngine::new(
        engine_manifest,
        TruthConfig {
            external_context,
            profiles,
            live_streaming_mode: true,
            ..Default::default()
        },
    );

    let mut last_schedule_regime_by_prog: BTreeMap<u16, BroadcastRegime> = BTreeMap::new();
    let mut last_hook_sent: HashMap<(u16, BroadcastRegime), Instant> = HashMap::new();
    let slice_secs = if rotate_secs > 0 { rotate_secs } else { 3600 };
    let mut backoff_secs = 5u64;

    loop {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }

        let mut on_record = |rec: &aircheck_corpus::CorpusRecord| {
            let events = engine.push_record(rec);
            if events.is_empty() {
                return;
            }
            let mut stdout = io::stdout().lock();
            for ev in events {
                if !program_filter.is_empty() && !program_filter.contains(&ev.program) {
                    continue;
                }
                if let Ok(line) = serde_json::to_string(&ev) {
                    let _ = writeln!(stdout, "{line}");
                }
                let prev = last_schedule_regime_by_prog.get(&ev.program).copied();
                let is_actionable = is_actionable_schedule_shift(&ev, prev);
                update_schedule_regime_state(&mut last_schedule_regime_by_prog, &ev);
                if is_actionable {
                    if let Some(ref tx) = dispatch_tx {
                        let key = (ev.program, ev.regime);
                        let debounced = last_hook_sent
                            .get(&key)
                            .is_some_and(|t| t.elapsed() < Duration::from_secs(10));
                        if !debounced {
                            last_hook_sent.insert(key, Instant::now());
                            if let Err(err) = tx.try_send(ev) {
                                eprintln!(
                                    "Warning: watch hook queue saturated; dropping notification ({err})"
                                );
                            }
                        }
                    }
                }
            }
            let _ = stdout.flush();
        };

        match run_watch_stream(
            &client,
            rf,
            &filter_spec,
            tuner_index,
            udp_port,
            out_dir.as_deref(),
            slice_secs,
            &shutdown,
            &mut on_record,
        ) {
            Ok(outcome) => match outcome.end_reason {
                SessionEndReason::SignalShutdown => break,
                SessionEndReason::DurationReached => {
                    backoff_secs = 5;
                    continue;
                }
                SessionEndReason::TunerPreempted
                | SessionEndReason::StreamInterrupted
                | SessionEndReason::YieldedToPrimaryDvr
                | SessionEndReason::Eof => {
                    if !auto_resume {
                        break;
                    }
                    if outcome.elapsed >= Duration::from_secs(30) {
                        backoff_secs = 5;
                    }
                    eprintln!(
                        "Watch session ended ({:?} after {:.1}s); backing off {backoff_secs}s...",
                        outcome.end_reason,
                        outcome.elapsed.as_secs_f64()
                    );
                    if sleep_interruptible(Duration::from_secs(backoff_secs), &shutdown) {
                        break;
                    }
                    backoff_secs = (backoff_secs * 2).min(60);
                }
            },
            Err(e) if e.is_retryable() && auto_resume => {
                eprintln!(
                    "Retryable watch tuner error on tuner{tuner_index} ({e}); backing off {backoff_secs}s..."
                );
                if sleep_interruptible(Duration::from_secs(backoff_secs), &shutdown) {
                    break;
                }
                backoff_secs = (backoff_secs * 2).min(60);
            }
            Err(e) => {
                drop(dispatch_tx);
                if let Some(h) = dispatch_handle {
                    let _ = h.join();
                }
                return Err(e.into_io_error());
            }
        }
    }

    drop(dispatch_tx);
    if let Some(h) = dispatch_handle {
        let _ = h.join();
    }
    Ok(())
}

/// Tracks the last schedule-level regime (`LiveOverrun`, `SchedulePreempted`, or `ProgramActive`)
/// while ignoring transient `Uncertain` RF blips and `CommercialBreak` spans so a brief glitch
/// during an overrun or preemption never drops the subsequent `ProgramActive` handoff webhook.
fn update_schedule_regime_state(
    last_schedule_regime_by_prog: &mut BTreeMap<u16, BroadcastRegime>,
    ev: &TruthEvent,
) {
    if ev.confidence < Confidence::High {
        return;
    }
    let is_transition = ev.kind == TruthEventKind::RegimeEntered
        || ev.kind == TruthEventKind::PriorDisagreementDetected;
    if !is_transition {
        return;
    }
    if matches!(
        ev.regime,
        BroadcastRegime::LiveOverrun
            | BroadcastRegime::SchedulePreempted
            | BroadcastRegime::ProgramActive
    ) {
        last_schedule_regime_by_prog.insert(ev.program, ev.regime);
    }
}

/// Filters webhook / `--exec` delivery strictly to `Confidence::High` actionable schedule shifts:
/// `LiveOverrun`, `SchedulePreempted`, and the subsequent `ProgramActive` handoff out of them.
fn is_actionable_schedule_shift(ev: &TruthEvent, prev_regime: Option<BroadcastRegime>) -> bool {
    if ev.confidence < Confidence::High {
        return false;
    }
    match ev.regime {
        BroadcastRegime::LiveOverrun => ev.kind == TruthEventKind::RegimeEntered,
        BroadcastRegime::SchedulePreempted => {
            ev.kind == TruthEventKind::PriorDisagreementDetected
                || ev.kind == TruthEventKind::RegimeEntered
        }
        BroadcastRegime::ProgramActive => {
            ev.kind == TruthEventKind::RegimeEntered
                && matches!(
                    prev_regime,
                    Some(BroadcastRegime::LiveOverrun | BroadcastRegime::SchedulePreempted)
                )
        }
        BroadcastRegime::CommercialBreak | BroadcastRegime::Uncertain => false,
    }
}

fn spawn_dispatcher(
    webhook: Option<String>,
    exec_cmd: Option<String>,
) -> (Option<SyncSender<TruthEvent>>, Option<thread::JoinHandle<()>>) {
    if webhook.is_none() && exec_cmd.is_none() {
        return (None, None);
    }
    let (tx, rx) = mpsc::sync_channel::<TruthEvent>(64);
    let handle = thread::spawn(move || {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(5))
            .timeout_read(Duration::from_secs(5))
            .timeout_write(Duration::from_secs(5))
            .build();

        while let Ok(ev) = rx.recv() {
            let Ok(payload) = serde_json::to_string(&ev) else {
                continue;
            };
            if let Some(ref url) = webhook {
                let mut delivered = false;
                for attempt in 0..3u32 {
                    match agent
                        .post(url)
                        .set("Content-Type", "application/json")
                        .send_string(&payload)
                    {
                        Ok(_) => {
                            delivered = true;
                            break;
                        }
                        Err(err) => {
                            eprintln!(
                                "Warning: webhook POST attempt {}/3 to {url} failed: {err}",
                                attempt + 1
                            );
                            if attempt < 2 {
                                thread::sleep(Duration::from_millis(500 * u64::from(attempt + 1)));
                            }
                        }
                    }
                }
                if !delivered {
                    eprintln!("Warning: giving up on webhook delivery for seq={}", ev.seq);
                }
            }
            if let Some(ref cmd) = exec_cmd {
                run_exec_hook(cmd, &payload);
            }
        }
    });
    (Some(tx), Some(handle))
}

fn run_exec_hook(cmd: &str, payload: &str) {
    // Redirect child stdout to null so hook output can never corrupt `aircheck watch`'s
    // pure NDJSON stdout stream; keep stderr inherited for operator visibility.
    let mut child = if cfg!(windows) {
        Command::new("cmd")
            .args(["/C", cmd])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
    } else {
        Command::new("sh")
            .args(["-c", cmd])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
    };
    match child {
        Ok(ref mut c) => {
            if let Some(mut stdin) = c.stdin.take() {
                let _ = writeln!(stdin, "{payload}");
            }
            match c.wait() {
                Ok(st) if st.success() => {}
                Ok(st) => eprintln!("Warning: --exec hook exited with status {st}"),
                Err(err) => eprintln!("Warning: failed waiting for --exec hook: {err}"),
            }
        }
        Err(err) => eprintln!("Warning: failed to spawn --exec hook `{cmd}`: {err}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_ev(kind: TruthEventKind, regime: BroadcastRegime, confidence: Confidence) -> TruthEvent {
        TruthEvent {
            seq: 1,
            program: 3,
            virtual_channel: Some("10.1".to_string()),
            kind,
            regime,
            confidence,
            pts_90khz: Some(90_000),
            rel_secs: Some(1.0),
            observed_at_utc_ms: None,
            stt_utc_ms: None,
            anchored_pts_90khz: None,
            evidence: vec![],
        }
    }

    #[test]
    fn webhook_filter_passes_only_high_confidence_schedule_shifts() {
        assert!(is_actionable_schedule_shift(
            &mk_ev(
                TruthEventKind::RegimeEntered,
                BroadcastRegime::LiveOverrun,
                Confidence::High
            ),
            Some(BroadcastRegime::ProgramActive)
        ));
        assert!(!is_actionable_schedule_shift(
            &mk_ev(
                TruthEventKind::RegimeEntered,
                BroadcastRegime::LiveOverrun,
                Confidence::Medium
            ),
            Some(BroadcastRegime::ProgramActive)
        ));
        assert!(is_actionable_schedule_shift(
            &mk_ev(
                TruthEventKind::PriorDisagreementDetected,
                BroadcastRegime::SchedulePreempted,
                Confidence::High
            ),
            Some(BroadcastRegime::ProgramActive)
        ));
        assert!(is_actionable_schedule_shift(
            &mk_ev(
                TruthEventKind::RegimeEntered,
                BroadcastRegime::ProgramActive,
                Confidence::High
            ),
            Some(BroadcastRegime::LiveOverrun)
        ));
        assert!(!is_actionable_schedule_shift(
            &mk_ev(
                TruthEventKind::RegimeEntered,
                BroadcastRegime::ProgramActive,
                Confidence::High
            ),
            Some(BroadcastRegime::CommercialBreak)
        ));
        assert!(!is_actionable_schedule_shift(
            &mk_ev(
                TruthEventKind::RegimeEntered,
                BroadcastRegime::CommercialBreak,
                Confidence::High
            ),
            Some(BroadcastRegime::ProgramActive)
        ));
    }

    #[test]
    fn transient_uncertain_or_break_during_overrun_preserves_handoff_webhook() {
        let mut state: BTreeMap<u16, BroadcastRegime> = BTreeMap::new();
        let ev_ov = mk_ev(
            TruthEventKind::RegimeEntered,
            BroadcastRegime::LiveOverrun,
            Confidence::High,
        );
        assert!(is_actionable_schedule_shift(&ev_ov, state.get(&3).copied()));
        update_schedule_regime_state(&mut state, &ev_ov);

        let ev_rf = mk_ev(
            TruthEventKind::RegimeEntered,
            BroadcastRegime::Uncertain,
            Confidence::Low,
        );
        assert!(!is_actionable_schedule_shift(&ev_rf, state.get(&3).copied()));
        update_schedule_regime_state(&mut state, &ev_rf);

        let ev_brk = mk_ev(
            TruthEventKind::RegimeEntered,
            BroadcastRegime::CommercialBreak,
            Confidence::High,
        );
        assert!(!is_actionable_schedule_shift(&ev_brk, state.get(&3).copied()));
        update_schedule_regime_state(&mut state, &ev_brk);

        let ev_handoff = mk_ev(
            TruthEventKind::RegimeEntered,
            BroadcastRegime::ProgramActive,
            Confidence::High,
        );
        assert!(
            is_actionable_schedule_shift(&ev_handoff, state.get(&3).copied()),
            "ProgramActive handoff after transient RF/CommercialBreak must still fire webhook"
        );
        update_schedule_regime_state(&mut state, &ev_handoff);
        assert_eq!(state.get(&3).copied(), Some(BroadcastRegime::ProgramActive));
    }
}
