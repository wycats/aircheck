//! Synthetic `proptest` and scenario tests for `crates/aircheck-truth` (`RFC 0003`).

use aircheck_corpus::{
    CaptureScope, CorpusEvent, CorpusRecord, SCHEMA_VERSION, SessionEndReason, SessionManifest,
    SourceKind,
};
use aircheck_invariants::{
    AiringPrior, CONTEXT_SCHEMA_VERSION, ChannelContext, ClwProfile, GuideSource, MultiplexMatch,
    MultiplexProfile, PROFILE_SCHEMA_VERSION, ProgramMatch, ProgramProfile, SessionContext,
    StationProfileSet, XdsAdBusMode,
};
use aircheck_truth::{
    BlindSpot, BroadcastRegime, BroadcastTruthEngine, Confidence, CoverageClass, EvidenceRef,
    TruthConfig, TruthEventKind, format_edl,
};
use aircheck_wire::psip::GPS_EPOCH_UNIX_SECS;
use aircheck_wire::{
    Cea608Channel, Cea608Frame, Cea608Mode, Cea608Op, Cea708Command, Cea708Packet,
    Cea708ServiceBlock, Cea708WindowDef, ContentAdvisory, DiscontinuityKind, EitEvent, PmtStream,
    PmtTable, PsipEit, PsipTvct, RawBytes, StreamTime, TvctChannel, WireEvent, XdsDecoded,
    XdsPacket, pts_delta_secs,
};
use proptest::prelude::*;

const PTS_MASK: u64 = (1u64 << 33) - 1;
const BASE_UTC_S: i64 = 1_798_858_800; // 2027-01-01 19:00:00 PST (synthetic broadcast epoch)

fn pts_at(base: u64, secs: f64) -> u64 {
    base.wrapping_add((secs * 90_000.0).round() as u64) & PTS_MASK
}

fn clean_manifest(source_kind: SourceKind, rf: Option<u16>) -> SessionManifest {
    SessionManifest {
        session_id: "test-truth".to_string(),
        schema_version: SCHEMA_VERSION,
        parser_version: "0.1.0-test".to_string(),
        source_kind,
        source_label: "test-mux".to_string(),
        capture_scope: CaptureScope::Multiplex,
        rf_channel: rf,
        virtual_channel: None,
        pid_filter: None,
        tuner_index: Some(1),
        started_at_utc_ms: BASE_UTC_S * 1000,
        ended_at_utc_ms: Some((BASE_UTC_S + 3600) * 1000),
        end_reason: Some(SessionEndReason::DurationReached),
        packets_seen: 100_000,
        events_written: 100,
        events_file: "events.jsonl.zst".to_string(),
    }
}

fn mk_rec(
    seq: &mut u64,
    program: Option<u16>,
    pid: Option<u16>,
    pts: Option<u64>,
    obs_ms: Option<i64>,
    event: CorpusEvent,
) -> CorpusRecord {
    *seq += 1;
    CorpusRecord {
        session_id: "test-truth".to_string(),
        seq: *seq,
        observed_at_utc_ms: obs_ms,
        byte_offset: *seq * 188,
        stream_time: StreamTime {
            pcr_90khz: pts,
            pts_90khz: pts,
        },
        stt_utc_ms: obs_ms,
        program,
        pid,
        event,
    }
}

fn pmt_rec(seq: &mut u64, prog: u16, pts: u64, obs_ms: Option<i64>, advisory: Option<&str>) -> CorpusRecord {
    mk_rec(
        seq,
        Some(prog),
        Some(0x0030),
        Some(pts),
        obs_ms,
        CorpusEvent::Wire(WireEvent::PmtChanged {
            table: PmtTable {
                program_number: prog,
                version_number: 1,
                pcr_pid: 0x0031,
                registration: Some("GA94".to_string()),
                advisories: advisory
                    .map(|a| {
                        vec![ContentAdvisory {
                            rating_region: 1,
                            description: Some(a.to_string()),
                            dimensions: vec![],
                        }]
                    })
                    .unwrap_or_default(),
                streams: vec![PmtStream {
                    stream_type: 0x02,
                    pid: 0x0031,
                    language: None,
                    registration: None,
                }],
            },
            raw: RawBytes::default(),
        }),
    )
}

fn tvct_rec(seq: &mut u64, prog: u16, source_id: u16, major: u16, minor: u16, obs_ms: Option<i64>) -> CorpusRecord {
    mk_rec(
        seq,
        None,
        Some(0x1FFB),
        None,
        obs_ms,
        CorpusEvent::Wire(WireEvent::PsipTvctChanged {
            table: PsipTvct {
                transport_stream_id: 0x0101,
                version_number: 1,
                channels: vec![TvctChannel {
                    short_name: "TST-HD".to_string(),
                    major_channel: major,
                    minor_channel: minor,
                    modulation_mode: 4,
                    program_number: prog,
                    source_id,
                    hidden: false,
                }],
            },
            raw: RawBytes::default(),
        }),
    )
}

fn xds_rating_rec(seq: &mut u64, prog: u16, pts: u64, obs_ms: Option<i64>, rating: &str) -> CorpusRecord {
    mk_rec(
        seq,
        Some(prog),
        Some(0x0031),
        Some(pts),
        obs_ms,
        CorpusEvent::Wire(WireEvent::XdsPacket(XdsPacket {
            class: 1,
            packet_type: 5,
            checksum_valid: true,
            decoded: XdsDecoded::UsTvRating {
                rating: rating.to_string(),
                suggestive_dialogue: false,
                coarse_language: false,
                sexual_content: false,
                violence: false,
            },
            raw: vec![],
        })),
    )
}

fn xds_name_rec(seq: &mut u64, prog: u16, pts: u64, obs_ms: Option<i64>, name: &str) -> CorpusRecord {
    mk_rec(
        seq,
        Some(prog),
        Some(0x0031),
        Some(pts),
        obs_ms,
        CorpusEvent::Wire(WireEvent::XdsPacket(XdsPacket {
            class: 1,
            packet_type: 3,
            checksum_valid: true,
            decoded: XdsDecoded::ProgramName {
                name: name.to_string(),
            },
            raw: vec![],
        })),
    )
}

#[allow(clippy::too_many_arguments)]
fn c608_mode_text_rec(
    seq: &mut u64,
    prog: u16,
    pts: u64,
    obs_ms: Option<i64>,
    mode: Option<Cea608Mode>,
    text: &str,
    eoc: bool,
    edm: bool,
) -> CorpusRecord {
    let mut ops = Vec::new();
    if let Some(m) = mode {
        ops.push(Cea608Op::Mode {
            channel: Cea608Channel::Cc1,
            mode: m,
        });
    }
    if !text.is_empty() {
        ops.push(Cea608Op::Text {
            channel: Cea608Channel::Cc1,
            text: text.to_string(),
        });
    }
    if eoc {
        ops.push(Cea608Op::EndOfCaption {
            channel: Cea608Channel::Cc1,
        });
    }
    if edm {
        ops.push(Cea608Op::EraseDisplayedMemory {
            channel: Cea608Channel::Cc1,
        });
    }
    mk_rec(
        seq,
        Some(prog),
        Some(0x0031),
        Some(pts),
        obs_ms,
        CorpusEvent::Wire(WireEvent::Cea608Frame(Cea608Frame {
            ops,
            text: text.to_string(),
            raw_pairs: vec![],
            entry_channel: Cea608Channel::Cc1,
            null_gap_before: false,
        })),
    )
}

fn clw_s1_to_s6_burst(seq: &mut u64, prog: u16, pts: u64, obs_ms: Option<i64>) -> Vec<CorpusRecord> {
    (1..=6u8)
        .map(|svc| {
            mk_rec(
                seq,
                Some(prog),
                Some(0x0031),
                Some(pts_at(pts, f64::from(svc - 1) * 0.03)),
                obs_ms,
                CorpusEvent::Wire(WireEvent::Cea708Packet(Cea708Packet {
                    sequence_number: svc % 4,
                    services: vec![Cea708ServiceBlock {
                        service_number: svc,
                        commands: vec![Cea708Command::ClearWindows { mask: 0xFF }],
                        raw: vec![],
                    }],
                    raw: vec![],
                })),
            )
        })
        .collect()
}

fn c708_dw_rec(seq: &mut u64, prog: u16, pts: u64, obs_ms: Option<i64>, svc: u8) -> CorpusRecord {
    mk_rec(
        seq,
        Some(prog),
        Some(0x0031),
        Some(pts),
        obs_ms,
        CorpusEvent::Wire(WireEvent::Cea708Packet(Cea708Packet {
            sequence_number: 1,
            services: vec![Cea708ServiceBlock {
                service_number: svc,
                commands: vec![
                    Cea708Command::DefineWindow(Cea708WindowDef {
                        window_id: 0,
                        visible: true,
                        relative_positioning: false,
                        anchor_vertical: 74,
                        anchor_horizontal: 0,
                        anchor_id: 0,
                        row_count: 2,
                        col_count: 32,
                        window_style: 1,
                        pen_style: 1,
                    }),
                    Cea708Command::Text {
                        text: "hola".to_string(),
                    },
                ],
                raw: vec![],
            }],
            raw: vec![],
        })),
    )
}

fn profile_set(
    rf: u16,
    prog: u16,
    bus: XdsAdBusMode,
    clw: Option<ClwProfile>,
) -> StationProfileSet {
    StationProfileSet {
        schema_version: PROFILE_SCHEMA_VERSION,
        multiplexes: vec![MultiplexProfile {
            id: "test-mux-prof".to_string(),
            matcher: MultiplexMatch {
                rf_channel: Some(rf),
                transport_stream_id: None,
            },
            stt_skew_ms: None,
            mgt_guide_pids: None,
            programs: vec![ProgramProfile {
                id: "test-prog-prof".to_string(),
                matcher: ProgramMatch {
                    program_number: Some(prog),
                    ..Default::default()
                },
                pmt_advisory: None,
                xds_ad_bus: Some(bus),
                afd_mode: None,
                ac3_tracks: vec![],
                cea708_profile: None,
                clw_profile: clw,
            }],
        }],
    }
}

