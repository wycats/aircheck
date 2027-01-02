//! Dual-execution `proptest` and regression suite for `aircheck-invariants`.
//!
//! Constructs synthetic `CorpusRecord` timelines and runs them through the EXACT SAME
//! `SessionFacts::from_records` + `evaluate_session` + `evaluate_batch` pipeline executed
//! by `aircheck audit` on real broadcast archives.

use aircheck_corpus::{
    CaptureScope, CorpusEvent, CorpusRecord, SCHEMA_VERSION, SessionEndReason, SessionManifest,
    SourceKind,
};
use aircheck_invariants::{
    AiringPrior, AuditOptions, CONTEXT_SCHEMA_VERSION, Cea708Mode, Cea708Profile, ChannelContext,
    GuideSource, MultiplexMatch, MultiplexProfile, PROFILE_SCHEMA_VERSION, PmtAdvisoryExpectation,
    ProgramMatch, ProgramProfile, RangeI64, SchedulePriors, SessionContext, SessionFacts,
    StationProfileSet, Verdict, XdsAdBusMode, evaluate_batch, evaluate_session, exit_codes,
    infer_observed_xds_ad_bus, merge_candidate_profile, render_markdown,
    synthesize_candidate_profile, synthesize_psip_context,
};
use aircheck_wire::{
    Ac3AudioCodingMode, Ac3Header, Cea608Channel, Cea608Frame, Cea608Mode, Cea608Op, Cea608Pac,
    Cea708Command, Cea708Packet, Cea708ServiceBlock, Cea708WindowDef, ContentAdvisory,
    DiscontinuityKind, EitEvent, PmtStream, PmtTable, PsipEit, PsipEtt, PsipStt, PsipTvct,
    RawBytes, Scte35Info, StreamTime, TvctChannel, WireEvent, XdsDecoded, XdsPacket,
    psip::GPS_EPOCH_UNIX_SECS,
};
use proptest::prelude::*;

const PTS_MASK: u64 = (1u64 << 33) - 1;
const VIDEO_PID: u16 = 0x0031;

fn base_manifest(packets_seen: u64, end_reason: Option<SessionEndReason>) -> SessionManifest {
    SessionManifest {
        session_id: "synth-session".to_string(),
        schema_version: SCHEMA_VERSION,
        parser_version: "0.1.0+synth".to_string(),
        source_kind: SourceKind::LivePort65001Udp,
        source_label: "synth-rf24".to_string(),
        capture_scope: CaptureScope::FilteredMultiplex,
        rf_channel: Some(24),
        virtual_channel: None,
        pid_filter: Some("auto".to_string()),
        tuner_index: Some(0),
        started_at_utc_ms: 1_798_700_000_000,
        ended_at_utc_ms: end_reason.map(|_| 1_798_703_600_000),
        end_reason,
        packets_seen,
        events_written: 100,
        events_file: "events.jsonl.zst".to_string(),
    }
}

fn wire_rec(seq: u64, prog: Option<u16>, pid: Option<u16>, pts: Option<u64>, ev: WireEvent) -> CorpusRecord {
    CorpusRecord {
        session_id: "synth-session".to_string(),
        seq,
        observed_at_utc_ms: Some(1_798_700_000_000),
        byte_offset: seq * 188,
        stream_time: StreamTime {
            pcr_90khz: pts,
            pts_90khz: pts,
        },
        stt_utc_ms: None,
        program: prog,
        pid,
        event: CorpusEvent::Wire(ev),
    }
}

fn pmt_rec(seq: u64, prog: u16, advisory: Option<&str>) -> CorpusRecord {
    let advisories = advisory
        .map(|d| {
            vec![ContentAdvisory {
                rating_region: 1,
                dimensions: vec![(0, 4)],
                description: Some(d.to_string()),
            }]
        })
        .unwrap_or_default();
    wire_rec(
        seq,
        Some(prog),
        Some(0x0030),
        None,
        WireEvent::PmtChanged {
            table: PmtTable {
                program_number: prog,
                version_number: 1,
                pcr_pid: VIDEO_PID,
                registration: Some("GA94".to_string()),
                advisories,
                streams: vec![
                    PmtStream {
                        pid: VIDEO_PID,
                        stream_type: 0x02,
                        language: None,
                        registration: None,
                    },
                    PmtStream {
                        pid: 0x0034,
                        stream_type: 0x81,
                        language: Some("eng".to_string()),
                        registration: None,
                    },
                    PmtStream {
                        pid: 0x0035,
                        stream_type: 0x81,
                        language: Some("spa".to_string()),
                        registration: None,
                    },
                ],
            },
            raw: RawBytes(vec![]),
        },
    )
}

fn mode_rec(seq: u64, prog: u16, pts: u64, mode: Cea608Mode, text: &str) -> CorpusRecord {
    let mut ops = vec![Cea608Op::Mode {
        channel: Cea608Channel::Cc1,
        mode,
    }];
    if !text.is_empty() {
        ops.push(Cea608Op::Text {
            channel: Cea608Channel::Cc1,
            text: text.to_string(),
        });
    }
    wire_rec(
        seq,
        Some(prog),
        Some(VIDEO_PID),
        Some(pts & PTS_MASK),
        WireEvent::Cea608Frame(Cea608Frame {
            ops,
            text: text.to_string(),
            raw_pairs: vec![],
            entry_channel: Cea608Channel::Cc1,
            null_gap_before: false,
        }),
    )
}

fn xds_rating_rec(seq: u64, prog: u16, pts: u64, rating: &str) -> CorpusRecord {
    wire_rec(
        seq,
        Some(prog),
        Some(VIDEO_PID),
        Some(pts & PTS_MASK),
        WireEvent::XdsPacket(XdsPacket {
            class: 0x01,
            packet_type: 0x05,
            checksum_valid: true,
            decoded: XdsDecoded::UsTvRating {
                rating: rating.to_string(),
                suggestive_dialogue: false,
                coarse_language: false,
                sexual_content: false,
                violence: false,
            },
            raw: vec![0x01, 0x05, 0x48, 0x43, 0x0F, 0x00],
        }),
    )
}

fn empty_context(source: GuideSource) -> SessionContext {
    SessionContext {
        schema_version: CONTEXT_SCHEMA_VERSION,
        captured_at_utc_ms: 1_798_700_000_000,
        guide_source: source,
        provider: None,
        broadcast_start_utc_s: None,
        rf_channel: Some(24),
        channels: vec![],
    }
}

fn rated_non_live_context(source: GuideSource) -> SessionContext {
    SessionContext {
        schema_version: CONTEXT_SCHEMA_VERSION,
        captured_at_utc_ms: 1_798_700_000_000,
        guide_source: source,
        provider: Some("test-epg".to_string()),
        broadcast_start_utc_s: None,
        rf_channel: Some(24),
        channels: vec![ChannelContext {
            virtual_channel: "2.1".to_string(),
            program_number: Some(3),
            airings: vec![AiringPrior {
                title: "Evening Quiz".to_string(),
                episode_title: None,
                description: None,
                start_utc_s: 1_798_700_000,
                duration_s: 3600,
                categories: vec!["Series".to_string()],
                genres: vec!["Game Show".to_string()],
                tags: vec!["CC".to_string()],
                content_rating: Some("TV-G".to_string()),
                series_id: Some("SH123".to_string()),
                is_live: false,
                is_new: true,
            }],
        }],
    }
}

fn empty_priors(source: GuideSource) -> SchedulePriors {
    SchedulePriors::from_single(empty_context(source))
}

fn rated_non_live_priors(source: GuideSource) -> SchedulePriors {
    SchedulePriors::from_single(rated_non_live_context(source))
}

fn arch_a_catalog() -> StationProfileSet {
    StationProfileSet {
        schema_version: PROFILE_SCHEMA_VERSION,
        multiplexes: vec![MultiplexProfile {
            id: "test-mux-24".to_string(),
            matcher: MultiplexMatch {
                rf_channel: Some(24),
                transport_stream_id: None,
            },
            stt_skew_ms: Some(RangeI64 {
                min: 24_000,
                max: 29_000,
            }),
            mgt_guide_pids: None,
            programs: vec![ProgramProfile {
                id: "test-aff-hd".to_string(),
                matcher: ProgramMatch {
                    program_number: Some(3),
                    source_id: None,
                    virtual_channel: None,
                    short_name: None,
                },
                pmt_advisory: Some(PmtAdvisoryExpectation::Present),
                xds_ad_bus: Some(XdsAdBusMode::InjectsNone),
                afd_mode: None,
                ac3_tracks: vec![],
                cea708_profile: Some(Cea708Profile {
                    mode: Cea708Mode::Upconverted32col,
                    active_services: vec![1],
                }),
                clw_profile: None,
            }],
        }],
    }
}

proptest! {
    #[test]
    fn inv202_clean_painton_passes_across_33bit_pts_wraparound(
        start_pts in 0u64..=PTS_MASK,
        rev_ms in 170u64..=4490u64,
    ) {
        let rev_ticks = rev_ms * 90;
        let pop_pts = start_pts.wrapping_add(rev_ticks) & PTS_MASK;
        let records = vec![
            pmt_rec(0, 3, Some("TV-14")),
            mode_rec(1, 3, start_pts, Cea608Mode::PaintOn, "Great deal!"),
            mode_rec(2, 3, pop_pts, Cea608Mode::PopOn, "Buy now"),
        ];
        let facts = SessionFacts::from_records(
            base_manifest(1_000_000, Some(SessionEndReason::DurationReached)),
            records,
            false,
        );
        let rep = evaluate_session(&facts, &empty_priors(GuideSource::PsipOnly), None, &AuditOptions::default());
        let o = rep.outcomes.iter().find(|o| o.invariant_id == "INV-202").expect("INV-202 outcome");
        prop_assert_eq!(o.verdict, Verdict::Pass);
    }

    #[test]
    fn inv202_clean_outlier_violates_and_rf_burst_downgrades_to_unverified_rf(
        start_pts in 0u64..=PTS_MASK,
        rev_ms in 4550u64..=5400u64,
        te_burst in 1usize..=50usize,
    ) {
        let rev_ticks = rev_ms * 90;
        let pop_pts = start_pts.wrapping_add(rev_ticks) & PTS_MASK;

        // 1. Clean (0-TE) pulse exceeding 4.50s ceiling -> Violated (ANOMALY, exit 3).
        let clean_recs = vec![
            pmt_rec(0, 3, Some("TV-14")),
            mode_rec(1, 3, start_pts, Cea608Mode::PaintOn, "Long ad cue"),
            mode_rec(2, 3, pop_pts, Cea608Mode::PopOn, "Second cue"),
        ];
        let facts_clean = SessionFacts::from_records(
            base_manifest(1_000_000, Some(SessionEndReason::DurationReached)),
            clean_recs.clone(),
            false,
        );
        let rep_clean = evaluate_session(&facts_clean, &empty_priors(GuideSource::PsipOnly), None, &AuditOptions::default());
        let o_clean = rep_clean.outcomes.iter().find(|o| o.invariant_id == "INV-202").unwrap();
        prop_assert_eq!(o_clean.verdict, Verdict::Violated);
        let batch_clean = evaluate_batch(vec![rep_clean], &AuditOptions::default());
        prop_assert_eq!(batch_clean.exit_code, exit_codes::ANOMALY);

        // 2. Same pulse with video-PID TE burst at +0.9s -> downgraded to UnverifiedRf (exit 0; --strict -> exit 4).
        let mut noisy_recs = clean_recs;
        let te_pts = start_pts.wrapping_add(81_000) & PTS_MASK; // +0.9s
        for i in 0..te_burst {
            noisy_recs.push(wire_rec(
                10 + i as u64,
                Some(3),
                Some(VIDEO_PID),
                Some(te_pts),
                WireEvent::Discontinuity {
                    kind: DiscontinuityKind::TransportError,
                    expected: None,
                    observed: None,
                    detail: "rf burst".to_string(),
                },
            ));
        }
        let facts_noisy = SessionFacts::from_records(
            base_manifest(1_000_000, Some(SessionEndReason::DurationReached)),
            noisy_recs,
            false,
        );
        let rep_noisy = evaluate_session(&facts_noisy, &empty_priors(GuideSource::PsipOnly), None, &AuditOptions::default());
        let o_noisy = rep_noisy.outcomes.iter().find(|o| o.invariant_id == "INV-202").unwrap();
        prop_assert_eq!(o_noisy.verdict, Verdict::UnverifiedRf);

        let batch_default = evaluate_batch(vec![rep_noisy.clone()], &AuditOptions::default());
        prop_assert_eq!(batch_default.exit_code, exit_codes::CLEAN);
        let strict_opts = AuditOptions { strict: true, ..Default::default() };
        let batch_strict = evaluate_batch(vec![rep_noisy], &strict_opts);
        prop_assert_eq!(batch_strict.exit_code, exit_codes::DRIFT);
    }
}

