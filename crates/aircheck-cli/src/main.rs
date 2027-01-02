mod audit;
mod capture;
mod common;
mod ingest;
mod inspect;
mod survey;
mod truth;
mod watch;

use std::path::PathBuf;

use clap::{Parser, Subcommand};

use crate::audit::AuditFormat;
use crate::capture::LiveTransport;
use crate::truth::{MinCoverage, TruthFormat};

#[derive(Parser)]
#[command(
    name = "aircheck",
    version = env!("AIRCHECK_BUILD_VERSION"),
    about = "Pixel-free ATSC 1.0 metadata corpus collector and inspector"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Ingest an offline MPEG-TS recording (local path or http:// URL) into a corpus directory.
    Ingest {
        /// Local .ts/.mpg file path or http:// URL.
        source: String,
        /// Exact output corpus session directory.
        #[arg(long)]
        out: PathBuf,
        /// Optional human-readable source label stored in session.json (avoids leaking URLs/paths).
        #[arg(long)]
        label: Option<String>,
        /// Optional cap on input bytes to read (useful for quick smoke tests).
        #[arg(long)]
        max_bytes: Option<u64>,
        /// Allow overwriting an existing corpus session in --out.
        #[arg(long, default_value_t = false)]
        overwrite: bool,
    },
    /// Passively capture live ATSC 1.0 metadata from a network tuner (HDHomeRun).
    Capture {
        /// Network tuner host or base URL (e.g. http://tuner.local).
        #[arg(long)]
        tuner: String,
        /// Physical RF channel number (e.g. 24).
        #[arg(long, conflicts_with = "channel")]
        rf: Option<u16>,
        /// Virtual channel number (e.g. 2.1; uses HTTP transport).
        #[arg(long, conflicts_with = "rf")]
        channel: Option<String>,
        /// Live transport protocol (defaults to unlocked port 65001 for --rf, HTTP for --channel).
        #[arg(long, value_enum)]
        transport: Option<LiveTransport>,
        /// Hardware PID filter for port 65001 ("auto", "auto:all", "full", or explicit hex PID ranges).
        #[arg(long)]
        filter: Option<String>,
        /// Tuner index to use for unlocked port 65001 capture (default: 1).
        #[arg(long, default_value_t = 1)]
        tuner_index: u8,
        /// Local UDP bind port for port 65001 capture (0 = ephemeral).
        #[arg(long, default_value_t = 0)]
        udp_port: u16,
        /// Stop capture cleanly after this many seconds (0 = continuous until SIGINT/SIGTERM).
        #[arg(long, default_value_t = 60)]
        duration: u64,
        /// When running continuously (--duration 0), rotate into fresh session subdirectories every N seconds.
        #[arg(long, default_value_t = 3600)]
        rotate_secs: u64,
        /// Automatically wait with backoff and resume if preempted or hit by transient network errors.
        #[arg(long, default_value_t = false)]
        auto_resume: bool,
        /// Allow overwriting an existing session if a timestamped name collides.
        #[arg(long, default_value_t = false)]
        overwrite: bool,
        /// Corpus root directory (session subdirectories are created inside --out).
        #[arg(long)]
        out: PathBuf,
    },
    /// Sequentially capture multiple physical RF channels on an unlocked tuner with wire-driven auto filtering.
    Survey {
        /// Network tuner host or base URL (e.g. http://tuner.local).
        #[arg(long)]
        tuner: String,
        /// Physical RF channels to sweep (comma-separated or repeated, e.g. --rf 22,25,26,12).
        #[arg(long, value_delimiter = ',', required = true)]
        rf: Vec<u16>,
        /// Capture duration per RF channel in seconds (default: 3600).
        #[arg(long, default_value_t = 3600)]
        each: u64,
        /// Tuner index to use for unlocked port 65001 capture (default: 0).
        #[arg(long, default_value_t = 0)]
        tuner_index: u8,
        /// Hardware PID filter ("auto" [default], "auto:all", "full", or explicit hex PID ranges).
        #[arg(long)]
        filter: Option<String>,
        /// Local UDP bind port for port 65001 capture (0 = ephemeral).
        #[arg(long, default_value_t = 0)]
        udp_port: u16,
        /// Maximum polite retries per RF channel on transient preemption or network errors.
        #[arg(long, default_value_t = 5)]
        max_retries: u32,
        /// Allow overwriting existing per-RF session directories in --out.
        #[arg(long, default_value_t = false)]
        overwrite: bool,
        /// Survey output root directory (creates rf<N>/ subdirectories inside --out).
        #[arg(long)]
        out: PathBuf,
    },
    /// Summarize a captured corpus session directory.
    Summary {
        /// Corpus session directory containing session.json + events.jsonl.zst.
        dir: PathBuf,
    },
    /// Re-decode an archived corpus session from its stored raw wire payloads through current parsers.
    Replay {
        /// Existing corpus session directory.
        src: PathBuf,
        /// Output directory for the re-decoded corpus session.
        #[arg(long)]
        out: PathBuf,
        /// Allow overwriting an existing corpus session in --out.
        #[arg(long, default_value_t = false)]
        overwrite: bool,
    },
    /// Inspect individual decoded events matching an event type filter.
    Inspect {
        /// Corpus session directory containing session.json + events.jsonl.zst.
        dir: PathBuf,
        /// Optional event type filter (e.g. afd_changed, discontinuity, xds_packet, ac3_header_changed).
        #[arg(long)]
        kind: Option<String>,
        /// Maximum number of matching records to print.
        #[arg(long, default_value_t = 25)]
        limit: usize,
    },
    /// Render a readable chronological timeline of structural events and caption cues (in seconds from start).
    Timeline {
        /// Corpus session directory containing session.json + events.jsonl.zst.
        dir: PathBuf,
        /// Optional start time in seconds from first stream PTS.
        #[arg(long)]
        from_sec: Option<f64>,
        /// Optional end time in seconds from first stream PTS.
        #[arg(long)]
        to_sec: Option<f64>,
        /// Optional MPEG program number filter.
        #[arg(long)]
        program: Option<u16>,
        /// Include CEA-708 DefineWindow and discontinuity lines in addition to structural + caption cues.
        #[arg(long, default_value_t = false)]
        verbose: bool,
    },
    /// Audit archived corpus sessions against executable broadcast canon invariants and station profiles.
    Audit {
        /// One or more session directories or parent corpus roots to walk recursively.
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// Optional local StationProfileSet JSON baseline file.
        #[arg(long)]
        profiles: Option<PathBuf>,
        /// Optional explicit ProgramProfile ID binding for offline single-program files.
        #[arg(long)]
        profile: Option<String>,
        /// Only audit sessions whose started_at_utc_ms falls within DURATION (e.g. 24h, 7d, 30m).
        #[arg(long)]
        since: Option<String>,
        /// Output format (md or json).
        #[arg(long, value_enum, default_value_t = AuditFormat::Md)]
        format: AuditFormat,
        /// Omit all-green sessions and partial QUEUE_PROGRESS (< target) from Markdown output.
        #[arg(long, default_value_t = false)]
        only_exceptions: bool,
        /// Write synthesized candidate profiles for clean unprofiled sessions to FILE.
        #[arg(long)]
        emit_profiles: Option<PathBuf>,
        /// Treat GopBufferOverflow in pre-anchor-interval archives as UnverifiedRf instead of INV-104 FAIL.
        #[arg(long, default_value_t = false)]
        allow_legacy_gop_overflow: bool,
        /// Elevate ContextSuspect and UnverifiedRf diagnostic callouts to exit code 4.
        #[arg(long, default_value_t = false)]
        strict: bool,
    },
    /// Classify commercial breaks, overruns, preemptions, and target-show bounds from a corpus session or .ts file.
    Truth {
        /// Corpus session directory or raw MPEG-TS (.ts/.mpg) recording path.
        source: PathBuf,
        /// Optional local StationProfileSet JSON baseline file.
        #[arg(long)]
        profiles: Option<PathBuf>,
        /// Optional explicit ProgramProfile ID (paired with --program on multi-program inputs).
        #[arg(long)]
        profile: Option<String>,
        /// Optional SessionContext JSON override (auto-loads <SESSION_DIR>/context.json if present).
        #[arg(long)]
        context: Option<PathBuf>,
        /// Target MPEG program number (required for --format edl on multi-program inputs).
        #[arg(long)]
        program: Option<u16>,
        /// Optional target program title for resolving TargetAiringWindow on padded recordings.
        #[arg(long)]
        target_title: Option<String>,
        /// In --format edl, also emit cut intervals for pre-show overrun lead-in and post-show tail.
        #[arg(long, default_value_t = false)]
        include_non_target: bool,
        /// Output format (json or edl).
        #[arg(long, value_enum, default_value_t = TruthFormat::Json)]
        format: TruthFormat,
        /// Refuse EDL export (exit 5) when observed coverage is below this threshold.
        #[arg(long, value_enum, default_value_t = MinCoverage::Full)]
        min_coverage: MinCoverage,
    },
    /// Passively watch a live RF multiplex for sports overruns, preemptions, and regime shifts (NDJSON + webhooks).
    Watch {
        /// Network tuner host or base URL (e.g. http://tuner.local).
        #[arg(long)]
        tuner: String,
        /// Physical RF channel number (e.g. 30).
        #[arg(long)]
        rf: u16,
        /// Tuner index to use for unlocked port 65001 capture (default: 1).
        #[arg(long, default_value_t = 1)]
        tuner_index: u8,
        /// Hardware PID filter (default: auto:all so sibling programs are preserved).
        #[arg(long)]
        filter: Option<String>,
        /// Local UDP bind port for port 65001 capture (0 = ephemeral).
        #[arg(long, default_value_t = 0)]
        udp_port: u16,
        /// Optional local StationProfileSet JSON baseline file.
        #[arg(long)]
        profiles: Option<PathBuf>,
        /// Optional external EPG SessionContext JSON file.
        #[arg(long)]
        context: Option<PathBuf>,
        /// Optional MPEG program filter (repeatable or comma-separated; default: all active programs).
        #[arg(long, value_delimiter = ',')]
        program: Vec<u16>,
        /// Optional LAN http:// URL to POST Confidence::High schedule-shift TruthEvent JSON payloads.
        #[arg(long)]
        webhook: Option<String>,
        /// Optional local hook command invoked with JSON TruthEvent on stdin.
        #[arg(long)]
        exec: Option<String>,
        /// Optional corpus root directory for simultaneous hourly-rotated archival capture.
        #[arg(long)]
        out: Option<PathBuf>,
        /// Session rotation interval in seconds when --out is set (default: 3600).
        #[arg(long, default_value_t = 3600)]
        rotate_secs: u64,
        /// Automatically wait with backoff and resume on preemption or transient tuner errors.
        #[arg(long, default_value_t = false)]
        auto_resume: bool,
    },
}