#[test]
fn confidence_and_coverage_ordering_are_ascending() {
    assert!(Confidence::Low < Confidence::Medium);
    assert!(Confidence::Medium < Confidence::High);
    assert!(CoverageClass::Unsupported < CoverageClass::Partial);
    assert!(CoverageClass::Partial < CoverageClass::Full);
}

#[test]
fn cold_start_begins_in_uncertain_regime() {
    let engine = BroadcastTruthEngine::new(
        clean_manifest(SourceKind::LivePort65001Udp, Some(30)),
        TruthConfig::default(),
    );
    assert_eq!(engine.current_regime(3), BroadcastRegime::Uncertain);
}

proptest! {
    #[test]
    fn injects_none_two_half_break_with_clw_barter_pod_and_micro_blink_under_33bit_wrap(
        base_pts in ((1u64 << 33) - 90_000 * 600)..(1u64 << 33)
    ) {
        let mut seq = 0u64;
        let prog = 3u16;
        let mut engine = BroadcastTruthEngine::new(
            clean_manifest(SourceKind::LivePort65001Udp, Some(30)),
            TruthConfig {
                profiles: Some(profile_set(30, prog, XdsAdBusMode::InjectsNone, Some(ClwProfile::MultiServiceSpliceFlush))),
                ..Default::default()
            },
        );
        engine.set_program_origin_pts(prog, base_pts);

        let mut recs = vec![
            pmt_rec(&mut seq, prog, pts_at(base_pts, 0.0), None, Some("TV-G")),
            xds_rating_rec(&mut seq, prog, pts_at(base_pts, 1.0), None, "TV-G"),
        ];
        // Sustained PopOn dialogue across Act 1 (0..280s)
        for i in 0..30 {
            recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base_pts, 5.0 + i as f64 * 9.0), None, Some(Cea608Mode::PopOn), "clue text", true, false));
        }
        // Barter pod entry at t=290.0s: isolated s1..s6 CLW(0xFF) + PaintOn -> PopOn (0.6s)
        recs.extend(clw_s1_to_s6_burst(&mut seq, prog, pts_at(base_pts, 290.0), None));
        recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base_pts, 290.6), None, Some(Cea608Mode::PaintOn), "BUY", false, false));
        recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base_pts, 291.2), None, Some(Cea608Mode::PopOn), "NOW", true, false));
        // Corroborated <1s micro-blink at 349.5s + CLW + local avail XDS -> None at 350.0s (exact 60s after barter pod)
        recs.push(xds_rating_rec(&mut seq, prog, pts_at(base_pts, 349.5), None, "None"));
        recs.push(xds_rating_rec(&mut seq, prog, pts_at(base_pts, 349.9), None, "TV-G"));
        recs.extend(clw_s1_to_s6_burst(&mut seq, prog, pts_at(base_pts, 350.0), None));
        recs.push(xds_rating_rec(&mut seq, prog, pts_at(base_pts, 350.1), None, "None"));
        // Brief 10s uncaptioned rated promo island inside local avail (must be merged, not split!)
        recs.push(xds_rating_rec(&mut seq, prog, pts_at(base_pts, 395.0), None, "TV-G"));
        recs.push(xds_rating_rec(&mut seq, prog, pts_at(base_pts, 405.0), None, "None"));
        // Break closes at 440.0s -> TV-G, followed by 19s uncaptioned bumper -> first caption at 459.0s
        recs.push(xds_rating_rec(&mut seq, prog, pts_at(base_pts, 440.0), None, "TV-G"));
        recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base_pts, 459.0), None, Some(Cea608Mode::PopOn), "Welcome back", true, false));
        recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base_pts, 520.0), None, Some(Cea608Mode::PopOn), "Next clue", true, false));

        for r in &recs {
            let _ = engine.push_record(r);
        }
        let tl = engine.finalize(false);
        let pt = tl.programs.get(&prog).expect("program present");
        prop_assert_eq!(pt.coverage.class, CoverageClass::Full);
        prop_assert!(!pt.coverage.recommend_comskip_fallback);
        prop_assert_eq!(pt.breaks.len(), 1, "two-half pod + silent island must fuse into 1 break");
        let b = &pt.breaks[0];
        prop_assert!((b.start_secs - 290.0).abs() <= 1.0, "start={} expected ~290.0", b.start_secs);
        prop_assert!((b.end_secs - 440.0).abs() <= 1.0, "end={} expected ~440.0", b.end_secs);
        prop_assert!(!b.exit_clamped);
        prop_assert!(b.first_post_break_caption_pts_90khz.is_some());
        let bumper_gap = pts_delta_secs(b.end_pts_90khz, b.first_post_break_caption_pts_90khz.unwrap());
        prop_assert!((bumper_gap - 19.0).abs() <= 0.5);
    }

    #[test]
    fn silent_vanc_break_backdates_and_sync_dot_wake_suppresses_act_head_painton(
        base_pts in ((1u64 << 33) - 90_000 * 300)..(1u64 << 33)
    ) {
        let mut seq = 0u64;
        let prog = 3u16;
        let mut engine = BroadcastTruthEngine::new(
            clean_manifest(SourceKind::LivePort65001Udp, Some(25)),
            TruthConfig {
                profiles: Some(profile_set(25, prog, XdsAdBusMode::SilentVanc, None)),
                ..Default::default()
            },
        );
        engine.set_program_origin_pts(prog, base_pts);

        let mut recs = vec![
            pmt_rec(&mut seq, prog, pts_at(base_pts, 0.0), None, Some("TV-14")),
            xds_rating_rec(&mut seq, prog, pts_at(base_pts, 1.0), None, "TV-14"),
            c708_dw_rec(&mut seq, prog, pts_at(base_pts, 10.0), None, 2),
        ];
        for i in 0..20 {
            recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base_pts, 10.0 + i as f64 * 8.0), None, Some(Cea608Mode::PopOn), "Act 1", true, false));
        }
        // Commercial #1 opens at 180.7s with PaintOn -> PopOn (0.8s)
        recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base_pts, 180.7), None, Some(Cea608Mode::PaintOn), "Ad1", false, false));
        recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base_pts, 181.5), None, Some(Cea608Mode::PopOn), "Ad1 body", true, false));
        // 30s later XdsSilence fires with last_vchip_pts = 181.8s
        recs.push(mk_rec(
            &mut seq,
            Some(prog),
            Some(0x0031),
            Some(pts_at(base_pts, 211.8)),
            None,
            CorpusEvent::XdsSilence {
                program: prog,
                silent_seconds: 30,
                last_vchip_pts_90khz: Some(pts_at(base_pts, 181.8)),
            },
        ));
        // Act 2 returns at 467.4s: 5-frame PaintOn(".") -> EDM wake + Service 2 DW + XdsResumed
        recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base_pts, 467.4), None, Some(Cea608Mode::PaintOn), ".", false, false));
        recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base_pts, 467.53), None, None, "", false, true));
        recs.push(c708_dw_rec(&mut seq, prog, pts_at(base_pts, 467.4), None, 2));
        recs.push(mk_rec(
            &mut seq,
            Some(prog),
            Some(0x0031),
            Some(pts_at(base_pts, 467.6)),
            None,
            CorpusEvent::XdsResumed {
                program: prog,
                silent_seconds: 286,
                last_vchip_pts_90khz: Some(pts_at(base_pts, 181.8)),
            },
        ));
        // Act 2 Cue #1 PaintOn -> PopOn 1.6s later MUST be suppressed!
        recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base_pts, 469.0), None, Some(Cea608Mode::PaintOn), "Previously", false, false));
        recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base_pts, 470.0), None, Some(Cea608Mode::PopOn), "Act 2 line", true, false));
        recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base_pts, 600.0), None, Some(Cea608Mode::PopOn), "Act 2 end", true, false));

        let mut live_events = Vec::new();
        for r in &recs {
            live_events.extend(engine.push_record(r));
        }

        prop_assert!(live_events.iter().any(|e| e.regime == BroadcastRegime::CommercialBreak && e.confidence == Confidence::Medium));
        prop_assert!(live_events.iter().any(|e| e.kind == TruthEventKind::ConfidenceUpgraded && e.regime == BroadcastRegime::CommercialBreak && e.confidence == Confidence::High && e.anchored_pts_90khz.is_some()));

        let tl = engine.finalize(false);
        let pt = tl.programs.get(&prog).expect("program present");
        prop_assert_eq!(pt.coverage.class, CoverageClass::Full);
        prop_assert_eq!(pt.breaks.len(), 1, "Act 2 Cue #1 PaintOn must be suppressed");
        let b = &pt.breaks[0];
        prop_assert!((b.start_secs - 180.7).abs() <= 0.5);
        prop_assert!((b.end_secs - 467.4).abs() <= 0.5);
    }
}