#[test]
fn five_frame_sync_dot_wake_is_not_flagged_as_commercial_violation() {
    // Reproduces PER 0004 NBC Act 5 return: PaintOn(".") -> EDM in 133.5ms, followed 17.18s later by PopOn.
    let t0 = 900_000u64;
    let records = vec![
        pmt_rec(0, 3, Some("TV-14")),
        mode_rec(1, 3, t0, Cea608Mode::PaintOn, ""),
        wire_rec(
            2,
            Some(3),
            Some(VIDEO_PID),
            Some(t0 + 3003),
            WireEvent::Cea608Frame(Cea608Frame {
                ops: vec![Cea608Op::Pac(Cea608Pac {
                    channel: Cea608Channel::Cc1,
                    row: 15,
                    indent: Some(12),
                    underline: false,
                })],
                text: String::new(),
                raw_pairs: vec![[0x14, 0x76]],
                entry_channel: Cea608Channel::Cc1,
                null_gap_before: false,
            }),
        ),
        wire_rec(
            3,
            Some(3),
            Some(VIDEO_PID),
            Some(t0 + 9009),
            WireEvent::Cea608Frame(Cea608Frame {
                ops: vec![Cea608Op::Text {
                    channel: Cea608Channel::Cc1,
                    text: ".".to_string(),
                }],
                text: ".".to_string(),
                raw_pairs: vec![[0x2E, 0x00]],
                entry_channel: Cea608Channel::Cc1,
                null_gap_before: false,
            }),
        ),
        wire_rec(
            4,
            Some(3),
            Some(VIDEO_PID),
            Some(t0 + 12_012), // 133.5 ms
            WireEvent::Cea608Frame(Cea608Frame {
                ops: vec![Cea608Op::EraseDisplayedMemory {
                    channel: Cea608Channel::Cc1,
                }],
                text: String::new(),
                raw_pairs: vec![[0x14, 0x2C]],
                entry_channel: Cea608Channel::Cc1,
                null_gap_before: false,
            }),
        ),
        // Act 5 Cue #1 arrives 14.65s later and reverts to PopOn at +17.18s from dot (2.53s from Cue #1).
        mode_rec(5, 3, t0 + 1_318_500, Cea608Mode::PaintOn, "[solemn music]"),
        mode_rec(6, 3, t0 + 1_546_200, Cea608Mode::PopOn, "What happened?"),
    ];
    let facts = SessionFacts::from_records(
        base_manifest(1_000_000, Some(SessionEndReason::DurationReached)),
        records,
        false,
    );
    let rep = evaluate_session(&facts, &empty_priors(GuideSource::PsipOnly), None, &AuditOptions::default());
    let o = rep.outcomes.iter().find(|o| o.invariant_id == "INV-202").unwrap();
    assert_eq!(o.verdict, Verdict::Pass);
    assert_eq!(o.evidence["sync_dot_wakes"].as_u64(), Some(1));
    assert_eq!(o.evidence["clean_paired_count"].as_u64(), Some(1));
}

#[test]
fn cea708_toggle_windows_dialogue_never_creates_false_silence_gap() {
    // Reproduces PER 0004 B1: 90s of continuous ToggleWindows Spanish dialogue with 0 DLW(0xFF)
    // followed by a real 290s commercial break silence.
    let mut records = vec![pmt_rec(0, 3, Some("TV-14"))];
    let mut seq = 1u64;
    for sec in 0..90u64 {
        records.push(wire_rec(
            seq,
            Some(3),
            Some(VIDEO_PID),
            Some(sec * 90_000),
            WireEvent::Cea708Packet(Cea708Packet {
                sequence_number: (sec % 4) as u8,
                services: vec![Cea708ServiceBlock {
                    service_number: 2,
                    commands: vec![
                        Cea708Command::ToggleWindows { mask: 0x03 },
                        Cea708Command::Text {
                            text: "Hola".to_string(),
                        },
                    ],
                    raw: vec![],
                }],
                raw: vec![],
            }),
        ));
        seq += 1;
    }
    // Real 290s commercial break silence -> resumes at t = 380s.
    records.push(wire_rec(
        seq,
        Some(3),
        Some(VIDEO_PID),
        Some(380 * 90_000),
        WireEvent::Cea708Packet(Cea708Packet {
            sequence_number: 0,
            services: vec![Cea708ServiceBlock {
                service_number: 2,
                commands: vec![Cea708Command::Text {
                    text: ".".to_string(),
                }],
                raw: vec![],
            }],
            raw: vec![],
        }),
    ));

    let facts = SessionFacts::from_records(
        base_manifest(1_000_000, Some(SessionEndReason::DurationReached)),
        records,
        false,
    );
    let s2 = facts.programs[&3].cea708_service_stats.get(&2).unwrap();
    assert_eq!(s2.block_gaps_ge_60s.len(), 1);
    assert!((s2.block_gaps_ge_60s[0].2 - 291.0).abs() < 1.5);
}

#[test]
fn context_suspect_contract_for_external_psip_curated_and_popon_non_downgrade() {
    let cat = arch_a_catalog();
    let opts = AuditOptions::default();

    // Build a live sports overrun timeline: 300s of RollUp(3) + XDS=None (0 rated XDS).
    let mut overrun_recs = vec![pmt_rec(0, 3, Some("TV-G")), xds_rating_rec(1, 3, 90_000, "None")];
    for i in 0..30u64 {
        overrun_recs.push(mode_rec(
            10 + i,
            3,
            (i + 1) * 10 * 90_000,
            Cea608Mode::RollUp(3),
            "FOURTH QUARTER",
        ));
    }
    let overrun_facts = SessionFacts::from_records(
        base_manifest(1_000_000, Some(SessionEndReason::DurationReached)),
        overrun_recs,
        false,
    );

    // 1. ExternalEpg -> ContextSuspect.
    let rep_ext = evaluate_session(
        &overrun_facts,
        &rated_non_live_priors(GuideSource::ExternalEpg),
        Some(&cat),
        &opts,
    );
    let inv204_ext = rep_ext.outcomes.iter().find(|o| o.invariant_id == "INV-204").unwrap();
    assert_eq!(inv204_ext.verdict, Verdict::ContextSuspect);

    // 2. PsipOnly -> ALSO ContextSuspect (RFC 0002 settled Stage 2 rule!).
    let rep_psip = evaluate_session(
        &overrun_facts,
        &rated_non_live_priors(GuideSource::PsipOnly),
        Some(&cat),
        &opts,
    );
    let inv204_psip = rep_psip.outcomes.iter().find(|o| o.invariant_id == "INV-204").unwrap();
    assert_eq!(inv204_psip.verdict, Verdict::ContextSuspect);

    // 3. ManualCurated -> NEVER ContextSuspect, AND surfaces xds_ad_bus DRIFT!
    let rep_cur = evaluate_session(
        &overrun_facts,
        &rated_non_live_priors(GuideSource::ManualCurated),
        Some(&cat),
        &opts,
    );
    let inv204_cur = rep_cur.outcomes.iter().find(|o| o.invariant_id == "INV-204").unwrap();
    assert_ne!(inv204_cur.verdict, Verdict::ContextSuspect);
    assert!(
        rep_cur.drift.iter().any(|d| d.field == "xds_ad_bus"),
        "ManualCurated ground truth must surface xds_ad_bus DRIFT on stuck-None wire"
    );

    // 4. Sustained PopOn with 0 XDS on profiled InjectsNone station -> NEVER ContextSuspect, fires DRIFT!
    let mut popon_recs = vec![pmt_rec(0, 3, Some("TV-G"))];
    for i in 0..30u64 {
        popon_recs.push(mode_rec(
            10 + i,
            3,
            (i + 1) * 10 * 90_000,
            Cea608Mode::PopOn,
            "Scripted line",
        ));
    }
    let popon_facts = SessionFacts::from_records(
        base_manifest(1_000_000, Some(SessionEndReason::DurationReached)),
        popon_recs,
        false,
    );
    let rep_pop = evaluate_session(
        &popon_facts,
        &rated_non_live_priors(GuideSource::ExternalEpg),
        Some(&cat),
        &opts,
    );
    let inv204_pop = rep_pop.outcomes.iter().find(|o| o.invariant_id == "INV-204").unwrap();
    assert_ne!(inv204_pop.verdict, Verdict::ContextSuspect);
    assert!(
        rep_pop.drift.iter().any(|d| d.field == "xds_ad_bus"),
        "expected xds_ad_bus DRIFT when PopOn confirms scripted show with missing XDS"
    );
    let batch_pop = evaluate_batch(vec![rep_pop], &opts);
    assert_eq!(batch_pop.exit_code, exit_codes::DRIFT);
}

#[test]
fn sigkill_incomplete_session_and_gop_overflow_gating() {
    // 1. SIGKILL right after clean frame flush: truncated=false, end_reason=None, packets_seen=0.
    let facts_killed = SessionFacts::from_records(
        base_manifest(0, None),
        vec![pmt_rec(0, 3, Some("TV-14"))],
        false,
    );
    assert!(!facts_killed.session_complete);
    let rep_killed = evaluate_session(
        &facts_killed,
        &empty_priors(GuideSource::PsipOnly),
        None,
        &AuditOptions::default(),
    );
    let inv203 = rep_killed.outcomes.iter().find(|o| o.invariant_id == "INV-203").unwrap();
    assert_eq!(inv203.verdict, Verdict::UnverifiedRf);

    // 2. GopBufferOverflow > 0 -> INV-104 FAIL (exit 2) AND Tier-2 gated to UnverifiedRf (no cascading anomaly).
    let recs_ovf = vec![
        pmt_rec(0, 3, Some("TV-14")),
        wire_rec(
            1,
            Some(3),
            Some(VIDEO_PID),
            Some(90_000),
            WireEvent::Discontinuity {
                kind: DiscontinuityKind::GopBufferOverflow,
                expected: None,
                observed: None,
                detail: "overflow".to_string(),
            },
        ),
    ];
    let facts_ovf = SessionFacts::from_records(
        base_manifest(1_000_000, Some(SessionEndReason::DurationReached)),
        recs_ovf,
        false,
    );
    let rep_ovf = evaluate_session(&facts_ovf, &empty_priors(GuideSource::PsipOnly), None, &AuditOptions::default());
    assert_eq!(
        rep_ovf.outcomes.iter().find(|o| o.invariant_id == "INV-104").unwrap().verdict,
        Verdict::Violated
    );
    assert_eq!(
        rep_ovf.outcomes.iter().find(|o| o.invariant_id == "INV-203").unwrap().verdict,
        Verdict::UnverifiedRf
    );
    let batch_fail = evaluate_batch(vec![rep_ovf], &AuditOptions::default());
    assert_eq!(batch_fail.exit_code, exit_codes::FAIL);
    assert_eq!(batch_fail.anomaly_count, 0);

    // Under --allow-legacy-gop-overflow, INV-104 downgrades to UnverifiedRf (exit 0).
    let legacy_opts = AuditOptions {
        allow_legacy_gop_overflow: true,
        ..Default::default()
    };
    let rep_legacy = evaluate_session(&facts_ovf, &empty_priors(GuideSource::PsipOnly), None, &legacy_opts);
    assert_eq!(
        rep_legacy.outcomes.iter().find(|o| o.invariant_id == "INV-104").unwrap().verdict,
        Verdict::UnverifiedRf
    );
    assert_eq!(evaluate_batch(vec![rep_legacy], &legacy_opts).exit_code, exit_codes::CLEAN);
}