fn main() {
    // Use try_parse() so CLI usage errors exit with code 1 (preserving RFC 0002 exit 2 for Tier-1 FAIL)
    // while `--help` and `--version` continue to exit 0.
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => {
            let is_err = err.use_stderr();
            let _ = err.print();
            std::process::exit(if is_err { 1 } else { 0 });
        }
    };
    let res = match cli.command {
        Commands::Ingest {
            source,
            out,
            label,
            max_bytes,
            overwrite,
        } => ingest::run_ingest(source, out, label, max_bytes, overwrite).map(|()| 0),
        Commands::Capture {
            tuner,
            rf,
            channel,
            transport,
            filter,
            tuner_index,
            udp_port,
            duration,
            rotate_secs,
            auto_resume,
            overwrite,
            out,
        } => capture::run_capture(
            tuner,
            rf,
            channel,
            transport,
            filter,
            tuner_index,
            udp_port,
            duration,
            rotate_secs,
            auto_resume,
            overwrite,
            out,
        )
        .map(|()| 0),
        Commands::Survey {
            tuner,
            rf,
            each,
            tuner_index,
            filter,
            udp_port,
            max_retries,
            overwrite,
            out,
        } => survey::run_survey(
            tuner,
            rf,
            each,
            tuner_index,
            filter,
            udp_port,
            max_retries,
            overwrite,
            out,
        )
        .map(|()| 0),
        Commands::Summary { dir } => inspect::run_summary(dir).map(|()| 0),
        Commands::Replay {
            src,
            out,
            overwrite,
        } => inspect::run_replay(src, out, overwrite).map(|()| 0),
        Commands::Inspect { dir, kind, limit } => inspect::run_inspect(dir, kind, limit).map(|()| 0),
        Commands::Timeline {
            dir,
            from_sec,
            to_sec,
            program,
            verbose,
        } => inspect::run_timeline(dir, from_sec, to_sec, program, verbose).map(|()| 0),
        Commands::Audit {
            paths,
            profiles,
            profile,
            since,
            format,
            only_exceptions,
            emit_profiles,
            allow_legacy_gop_overflow,
            strict,
        } => audit::run_audit(
            paths,
            profiles,
            profile,
            since,
            format,
            only_exceptions,
            emit_profiles,
            allow_legacy_gop_overflow,
            strict,
        ),
        Commands::Truth {
            source,
            profiles,
            profile,
            context,
            program,
            target_title,
            include_non_target,
            format,
            min_coverage,
        } => truth::run_truth(
            source,
            profiles,
            profile,
            context,
            program,
            target_title,
            include_non_target,
            format,
            min_coverage,
        ),
        Commands::Watch {
            tuner,
            rf,
            tuner_index,
            filter,
            udp_port,
            profiles,
            context,
            program,
            webhook,
            exec,
            out,
            rotate_secs,
            auto_resume,
        } => watch::run_watch(
            tuner,
            rf,
            tuner_index,
            filter,
            udp_port,
            profiles,
            context,
            program,
            webhook,
            exec,
            out,
            rotate_secs,
            auto_resume,
        )
        .map(|()| 0),
    };
    match res {
        Ok(0) => {}
        Ok(code) => std::process::exit(code),
        Err(err) => {
            eprintln!("aircheck error: {err}");
            std::process::exit(1);
        }
    }
}