#[test]
fn fox_production_card_clamps_exit_and_network_only_break_emits_unverified_tail() {
    let mut seq = 0u64;
    let prog = 3u16;
    let base = 90_000 * 10;
    let mut engine = BroadcastTruthEngine::new(
        clean_manifest(SourceKind::LivePort65001Udp, Some(12)),
        TruthConfig {
            profiles: Some(profile_set(12, prog, XdsAdBusMode::InjectsNone, None)),
            ..Default::default()
        },
    );
    engine.set_program_origin_pts(prog, base);

    let mut recs = vec![
        pmt_rec(&mut seq, prog, pts_at(base, 0.0), None, Some("TV-14")),
        xds_rating_rec(&mut seq, prog, pts_at(base, 1.0), None, "TV-14"),
    ];
    for i in 0..25 {
        recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, 5.0 + i as f64 * 8.0), None, Some(Cea608Mode::PopOn), "Dialogue", true, false));
    }
    // Break 1: local avail 220..340s, but Episode 2 PopOn dialogue begins early at 335.14s (+4.86s XDS lag!)
    recs.push(xds_rating_rec(&mut seq, prog, pts_at(base, 220.0), None, "None"));
    recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, 335.14), None, Some(Cea608Mode::PopOn), "Ep 2 line 1", true, false));
    recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, 337.5), None, Some(Cea608Mode::PopOn), "Ep 2 line 2", true, false));
    recs.push(xds_rating_rec(&mut seq, prog, pts_at(base, 340.0), None, "TV-14"));
    recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, 342.0), None, Some(Cea608Mode::PopOn), "Ep 2 line 3", true, false));

    // Break 2 (network-only, no XDS -> None): PaintOn ad at 500s ending captions at 515s, then 70s uncaptioned FOX promo tail until 585s!
    recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, 500.0), None, Some(Cea608Mode::PaintOn), "NetAd", false, false));
    recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, 501.0), None, Some(Cea608Mode::PopOn), "NetAd text", true, false));
    recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, 515.0), None, Some(Cea608Mode::PopOn), "NetAd end", true, false));
    recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, 585.0), None, Some(Cea608Mode::PopOn), "Act 3 line 1", true, false));
    recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, 589.0), None, Some(Cea608Mode::PopOn), "Act 3 line 2", true, false));

    for r in &recs {
        let _ = engine.push_record(r);
    }
    let tl = engine.finalize(false);
    let pt = tl.programs.get(&prog).unwrap();
    assert_eq!(pt.breaks.len(), 2);
    // Break 1 clamped to 335.14s, preserving raw 340.0s exit.
    assert!(pt.breaks[0].exit_clamped);
    assert!((pt.breaks[0].end_secs - 335.14).abs() <= 0.1);
    assert_eq!(pt.breaks[0].raw_exit_pts_90khz, Some(pts_at(base, 340.0)));
    // Break 2 records UncaptionedNetworkPromoTail unverified window and downgrades session to Partial.
    assert_eq!(pt.coverage.class, CoverageClass::Partial);
    assert!(pt.coverage.blind_spots.contains(&BlindSpot::UncaptionedNetworkPromoTail));
    assert_eq!(pt.unverified_windows.len(), 1);
    assert!((pt.unverified_windows[0].start_secs - 515.0).abs() <= 0.5);
    assert!((pt.unverified_windows[0].end_secs - 585.0).abs() <= 0.5);
    assert!(pt.breaks[1].unverified_tail.is_some());
}

#[test]
fn live_unrated_countdown_exceeding_300s_is_excluded_from_breaks() {
    let mut seq = 0u64;
    let prog = 3u16;
    let base = 90_000 * 5;
    let mut engine = BroadcastTruthEngine::new(
        clean_manifest(SourceKind::LivePort65001Udp, Some(30)),
        TruthConfig {
            profiles: Some(profile_set(30, prog, XdsAdBusMode::InjectsNone, None)),
            ..Default::default()
        },
    );
    engine.set_program_origin_pts(prog, base);
    let recs = vec![
        pmt_rec(&mut seq, prog, pts_at(base, 0.0), None, Some("TV-PG")),
        xds_rating_rec(&mut seq, prog, pts_at(base, 1.0), None, "TV-PG"),
        // 673s live New Year's countdown with XDS = None (> 300s ceiling -> NOT a commercial break!)
        xds_rating_rec(&mut seq, prog, pts_at(base, 100.0), None, "None"),
        xds_rating_rec(&mut seq, prog, pts_at(base, 773.0), None, "TV-PG"),
        // Normal 120s local avail afterwards
        xds_rating_rec(&mut seq, prog, pts_at(base, 900.0), None, "None"),
        xds_rating_rec(&mut seq, prog, pts_at(base, 1020.0), None, "TV-PG"),
    ];
    for r in &recs {
        let _ = engine.push_record(r);
    }
    let tl = engine.finalize(false);
    let pt = tl.programs.get(&prog).unwrap();
    assert_eq!(pt.breaks.len(), 1);
    assert!((pt.breaks[0].start_secs - 900.0).abs() <= 0.5);
}

#[test]
fn live_overrun_ignores_pmt_0x87_handoffs_and_trims_padded_edl() {
    let mut seq = 0u64;
    let prog = 3u16;
    let base = 90_000;
    let sched_start = BASE_UTC_S;
    let ctx = SessionContext {
        schema_version: CONTEXT_SCHEMA_VERSION,
        captured_at_utc_ms: sched_start * 1000,
        guide_source: GuideSource::ExternalEpg,
        provider: Some("test-epg".to_string()),
        broadcast_start_utc_s: Some(sched_start),
        rf_channel: Some(30),
        channels: vec![ChannelContext {
            virtual_channel: "10.1".to_string(),
            program_number: Some(prog),
            airings: vec![AiringPrior {
                title: "Syndicated Quiz Show".to_string(),
                episode_title: None,
                description: None,
                start_utc_s: sched_start,
                duration_s: 1800,
                categories: vec![],
                genres: vec!["Game Show".to_string()],
                tags: vec![],
                content_rating: Some("TV-G".to_string()),
                series_id: None,
                is_live: false,
                is_new: true,
            }],
        }],
    };
    let mut manifest = clean_manifest(SourceKind::LivePort65001Udp, Some(30));
    manifest.ended_at_utc_ms = Some((sched_start + 4680) * 1000);

    let mut engine = BroadcastTruthEngine::new(
        manifest,
        TruthConfig {
            external_context: Some(ctx),
            profiles: Some(profile_set(30, prog, XdsAdBusMode::InjectsNone, None)),
            target_title: Some("Syndicated Quiz Show".to_string()),
            ..Default::default()
        },
    );
    engine.set_program_origin_pts(prog, base);

    let obs = |s: f64| Some((sched_start + s.round() as i64) * 1000);
    let mut recs = vec![
        tvct_rec(&mut seq, prog, 1, 10, 1, obs(0.0)),
        // Local PMT 0x87 flips to TV-G right on schedule at t=0 despite live basketball!
        pmt_rec(&mut seq, prog, pts_at(base, 0.0), obs(0.0), Some("TV-G")),
        xds_rating_rec(&mut seq, prog, pts_at(base, 1.0), obs(1.0), "None"),
    ];
    // 18m (1084s) of live sports RollUp(3) + XDS=None
    for i in 0..10 {
        let t = 10.0 + i as f64 * 100.0;
        recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, t), obs(t), Some(Cea608Mode::RollUp(3)), "FREE THROW", false, false));
    }
    // At t=1084s, clean handoff to Syndicated Quiz Show: XDS=TV-G + PopOn!
    recs.push(xds_rating_rec(&mut seq, prog, pts_at(base, 1084.0), obs(1084.0), "TV-G"));
    for i in 0..25 {
        let t = 1085.0 + i as f64 * 20.0;
        recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, t), obs(t), Some(Cea608Mode::PopOn), "Quiz clue", true, false));
    }
    // One commercial break at 1600..1750s
    recs.push(xds_rating_rec(&mut seq, prog, pts_at(base, 1600.0), obs(1600.0), "None"));
    recs.push(xds_rating_rec(&mut seq, prog, pts_at(base, 1750.0), obs(1750.0), "TV-G"));
    // End of Quiz Show at 2884s + trailing 30m show up to 4680s
    recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, 2880.0), obs(2880.0), Some(Cea608Mode::PopOn), "Captioned by QuizNet", true, false));
    recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, 4680.0), obs(4680.0), Some(Cea608Mode::PopOn), "Late news", true, false));

    let mut live_events = Vec::new();
    for r in &recs {
        live_events.extend(engine.push_record(r));
    }

    assert!(
        live_events
            .iter()
            .any(|e| e.regime == BroadcastRegime::LiveOverrun && e.confidence == Confidence::High),
        "must detect LiveOverrun despite PMT 0x87 TV-G flip"
    );
    assert!(
        live_events.iter().any(|e| {
            e.regime == BroadcastRegime::ProgramActive
                && e.confidence == Confidence::High
                && e.rel_secs.is_some_and(|s| (s - 1084.0).abs() <= 2.0)
        }),
        "must transition cleanly to ProgramActive at 1084s handoff"
    );

    let tl = engine.finalize(false);
    let pt = tl.programs.get(&prog).unwrap();
    assert_eq!(pt.coverage.class, CoverageClass::Full);
    assert_eq!(pt.overruns.len(), 1);
    let tw = pt.target_window.as_ref().expect("target_window resolved");
    assert!((tw.start_secs - 1084.0).abs() <= 1.0);
    assert!((tw.end_secs - 2880.0).abs() <= 10.0);
    assert!(tw.complete);

    let edl_breaks_only = format_edl(pt, false);
    assert_eq!(edl_breaks_only, "1600.00\t1750.00\t0\n");

    let edl_trimmed = format_edl(pt, true);
    assert!(edl_trimmed.starts_with("0.00\t1084.00\t0\n"));
    assert!(edl_trimmed.contains("1600.00\t1750.00\t0\n"));
    assert!(edl_trimmed.contains("2880.00\t4680.00\t0\n"));
}