#[test]
fn native_42col_public_tv_triggers_anomaly_then_passes_once_profiled() {
    let mut recs = vec![
        pmt_rec(0, 3, None),
        wire_rec(
            1,
            Some(3),
            Some(0x0035),
            Some(90_000),
            WireEvent::Ac3HeaderChanged {
                header: Ac3Header {
                    fscod: 0,
                    sample_rate_hz: Some(48_000),
                    frmsizecod: 20,
                    bitrate_kbps: Some(192),
                    bsid: 8,
                    bsmod: 4, // Dialogue
                    acmod: Ac3AudioCodingMode::Mono,
                    lfeon: false,
                    layout: "1.0".to_string(),
                    dialnorm: 27,
                    dialnorm2: None,
                },
                raw: RawBytes(vec![]),
            },
        ),
        wire_rec(
            2,
            Some(3),
            Some(VIDEO_PID),
            Some(90_000),
            WireEvent::Cea708Packet(Cea708Packet {
                sequence_number: 0,
                services: vec![Cea708ServiceBlock {
                    service_number: 1,
                    commands: vec![Cea708Command::DefineWindow(Cea708WindowDef {
                        window_id: 0,
                        visible: true,
                        relative_positioning: true,
                        anchor_vertical: 99,
                        anchor_horizontal: 50,
                        anchor_id: 7,
                        row_count: 2,
                        col_count: 42,
                        window_style: 1,
                        pen_style: 1,
                    })],
                    raw: vec![],
                }],
                raw: vec![],
            }),
        ),
        // Ensure >= 300s PTS span so candidate profile synthesis runs.
        mode_rec(3, 3, 360 * 90_000, Cea608Mode::PopOn, "Public TV"),
    ];
    let mut manifest = base_manifest(1_000_000, Some(SessionEndReason::DurationReached));
    manifest.rf_channel = Some(38);
    recs.push(wire_rec(
        4,
        None,
        Some(0x1FFB),
        None,
        WireEvent::PsipTvctChanged {
            table: PsipTvct {
                transport_stream_id: 100,
                version_number: 1,
                channels: vec![TvctChannel {
                    short_name: "PUB-HD".to_string(),
                    major_channel: 38,
                    minor_channel: 1,
                    modulation_mode: 4,
                    program_number: 3,
                    source_id: 1,
                    hidden: false,
                }],
            },
            raw: RawBytes(vec![]),
        },
    ));
    let facts = SessionFacts::from_records(manifest, recs, false);
    let priors = SchedulePriors::psip_only(synthesize_psip_context(&facts));

    // 1. Unprofiled -> INV-203 emits ANOMALY (exit 3).
    let rep1 = evaluate_session(&facts, &priors, None, &AuditOptions::default());
    assert_eq!(
        rep1.outcomes.iter().find(|o| o.invariant_id == "INV-203").unwrap().verdict,
        Verdict::Violated
    );
    assert_eq!(evaluate_batch(vec![rep1], &AuditOptions::default()).exit_code, exit_codes::ANOMALY);

    // 2. Synthesize candidate profile -> includes native_42col & bsmod=4 -> re-audit passes (exit 0)!
    let cand = synthesize_candidate_profile(&facts, &priors).expect("candidate profile");
    assert_eq!(cand.programs[0].cea708_profile.as_ref().unwrap().mode, Cea708Mode::Native42col);
    assert_eq!(cand.programs[0].ac3_tracks[0].bsmod, 4);
    assert_eq!(cand.programs[0].pmt_advisory, Some(PmtAdvisoryExpectation::Absent));

    let cat = StationProfileSet {
        schema_version: PROFILE_SCHEMA_VERSION,
        multiplexes: vec![cand],
    };
    let rep2 = evaluate_session(&facts, &priors, Some(&cat), &AuditOptions::default());
    assert_eq!(
        rep2.outcomes.iter().find(|o| o.invariant_id == "INV-203").unwrap().verdict,
        Verdict::Pass
    );
    assert!(rep2.drift.is_empty());
    assert_eq!(evaluate_batch(vec![rep2], &AuditOptions::default()).exit_code, exit_codes::CLEAN);
}

#[test]
fn offline_psip_synthesis_uses_stt_bounds_and_exact_gps_offset() {
    let mut manifest = base_manifest(500_000, Some(SessionEndReason::Eof));
    manifest.source_kind = SourceKind::OfflineFile;
    // Ingest happened days later than broadcast!
    manifest.started_at_utc_ms = 1_800_000_000_000;
    manifest.ended_at_utc_ms = Some(1_800_000_003_000);

    let broadcast_utc_s = 1_798_700_000i64;
    let gps_offset = 18u8;
    let gps_time = (broadcast_utc_s - GPS_EPOCH_UNIX_SECS + i64::from(gps_offset)) as u32;

    let recs = vec![
        wire_rec(
            0,
            None,
            Some(0x1FFB),
            None,
            WireEvent::PsipStt {
                table: PsipStt {
                    system_time_gps: gps_time,
                    gps_utc_offset: gps_offset,
                    ds_status: false,
                    utc_ms: broadcast_utc_s * 1000,
                },
                raw: RawBytes(vec![]),
            },
        ),
        wire_rec(
            1,
            None,
            Some(0x1FFB),
            None,
            WireEvent::PsipTvctChanged {
                table: PsipTvct {
                    transport_stream_id: 200,
                    version_number: 1,
                    channels: vec![TvctChannel {
                        short_name: "TST".to_string(),
                        major_channel: 2,
                        minor_channel: 1,
                        modulation_mode: 4,
                        program_number: 3,
                        source_id: 1,
                        hidden: false,
                    }],
                },
                raw: RawBytes(vec![]),
            },
        ),
        wire_rec(
            2,
            None,
            Some(0x1D00),
            None,
            WireEvent::PsipEitChanged {
                table: PsipEit {
                    source_id: 1,
                    version_number: 1,
                    section_number: 0,
                    events: vec![EitEvent {
                        event_id: 42,
                        start_time_gps: gps_time,
                        length_seconds: 1800,
                        etm_location: 1,
                        title: Some("Archived Drama".to_string()),
                        advisories: vec![ContentAdvisory {
                            rating_region: 1,
                            dimensions: vec![],
                            description: Some("TV-14".to_string()),
                        }],
                    }],
                },
                raw: RawBytes(vec![]),
            },
        ),
        wire_rec(
            3,
            None,
            Some(0x1E00),
            None,
            WireEvent::PsipEttChanged {
                table: PsipEtt {
                    version_number: 1,
                    etm_id: 100,
                    source_id: 1,
                    event_id: Some(42),
                    text: Some("Episode synopsis".to_string()),
                },
                raw: RawBytes(vec![]),
            },
        ),
    ];

    let facts = SessionFacts::from_records(manifest, recs, false);
    let ctx = synthesize_psip_context(&facts);
    assert_eq!(ctx.channels.len(), 1);
    assert_eq!(ctx.channels[0].airings.len(), 1);
    assert_eq!(ctx.channels[0].airings[0].title, "Archived Drama");
    assert_eq!(ctx.channels[0].airings[0].start_utc_s, broadcast_utc_s);
    assert_eq!(
        ctx.channels[0].airings[0].description.as_deref(),
        Some("Episode synopsis")
    );
}

#[test]
fn only_exceptions_hides_partial_queue_progress_and_shows_reached_milestone() {
    let make_avail_session = |avails: usize| {
        let mut recs = vec![pmt_rec(0, 3, Some("TV-14")), xds_rating_rec(1, 3, 90_000, "TV-14")];
        let mut seq = 2u64;
        for i in 0..avails {
            let t_none = ((i as u64) * 300 + 60) * 90_000;
            let t_back = t_none + 60 * 90_000;
            recs.push(xds_rating_rec(seq, 3, t_none, "None"));
            recs.push(xds_rating_rec(seq + 1, 3, t_back, "TV-14"));
            seq += 2;
        }
        let facts = SessionFacts::from_records(
            base_manifest(1_000_000, Some(SessionEndReason::DurationReached)),
            recs,
            false,
        );
        evaluate_session(&facts, &empty_priors(GuideSource::PsipOnly), None, &AuditOptions::default())
    };

    let only_exc = AuditOptions {
        only_exceptions: true,
        ..Default::default()
    };

    // 3 / 5 local avails -> hidden under --only-exceptions Markdown!
    let batch_partial = evaluate_batch(vec![make_avail_session(3)], &only_exc);
    let md_partial = render_markdown(&batch_partial, &only_exc);
    assert!(!md_partial.contains("QUEUE_PROGRESS"), "partial 3/5 should be hidden:\n{md_partial}");
    assert_eq!(batch_partial.queue_progress.len(), 1);
    assert!(!batch_partial.queue_progress[0].reached);

    // 5 / 5 local avails -> surfaced under --only-exceptions Markdown!
    let batch_reached = evaluate_batch(vec![make_avail_session(5)], &only_exc);
    let md_reached = render_markdown(&batch_reached, &only_exc);
    assert!(md_reached.contains("QUEUE_PROGRESS"), "reached 5/5 should appear:\n{md_reached}");
    assert!(batch_reached.queue_progress[0].reached);
    assert_eq!(batch_reached.exit_code, exit_codes::CLEAN);
}

#[test]
fn scheduled_news_straddling_syndicated_show_does_not_trigger_false_context_suspect() {
    // Reproduces an hourly capture straddling 45m of scheduled local news (RollUp + XDS=None)
    // followed by 15m of a scheduled TV-G game show (PopOn + XDS=TV-G).
    let mut recs = vec![pmt_rec(0, 3, Some("TV-G")), xds_rating_rec(1, 3, 90_000, "None")];
    let mut seq = 10u64;
    for i in 0..45u64 {
        recs.push(mode_rec(seq, 3, (i + 1) * 60 * 90_000, Cea608Mode::RollUp(3), "EVENING NEWS"));
        seq += 1;
    }
    recs.push(xds_rating_rec(seq, 3, 2700 * 90_000, "TV-G"));
    seq += 1;
    for i in 0..15u64 {
        recs.push(mode_rec(seq, 3, (2701 + i * 60) * 90_000, Cea608Mode::PopOn, "Quiz clue"));
        seq += 1;
    }

    let facts = SessionFacts::from_records(
        base_manifest(1_000_000, Some(SessionEndReason::DurationReached)),
        recs,
        false,
    );
    let straddle_ctx = SessionContext {
        schema_version: CONTEXT_SCHEMA_VERSION,
        captured_at_utc_ms: 1_798_700_000_000,
        guide_source: GuideSource::ExternalEpg,
        provider: Some("test-epg".to_string()),
        broadcast_start_utc_s: None,
        rf_channel: Some(24),
        channels: vec![ChannelContext {
            virtual_channel: "2.1".to_string(),
            program_number: Some(3),
            airings: vec![
                AiringPrior {
                    title: "Evening News at 6".to_string(),
                    episode_title: None,
                    description: None,
                    start_utc_s: 1_798_699_100, // started 15m before capture, covers first 45m
                    duration_s: 3600,
                    categories: vec!["Show".to_string()],
                    genres: vec!["News".to_string()],
                    tags: vec!["CC".to_string()],
                    content_rating: None,
                    series_id: None,
                    is_live: false,
                    is_new: true,
                },
                AiringPrior {
                    title: "Evening Quiz".to_string(),
                    episode_title: None,
                    description: None,
                    start_utc_s: 1_798_702_700, // covers last 15m
                    duration_s: 1800,
                    categories: vec!["Series".to_string()],
                    genres: vec!["Game Show".to_string()],
                    tags: vec!["CC".to_string()],
                    content_rating: Some("TV-G".to_string()),
                    series_id: Some("SH123".to_string()),
                    is_live: false,
                    is_new: true,
                },
            ],
        }],
    };
    let rep = evaluate_session(
        &facts,
        &SchedulePriors::from_single(straddle_ctx),
        None,
        &AuditOptions::default(),
    );
    let inv302 = rep.outcomes.iter().find(|o| o.invariant_id == "INV-302").unwrap();
    assert_eq!(inv302.verdict, Verdict::Pass);
}

