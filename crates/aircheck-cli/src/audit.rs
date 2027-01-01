use std::fs;
use std::io;
use std::path::PathBuf;

use aircheck_invariants::{
    AuditOptions, audit_paths, load_profiles, render_json, render_markdown,
};
use clap::ValueEnum;

use crate::common::now_utc_ms;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum AuditFormat {
    Md,
    Json,
}

/// Parses a human duration string such as `24h`, `7d`, `30m`, or `3600s` into milliseconds.
pub fn parse_duration_ms(spec: &str) -> io::Result<i64> {
    let s = spec.trim();
    if s.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "empty --since duration",
        ));
    }
    let (num_str, mult_ms): (&str, i64) = if let Some(n) = s.strip_suffix('d') {
        (n, 86_400_000)
    } else if let Some(n) = s.strip_suffix('h') {
        (n, 3_600_000)
    } else if let Some(n) = s.strip_suffix('m') {
        (n, 60_000)
    } else if let Some(n) = s.strip_suffix('s') {
        (n, 1_000)
    } else {
        (s, 1_000)
    };
    let val: i64 = num_str.trim().parse().map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid --since duration '{spec}' (expected e.g. 24h, 7d, 30m, 3600s)"),
        )
    })?;
    if val < 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("--since duration must be non-negative: '{spec}'"),
        ));
    }
    val.checked_mul(mult_ms).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("--since duration overflow: '{spec}'"),
        )
    })
}

#[allow(clippy::too_many_arguments)]
pub fn run_audit(
    paths: Vec<PathBuf>,
    profiles_path: Option<PathBuf>,
    explicit_profile_id: Option<String>,
    since: Option<String>,
    format: AuditFormat,
    only_exceptions: bool,
    emit_profiles_path: Option<PathBuf>,
    allow_legacy_gop_overflow: bool,
    strict: bool,
) -> io::Result<i32> {
    let catalog = match profiles_path {
        Some(p) => Some(load_profiles(p)?),
        None => None,
    };
    if let Some(ref pid) = explicit_profile_id {
        let Some(ref cat) = catalog else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("--profile '{pid}' requires --profiles <FILE>"),
            ));
        };
        let exists = cat
            .multiplexes
            .iter()
            .any(|m| m.programs.iter().any(|p| p.id == *pid));
        if !exists {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("--profile '{pid}' does not match any program profile id in --profiles"),
            ));
        }
    }
    let min_started_utc_ms = match since {
        Some(spec) => {
            let dur_ms = parse_duration_ms(&spec)?;
            Some(now_utc_ms().saturating_sub(dur_ms))
        }
        None => None,
    };
    let options = AuditOptions {
        explicit_profile_id,
        allow_legacy_gop_overflow,
        strict,
        only_exceptions,
    };

    let (report, candidates) = audit_paths(&paths, catalog.as_ref(), min_started_utc_ms, &options)?;

    if let Some(emit_path) = emit_profiles_path {
        if let Some(parent) = emit_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let body = serde_json::to_string_pretty(&candidates)
            .map_err(|e| io::Error::other(format!("serialize candidate profiles: {e}")))?;
        fs::write(&emit_path, format!("{body}\n"))?;
    }

    match format {
        AuditFormat::Md => print!("{}", render_markdown(&report, &options)),
        AuditFormat::Json => {
            let body = render_json(&report)
                .map_err(|e| io::Error::other(format!("serialize audit JSON: {e}")))?;
            println!("{body}");
        }
    }

    Ok(report.exit_code)
}