#[test]
fn upstream_absent_overrun_survives_120s_ad_break_and_closes_after_300s_popon() {
    let mut seq = 0u64;
    let prog = 3u16;
    let base = 90_000;
    let sched_start = BASE_UTC_S;
    let ctx = SessionContext {
        schema_version: CONTEXT_SCHEMA_VERSION,
        captured_at_utc_ms: sched_start * 1000,
        guide_source: GuideSource::ExternalEpg,
        provider: Some("test-epg".to_string()),
        broadcast_start_utc_s: Some(sched_start),
        rf_channel: Some(25),
        channels: vec![ChannelContext {
            virtual_channel: "6.1".to_string(),
            program_number: Some(prog),
            airings: vec![AiringPrior {
                title: "Sunday Drama".to_string(),
                episode_title: None,
                description: None,
                start_utc_s: sched_start,
                duration_s: 3600,
                categories: vec![],
                genres: vec!["Drama".to_string()],
                tags: vec![],
                content_rating: Some("TV-14".to_string()),
                series_id: None,
                is_live: false,
                is_new: true,
            }],
        }],
    };
    let mut engine = BroadcastTruthEngine::new(
        clean_manifest(SourceKind::LivePort65001Udp, Some(25)),
        TruthConfig {
            external_context: Some(ctx),
            profiles: Some(profile_set(25, prog, XdsAdBusMode::UpstreamAbsent, None)),
            ..Default::default()
        },
    );
    engine.set_program_origin_pts(prog, base);
    let obs = |s: f64| Some((sched_start + s.round() as i64) * 1000);

    // 0..200s: Live game RollUp(3) triggers LiveOverrun at >=90s
    let mut live_events = Vec::new();
    for t in [10.0, 50.0, 95.0, 150.0] {
        live_events.extend(engine.push_record(&c608_mode_text_rec(&mut seq, prog, pts_at(base, t), obs(t), Some(Cea608Mode::RollUp(3)), "GAME", false, false)));
    }
    assert_eq!(engine.current_regime(prog), BroadcastRegime::LiveOverrun);

    // 200..320s: 120-second PopOn commercial break during the live game MUST NOT close LiveOverrun!
    for t in [200.0, 240.0, 280.0, 315.0] {
        live_events.extend(engine.push_record(&c608_mode_text_rec(&mut seq, prog, pts_at(base, t), obs(t), Some(Cea608Mode::PopOn), "Ad", true, false)));
    }
    assert_eq!(engine.current_regime(prog), BroadcastRegime::LiveOverrun);

    // Back to live game RollUp(3) at 325s
    live_events.extend(engine.push_record(&c608_mode_text_rec(&mut seq, prog, pts_at(base, 325.0), obs(325.0), Some(Cea608Mode::RollUp(3)), "FINAL MINUTE", false, false)));

    // At 400s, actual drama starts with sustained PopOn > 300s (400..720s)
    for t in [400.0, 500.0, 600.0, 720.0] {
        live_events.extend(engine.push_record(&c608_mode_text_rec(&mut seq, prog, pts_at(base, t), obs(t), Some(Cea608Mode::PopOn), "Drama line", true, false)));
    }
    assert_eq!(engine.current_regime(prog), BroadcastRegime::ProgramActive);
    let handoff = live_events
        .iter()
        .find(|e| e.regime == BroadcastRegime::ProgramActive)
        .expect("ProgramActive event emitted");
    assert_eq!(handoff.anchored_pts_90khz, Some(pts_at(base, 400.0)));
    let tl = engine.finalize(false);
    let pt = tl.programs.get(&prog).unwrap();
    assert_eq!(pt.overruns.len(), 1);
    assert!(
        pt.overruns[0]
            .overrun_secs
            .is_some_and(|s| (s - 400.0).abs() <= 2.0),
        "B2 clock domain: expected overrun_secs ~400.0s (handoff time), got {:?}",
        pt.overruns[0].overrun_secs
    );
}

#[test]
fn schedule_preemption_preserves_both_titles_and_aux_xds_name() {
    let mut seq = 0u64;
    let prog = 3u16;
    let base = 90_000;
    let sched_start = BASE_UTC_S;
    let ctx = SessionContext {
        schema_version: CONTEXT_SCHEMA_VERSION,
        captured_at_utc_ms: sched_start * 1000,
        guide_source: GuideSource::ExternalEpg,
        provider: Some("cloud-epg".to_string()),
        broadcast_start_utc_s: Some(sched_start),
        rf_channel: Some(26),
        channels: vec![ChannelContext {
            virtual_channel: "8.1".to_string(),
            program_number: Some(prog),
            airings: vec![AiringPrior {
                title: "Weekday Morning Show".to_string(),
                episode_title: None,
                description: None,
                start_utc_s: sched_start,
                duration_s: 3600,
                categories: vec![],
                genres: vec!["Talk".to_string()],
                tags: vec![],
                content_rating: Some("TV-G".to_string()),
                series_id: None,
                is_live: false,
                is_new: true,
            }],
        }],
    };
    let mut engine = BroadcastTruthEngine::new(
        clean_manifest(SourceKind::LivePort65001Udp, Some(26)),
        TruthConfig {
            external_context: Some(ctx),
            ..Default::default()
        },
    );
    let obs = Some((sched_start + 60) * 1000);
    let gps_start = (sched_start - GPS_EPOCH_UNIX_SECS + 18) as u32;

    let mut live_events = Vec::new();
    live_events.extend(engine.push_record(&tvct_rec(&mut seq, prog, 1, 8, 1, obs)));
    live_events.extend(engine.push_record(&xds_name_rec(&mut seq, prog, pts_at(base, 5.0), obs, "137TH HOLIDAY PARADE")));
    live_events.extend(engine.push_record(&mk_rec(
        &mut seq,
        None,
        Some(0x1D00),
        None,
        obs,
        CorpusEvent::Wire(WireEvent::PsipEitChanged {
            table: PsipEit {
                source_id: 1,
                version_number: 1,
                section_number: 0,
                events: vec![EitEvent {
                    event_id: 10,
                    start_time_gps: gps_start,
                    length_seconds: 3600,
                    etm_location: 0,
                    title: Some("Special: 138th Holiday Parade".to_string()),
                    advisories: vec![],
                }],
            },
            raw: RawBytes::default(),
        }),
    )));

    assert!(live_events.iter().any(|e| {
        e.kind == TruthEventKind::PriorDisagreementDetected
            && e.regime == BroadcastRegime::SchedulePreempted
            && e.evidence.iter().any(|ev| matches!(ev, EvidenceRef::PriorDisagreement { .. }))
    }));

    let tl = engine.finalize(false);
    let pt = tl.programs.get(&prog).unwrap();
    assert_eq!(pt.preemptions.len(), 1);
    assert_eq!(pt.preemptions[0].observed_xds_title.as_deref(), Some("137TH HOLIDAY PARADE"));
}

#[test]
fn two_layer_vanc_upstream_absent_partial_vs_syndicated_silent_vanc_full() {
    let profs = profile_set(25, 3, XdsAdBusMode::UpstreamAbsent, None);

    // Case A: Network drama on UpstreamAbsent -> Partial + unverified window
    let mut seq = 0u64;
    let base = 90_000;
    let mut eng_a = BroadcastTruthEngine::new(
        clean_manifest(SourceKind::LivePort65001Udp, Some(25)),
        TruthConfig {
            profiles: Some(profs.clone()),
            ..Default::default()
        },
    );
    for i in 0..25 {
        let _ = eng_a.push_record(&c608_mode_text_rec(&mut seq, 3, pts_at(base, 5.0 + i as f64 * 8.0), None, Some(Cea608Mode::PopOn), "Drama", true, false));
    }
    let _ = eng_a.push_record(&c608_mode_text_rec(&mut seq, 3, pts_at(base, 300.0), None, Some(Cea608Mode::PaintOn), "Ad1", false, false));
    let _ = eng_a.push_record(&c608_mode_text_rec(&mut seq, 3, pts_at(base, 301.0), None, Some(Cea608Mode::PopOn), "Ad1 body", true, false));
    let _ = eng_a.push_record(&c608_mode_text_rec(&mut seq, 3, pts_at(base, 320.0), None, Some(Cea608Mode::PopOn), "Ad1 end", true, false));
    // 60s uncaptioned local avail until Act 2 at 380s
    let _ = eng_a.push_record(&c608_mode_text_rec(&mut seq, 3, pts_at(base, 380.0), None, Some(Cea608Mode::PopOn), "Act 2 line 1", true, false));
    let _ = eng_a.push_record(&c608_mode_text_rec(&mut seq, 3, pts_at(base, 385.0), None, Some(Cea608Mode::PopOn), "Act 2 line 2", true, false));
    let tl_a = eng_a.finalize(false);
    let pt_a = tl_a.programs.get(&3).unwrap();
    assert_eq!(pt_a.coverage.class, CoverageClass::Partial);
    assert!(pt_a.coverage.blind_spots.contains(&BlindSpot::NoLocalAvailBoundary));
    assert_eq!(pt_a.unverified_windows.len(), 1);

    // Case B: Syndicated tape on the SAME UpstreamAbsent carrier carrying XDS + SilentVanc -> upgrades to Full!
    let mut eng_b = BroadcastTruthEngine::new(
        clean_manifest(SourceKind::LivePort65001Udp, Some(25)),
        TruthConfig {
            profiles: Some(profs),
            ..Default::default()
        },
    );
    let _ = eng_b.push_record(&xds_rating_rec(&mut seq, 3, pts_at(base, 1.0), None, "TV-PG"));
    let _ = eng_b.push_record(&mk_rec(
        &mut seq,
        Some(3),
        Some(0x0031),
        Some(pts_at(base, 210.0)),
        None,
        CorpusEvent::XdsSilence {
            program: 3,
            silent_seconds: 30,
            last_vchip_pts_90khz: Some(pts_at(base, 180.0)),
        },
    ));
    let _ = eng_b.push_record(&mk_rec(
        &mut seq,
        Some(3),
        Some(0x0031),
        Some(pts_at(base, 360.0)),
        None,
        CorpusEvent::XdsResumed {
            program: 3,
            silent_seconds: 180,
            last_vchip_pts_90khz: Some(pts_at(base, 180.0)),
        },
    ));
    let tl_b = eng_b.finalize(false);
    let pt_b = tl_b.programs.get(&3).unwrap();
    assert_eq!(pt_b.coverage.class, CoverageClass::Full);
    assert_eq!(pt_b.coverage.observed_xds_ad_bus, Some(XdsAdBusMode::SilentVanc));
    assert_eq!(pt_b.breaks.len(), 1);
}