#[test]
fn archetype_a_boundary_silence_graze_passes_while_sustained_silence_violates() {
    let base_recs = vec![
        pmt_rec(0, 3, Some("TV-G")),
        xds_rating_rec(1, 3, 90_000, "None"),
        xds_rating_rec(2, 3, 100 * 90_000, "TV-G"),
    ];

    // 1. Single 20s boundary graze (XdsSilence -> XdsResumed with silent_seconds=20) -> Pass as ExplicitNone.
    let mut graze_recs = base_recs.clone();
    graze_recs.push(CorpusRecord {
        session_id: "synth-session".to_string(),
        seq: 3,
        observed_at_utc_ms: Some(1_798_700_000_000),
        byte_offset: 300,
        stream_time: StreamTime { pcr_90khz: Some(99 * 90_000), pts_90khz: Some(99 * 90_000) },
        stt_utc_ms: None,
        program: Some(3),
        pid: Some(VIDEO_PID),
        event: CorpusEvent::XdsSilence { program: 3, silent_seconds: 20, last_vchip_pts_90khz: None },
    });
    graze_recs.push(CorpusRecord {
        session_id: "synth-session".to_string(),
        seq: 4,
        observed_at_utc_ms: Some(1_798_700_000_700),
        byte_offset: 400,
        stream_time: StreamTime { pcr_90khz: Some(100 * 90_000), pts_90khz: Some(100 * 90_000) },
        stt_utc_ms: None,
        program: Some(3),
        pid: Some(VIDEO_PID),
        event: CorpusEvent::XdsResumed { program: 3, silent_seconds: 20, last_vchip_pts_90khz: None },
    });
    let facts_graze = SessionFacts::from_records(
        base_manifest(1_000_000, Some(SessionEndReason::DurationReached)),
        graze_recs,
        false,
    );
    let rep_graze = evaluate_session(&facts_graze, &empty_priors(GuideSource::PsipOnly), None, &AuditOptions::default());
    let inv204_graze = rep_graze.outcomes.iter().find(|o| o.invariant_id == "INV-204").unwrap();
    assert_eq!(inv204_graze.verdict, Verdict::Pass);

    // 2. Sustained 60s break silence mixed with explicit None -> Violated (ANOMALY).
    let mut mixed_recs = base_recs;
    mixed_recs.push(CorpusRecord {
        session_id: "synth-session".to_string(),
        seq: 3,
        observed_at_utc_ms: Some(1_798_700_000_000),
        byte_offset: 300,
        stream_time: StreamTime { pcr_90khz: Some(120 * 90_000), pts_90khz: Some(120 * 90_000) },
        stt_utc_ms: None,
        program: Some(3),
        pid: Some(VIDEO_PID),
        event: CorpusEvent::XdsSilence { program: 3, silent_seconds: 20, last_vchip_pts_90khz: None },
    });
    mixed_recs.push(CorpusRecord {
        session_id: "synth-session".to_string(),
        seq: 4,
        observed_at_utc_ms: Some(1_798_700_060_000),
        byte_offset: 400,
        stream_time: StreamTime { pcr_90khz: Some(180 * 90_000), pts_90khz: Some(180 * 90_000) },
        stt_utc_ms: None,
        program: Some(3),
        pid: Some(VIDEO_PID),
        event: CorpusEvent::XdsResumed { program: 3, silent_seconds: 60, last_vchip_pts_90khz: None },
    });
    let facts_mixed = SessionFacts::from_records(
        base_manifest(1_000_000, Some(SessionEndReason::DurationReached)),
        mixed_recs,
        false,
    );
    let rep_mixed = evaluate_session(&facts_mixed, &empty_priors(GuideSource::PsipOnly), None, &AuditOptions::default());
    let inv204_mixed = rep_mixed.outcomes.iter().find(|o| o.invariant_id == "INV-204").unwrap();
    assert_eq!(inv204_mixed.verdict, Verdict::Violated);
}

#[test]
fn extended_cea708_service_beacons_excluded_from_profile_and_merge_unions_programs() {
    let mut recs_a = vec![pmt_rec(0, 3, Some("TV-G")), mode_rec(1, 3, 0, Cea608Mode::PopOn, "A0")];
    for i in 0..30u64 {
        recs_a.push(wire_rec(
            10 + i,
            Some(3),
            Some(VIDEO_PID),
            Some((i + 1) * 90_000),
            WireEvent::Cea708Packet(Cea708Packet {
                sequence_number: (i % 4) as u8,
                services: vec![
                    Cea708ServiceBlock {
                        service_number: 1,
                        commands: vec![Cea708Command::DefineWindow(Cea708WindowDef {
                            window_id: 0,
                            visible: true,
                            relative_positioning: false,
                            anchor_vertical: 60,
                            anchor_horizontal: 0,
                            anchor_id: 0,
                            row_count: 2,
                            col_count: 32,
                            window_style: 1,
                            pen_style: 1,
                        })],
                        raw: vec![],
                    },
                    // Transient extended ad-verification beacon on service 28.
                    Cea708ServiceBlock {
                        service_number: 28,
                        commands: vec![Cea708Command::Text { text: "BEACON".to_string() }],
                        raw: vec![],
                    },
                ],
                raw: vec![],
            }),
        ));
    }
    recs_a.push(mode_rec(50, 3, 360 * 90_000, Cea608Mode::PopOn, "A1"));
    let facts_a = SessionFacts::from_records(
        base_manifest(1_000_000, Some(SessionEndReason::DurationReached)),
        recs_a,
        false,
    );
    let mut cand_a = synthesize_candidate_profile(&facts_a, &empty_priors(GuideSource::PsipOnly)).unwrap();
    assert_eq!(cand_a.programs[0].cea708_profile.as_ref().unwrap().active_services, vec![1]);

    // Second session observes program 7 on the same RF carrier.
    let recs_b = vec![
        pmt_rec(0, 7, Some("TV-14")),
        mode_rec(1, 7, 0, Cea608Mode::PopOn, "B0"),
        mode_rec(2, 7, 360 * 90_000, Cea608Mode::PopOn, "B1"),
    ];
    let facts_b = SessionFacts::from_records(
        base_manifest(1_000_000, Some(SessionEndReason::DurationReached)),
        recs_b,
        false,
    );
    let cand_b = synthesize_candidate_profile(&facts_b, &empty_priors(GuideSource::PsipOnly)).unwrap();
    merge_candidate_profile(&mut cand_a, cand_b);
    let prog_nums: Vec<Option<u16>> = cand_a.programs.iter().map(|p| p.matcher.program_number).collect();
    assert_eq!(prog_nums, vec![Some(3), Some(7)]);
}

#[test]
fn non_overlapping_future_epg_airings_are_excluded_from_earlier_session() {
    let facts = SessionFacts::from_records(
        base_manifest(1_000_000, Some(SessionEndReason::DurationReached)),
        vec![pmt_rec(0, 3, None)],
        false,
    );
    let future_ctx = SessionContext {
        schema_version: CONTEXT_SCHEMA_VERSION,
        captured_at_utc_ms: 1_798_710_000_000,
        guide_source: GuideSource::ExternalEpg,
        provider: Some("test-epg".to_string()),
        broadcast_start_utc_s: None,
        rf_channel: Some(24),
        channels: vec![ChannelContext {
            virtual_channel: "2.1".to_string(),
            program_number: Some(3),
            airings: vec![AiringPrior {
                title: "Two Hours Later News".to_string(),
                episode_title: None,
                description: None,
                start_utc_s: 1_798_710_000, // strictly after window end 1_798_703_600
                duration_s: 3600,
                categories: vec![],
                genres: vec!["News".to_string()],
                tags: vec![],
                content_rating: None,
                series_id: None,
                is_live: true,
                is_new: true,
            }],
        }],
    };
    assert!(future_ctx.overlapping_airings(&facts, 3).is_empty());
}

