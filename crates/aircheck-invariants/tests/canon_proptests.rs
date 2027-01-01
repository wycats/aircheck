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
    ProgramMatch, ProgramProfile, RangeI64, SessionContext, SessionFacts, StationProfileSet,
    Verdict, XdsArchetype, evaluate_batch, evaluate_session, exit_codes, render_markdown,
    synthesize_candidate_profile, synthesize_psip_context, merge_candidate_profile,
};
use aircheck_wire::{
    Ac3AudioCodingMode, Ac3Header, Cea608Channel, Cea608Frame, Cea608Mode, Cea608Op, Cea608Pac,
    Cea708Command, Cea708Packet, Cea708ServiceBlock, Cea708WindowDef, ContentAdvisory,
    DiscontinuityKind, EitEvent, PmtStream, PmtTable, PsipEit, PsipEtt, PsipStt, PsipTvct,
    RawBytes, StreamTime, TvctChannel, WireEvent, XdsDecoded, XdsPacket, psip::GPS_EPOCH_UNIX_SECS,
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
                xds_archetype: Some(XdsArchetype::ExplicitNone),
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
        rev_ms in 170u64..=3260u64,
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
        let rep = evaluate_session(&facts, &empty_context(GuideSource::PsipOnly), None, &AuditOptions::default());
        let o = rep.outcomes.iter().find(|o| o.invariant_id == "INV-202").expect("INV-202 outcome");
        prop_assert_eq!(o.verdict, Verdict::Pass);
    }

    #[test]
    fn inv202_clean_outlier_violates_and_rf_burst_downgrades_to_unverified_rf(
        start_pts in 0u64..=PTS_MASK,
        rev_ms in 3350u64..=5400u64,
        te_burst in 1usize..=50usize,
    ) {
        let rev_ticks = rev_ms * 90;
        let pop_pts = start_pts.wrapping_add(rev_ticks) & PTS_MASK;

        // 1. Clean (0-TE) pulse exceeding 3.27s ceiling -> Violated (ANOMALY, exit 3).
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
        let rep_clean = evaluate_session(&facts_clean, &empty_context(GuideSource::PsipOnly), None, &AuditOptions::default());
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
        let rep_noisy = evaluate_session(&facts_noisy, &empty_context(GuideSource::PsipOnly), None, &AuditOptions::default());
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
    let rep = evaluate_session(&facts, &empty_context(GuideSource::PsipOnly), None, &AuditOptions::default());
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
        &rated_non_live_context(GuideSource::ExternalEpg),
        Some(&cat),
        &opts,
    );
    let inv204_ext = rep_ext.outcomes.iter().find(|o| o.invariant_id == "INV-204").unwrap();
    assert_eq!(inv204_ext.verdict, Verdict::ContextSuspect);

    // 2. PsipOnly -> ALSO ContextSuspect (RFC 0002 settled Stage 2 rule!).
    let rep_psip = evaluate_session(
        &overrun_facts,
        &rated_non_live_context(GuideSource::PsipOnly),
        Some(&cat),
        &opts,
    );
    let inv204_psip = rep_psip.outcomes.iter().find(|o| o.invariant_id == "INV-204").unwrap();
    assert_eq!(inv204_psip.verdict, Verdict::ContextSuspect);

    // 3. ManualCurated -> NEVER ContextSuspect, AND surfaces xds_archetype DRIFT!
    let rep_cur = evaluate_session(
        &overrun_facts,
        &rated_non_live_context(GuideSource::ManualCurated),
        Some(&cat),
        &opts,
    );
    let inv204_cur = rep_cur.outcomes.iter().find(|o| o.invariant_id == "INV-204").unwrap();
    assert_ne!(inv204_cur.verdict, Verdict::ContextSuspect);
    assert!(
        rep_cur.drift.iter().any(|d| d.field == "xds_archetype"),
        "ManualCurated ground truth must surface xds_archetype DRIFT on stuck-None wire"
    );

    // 4. Sustained PopOn with 0 XDS on profiled Archetype-A station -> NEVER ContextSuspect, fires DRIFT!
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
        &rated_non_live_context(GuideSource::ExternalEpg),
        Some(&cat),
        &opts,
    );
    let inv204_pop = rep_pop.outcomes.iter().find(|o| o.invariant_id == "INV-204").unwrap();
    assert_ne!(inv204_pop.verdict, Verdict::ContextSuspect);
    assert!(
        rep_pop.drift.iter().any(|d| d.field == "xds_archetype"),
        "expected xds_archetype DRIFT when PopOn confirms scripted show with missing XDS"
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
        &empty_context(GuideSource::PsipOnly),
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
    let rep_ovf = evaluate_session(&facts_ovf, &empty_context(GuideSource::PsipOnly), None, &AuditOptions::default());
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
    let rep_legacy = evaluate_session(&facts_ovf, &empty_context(GuideSource::PsipOnly), None, &legacy_opts);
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
    let ctx = synthesize_psip_context(&facts);

    // 1. Unprofiled -> INV-203 emits ANOMALY (exit 3).
    let rep1 = evaluate_session(&facts, &ctx, None, &AuditOptions::default());
    assert_eq!(
        rep1.outcomes.iter().find(|o| o.invariant_id == "INV-203").unwrap().verdict,
        Verdict::Violated
    );
    assert_eq!(evaluate_batch(vec![rep1], &AuditOptions::default()).exit_code, exit_codes::ANOMALY);

    // 2. Synthesize candidate profile -> includes native_42col & bsmod=4 -> re-audit passes (exit 0)!
    let cand = synthesize_candidate_profile(&facts, &ctx).expect("candidate profile");
    assert_eq!(cand.programs[0].cea708_profile.as_ref().unwrap().mode, Cea708Mode::Native42col);
    assert_eq!(cand.programs[0].ac3_tracks[0].bsmod, 4);
    assert_eq!(cand.programs[0].pmt_advisory, Some(PmtAdvisoryExpectation::Absent));

    let cat = StationProfileSet {
        schema_version: PROFILE_SCHEMA_VERSION,
        multiplexes: vec![cand],
    };
    let rep2 = evaluate_session(&facts, &ctx, Some(&cat), &AuditOptions::default());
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
        evaluate_session(&facts, &empty_context(GuideSource::PsipOnly), None, &AuditOptions::default())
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
    let rep = evaluate_session(&facts, &straddle_ctx, None, &AuditOptions::default());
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
    let rep_graze = evaluate_session(&facts_graze, &empty_context(GuideSource::PsipOnly), None, &AuditOptions::default());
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
    let rep_mixed = evaluate_session(&facts_mixed, &empty_context(GuideSource::PsipOnly), None, &AuditOptions::default());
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
    let mut cand_a = synthesize_candidate_profile(&facts_a, &empty_context(GuideSource::PsipOnly)).unwrap();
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
    let cand_b = synthesize_candidate_profile(&facts_b, &empty_context(GuideSource::PsipOnly)).unwrap();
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
    let inv202_rep = evaluate_session(&inv202_facts, &empty_context(GuideSource::PsipOnly), None, &opts);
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
    let afd_rep = evaluate_session(&afd_facts, &empty_context(GuideSource::PsipOnly), Some(&cat), &opts);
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
    let clw_rep = evaluate_session(&clw_facts, &empty_context(GuideSource::PsipOnly), Some(&cat), &opts);
    let o305 = clw_rep.outcomes.iter().find(|o| o.invariant_id == "INV-305").unwrap();
    assert_eq!(o305.verdict, Verdict::Violated);

    // 4. Stuck on XDS=None during confirmed PopOn rated show -> fires xds_archetype DRIFT!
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
        &rated_non_live_context(GuideSource::ExternalEpg),
        Some(&cat),
        &opts,
    );
    assert!(
        stuck_rep.drift.iter().any(|d| d.field == "xds_archetype" && d.observed == "none_only"),
        "expected none_only xds_archetype DRIFT, got: {:?}",
        stuck_rep.drift
    );
}