#[test]
fn non_commercial_continuous_xds_public_tv_scores_full_with_zero_breaks() {
    let mut seq = 0u64;
    let base = 90_000;
    let mut engine = BroadcastTruthEngine::new(
        clean_manifest(SourceKind::LivePort65001Udp, Some(10)),
        TruthConfig::default(),
    );
    let _ = engine.push_record(&xds_rating_rec(&mut seq, 3, pts_at(base, 1.0), None, "TV-G"));
    let _ = engine.push_record(&c608_mode_text_rec(&mut seq, 3, pts_at(base, 10.0), None, Some(Cea608Mode::PopOn), "Documentary", true, false));
    let _ = engine.push_record(&c608_mode_text_rec(&mut seq, 3, pts_at(base, 1800.0), None, Some(Cea608Mode::PopOn), "Credits", true, false));
    let tl = engine.finalize(false);
    let pt = tl.programs.get(&3).unwrap();
    assert_eq!(pt.coverage.class, CoverageClass::Full);
    assert!(pt.breaks.is_empty());
    assert!(pt.coverage.observed_signals.iter().any(|s| s == "non_commercial_continuous"));
}

#[test]
fn rf_degradation_and_truncated_input_downgrade_to_unsupported() {
    let mut seq = 0u64;
    let base = 90_000;
    let mut engine = BroadcastTruthEngine::new(
        clean_manifest(SourceKind::LivePort65001Udp, Some(30)),
        TruthConfig::default(),
    );
    let _ = engine.push_record(&xds_rating_rec(&mut seq, 3, pts_at(base, 1.0), None, "TV-G"));
    let evs = engine.push_record(&mk_rec(
        &mut seq,
        Some(3),
        Some(0x0031),
        Some(pts_at(base, 50.0)),
        None,
        CorpusEvent::Wire(WireEvent::Discontinuity {
            kind: DiscontinuityKind::GopBufferOverflow,
            expected: None,
            observed: None,
            detail: "test overflow".to_string(),
        }),
    ));
    assert!(evs.iter().any(|e| e.regime == BroadcastRegime::Uncertain && e.confidence == Confidence::Low));
    let tl = engine.finalize(true);
    let pt = tl.programs.get(&3).unwrap();
    assert_eq!(pt.coverage.class, CoverageClass::Unsupported);
    assert!(pt.coverage.blind_spots.contains(&BlindSpot::TruncatedCapture));
}

#[test]
fn live_rollup_news_absorbs_rollup2_mid_pod_commercials() {
    let mut seq = 0u64;
    let base = 90_000;
    let mut engine = BroadcastTruthEngine::new(
        clean_manifest(SourceKind::LivePort65001Udp, Some(26)),
        TruthConfig::default(),
    );
    engine.set_program_origin_pts(3, base);
    // Live RollUp(3) news for 220s
    for i in 0..25 {
        let _ = engine.push_record(&c608_mode_text_rec(&mut seq, 3, pts_at(base, 5.0 + i as f64 * 9.0), None, Some(Cea608Mode::RollUp(3)), "News", false, false));
    }
    // Break starts at 240s: PopOn spot (240..280s) -> brief 20s RollUp(2) ad (280..300s) -> PopOn spot (300..360s) -> News returns at 360s
    let _ = engine.push_record(&c608_mode_text_rec(&mut seq, 3, pts_at(base, 240.0), None, Some(Cea608Mode::PopOn), "Ad1", true, false));
    let _ = engine.push_record(&c608_mode_text_rec(&mut seq, 3, pts_at(base, 280.0), None, Some(Cea608Mode::RollUp(2)), "RollUp2Ad", false, false));
    let _ = engine.push_record(&c608_mode_text_rec(&mut seq, 3, pts_at(base, 300.0), None, Some(Cea608Mode::PopOn), "Ad3", true, false));
    let _ = engine.push_record(&c608_mode_text_rec(&mut seq, 3, pts_at(base, 360.0), None, Some(Cea608Mode::RollUp(3)), "Back to news", false, false));
    let tl = engine.finalize(false);
    let pt = tl.programs.get(&3).unwrap();
    assert_eq!(pt.breaks.len(), 1, "20s RollUp(2) ad inside break must merge into 1 break");
    assert!((pt.breaks[0].start_secs - 240.0).abs() <= 1.0);
    assert!((pt.breaks[0].end_secs - 360.0).abs() <= 1.0);
}

#[test]
fn hour_long_unrated_newscast_xds_silence_is_not_a_break_and_falls_back_to_rollup() {
    let mut seq = 0u64;
    let base = 90_000;
    let mut engine = BroadcastTruthEngine::new(
        clean_manifest(SourceKind::LivePort65001Udp, Some(12)),
        TruthConfig {
            profiles: Some(profile_set(12, 3, XdsAdBusMode::InjectsNone, None)),
            ..Default::default()
        },
    );
    engine.set_program_origin_pts(3, base);

    // Rated show ends at 180s -> 56-minute unrated live RollUp(3) newscast -> next rated show at 3580s!
    let _ = engine.push_record(&xds_rating_rec(&mut seq, 3, pts_at(base, 1.0), None, "TV-PG"));
    let _ = engine.push_record(&mk_rec(
        &mut seq,
        Some(3),
        Some(0x0031),
        Some(pts_at(base, 210.0)),
        None,
        CorpusEvent::XdsSilence {
            program: 3,
            silent_seconds: 30,
            last_vchip_pts_90khz: Some(pts_at(base, 180.0)),
        },
    ));
    for i in 0..30 {
        let _ = engine.push_record(&c608_mode_text_rec(&mut seq, 3, pts_at(base, 220.0 + i as f64 * 10.0), None, Some(Cea608Mode::RollUp(3)), "News anchor", false, false));
    }
    // One real 150s commercial break during the live newscast at 600..750s
    let _ = engine.push_record(&c608_mode_text_rec(&mut seq, 3, pts_at(base, 600.0), None, Some(Cea608Mode::PopOn), "Ad", true, false));
    let _ = engine.push_record(&c608_mode_text_rec(&mut seq, 3, pts_at(base, 750.0), None, Some(Cea608Mode::RollUp(3)), "Weather", false, false));
    let _ = engine.push_record(&mk_rec(
        &mut seq,
        Some(3),
        Some(0x0031),
        Some(pts_at(base, 3580.0)),
        None,
        CorpusEvent::XdsResumed {
            program: 3,
            silent_seconds: 3400,
            last_vchip_pts_90khz: Some(pts_at(base, 180.0)),
        },
    ));
    let _ = engine.push_record(&xds_rating_rec(&mut seq, 3, pts_at(base, 3580.0), None, "TV-14"));

    let tl = engine.finalize(false);
    let pt = tl.programs.get(&3).unwrap();
    assert_eq!(pt.coverage.class, CoverageClass::Partial, "unrated newscast with RollUp-only breaks must score Partial");
    assert_eq!(pt.breaks.len(), 1, "3400s unrated newscast must NOT be emitted as a commercial break");
    assert!((pt.breaks[0].start_secs - 600.0).abs() <= 1.0);
    assert!((pt.breaks[0].end_secs - 750.0).abs() <= 1.0);
}

#[test]
fn b1_mid_show_rollup2_commercial_never_fires_false_live_overrun() {
    let sched_start = BASE_UTC_S;
    let ctx = |rf: u16| SessionContext {
        schema_version: CONTEXT_SCHEMA_VERSION,
        captured_at_utc_ms: sched_start * 1000,
        guide_source: GuideSource::ExternalEpg,
        provider: Some("test-epg".to_string()),
        broadcast_start_utc_s: Some(sched_start),
        rf_channel: Some(rf),
        channels: vec![ChannelContext {
            virtual_channel: "6.1".to_string(),
            program_number: Some(3),
            airings: vec![AiringPrior {
                title: "Scripted Primetime Drama".to_string(),
                episode_title: None,
                description: None,
                start_utc_s: sched_start,
                duration_s: 3600,
                categories: vec![],
                genres: vec!["Drama".to_string()],
                tags: vec![],
                content_rating: Some("TV-14".to_string()),
                series_id: None,
                is_live: false,
                is_new: true,
            }],
        }],
    };
    let obs = |s: f64| Some((sched_start + s.round() as i64) * 1000);

    // Case 1: UpstreamAbsent (XDS never rated) — 20s RollUp(2) ad at t=300..320s
    let mut seq = 0u64;
    let base = 90_000;
    let mut eng_up = BroadcastTruthEngine::new(
        clean_manifest(SourceKind::LivePort65001Udp, Some(25)),
        TruthConfig {
            external_context: Some(ctx(25)),
            profiles: Some(profile_set(25, 3, XdsAdBusMode::UpstreamAbsent, None)),
            ..Default::default()
        },
    );
    let mut evs_up = Vec::new();
    for t in [10.0, 50.0, 120.0, 200.0] {
        evs_up.extend(eng_up.push_record(&c608_mode_text_rec(&mut seq, 3, pts_at(base, t), obs(t), Some(Cea608Mode::PopOn), "Act 1", true, false)));
    }
    for t in [300.0, 305.0, 310.0, 315.0, 320.0] {
        evs_up.extend(eng_up.push_record(&c608_mode_text_rec(&mut seq, 3, pts_at(base, t), obs(t), Some(Cea608Mode::RollUp(2)), "NATIONAL AD", false, false)));
    }
    assert!(!evs_up.iter().any(|e| e.regime == BroadcastRegime::LiveOverrun));
    assert_ne!(eng_up.current_regime(3), BroadcastRegime::LiveOverrun);

    // Case 2: InjectsNone inside a local avail (XDS=None) — 15s RollUp(2) ad at t=305..320s
    let mut eng_in = BroadcastTruthEngine::new(
        clean_manifest(SourceKind::LivePort65001Udp, Some(30)),
        TruthConfig {
            external_context: Some(ctx(30)),
            profiles: Some(profile_set(30, 3, XdsAdBusMode::InjectsNone, None)),
            ..Default::default()
        },
    );
    let mut evs_in = Vec::new();
    evs_in.extend(eng_in.push_record(&xds_rating_rec(&mut seq, 3, pts_at(base, 1.0), obs(1.0), "TV-14")));
    for t in [10.0, 60.0, 120.0, 250.0] {
        evs_in.extend(eng_in.push_record(&c608_mode_text_rec(&mut seq, 3, pts_at(base, t), obs(t), Some(Cea608Mode::PopOn), "Act 1", true, false)));
    }
    evs_in.extend(eng_in.push_record(&xds_rating_rec(&mut seq, 3, pts_at(base, 300.0), obs(300.0), "None")));
    for t in [305.0, 308.0, 312.0, 318.0] {
        evs_in.extend(eng_in.push_record(&c608_mode_text_rec(&mut seq, 3, pts_at(base, t), obs(t), Some(Cea608Mode::RollUp(2)), "LOCAL AD", false, false)));
    }
    assert!(!evs_in.iter().any(|e| e.regime == BroadcastRegime::LiveOverrun));
}