#[test]
fn colleague_blocker_regressions_inv202_inv305_inv308_and_stuck_none_drift() {
    let opts = AuditOptions::default();

    // 1. INV-202: PaintOn -> RollUp(3) in 4.5s, consecutive PaintOn cues, and same-frame [EDM, PaintOn]
    //    sync dot must all PASS without false ANOMALY.
    let t0 = 900_000u64;
    let inv202_recs = vec![
        pmt_rec(0, 3, Some("TV-14")),
        // Same-frame [EDM, PaintOn] followed by "." and EDM at +133ms -> sync dot wake!
        wire_rec(
            1,
            Some(3),
            Some(VIDEO_PID),
            Some(t0),
            WireEvent::Cea608Frame(Cea608Frame {
                ops: vec![
                    Cea608Op::EraseDisplayedMemory { channel: Cea608Channel::Cc1 },
                    Cea608Op::Mode { channel: Cea608Channel::Cc1, mode: Cea608Mode::PaintOn },
                ],
                text: String::new(),
                raw_pairs: vec![],
                entry_channel: Cea608Channel::Cc1,
                null_gap_before: false,
            }),
        ),
        wire_rec(
            2,
            Some(3),
            Some(VIDEO_PID),
            Some(t0 + 6_006),
            WireEvent::Cea608Frame(Cea608Frame {
                ops: vec![Cea608Op::Text { channel: Cea608Channel::Cc1, text: ".".to_string() }],
                text: ".".to_string(),
                raw_pairs: vec![],
                entry_channel: Cea608Channel::Cc1,
                null_gap_before: false,
            }),
        ),
        wire_rec(
            3,
            Some(3),
            Some(VIDEO_PID),
            Some(t0 + 12_012),
            WireEvent::Cea608Frame(Cea608Frame {
                ops: vec![Cea608Op::EraseDisplayedMemory { channel: Cea608Channel::Cc1 }],
                text: String::new(),
                raw_pairs: vec![],
                entry_channel: Cea608Channel::Cc1,
                null_gap_before: false,
            }),
        ),
        // Consecutive PaintOn cues: Act-end at +20s, Commercial #1 at +24.5s, PopOn at +25.5s (1.0s pulse!).
        mode_rec(4, 3, t0 + 20 * 90_000, Cea608Mode::PaintOn, "Act end"),
        mode_rec(5, 3, t0 + 24 * 90_000 + 45_000, Cea608Mode::PaintOn, "Ad opener"),
        mode_rec(6, 3, t0 + 25 * 90_000 + 45_000, Cea608Mode::PopOn, "Ad body"),
        // PaintOn -> RollUp(3) in 4.5s (not PopOn -> must not violate INV-202).
        mode_rec(7, 3, t0 + 60 * 90_000, Cea608Mode::PaintOn, "Promo"),
        mode_rec(8, 3, t0 + 64 * 90_000 + 45_000, Cea608Mode::RollUp(3), "News"),
    ];
    let inv202_facts = SessionFacts::from_records(
        base_manifest(1_000_000, Some(SessionEndReason::DurationReached)),
        inv202_recs,
        false,
    );
    let inv202_rep = evaluate_session(&inv202_facts, &empty_priors(GuideSource::PsipOnly), None, &opts);
    let o202 = inv202_rep.outcomes.iter().find(|o| o.invariant_id == "INV-202").unwrap();
    assert_eq!(o202.verdict, Verdict::Pass, "unexpected INV-202 failure: {}", o202.summary);
    assert_eq!(o202.evidence["sync_dot_wakes"].as_u64(), Some(1));
    assert_eq!(o202.evidence["clean_paired_count"].as_u64(), Some(1));

    // 2. INV-308: capture starting mid-insert (AFD 0 -> 8 in 5s without leading non-0) must NOT violate.
    let mut cat = arch_a_catalog();
    cat.multiplexes[0].programs[0].afd_mode = Some(aircheck_invariants::AfdMode::LocalInsertToggles {
        nominal: 8,
        insert: 0,
    });
    cat.multiplexes[0].programs[0].clw_profile =
        Some(aircheck_invariants::ClwProfile::MultiServiceSpliceFlush);
    let afd_recs = vec![
        pmt_rec(0, 3, Some("TV-14")),
        wire_rec(
            1,
            Some(3),
            Some(VIDEO_PID),
            Some(90_000),
            WireEvent::AfdChanged {
                active_format_flag: true,
                active_format: Some(0),
                raw: RawBytes(vec![]),
            },
        ),
        wire_rec(
            2,
            Some(3),
            Some(VIDEO_PID),
            Some(6 * 90_000),
            WireEvent::AfdChanged {
                active_format_flag: true,
                active_format: Some(8),
                raw: RawBytes(vec![]),
            },
        ),
    ];
    let afd_facts = SessionFacts::from_records(
        base_manifest(1_000_000, Some(SessionEndReason::DurationReached)),
        afd_recs,
        false,
    );
    let afd_rep = evaluate_session(&afd_facts, &empty_priors(GuideSource::PsipOnly), Some(&cat), &opts);
    let o308 = afd_rep.outcomes.iter().find(|o| o.invariant_id == "INV-308").unwrap();
    assert_eq!(o308.verdict, Verdict::Pass);

    // 3. INV-305: 6-frame 1080i CLW(0xFF) burst (167ms spread) mid-act (XDS=TV-G, >5s from edges) -> Violated!
    let mut clw_recs = vec![
        pmt_rec(0, 3, Some("TV-G")),
        xds_rating_rec(1, 3, 90_000, "TV-G"),
        xds_rating_rec(2, 3, 200 * 90_000, "None"),
    ];
    for svc in 1..=6u8 {
        clw_recs.push(wire_rec(
            10 + u64::from(svc),
            Some(3),
            Some(VIDEO_PID),
            Some(100 * 90_000 + u64::from(svc - 1) * 3_003), // 166.8ms across 6 frames
            WireEvent::Cea708Packet(Cea708Packet {
                sequence_number: svc % 4,
                services: vec![Cea708ServiceBlock {
                    service_number: svc,
                    commands: vec![Cea708Command::ClearWindows { mask: 0xFF }],
                    raw: vec![],
                }],
                raw: vec![],
            }),
        ));
    }
    let clw_facts = SessionFacts::from_records(
        base_manifest(1_000_000, Some(SessionEndReason::DurationReached)),
        clw_recs,
        false,
    );
    let clw_rep = evaluate_session(&clw_facts, &empty_priors(GuideSource::PsipOnly), Some(&cat), &opts);
    let o305 = clw_rep.outcomes.iter().find(|o| o.invariant_id == "INV-305").unwrap();
    assert_eq!(o305.verdict, Verdict::Violated);

    // 4. Stuck on XDS=None during confirmed PopOn rated show -> fires xds_ad_bus DRIFT!
    let mut stuck_recs = vec![pmt_rec(0, 3, Some("TV-G")), xds_rating_rec(1, 3, 90_000, "None")];
    for i in 0..30u64 {
        stuck_recs.push(mode_rec(
            10 + i,
            3,
            (i + 1) * 10 * 90_000,
            Cea608Mode::PopOn,
            "Scripted line",
        ));
    }
    let stuck_facts = SessionFacts::from_records(
        base_manifest(1_000_000, Some(SessionEndReason::DurationReached)),
        stuck_recs,
        false,
    );
    let stuck_rep = evaluate_session(
        &stuck_facts,
        &rated_non_live_priors(GuideSource::ExternalEpg),
        Some(&cat),
        &opts,
    );
    assert!(
        stuck_rep.drift.iter().any(|d| d.field == "xds_ad_bus" && d.observed == "none_only"),
        "expected none_only xds_ad_bus DRIFT, got: {:?}",
        stuck_rep.drift
    );
}

#[test]
fn schedule_priors_surface_external_vs_psip_disagreement_and_suppress_false_drift() {
    // Reproduces holiday preemption: external EPG lists "Today 3rd Hour" while on-wire PSIP EIT
    // carries "NBC Special: 138th Rose Parade". Neither source shadows the other.
    let mut recs = vec![pmt_rec(0, 3, None)];
    for i in 0..30u64 {
        recs.push(mode_rec(
            10 + i,
            3,
            (i + 1) * 10 * 90_000,
            Cea608Mode::PopOn,
            "Parade float commentary",
        ));
    }
    let facts = SessionFacts::from_records(
        base_manifest(1_000_000, Some(SessionEndReason::DurationReached)),
        recs,
        false,
    );
    let ext = SessionContext {
        schema_version: CONTEXT_SCHEMA_VERSION,
        captured_at_utc_ms: 1_798_700_000_000,
        guide_source: GuideSource::ExternalEpg,
        provider: Some("cloud-epg".to_string()),
        broadcast_start_utc_s: None,
        rf_channel: Some(24),
        channels: vec![ChannelContext {
            virtual_channel: "4.1".to_string(),
            program_number: Some(3),
            airings: vec![AiringPrior {
                title: "Today 3rd Hour".to_string(),
                episode_title: None,
                description: None,
                start_utc_s: 1_798_700_000,
                duration_s: 3600,
                categories: vec![],
                genres: vec!["Talk".to_string()],
                tags: vec![],
                content_rating: Some("TV-G".to_string()),
                series_id: None,
                is_live: false,
                is_new: false,
            }],
        }],
    };
    let psip = SessionContext {
        schema_version: CONTEXT_SCHEMA_VERSION,
        captured_at_utc_ms: 1_798_700_000_000,
        guide_source: GuideSource::PsipOnly,
        provider: None,
        broadcast_start_utc_s: None,
        rf_channel: Some(24),
        channels: vec![ChannelContext {
            virtual_channel: "4.1".to_string(),
            program_number: Some(3),
            airings: vec![AiringPrior {
                title: "NBC Special: 138th Rose Parade".to_string(),
                episode_title: None,
                description: None,
                start_utc_s: 1_798_700_000,
                duration_s: 7200,
                categories: vec![],
                genres: vec![],
                tags: vec![],
                content_rating: Some("TV-PG".to_string()),
                series_id: None,
                is_live: false,
                is_new: false,
            }],
        }],
    };
    let priors = SchedulePriors::from_parts(Some(ext), psip);
    let cat = arch_a_catalog();
    let only_exc = AuditOptions {
        only_exceptions: true,
        ..Default::default()
    };
    let rep = evaluate_session(&facts, &priors, Some(&cat), &only_exc);

    assert_eq!(rep.prior_disagreements.len(), 1);
    assert_eq!(rep.prior_disagreements[0].program, 3);
    assert!(
        rep.drift.is_empty(),
        "prior disagreement must suppress false pmt_advisory/xds_ad_bus DRIFT, got: {:?}",
        rep.drift
    );
    let inv102 = rep.outcomes.iter().find(|o| o.invariant_id == "INV-102").unwrap();
    assert_eq!(inv102.evidence["prior_disagreements"].as_array().map(Vec::len), Some(1));

    let batch = evaluate_batch(vec![rep], &only_exc);
    assert_eq!(batch.exit_code, exit_codes::CLEAN);
    let md = render_markdown(&batch, &only_exc);
    assert!(md.contains("PRIOR_DISAGREEMENT"), "expected PRIOR_DISAGREEMENT in markdown:\n{md}");
    assert!(md.contains("138th Rose Parade"));
}

#[test]
fn tuner_telemetry_step_drop_detects_antenna_fall_and_ignores_transient_glitches() {
    let mut recs = vec![pmt_rec(0, 3, Some("TV-14"))];
    let mut seq = 1u64;
    let push_telem = |recs: &mut Vec<CorpusRecord>, seq: &mut u64, ts_ms: i64, ss: u8, snq: u8, seq_q: u8| {
        recs.push(CorpusRecord {
            session_id: "synth-session".to_string(),
            seq: *seq,
            observed_at_utc_ms: Some(ts_ms),
            byte_offset: *seq * 188,
            stream_time: StreamTime::default(),
            stt_utc_ms: None,
            program: None,
            pid: None,
            event: CorpusEvent::TunerTelemetry {
                signal_strength: Some(ss),
                signal_quality: Some(snq),
                symbol_quality: Some(seq_q),
                raw_status: format!("ss={ss} snq={snq} seq={seq_q}"),
            },
        });
        *seq += 1;
    };

    // Baseline healthy telemetry (SS=100, SNQ=85, SEQ=100) with one ignored transient zero-seq lock tick.
    for i in 0..5i64 {
        push_telem(&mut recs, &mut seq, 1_798_700_000_000 + i * 15_000, 100, 85, 100);
    }
    push_telem(&mut recs, &mut seq, 1_798_700_075_000, 70, 30, 0); // seq==0 ignored
    push_telem(&mut recs, &mut seq, 1_798_700_090_000, 100, 85, 100);
    // Physical antenna fall: sudden sustained drop to SS=90, SNQ=67.
    let drop_ts = 1_798_700_105_000i64;
    for i in 0..6i64 {
        push_telem(&mut recs, &mut seq, drop_ts + i * 15_000, 90, 67, 100);
    }

    let facts = SessionFacts::from_records(
        base_manifest(1_000_000, Some(SessionEndReason::DurationReached)),
        recs,
        false,
    );
    assert_eq!(facts.rf.tuner.step_drops.len(), 1);
    let drop = &facts.rf.tuner.step_drops[0];
    assert_eq!(drop.observed_at_utc_ms, drop_ts);
    assert_eq!(drop.ss_before, 100);
    assert_eq!(drop.ss_after, 90);
    assert_eq!(drop.snq_before, 85);
    assert_eq!(drop.snq_after, 67);

    let cat = arch_a_catalog();
    let rep = evaluate_session(&facts, &empty_priors(GuideSource::PsipOnly), Some(&cat), &AuditOptions::default());
    assert!(
        rep.drift.iter().any(|d| d.field == "rf_telemetry_step_drop"),
        "expected rf_telemetry_step_drop DRIFT, got: {:?}",
        rep.drift
    );
    assert!(rep.tuner_rf.is_some());
    assert_eq!(evaluate_batch(vec![rep], &AuditOptions::default()).exit_code, exit_codes::DRIFT);
}

#[test]
fn unrated_xds_none_in_acts_with_silent_vanc_breaks_passes_inv204() {
    // Reproduces syndicated unrated tape (e.g. Entertainment Tonight): continuous XDS=None during
    // show acts, cutting to XDS-free local ads (3 clean 123s XdsResumed events).
    let mut recs = vec![
        pmt_rec(0, 3, None),
        xds_rating_rec(1, 3, 10 * 90_000, "None"),
        xds_rating_rec(2, 3, 400 * 90_000, "None"),
    ];
    for i in 0..30u64 {
        recs.push(mode_rec(
            100 + i,
            3,
            (i + 1) * 10 * 90_000,
            Cea608Mode::PopOn,
            "Syndicated entertainment line",
        ));
    }
    for (idx, t_res) in [(0u64, 300u64), (1, 700), (2, 1100)] {
        recs.push(CorpusRecord {
            session_id: "synth-session".to_string(),
            seq: 10 + idx * 2,
            observed_at_utc_ms: Some(1_798_700_000_000 + (t_res as i64) * 1000),
            byte_offset: 1000,
            stream_time: StreamTime { pcr_90khz: Some((t_res - 100) * 90_000), pts_90khz: Some((t_res - 100) * 90_000) },
            stt_utc_ms: None,
            program: Some(3),
            pid: Some(VIDEO_PID),
            event: CorpusEvent::XdsSilence { program: 3, silent_seconds: 20, last_vchip_pts_90khz: None },
        });
        recs.push(CorpusRecord {
            session_id: "synth-session".to_string(),
            seq: 11 + idx * 2,
            observed_at_utc_ms: Some(1_798_700_000_000 + (t_res as i64) * 1000),
            byte_offset: 1200,
            stream_time: StreamTime { pcr_90khz: Some(t_res * 90_000), pts_90khz: Some(t_res * 90_000) },
            stt_utc_ms: None,
            program: Some(3),
            pid: Some(VIDEO_PID),
            event: CorpusEvent::XdsResumed { program: 3, silent_seconds: 123, last_vchip_pts_90khz: None },
        });
    }
    let facts = SessionFacts::from_records(
        base_manifest(1_000_000, Some(SessionEndReason::DurationReached)),
        recs,
        false,
    );
    assert_eq!(infer_observed_xds_ad_bus(&facts.programs[&3]), Some(XdsAdBusMode::SilentVanc));

    // Verify an UpstreamAbsent transmitter profile permits syndicated SilentVanc even under a
    // confirmed PopOn rated prior (exercising the exact `compare_profile_drift` allowance).
    let mut cat = arch_a_catalog();
    cat.multiplexes[0].programs[0].pmt_advisory = Some(PmtAdvisoryExpectation::Absent);
    cat.multiplexes[0].programs[0].xds_ad_bus = Some(XdsAdBusMode::UpstreamAbsent);
    let rep = evaluate_session(
        &facts,
        &rated_non_live_priors(GuideSource::ExternalEpg),
        Some(&cat),
        &AuditOptions::default(),
    );
    let inv204 = rep.outcomes.iter().find(|o| o.invariant_id == "INV-204").unwrap();
    assert_eq!(inv204.verdict, Verdict::Pass);
    assert!(rep.drift.is_empty(), "unexpected DRIFT: {:?}", rep.drift);
}

#[test]
fn preserves_dlsv_subratings_xds_metadata_scte35_cc2_text_and_caps_inv303_avails() {
    let recs = vec![
        pmt_rec(0, 3, Some("TV-PG")),
        // Rated TV-PG (D, S, V) before NYE countdown.
        wire_rec(
            1,
            Some(3),
            Some(VIDEO_PID),
            Some(10 * 90_000),
            WireEvent::XdsPacket(XdsPacket {
                class: 0x01,
                packet_type: 0x05,
                checksum_valid: true,
                decoded: XdsDecoded::UsTvRating {
                    rating: "TV-PG".to_string(),
                    suggestive_dialogue: true,
                    coarse_language: false,
                    sexual_content: true,
                    violence: true,
                },
                raw: vec![],
            }),
        ),
        // 11m 13s (673s) unrated live ball-drop segment (> 300s -> excluded from local_avails, preserved separately).
        xds_rating_rec(2, 3, 100 * 90_000, "None"),
        // Return after midnight as TV-PG (D, V) -> S dropped (1 subrating shift).
        wire_rec(
            3,
            Some(3),
            Some(VIDEO_PID),
            Some(773 * 90_000),
            WireEvent::XdsPacket(XdsPacket {
                class: 0x01,
                packet_type: 0x05,
                checksum_valid: true,
                decoded: XdsDecoded::UsTvRating {
                    rating: "TV-PG".to_string(),
                    suggestive_dialogue: true,
                    coarse_language: false,
                    sexual_content: false,
                    violence: true,
                },
                raw: vec![],
            }),
        ),
        // Normal 60s local avail (within [15s, 300s] -> counted in local_avails), returning to same TV-PG (D, V).
        xds_rating_rec(4, 3, 900 * 90_000, "None"),
        wire_rec(
            5,
            Some(3),
            Some(VIDEO_PID),
            Some(960 * 90_000),
            WireEvent::XdsPacket(XdsPacket {
                class: 0x01,
                packet_type: 0x05,
                checksum_valid: true,
                decoded: XdsDecoded::UsTvRating {
                    rating: "TV-PG".to_string(),
                    suggestive_dialogue: true,
                    coarse_language: false,
                    sexual_content: false,
                    violence: true,
                },
                raw: vec![],
            }),
        ),
        // NetworkName, CallLetters, MpaaRating, SCTE-35, CC2, TextMode.
        wire_rec(
            6,
            Some(3),
            Some(VIDEO_PID),
            Some(50 * 90_000),
            WireEvent::XdsPacket(XdsPacket {
                class: 0x05,
                packet_type: 0x01,
                checksum_valid: true,
                decoded: XdsDecoded::NetworkName {
                    name: "CBS".to_string(),
                },
                raw: vec![],
            }),
        ),
        wire_rec(
            7,
            Some(3),
            Some(VIDEO_PID),
            Some(55 * 90_000),
            WireEvent::XdsPacket(XdsPacket {
                class: 0x05,
                packet_type: 0x02,
                checksum_valid: true,
                decoded: XdsDecoded::CallLetters {
                    call_sign: "WXYZ".to_string(),
                },
                raw: vec![],
            }),
        ),
        wire_rec(
            8,
            Some(3),
            Some(VIDEO_PID),
            Some(60 * 90_000),
            WireEvent::XdsPacket(XdsPacket {
                class: 0x01,
                packet_type: 0x05,
                checksum_valid: true,
                decoded: XdsDecoded::MpaaRating {
                    rating: "PG-13".to_string(),
                },
                raw: vec![],
            }),
        ),
        wire_rec(
            9,
            Some(3),
            Some(0x0040),
            Some(900 * 90_000),
            WireEvent::Scte35Section {
                info: Scte35Info {
                    protocol_version: 0,
                    encrypted_packet: false,
                    pts_adjustment: 0,
                    cw_index: 0,
                    tier: 0x0FFF,
                    splice_command_type: 0x05,
                    splice_event_id: Some(77),
                    out_of_network: Some(true),
                },
                raw: RawBytes(vec![]),
            },
        ),
        wire_rec(
            10,
            Some(3),
            Some(VIDEO_PID),
            Some(65 * 90_000),
            WireEvent::Cea608Frame(Cea608Frame {
                ops: vec![
                    Cea608Op::Mode { channel: Cea608Channel::Cc2, mode: Cea608Mode::PopOn },
                    Cea608Op::TextMode { channel: Cea608Channel::Cc1 },
                ],
                text: String::new(),
                raw_pairs: vec![],
                entry_channel: Cea608Channel::Cc2,
                null_gap_before: false,
            }),
        ),
    ];

    let facts = SessionFacts::from_records(
        base_manifest(1_000_000, Some(SessionEndReason::DurationReached)),
        recs,
        false,
    );
    let rep = evaluate_session(&facts, &empty_priors(GuideSource::PsipOnly), None, &AuditOptions::default());

    let inv102 = rep.outcomes.iter().find(|o| o.invariant_id == "INV-102").unwrap();
    assert_eq!(inv102.evidence["xds_subrating_shifts"].as_u64(), Some(1));
    assert_eq!(inv102.evidence["xds_network_names"].as_array().map(Vec::len), Some(1));
    assert_eq!(inv102.evidence["xds_call_letters"].as_array().map(Vec::len), Some(1));
    assert_eq!(inv102.evidence["xds_mpaa_ratings"].as_array().map(Vec::len), Some(1));

    let inv103 = rep.outcomes.iter().find(|o| o.invariant_id == "INV-103").unwrap();
    assert_eq!(inv103.evidence["scte35_events"].as_array().map(Vec::len), Some(1));
    assert_eq!(inv103.evidence["c608_cc2_frames"].as_u64(), Some(1));
    assert_eq!(inv103.evidence["c608_text_mode_frames"].as_u64(), Some(1));

    let inv303 = rep.outcomes.iter().find(|o| o.invariant_id == "INV-303").unwrap();
    assert_eq!(inv303.evidence["local_avails"].as_u64(), Some(1));
    assert_eq!(
        inv303.evidence["unrated_long_spans_gt_300s"].as_array().map(Vec::len),
        Some(1)
    );
}

#[test]
fn commercial_shrink_wrapped_708_passes_inv203_and_preserves_extended_beacons() {
    let mut recs = vec![pmt_rec(0, 3, Some("TV-G"))];
    let mut seq = 1u64;
    for i in 0..200u64 {
        recs.push(wire_rec(
            seq,
            Some(3),
            Some(VIDEO_PID),
            Some((i + 1) * 90_000),
            WireEvent::Cea708Packet(Cea708Packet {
                sequence_number: (i % 4) as u8,
                services: vec![Cea708ServiceBlock {
                    service_number: 1,
                    commands: vec![Cea708Command::DefineWindow(Cea708WindowDef {
                        window_id: 0,
                        visible: true,
                        relative_positioning: false,
                        anchor_vertical: 60,
                        anchor_horizontal: 0,
                        anchor_id: 0,
                        row_count: 2,
                        col_count: 32,
                        window_style: 1,
                        pen_style: 1,
                    })],
                    raw: vec![],
                }],
                raw: vec![],
            }),
        ));
        seq += 1;
    }
    // 3 shrink-wrapped commercial DefineWindows (col=28, col=35 -> 1.5% < 5%) + Service 28 ad beacon.
    for (idx, col) in [(0u64, 28u8), (1, 35), (2, 24)] {
        recs.push(wire_rec(
            seq,
            Some(3),
            Some(VIDEO_PID),
            Some((210 + idx) * 90_000),
            WireEvent::Cea708Packet(Cea708Packet {
                sequence_number: (idx % 4) as u8,
                services: vec![
                    Cea708ServiceBlock {
                        service_number: 1,
                        commands: vec![Cea708Command::DefineWindow(Cea708WindowDef {
                            window_id: 0,
                            visible: true,
                            relative_positioning: false,
                            anchor_vertical: 60,
                            anchor_horizontal: 0,
                            anchor_id: 0,
                            row_count: 2,
                            col_count: col,
                            window_style: 1,
                            pen_style: 1,
                        })],
                        raw: vec![],
                    },
                    Cea708ServiceBlock {
                        service_number: 28,
                        commands: vec![Cea708Command::Text { text: "pwABhuYAKT1ssNI".to_string() }],
                        raw: vec![],
                    },
                ],
                raw: vec![],
            }),
        ));
        seq += 1;
    }

    let facts = SessionFacts::from_records(
        base_manifest(1_000_000, Some(SessionEndReason::DurationReached)),
        recs,
        false,
    );
    let cat = arch_a_catalog();
    let rep = evaluate_session(&facts, &empty_priors(GuideSource::PsipOnly), Some(&cat), &AuditOptions::default());
    let inv203 = rep.outcomes.iter().find(|o| o.invariant_id == "INV-203").unwrap();
    assert_eq!(inv203.verdict, Verdict::Pass, "shrink-wrapped commercial spots should not violate INV-203: {}", inv203.summary);
    assert_eq!(inv203.evidence["commercial_shrink_wrapped_dw"].as_u64(), Some(3));
    assert_eq!(inv203.evidence["extended_service_blocks"]["28"].as_u64(), Some(3));
    assert!(
        !rep.drift.iter().any(|d| d.field == "cea708_profile.mode"),
        "commercial shrink-wrapped spots must not cause cea708_profile.mode DRIFT"
    );
}