#[test]
fn b2_upstream_absent_overrun_exits_after_prior_rated_xds_and_cold_open_break() {
    let mut seq = 0u64;
    let prog = 3u16;
    let base = 90_000;
    let sched_start = BASE_UTC_S + 3600;
    let ctx = SessionContext {
        schema_version: CONTEXT_SCHEMA_VERSION,
        captured_at_utc_ms: sched_start * 1000,
        guide_source: GuideSource::ExternalEpg,
        provider: Some("test-epg".to_string()),
        broadcast_start_utc_s: Some(sched_start),
        rf_channel: Some(25),
        channels: vec![ChannelContext {
            virtual_channel: "6.1".to_string(),
            program_number: Some(prog),
            airings: vec![AiringPrior {
                title: "Sunday Primetime Drama".to_string(),
                episode_title: None,
                description: None,
                start_utc_s: sched_start,
                duration_s: 3600,
                categories: vec![],
                genres: vec!["Drama".to_string()],
                tags: vec![],
                content_rating: Some("TV-14".to_string()),
                series_id: None,
                is_live: false,
                is_new: true,
            }],
        }],
    };
    let mut engine = BroadcastTruthEngine::new(
        clean_manifest(SourceKind::LivePort65001Udp, Some(25)),
        TruthConfig {
            external_context: Some(ctx),
            profiles: Some(profile_set(25, prog, XdsAdBusMode::UpstreamAbsent, None)),
            ..Default::default()
        },
    );
    engine.set_program_origin_pts(prog, base);
    let obs = |s: f64| Some((BASE_UTC_S + s.round() as i64) * 1000);

    // Earlier hour: syndicated show on the same carrier carried rated XDS (tests non-sticky saw_rated_xds!)
    let _ = engine.push_record(&xds_rating_rec(&mut seq, prog, pts_at(base, 10.0), obs(10.0), "TV-PG"));
    let _ = engine.push_record(&xds_rating_rec(&mut seq, prog, pts_at(base, 1800.0), obs(1800.0), "None"));

    // Live sports runs from t=3500s across sched_start (t=3600s) to t=3900s -> LiveOverrun!
    for t in [3500.0, 3605.0, 3660.0, 3720.0, 3850.0] {
        let _ = engine.push_record(&c608_mode_text_rec(&mut seq, prog, pts_at(base, t), obs(t), Some(Cea608Mode::RollUp(3)), "OVERTIME", false, false));
    }
    assert_eq!(engine.current_regime(prog), BroadcastRegime::LiveOverrun);

    // Drama starts at t=3900s with a 180s cold open (<300s) beginning via RollUp -> PaintOn -> PopOn!
    let _ = engine.push_record(&c608_mode_text_rec(&mut seq, prog, pts_at(base, 3900.0), obs(3900.0), Some(Cea608Mode::PaintOn), "Previously", false, false));
    for t in [3901.0, 3960.0, 4020.0, 4075.0] {
        let _ = engine.push_record(&c608_mode_text_rec(&mut seq, prog, pts_at(base, t), obs(t), Some(Cea608Mode::PopOn), "Cold open", true, false));
    }
    // Break #1 (4080..4200s) injects 3 PaintOn commercial spots!
    for ad_t in [4080.0, 4110.0, 4140.0] {
        let _ = engine.push_record(&c608_mode_text_rec(&mut seq, prog, pts_at(base, ad_t), obs(ad_t), Some(Cea608Mode::PaintOn), "Ad", false, false));
        let _ = engine.push_record(&c608_mode_text_rec(&mut seq, prog, pts_at(base, ad_t + 1.0), obs(ad_t + 1.0), Some(Cea608Mode::PopOn), "Ad body", true, false));
    }
    // Act 1 runs 4210..4620s (> 300s clean PopOn after rolling PaintOn window clears -> MUST exit LiveOverrun!)
    for t in [4210.0, 4350.0, 4500.0, 4620.0] {
        let _ = engine.push_record(&c608_mode_text_rec(&mut seq, prog, pts_at(base, t), obs(t), Some(Cea608Mode::PopOn), "Act 1 dialogue", true, false));
    }
    assert_eq!(
        engine.current_regime(prog),
        BroadcastRegime::ProgramActive,
        "LiveOverrun must exit cleanly after cold open + Break #1 PaintOn spots + sustained Act 1"
    );
}

#[test]
fn b3_schedule_preempted_exits_cleanly_when_priors_agree_again() {
    let mut seq = 0u64;
    let prog = 3u16;
    let base = 90_000;
    let sched_start = BASE_UTC_S;
    let make_ctx = |title: &str| SessionContext {
        schema_version: CONTEXT_SCHEMA_VERSION,
        captured_at_utc_ms: sched_start * 1000,
        guide_source: GuideSource::ExternalEpg,
        provider: Some("cloud-epg".to_string()),
        broadcast_start_utc_s: Some(sched_start),
        rf_channel: Some(26),
        channels: vec![ChannelContext {
            virtual_channel: "8.1".to_string(),
            program_number: Some(prog),
            airings: vec![AiringPrior {
                title: title.to_string(),
                episode_title: None,
                description: None,
                start_utc_s: sched_start,
                duration_s: 3600,
                categories: vec![],
                genres: vec![],
                tags: vec![],
                content_rating: Some("TV-G".to_string()),
                series_id: None,
                is_live: false,
                is_new: true,
            }],
        }],
    };
    let mut engine = BroadcastTruthEngine::new(
        clean_manifest(SourceKind::LivePort65001Udp, Some(26)),
        TruthConfig {
            external_context: Some(make_ctx("Weekday Morning Show")),
            ..Default::default()
        },
    );
    let obs = Some((sched_start + 60) * 1000);
    let gps_start = (sched_start - GPS_EPOCH_UNIX_SECS + 18) as u32;

    let _ = engine.push_record(&tvct_rec(&mut seq, prog, 1, 8, 1, obs));
    let _ = engine.push_record(&xds_rating_rec(&mut seq, prog, pts_at(base, 5.0), obs, "TV-G"));
    let _ = engine.push_record(&mk_rec(
        &mut seq,
        None,
        Some(0x1D00),
        None,
        obs,
        CorpusEvent::Wire(WireEvent::PsipEitChanged {
            table: PsipEit {
                source_id: 1,
                version_number: 1,
                section_number: 0,
                events: vec![EitEvent {
                    event_id: 10,
                    start_time_gps: gps_start,
                    length_seconds: 3600,
                    etm_location: 0,
                    title: Some("Special: Holiday Parade".to_string()),
                    advisories: vec![],
                }],
            },
            raw: RawBytes::default(),
        }),
    ));
    assert_eq!(engine.current_regime(prog), BroadcastRegime::SchedulePreempted);

    // Once external context updates to match PSIP EIT, SchedulePreempted must exit cleanly!
    let mut evs = engine.update_external_context(make_ctx("Special: Holiday Parade"));
    evs.extend(engine.push_record(&c608_mode_text_rec(
        &mut seq,
        prog,
        pts_at(base, 400.0),
        Some((sched_start + 400) * 1000),
        Some(Cea608Mode::PopOn),
        "Parade host",
        true,
        false,
    )));
    assert_eq!(engine.current_regime(prog), BroadcastRegime::ProgramActive);
    assert!(evs.iter().any(|e| e.regime == BroadcastRegime::ProgramActive && e.confidence == Confidence::High));
}

#[test]
fn b4_prior_break_exit_clw_at_exact_180s_never_swallows_act2() {
    let mut seq = 0u64;
    let prog = 3u16;
    let base = 90_000;
    let mut engine = BroadcastTruthEngine::new(
        clean_manifest(SourceKind::LivePort65001Udp, Some(30)),
        TruthConfig {
            profiles: Some(profile_set(30, prog, XdsAdBusMode::InjectsNone, Some(ClwProfile::MultiServiceSpliceFlush))),
            ..Default::default()
        },
    );
    engine.set_program_origin_pts(prog, base);

    let mut recs = vec![
        pmt_rec(&mut seq, prog, pts_at(base, 0.0), None, Some("TV-G")),
        xds_rating_rec(&mut seq, prog, pts_at(base, 1.0), None, "TV-G"),
        // Break 1: 50..200s with an exit CLW(0xFF) at 200.2s!
        xds_rating_rec(&mut seq, prog, pts_at(base, 50.0), None, "None"),
        xds_rating_rec(&mut seq, prog, pts_at(base, 200.0), None, "TV-G"),
    ];
    recs.extend(clw_s1_to_s6_burst(&mut seq, prog, pts_at(base, 200.2), None));
    // Act 2: exact 180s (multiple of 30s!) of PopOn dialogue from 205..375s
    for i in 0..20 {
        recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, 205.0 + i as f64 * 8.5), None, Some(Cea608Mode::PopOn), "Act 2", true, false));
    }
    // Break 2: 380..500s (179.8s after Break 1 exit CLW!)
    recs.push(xds_rating_rec(&mut seq, prog, pts_at(base, 380.0), None, "None"));
    recs.push(xds_rating_rec(&mut seq, prog, pts_at(base, 500.0), None, "TV-G"));

    for r in &recs {
        let _ = engine.push_record(r);
    }
    let tl = engine.finalize(false);
    let pt = tl.programs.get(&prog).unwrap();
    assert_eq!(pt.breaks.len(), 2, "Break 2 must NOT grab Break 1 exit CLW and swallow Act 2");
    assert!((pt.breaks[0].end_secs - 200.0).abs() <= 1.0);
    assert!((pt.breaks[1].start_secs - 380.0).abs() <= 1.0);
}

#[test]
fn b5_isolated_act_return_and_mid_act_painton_on_injects_none_creates_no_false_cut() {
    let mut seq = 0u64;
    let prog = 3u16;
    let base = 90_000;
    let mut engine = BroadcastTruthEngine::new(
        clean_manifest(SourceKind::LivePort65001Udp, Some(30)),
        TruthConfig {
            profiles: Some(profile_set(30, prog, XdsAdBusMode::InjectsNone, None)),
            ..Default::default()
        },
    );
    engine.set_program_origin_pts(prog, base);

    let mut recs = vec![
        pmt_rec(&mut seq, prog, pts_at(base, 0.0), None, Some("TV-14")),
        xds_rating_rec(&mut seq, prog, pts_at(base, 1.0), None, "TV-14"),
        xds_rating_rec(&mut seq, prog, pts_at(base, 100.0), None, "None"),
        xds_rating_rec(&mut seq, prog, pts_at(base, 220.0), None, "TV-14"),
        // Isolated Act-return PaintOn at +2.0s after None -> Rated
        c608_mode_text_rec(&mut seq, prog, pts_at(base, 222.0), None, Some(Cea608Mode::PaintOn), "Previously", false, false),
        c608_mode_text_rec(&mut seq, prog, pts_at(base, 223.0), None, Some(Cea608Mode::PopOn), "Act 2 line 1", true, false),
    ];
    for i in 0..20 {
        recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, 230.0 + i as f64 * 8.0), None, Some(Cea608Mode::PopOn), "Act 2", true, false));
    }
    // Isolated mid-act PaintOn at 400s inside continuous PopOn dialogue (no uncaptioned tail!)
    recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, 400.0), None, Some(Cea608Mode::PaintOn), "Quick line", false, false));
    recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, 401.2), None, Some(Cea608Mode::PopOn), "Reply", true, false));
    for i in 0..15 {
        recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, 410.0 + i as f64 * 8.0), None, Some(Cea608Mode::PopOn), "Still Act 2", true, false));
    }

    for r in &recs {
        let _ = engine.push_record(r);
    }
    let tl = engine.finalize(false);
    let pt = tl.programs.get(&prog).unwrap();
    assert_eq!(pt.breaks.len(), 1, "isolated Act-return / mid-act PaintOn must NOT emit false cuts");
    assert!((pt.breaks[0].start_secs - 100.0).abs() <= 1.0);
    assert!((pt.breaks[0].end_secs - 220.0).abs() <= 1.0);
}

#[test]
fn b6_unrated_show_on_profiled_injects_none_never_scores_full() {
    let mut seq = 0u64;
    let prog = 3u16;
    let base = 90_000;
    let mut engine = BroadcastTruthEngine::new(
        clean_manifest(SourceKind::LivePort65001Udp, Some(30)),
        TruthConfig {
            profiles: Some(profile_set(30, prog, XdsAdBusMode::InjectsNone, None)),
            ..Default::default()
        },
    );
    engine.set_program_origin_pts(prog, base);
    // Unrated show: XDS stays None (0 rated packets), 0 observed breaks!
    let _ = engine.push_record(&pmt_rec(&mut seq, prog, pts_at(base, 0.0), None, None));
    let _ = engine.push_record(&xds_rating_rec(&mut seq, prog, pts_at(base, 1.0), None, "None"));
    for i in 0..15 {
        let _ = engine.push_record(&c608_mode_text_rec(&mut seq, prog, pts_at(base, 10.0 + i as f64 * 60.0), None, Some(Cea608Mode::PopOn), "Unrated line", true, false));
    }
    let tl = engine.finalize(false);
    let pt = tl.programs.get(&prog).unwrap();
    assert!(
        pt.coverage.class < CoverageClass::Full,
        "unrated show with observed_bus == None must never inherit Full from static profile_bus (got {:?})",
        pt.coverage.class
    );
    assert!(pt.coverage.recommend_comskip_fallback);
}

#[test]
fn b7_live_streaming_mode_prunes_old_te_preventing_26h_wraparound_aliasing() {
    let mut seq = 0u64;
    let prog = 3u16;
    let base = 90_000 * 10;
    let mut engine = BroadcastTruthEngine::new(
        clean_manifest(SourceKind::LivePort65001Udp, Some(30)),
        TruthConfig {
            profiles: Some(profile_set(30, prog, XdsAdBusMode::InjectsNone, None)),
            live_streaming_mode: true,
            ..Default::default()
        },
    );
    // Day 1: TE burst at PTS = base (10s)
    let _ = engine.push_record(&xds_rating_rec(&mut seq, prog, base, Some(BASE_UTC_S * 1000), "TV-G"));
    let _ = engine.push_record(&mk_rec(
        &mut seq,
        Some(prog),
        Some(0x0031),
        Some(base),
        Some(BASE_UTC_S * 1000),
        CorpusEvent::Wire(WireEvent::Discontinuity {
            kind: DiscontinuityKind::TransportError,
            expected: None,
            observed: None,
            detail: "day-1 glitch".to_string(),
        }),
    ));
    // Stream >2,100 clean caption frames advancing across 26.5h (2^33 / 90_000 = 95443.7s) back to `base`!
    let wrap_secs = (1u64 << 33) as f64 / 90_000.0;
    let steps = 2_200usize;
    for i in 1..=steps {
        let dt = (i as f64 / steps as f64) * (wrap_secs - 10.0);
        let pts = pts_at(base, dt);
        let obs = Some((BASE_UTC_S + dt.round() as i64) * 1000);
        let _ = engine.push_record(&c608_mode_text_rec(&mut seq, prog, pts, obs, Some(Cea608Mode::PopOn), "Clean", true, false));
    }
    // Day 2: clean XDS -> None break at exact same wrapped PTS = `base`!
    let day2_obs = Some((BASE_UTC_S + wrap_secs.round() as i64) * 1000);
    let evs = engine.push_record(&xds_rating_rec(&mut seq, prog, base, day2_obs, "None"));
    let brk = evs
        .iter()
        .find(|e| e.regime == BroadcastRegime::CommercialBreak)
        .expect("CommercialBreak event emitted on day 2");
    assert_eq!(
        brk.confidence,
        Confidence::High,
        "Day-1 TE must be pruned before 26.5h PTS wraparound so clean day-2 events stay High confidence"
    );
}

#[test]
fn b9_xds_resumed_after_sync_dot_wake_preserves_20s_act_head_suppression() {
    let mut seq = 0u64;
    let prog = 3u16;
    let base = 90_000;
    let mut engine = BroadcastTruthEngine::new(
        clean_manifest(SourceKind::LivePort65001Udp, Some(26)),
        TruthConfig {
            profiles: Some(profile_set(26, prog, XdsAdBusMode::SilentVanc, None)),
            ..Default::default()
        },
    );
    engine.set_program_origin_pts(prog, base);

    let mut recs = vec![
        pmt_rec(&mut seq, prog, pts_at(base, 0.0), None, Some("TV-14")),
        xds_rating_rec(&mut seq, prog, pts_at(base, 1.0), None, "TV-14"),
    ];
    for i in 0..15 {
        recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, 10.0 + i as f64 * 10.0), None, Some(Cea608Mode::PopOn), "Act 1", true, false));
    }
    // Break 180..467.4s
    recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, 180.0), None, Some(Cea608Mode::PaintOn), "Ad1", false, false));
    recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, 181.0), None, Some(Cea608Mode::PopOn), "Ad1 body", true, false));
    recs.push(mk_rec(
        &mut seq,
        Some(prog),
        Some(0x0031),
        Some(pts_at(base, 211.0)),
        None,
        CorpusEvent::XdsSilence {
            program: prog,
            silent_seconds: 30,
            last_vchip_pts_90khz: Some(pts_at(base, 181.0)),
        },
    ));
    // SyncDotWake at 467.40..467.53s -> sets 20s suppression window to 487.53s
    recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, 467.40), None, Some(Cea608Mode::PaintOn), ".", false, false));
    recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, 467.53), None, None, "", false, true));
    // XdsResumed arrives 0.07s later at 467.60s — MUST NOT shrink suppression window to 472.60s!
    recs.push(mk_rec(
        &mut seq,
        Some(prog),
        Some(0x0031),
        Some(pts_at(base, 467.60)),
        None,
        CorpusEvent::XdsResumed {
            program: prog,
            silent_seconds: 286,
            last_vchip_pts_90khz: Some(pts_at(base, 181.0)),
        },
    ));
    // Music-only Act 2 opening Cue #1 arrives at +14.65s after wake (482.18s) -> MUST be suppressed!
    recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, 482.18), None, Some(Cea608Mode::PaintOn), "[dramatic music]", false, false));
    recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, 484.70), None, Some(Cea608Mode::PopOn), "Act 2 line", true, false));

    let mut live_evs = Vec::new();
    for r in &recs {
        live_evs.extend(engine.push_record(r));
    }
    let post_wake_false_break = live_evs.iter().any(|e| {
        e.regime == BroadcastRegime::CommercialBreak
            && e.rel_secs.is_some_and(|s| s > 470.0)
    });
    assert!(!post_wake_false_break, "XdsResumed must preserve SyncDotWake's 20s suppression window");

    let tl = engine.finalize(false);
    let pt = tl.programs.get(&prog).unwrap();
    assert_eq!(pt.breaks.len(), 1);
}