#[test]
fn rapid_clw_wipe_train_separated_from_isolated_splice_flushes() {
    let mut cat = arch_a_catalog();
    cat.multiplexes[0].programs[0].clw_profile =
        Some(aircheck_invariants::ClwProfile::MultiServiceSpliceFlush);

    let mut recs = vec![
        pmt_rec(0, 3, Some("TV-PG")),
        xds_rating_rec(1, 3, 10 * 90_000, "TV-PG"),
        xds_rating_rec(2, 3, 300 * 90_000, "None"),
    ];
    let mut seq = 10u64;
    // 10 rapid s1..s6 CLW(0xFF) bursts spaced 0.3s apart mid-act (t=100s..102.7s) -> 1 wipe train!
    for burst_idx in 0..10u64 {
        let base_pts = 100 * 90_000 + burst_idx * 27_000; // 0.30s apart
        for svc in 1..=6u8 {
            recs.push(wire_rec(
                seq,
                Some(3),
                Some(VIDEO_PID),
                Some(base_pts + u64::from(svc - 1) * 1_500),
                WireEvent::Cea708Packet(Cea708Packet {
                    sequence_number: (seq % 4) as u8,
                    services: vec![Cea708ServiceBlock {
                        service_number: svc,
                        commands: vec![Cea708Command::ClearWindows { mask: 0xFF }],
                        raw: vec![],
                    }],
                    raw: vec![],
                }),
            ));
            seq += 1;
        }
    }
    // 1 isolated burst right on the XDS=None splice edge (t=300s).
    for svc in 1..=6u8 {
        recs.push(wire_rec(
            seq,
            Some(3),
            Some(VIDEO_PID),
            Some(300 * 90_000 + u64::from(svc - 1) * 1_500),
            WireEvent::Cea708Packet(Cea708Packet {
                sequence_number: (seq % 4) as u8,
                services: vec![Cea708ServiceBlock {
                    service_number: svc,
                    commands: vec![Cea708Command::ClearWindows { mask: 0xFF }],
                    raw: vec![],
                }],
                raw: vec![],
            }),
        ));
        seq += 1;
    }

    let facts = SessionFacts::from_records(
        base_manifest(1_000_000, Some(SessionEndReason::DurationReached)),
        recs,
        false,
    );
    assert_eq!(facts.programs[&3].clw_wipe_trains.len(), 1);
    assert_eq!(facts.programs[&3].clw_wipe_trains[0].burst_count, 10);
    assert_eq!(facts.programs[&3].multi_service_clw_bursts.len(), 1);

    let rep = evaluate_session(&facts, &empty_priors(GuideSource::PsipOnly), Some(&cat), &AuditOptions::default());
    let inv305 = rep.outcomes.iter().find(|o| o.invariant_id == "INV-305").unwrap();
    assert_eq!(inv305.verdict, Verdict::Pass, "rapid wipe train should not trigger false mid-act INV-305 anomaly: {}", inv305.summary);
    assert_eq!(inv305.evidence["clw_wipe_trains"].as_array().map(Vec::len), Some(1));
}

#[test]
fn profile_serde_backward_compat_xds_archetype_aliases() {
    let legacy_json = r#"{
        "schema_version": 1,
        "multiplexes": [{
            "id": "legacy-mux",
            "match": { "rf_channel": 24 },
            "programs": [
                {
                    "id": "p1",
                    "match": { "program_number": 3 },
                    "xds_archetype": "explicit_none",
                    "cea708_profile": { "mode": "upconverted_32col", "active_services": [1] }
                },
                {
                    "id": "p2",
                    "match": { "program_number": 4 },
                    "xds_archetype": "vchip_silence",
                    "cea708_profile": { "mode": "upconverted32col", "active_services": [1] }
                },
                {
                    "id": "p3",
                    "match": { "program_number": 5 },
                    "xds_archetype": "absent",
                    "cea708_profile": { "mode": "native_42col", "active_services": [1] }
                },
                {
                    "id": "p4",
                    "match": { "program_number": 6 },
                    "xds_ad_bus": "silent_vanc",
                    "cea708_profile": { "mode": "native42col", "active_services": [1] }
                }
            ]
        }]
    }"#;
    let parsed: StationProfileSet = serde_json::from_str(legacy_json).expect("legacy profile json");
    let progs = &parsed.multiplexes[0].programs;
    assert_eq!(progs[0].xds_ad_bus, Some(XdsAdBusMode::InjectsNone));
    assert_eq!(progs[1].xds_ad_bus, Some(XdsAdBusMode::SilentVanc));
    assert_eq!(progs[2].xds_ad_bus, Some(XdsAdBusMode::UpstreamAbsent));
    assert_eq!(progs[0].cea708_profile.as_ref().unwrap().mode, Cea708Mode::Upconverted32col);
    assert_eq!(progs[1].cea708_profile.as_ref().unwrap().mode, Cea708Mode::Upconverted32col);
    assert_eq!(progs[2].cea708_profile.as_ref().unwrap().mode, Cea708Mode::Native42col);
    assert_eq!(progs[3].cea708_profile.as_ref().unwrap().mode, Cea708Mode::Native42col);

    // Canonical serialization must emit RFC 0002 snake_case with underscore ("upconverted_32col" / "native_42col").
    let serialized = serde_json::to_string(&parsed).unwrap();
    assert!(serialized.contains("\"upconverted_32col\""));
    assert!(serialized.contains("\"native_42col\""));
}

#[test]
fn colleague_distillation_blockers_regressions() {
    // 1. INV-202: clean 5.71s "(dramatic music)" cue sits outside 5.50s pairing window -> Pass as non_reverting_act_ends!
    let t0 = 900_000u64;
    let inv202_recs = vec![
        pmt_rec(0, 3, Some("TV-14")),
        mode_rec(1, 3, t0, Cea608Mode::PaintOn, "(dramatic music)"),
        mode_rec(2, 3, t0 + 513_900, Cea608Mode::PopOn, "Next scene"), // 5.71s
    ];
    let inv202_facts = SessionFacts::from_records(
        base_manifest(1_000_000, Some(SessionEndReason::DurationReached)),
        inv202_recs,
        false,
    );
    let inv202_rep = evaluate_session(&inv202_facts, &empty_priors(GuideSource::PsipOnly), None, &AuditOptions::default());
    let o202 = inv202_rep.outcomes.iter().find(|o| o.invariant_id == "INV-202").unwrap();
    assert_eq!(o202.verdict, Verdict::Pass, "5.71s cue > 5.50s pairing window must Pass: {}", o202.summary);
    assert_eq!(o202.evidence["non_reverting_act_ends"].as_u64(), Some(1));

    // 2. SchedulePriors: 3,600.2s spillover with agreeing next hour must NOT mask a 09:00-10:00 preemption,
    //    AND common news/numeric titles ("PBS News Hour" vs "PBS NewsHour", "CBS News" vs "CBS News Overnight",
    //    "FOX News at 10" vs "FOX 13 News at Ten", "9-1-1" vs "9-1-1: Lone Star") must NOT false-disagree.
    let mut spill_manifest = base_manifest(1_000_000, Some(SessionEndReason::DurationReached));
    spill_manifest.started_at_utc_ms = 1_798_700_000_000;
    spill_manifest.ended_at_utc_ms = Some(1_798_703_600_200); // 3600.2s -> 1s into next hour!
    let spill_facts = SessionFacts::from_records(
        spill_manifest,
        vec![pmt_rec(0, 3, None), mode_rec(1, 3, 0, Cea608Mode::PopOn, "Start"), mode_rec(2, 3, 3600 * 90_000 + 18_000, Cea608Mode::PopOn, "End")],
        false,
    );
    let make_ctx = |src: GuideSource, titles: &[(&str, i64, u32)]| SessionContext {
        schema_version: CONTEXT_SCHEMA_VERSION,
        captured_at_utc_ms: 1_798_700_000_000,
        guide_source: src,
        provider: None,
        broadcast_start_utc_s: None,
        rf_channel: Some(24),
        channels: vec![ChannelContext {
            virtual_channel: "4.1".to_string(),
            program_number: Some(3),
            airings: titles
                .iter()
                .map(|&(t, s, d)| AiringPrior {
                    title: t.to_string(),
                    episode_title: None,
                    description: None,
                    start_utc_s: s,
                    duration_s: d,
                    categories: vec![],
                    genres: vec![],
                    tags: vec![],
                    content_rating: None,
                    series_id: None,
                    is_live: false,
                    is_new: false,
                })
                .collect(),
        }],
    };
    let ext_spill = make_ctx(
        GuideSource::ExternalEpg,
        &[("Today 3rd Hour", 1_798_700_000, 3600), ("Local Midday", 1_798_703_600, 3600)],
    );
    let psip_spill = make_ctx(
        GuideSource::PsipOnly,
        &[("NBC Special: 138th Rose Parade", 1_798_700_000, 3600), ("Local Midday", 1_798_703_600, 3600)],
    );
    let priors_spill = SchedulePriors::from_parts(Some(ext_spill), psip_spill);
    assert_eq!(priors_spill.prior_disagreements(&spill_facts).len(), 1);

    for (a, b) in [
        ("PBS News Hour", "PBS NewsHour"),
        ("CBS News", "CBS News Overnight"),
        ("ABC News", "ABC News Live"),
        ("FOX News at 10", "FOX 13 News at Ten"),
        ("9-1-1", "9-1-1: Lone Star"),
        ("20/20", "20/20 Special"),
    ] {
        let p = SchedulePriors::from_parts(
            Some(make_ctx(GuideSource::ExternalEpg, &[(a, 1_798_700_000, 3600)])),
            make_ctx(GuideSource::PsipOnly, &[(b, 1_798_700_000, 3600)]),
        );
        assert!(
            p.prior_disagreements(&spill_facts).is_empty(),
            "compatible titles '{a}' vs '{b}' should not trigger PRIOR_DISAGREEMENT"
        );
    }

    // 3. TunerTelemetry: 95/100 flicker must NOT false-fire; permanent seq==0 lock-loss fall on a
    //    dirty (>0.15% TE) session MUST still emit `rf_telemetry_step_drop` DRIFT!
    let mut flicker_recs = vec![pmt_rec(0, 3, Some("TV-14"))];
    for (idx, ss) in [100u8, 95, 100, 95, 95, 95, 100, 95].iter().enumerate() {
        flicker_recs.push(CorpusRecord {
            session_id: "synth-session".to_string(),
            seq: 1 + idx as u64,
            observed_at_utc_ms: Some(1_798_700_000_000 + (idx as i64) * 15_000),
            byte_offset: 188,
            stream_time: StreamTime::default(),
            stt_utc_ms: None,
            program: None,
            pid: None,
            event: CorpusEvent::TunerTelemetry {
                signal_strength: Some(*ss),
                signal_quality: Some(85),
                symbol_quality: Some(100),
                raw_status: String::new(),
            },
        });
    }
    let flicker_facts = SessionFacts::from_records(
        base_manifest(1_000_000, Some(SessionEndReason::DurationReached)),
        flicker_recs,
        false,
    );
    assert!(flicker_facts.rf.tuner.step_drops.is_empty(), "95/100 flicker must not trigger step drop");

    let mut lockloss_recs = vec![pmt_rec(0, 3, Some("TV-14"))];
    let mut seq = 1u64;
    for i in 0..4i64 {
        lockloss_recs.push(CorpusRecord {
            session_id: "synth-session".to_string(),
            seq,
            observed_at_utc_ms: Some(1_798_700_000_000 + i * 15_000),
            byte_offset: 188,
            stream_time: StreamTime::default(),
            stt_utc_ms: None,
            program: None,
            pid: None,
            event: CorpusEvent::TunerTelemetry {
                signal_strength: Some(100),
                signal_quality: Some(85),
                symbol_quality: Some(100),
                raw_status: String::new(),
            },
        });
        seq += 1;
    }
    for i in 4..8i64 {
        lockloss_recs.push(CorpusRecord {
            session_id: "synth-session".to_string(),
            seq,
            observed_at_utc_ms: Some(1_798_700_000_000 + i * 15_000),
            byte_offset: 188,
            stream_time: StreamTime::default(),
            stt_utc_ms: None,
            program: None,
            pid: None,
            event: CorpusEvent::TunerTelemetry {
                signal_strength: Some(40),
                signal_quality: Some(0),
                symbol_quality: Some(0), // total lock loss!
                raw_status: String::new(),
            },
        });
        seq += 1;
    }
    // Inject enough TE to make session dirty (>0.15% on 10_000 packets = 25 TE).
    for _ in 0..25 {
        lockloss_recs.push(wire_rec(
            seq,
            Some(3),
            Some(VIDEO_PID),
            Some(90_000),
            WireEvent::Discontinuity {
                kind: DiscontinuityKind::TransportError,
                expected: None,
                observed: None,
                detail: "antenna fell".to_string(),
            },
        ));
        seq += 1;
    }
    let lockloss_facts = SessionFacts::from_records(
        base_manifest(10_000, Some(SessionEndReason::DurationReached)),
        lockloss_recs,
        false,
    );
    assert_eq!(lockloss_facts.rf.tuner.step_drops.len(), 1);
    let cat = arch_a_catalog();
    let lockloss_rep = evaluate_session(
        &lockloss_facts,
        &empty_priors(GuideSource::PsipOnly),
        Some(&cat),
        &AuditOptions::default(),
    );
    assert!(
        lockloss_rep.drift.iter().any(|d| d.field == "rf_telemetry_step_drop"),
        "severe antenna fall causing dirty TE% must still surface rf_telemetry_step_drop DRIFT"
    );

    // 4. Rapid 4 Hz (0.25s-spaced, <= 280ms grouping window) 3-burst CLW(0xFF) wipe train must
    //    NOT drop burst #2 or trigger a false INV-305 mid-act anomaly.
    let mut clw_cat = arch_a_catalog();
    clw_cat.multiplexes[0].programs[0].clw_profile =
        Some(aircheck_invariants::ClwProfile::MultiServiceSpliceFlush);
    let mut fast_clw_recs = vec![
        pmt_rec(0, 3, Some("TV-PG")),
        xds_rating_rec(1, 3, 10 * 90_000, "TV-PG"),
        xds_rating_rec(2, 3, 300 * 90_000, "None"),
    ];
    let mut cseq = 10u64;
    for burst_idx in 0..3u64 {
        let base_pts = 100 * 90_000 + burst_idx * 22_500; // 0.25s = 4 Hz!
        for svc in 1..=6u8 {
            fast_clw_recs.push(wire_rec(
                cseq,
                Some(3),
                Some(VIDEO_PID),
                Some(base_pts + u64::from(svc - 1) * 1_500),
                WireEvent::Cea708Packet(Cea708Packet {
                    sequence_number: (cseq % 4) as u8,
                    services: vec![Cea708ServiceBlock {
                        service_number: svc,
                        commands: vec![Cea708Command::ClearWindows { mask: 0xFF }],
                        raw: vec![],
                    }],
                    raw: vec![],
                }),
            ));
            cseq += 1;
        }
    }
    let fast_clw_facts = SessionFacts::from_records(
        base_manifest(1_000_000, Some(SessionEndReason::DurationReached)),
        fast_clw_recs,
        false,
    );
    assert_eq!(fast_clw_facts.programs[&3].clw_wipe_trains.len(), 1);
    assert_eq!(fast_clw_facts.programs[&3].clw_wipe_trains[0].burst_count, 3);
    assert!(fast_clw_facts.programs[&3].multi_service_clw_bursts.is_empty());
    let fast_clw_rep = evaluate_session(
        &fast_clw_facts,
        &empty_priors(GuideSource::PsipOnly),
        Some(&clw_cat),
        &AuditOptions::default(),
    );
    let o305 = fast_clw_rep.outcomes.iter().find(|o| o.invariant_id == "INV-305").unwrap();
    assert_eq!(o305.verdict, Verdict::Pass);
}