#[test]
fn r2_b2_second_antenna_step_drop_after_streaming_prune_still_fires_rf_degradation() {
    let mut seq = 0u64;
    let prog = 3u16;
    let base = 90_000;
    let mut engine = BroadcastTruthEngine::new(
        clean_manifest(SourceKind::LivePort65001Udp, Some(30)),
        TruthConfig {
            profiles: Some(profile_set(30, prog, XdsAdBusMode::InjectsNone, None)),
            live_streaming_mode: true,
            ..Default::default()
        },
    );
    let _ = engine.push_record(&xds_rating_rec(
        &mut seq,
        prog,
        pts_at(base, 1.0),
        Some(BASE_UTC_S * 1000),
        "TV-G",
    ));
    assert_eq!(engine.current_regime(prog), BroadcastRegime::ProgramActive);

    let mut t_s = 15i64;
    let push_telem = |engine: &mut BroadcastTruthEngine, seq: &mut u64, t_s: &mut i64, ss: u8, snq: u8| {
        *t_s += 15;
        engine.push_record(&mk_rec(
            seq,
            None,
            None,
            None,
            Some((BASE_UTC_S + *t_s) * 1000),
            CorpusEvent::TunerTelemetry {
                signal_strength: Some(ss),
                signal_quality: Some(snq),
                symbol_quality: Some(100),
                raw_status: String::new(),
            },
        ))
    };

    // First antenna fall: 6 healthy samples (ss=95, snq=100) -> 6 dropped samples (ss=65, snq=60)
    for _ in 0..6 {
        let _ = push_telem(&mut engine, &mut seq, &mut t_s, 95, 100);
    }
    let mut drop1_fired = false;
    for _ in 0..6 {
        let evs = push_telem(&mut engine, &mut seq, &mut t_s, 65, 60);
        if evs.iter().any(|e| {
            e.regime == BroadcastRegime::Uncertain
                && e.evidence
                    .iter()
                    .any(|ev| matches!(ev, EvidenceRef::RfDegradation { detail } if detail.starts_with("tuner_step_drop_")))
        }) {
            drop1_fired = true;
        }
    }
    assert!(drop1_fired, "first antenna step drop must fire RfDegradation");

    // Recover and push > 2,000 clean records + 70 healthy telemetry samples so streaming pruning
    // drains the first drop out of `tuner_samples` (64-sample rolling window).
    let _ = engine.push_record(&xds_rating_rec(
        &mut seq,
        prog,
        pts_at(base, 500.0),
        Some((BASE_UTC_S + t_s) * 1000),
        "TV-G",
    ));
    for i in 0..2_050usize {
        let dt = 505.0 + i as f64 * 0.5;
        let _ = engine.push_record(&c608_mode_text_rec(
            &mut seq,
            prog,
            pts_at(base, dt),
            Some((BASE_UTC_S + t_s + i as i64) * 1000),
            Some(Cea608Mode::PopOn),
            "Healthy",
            true,
            false,
        ));
    }
    t_s += 2_100;
    for _ in 0..70 {
        let _ = push_telem(&mut engine, &mut seq, &mut t_s, 95, 100);
    }
    // Trigger another prune boundary right after healthy recovery.
    for i in 0..2_000usize {
        let dt = 2_000.0 + i as f64 * 0.5;
        let _ = engine.push_record(&c608_mode_text_rec(
            &mut seq,
            prog,
            pts_at(base, dt),
            Some((BASE_UTC_S + t_s + i as i64) * 1000),
            Some(Cea608Mode::PopOn),
            "Healthy 2",
            true,
            false,
        ));
    }
    t_s += 2_050;
    // Re-confirm healthy baseline right before Drop #2
    for _ in 0..6 {
        let _ = push_telem(&mut engine, &mut seq, &mut t_s, 95, 100);
    }

    // Second antenna fall hours later -> MUST ALSO fire RfDegradation!
    let mut drop2_fired = false;
    for _ in 0..6 {
        let evs = push_telem(&mut engine, &mut seq, &mut t_s, 62, 55);
        if evs.iter().any(|e| {
            e.regime == BroadcastRegime::Uncertain
                && e.evidence
                    .iter()
                    .any(|ev| matches!(ev, EvidenceRef::RfDegradation { detail } if detail.starts_with("tuner_step_drop_")))
        }) {
            drop2_fired = true;
        }
    }
    assert!(
        drop2_fired,
        "second antenna step drop after streaming tuner_samples prune MUST still fire RfDegradation"
    );
}

#[test]
fn micro_blink_does_not_suppress_barter_painton_and_early_start_preserves_intro() {
    let mut seq = 0u64;
    let prog = 3u16;
    let base = 90_000;
    // Capture begins 39s before wall-clock scheduled start while the show is already underway!
    let s0 = BASE_UTC_S - 39;
    let mut manifest = clean_manifest(SourceKind::LivePort65001Udp, Some(24));
    manifest.started_at_utc_ms = s0 * 1000;
    manifest.ended_at_utc_ms = Some((s0 + 3600) * 1000);

    let ctx = SessionContext {
        schema_version: CONTEXT_SCHEMA_VERSION,
        captured_at_utc_ms: s0 * 1000,
        guide_source: GuideSource::ExternalEpg,
        provider: Some("test-epg".to_string()),
        broadcast_start_utc_s: Some(s0),
        rf_channel: Some(24),
        channels: vec![ChannelContext {
            virtual_channel: "2.1".to_string(),
            program_number: Some(prog),
            airings: vec![
                AiringPrior {
                    title: "Evening Quiz".to_string(),
                    episode_title: None,
                    description: None,
                    start_utc_s: BASE_UTC_S,
                    duration_s: 1800,
                    categories: vec![],
                    genres: vec!["Game Show".to_string()],
                    tags: vec![],
                    content_rating: Some("TV-G".to_string()),
                    series_id: None,
                    is_live: false,
                    is_new: true,
                },
                AiringPrior {
                    title: "Spinning Wheel".to_string(),
                    episode_title: None,
                    description: None,
                    start_utc_s: BASE_UTC_S + 1800,
                    duration_s: 1800,
                    categories: vec![],
                    genres: vec!["Game Show".to_string()],
                    tags: vec![],
                    content_rating: Some("TV-G".to_string()),
                    series_id: None,
                    is_live: false,
                    is_new: true,
                },
            ],
        }],
    };

    let mut engine = BroadcastTruthEngine::new(
        manifest,
        TruthConfig {
            external_context: Some(ctx),
            profiles: Some(profile_set(24, prog, XdsAdBusMode::InjectsNone, None)),
            target_title: Some("Evening Quiz".to_string()),
            ..Default::default()
        },
    );
    engine.set_program_origin_pts(prog, base);
    let obs = |s: f64| Some((s0 + s.round() as i64) * 1000);

    let mut recs = vec![
        tvct_rec(&mut seq, prog, 1, 2, 1, obs(0.0)),
        pmt_rec(&mut seq, prog, pts_at(base, 0.0), obs(0.0), Some("TV-G")),
        xds_rating_rec(&mut seq, prog, pts_at(base, 0.2), obs(0.2), "TV-G"),
    ];
    // Continuous opening monologue right across t=39s (must NOT be sliced off!)
    for i in 0..10 {
        let t = 5.0 + i as f64 * 10.0;
        recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, t), obs(t), Some(Cea608Mode::PopOn), "Opening host line", true, false));
    }
    // Break with 100ms barter micro-blink at 1332.5 -> 1332.6 followed 0.2s later by commercial PaintOn at 1332.8!
    recs.push(xds_rating_rec(&mut seq, prog, pts_at(base, 1332.5), obs(1332.5), "None"));
    recs.push(xds_rating_rec(&mut seq, prog, pts_at(base, 1332.6), obs(1332.6), "TV-G"));
    recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, 1332.8), obs(1332.8), Some(Cea608Mode::PaintOn), "Barter Ad 1", false, false));
    recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, 1334.5), obs(1334.5), Some(Cea608Mode::PopOn), "Barter Ad 1 body", true, false));
    recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, 1347.8), obs(1347.8), Some(Cea608Mode::PaintOn), "Barter Ad 2", false, false));
    recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, 1349.5), obs(1349.5), Some(Cea608Mode::PopOn), "Barter Ad 2 body", true, false));
    recs.push(xds_rating_rec(&mut seq, prog, pts_at(base, 1400.0), obs(1400.0), "None"));
    recs.push(xds_rating_rec(&mut seq, prog, pts_at(base, 1608.0), obs(1608.0), "TV-G"));
    // Split 2-byte CEA-608 closing credit ("Captioned" + " " + "by") at 1744.5s right before station break!
    recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, 1744.2), obs(1744.2), Some(Cea608Mode::PopOn), "Captioned", false, false));
    recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, 1744.3), obs(1744.3), None, " ", false, false));
    recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, 1744.5), obs(1744.5), None, "by Test Captioning", true, false));
    // Inter-show station break spanning approx_end (1753..1859s) before Spinning Wheel!
    recs.push(xds_rating_rec(&mut seq, prog, pts_at(base, 1753.0), obs(1753.0), "None"));
    recs.push(xds_rating_rec(&mut seq, prog, pts_at(base, 1859.0), obs(1859.0), "TV-G"));
    recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, 1860.0), obs(1860.0), Some(Cea608Mode::PopOn), "Spinning Wheel", true, false));
    recs.push(c608_mode_text_rec(&mut seq, prog, pts_at(base, 3596.0), obs(3596.0), Some(Cea608Mode::PopOn), "End of hour", true, false));

    for r in &recs {
        let _ = engine.push_record(r);
    }
    let tl = engine.finalize(false);
    let pt = tl.programs.get(&prog).unwrap();
    let b0 = &pt.breaks[0];
    assert!(
        (b0.start_secs - 1332.8).abs() <= 0.5,
        "100ms micro-blink must NOT suppress barter PaintOn at 1332.8s (got {})",
        b0.start_secs
    );
    let tw = pt.target_window.as_ref().expect("target_window resolved");
    assert!((tw.start_secs - 0.0).abs() <= 0.5, "early-start show must keep intro from 0.0s (got {})", tw.start_secs);
    assert!((tw.end_secs - 1744.5).abs() <= 1.0, "split 'Captioned by' credit must snap end to 1744.5s (got {})", tw.end_secs);

    let edl = format_edl(pt, true);
    assert!(!edl.starts_with("0.00\t"), "must NOT trim opening monologue: {edl}");
    assert!(edl.contains("1744.50\t3596.00\t0\n"), "closing credit + station break + trailing show must merge cleanly: {edl}");
}