#[test]
fn inv305_distinguishes_barter_pod_entries_and_live_rollup_clears_from_mid_act_fps() {
    let mut cat = arch_a_catalog();
    cat.multiplexes[0].programs[0].clw_profile =
        Some(aircheck_invariants::ClwProfile::MultiServiceSpliceFlush);

    let push_clw = |recs: &mut Vec<CorpusRecord>, seq: &mut u64, pts_s: u64| {
        for svc in 1..=6u8 {
            recs.push(wire_rec(
                *seq,
                Some(3),
                Some(VIDEO_PID),
                Some(pts_s * 90_000 + u64::from(svc - 1) * 1_500),
                WireEvent::Cea708Packet(Cea708Packet {
                    sequence_number: (*seq % 4) as u8,
                    services: vec![Cea708ServiceBlock {
                        service_number: svc,
                        commands: vec![Cea708Command::ClearWindows { mask: 0xFF }],
                        raw: vec![],
                    }],
                    raw: vec![],
                }),
            ));
            *seq += 1;
        }
    };

    let mut recs = vec![
        pmt_rec(0, 3, Some("TV-PG")),
        xds_rating_rec(1, 3, 10 * 90_000, "TV-PG"),
        // 1. Live RollUp clear at t=100s -> classified as live_rollup_clear_bursts.
        mode_rec(2, 3, 95 * 90_000, Cea608Mode::RollUp(2), "LIVE SONG LYRIC"),
    ];
    let mut seq = 10u64;
    push_clw(&mut recs, &mut seq, 100);
    // 2. Scripted PopOn barter-pod entry at t=391s -> PaintOn at t=392s + XDS=None at t=421s (+30s).
    recs.push(mode_rec(seq, 3, 385 * 90_000, Cea608Mode::PopOn, "Show line"));
    seq += 1;
    push_clw(&mut recs, &mut seq, 391);
    recs.push(mode_rec(seq, 3, 392 * 90_000, Cea608Mode::PaintOn, "Commercial opener"));
    seq += 1;
    recs.push(mode_rec(seq, 3, 393 * 90_000, Cea608Mode::PopOn, "Commercial body"));
    seq += 1;
    recs.push(xds_rating_rec(seq, 3, 421 * 90_000, "None"));
    seq += 1;
    recs.push(xds_rating_rec(seq, 3, 480 * 90_000, "TV-PG"));
    seq += 1;
    // 3. Uncaptioned barter-pod entry at t=800s -> exact 90s later XDS=None at t=890s (0 PaintOn).
    push_clw(&mut recs, &mut seq, 800);
    recs.push(xds_rating_rec(seq, 3, 890 * 90_000, "None"));

    let facts = SessionFacts::from_records(
        base_manifest(1_000_000, Some(SessionEndReason::DurationReached)),
        recs,
        false,
    );
    let rep = evaluate_session(
        &facts,
        &empty_priors(GuideSource::PsipOnly),
        Some(&cat),
        &AuditOptions::default(),
    );
    let o305 = rep.outcomes.iter().find(|o| o.invariant_id == "INV-305").unwrap();
    assert_eq!(o305.verdict, Verdict::Pass, "barter-pod & RollUp bursts must not fail INV-305: {}", o305.summary);
    assert_eq!(o305.evidence["live_rollup_clear_bursts"].as_array().map(Vec::len), Some(1));
    assert_eq!(o305.evidence["barter_pod_entry_bursts"].as_array().map(Vec::len), Some(2));
    assert_eq!(o305.evidence["mid_act_false_positives"].as_array().map(Vec::len), Some(0));
}

#[test]
fn b8_has_sustained_xds_silence_preserves_grazes_and_unresumed_silences_while_filtering_long_newscast() {
    let mk_silence = |seq: u64, pts_s: u64, sil_s: u64| CorpusRecord {
        session_id: "synth-session".to_string(),
        seq,
        observed_at_utc_ms: Some(1_798_700_000_000 + (pts_s * 1000) as i64),
        byte_offset: seq * 188,
        stream_time: StreamTime {
            pcr_90khz: Some(pts_s * 90_000),
            pts_90khz: Some(pts_s * 90_000),
        },
        stt_utc_ms: None,
        program: Some(3),
        pid: Some(VIDEO_PID),
        event: CorpusEvent::XdsSilence {
            program: 3,
            silent_seconds: sil_s,
            last_vchip_pts_90khz: Some(pts_s.saturating_sub(sil_s) * 90_000),
        },
    };
    let mk_resume = |seq: u64, pts_s: u64, sil_s: u64| CorpusRecord {
        session_id: "synth-session".to_string(),
        seq,
        observed_at_utc_ms: Some(1_798_700_000_000 + (pts_s * 1000) as i64),
        byte_offset: seq * 188,
        stream_time: StreamTime {
            pcr_90khz: Some(pts_s * 90_000),
            pts_90khz: Some(pts_s * 90_000),
        },
        stt_utc_ms: None,
        program: Some(3),
        pid: Some(VIDEO_PID),
        event: CorpusEvent::XdsResumed {
            program: 3,
            silent_seconds: sil_s,
            last_vchip_pts_90khz: Some(pts_s.saturating_sub(sil_s) * 90_000),
        },
    };

    // Case 1: SilentVanc with 1 brief <28s graze (20s) + 1 unresumed EOF silence -> MUST stay SilentVanc!
    let recs_graze = vec![
        pmt_rec(0, 3, Some("TV-14")),
        xds_rating_rec(1, 3, 10 * 90_000, "TV-14"),
        mk_silence(2, 100, 20),
        mk_resume(3, 100, 20),
        mk_silence(4, 300, 30),
        mode_rec(5, 3, 600 * 90_000, Cea608Mode::PopOn, "End"),
    ];
    let facts_graze = SessionFacts::from_records(
        base_manifest(1_000_000, Some(SessionEndReason::DurationReached)),
        recs_graze,
        false,
    );
    assert_eq!(
        infer_observed_xds_ad_bus(&facts_graze.programs[&3]),
        Some(XdsAdBusMode::SilentVanc),
        "1 <28s graze + 1 unresumed silence must still classify as SilentVanc"
    );

    // Case 2: Single 3400s unrated-newscast silence+resume (> 420s, matched 1:1) -> NOT SilentVanc!
    let recs_news = vec![
        pmt_rec(0, 3, Some("TV-PG")),
        xds_rating_rec(1, 3, 10 * 90_000, "TV-PG"),
        mk_silence(2, 210, 30),
        mk_resume(3, 3580, 3400),
        xds_rating_rec(4, 3, 3580 * 90_000, "TV-14"),
    ];
    let facts_news = SessionFacts::from_records(
        base_manifest(1_000_000, Some(SessionEndReason::DurationReached)),
        recs_news,
        false,
    );
    assert_eq!(
        infer_observed_xds_ad_bus(&facts_news.programs[&3]),
        None,
        "single 3400s unrated newscast silence+resume must NOT classify as SilentVanc"
    );
}
