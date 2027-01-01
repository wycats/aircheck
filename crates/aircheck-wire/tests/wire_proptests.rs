//! Property-based wire-parsing tests for `aircheck-wire` Tier-1 invariants.

use aircheck_wire::ac3::parse_ac3_syncframe_header;
use aircheck_wire::captions::{Cea608Channel, Cea608Decoder, Cea608Mode, Cea608Op, XdsDecoder};
use aircheck_wire::mpeg2::{Mpeg2VideoScanner, parse_dtg1_afd};
use aircheck_wire::pts_delta_90khz;
use proptest::prelude::*;

const PTS_MASK: u64 = (1u64 << 33) - 1;
const HALF_RANGE: i64 = (1i64 << 32) - 1;

proptest! {
    #[test]
    fn pts_delta_is_antisymmetric_and_wraparound_invariant(
        base in 0u64..=PTS_MASK,
        delta in -HALF_RANGE..=HALF_RANGE,
    ) {
        let later = (base as i64).wrapping_add(delta) as u64 & PTS_MASK;
        prop_assert_eq!(pts_delta_90khz(base, later), delta);
        prop_assert_eq!(pts_delta_90khz(later, base), -delta);
        prop_assert_eq!(pts_delta_90khz(base, base), 0);
    }

    #[test]
    fn cea608_never_leaks_control_bytes_into_text_and_isolates_cc1_cc2(
        pairs in prop::collection::vec((0u8..=0x7Fu8, 0u8..=0x7Fu8), 1..40),
    ) {
        let mut dec = Cea608Decoder::default();
        if let Some(frame) = dec.decode_picture(&pairs) {
            prop_assert!(!frame.text.bytes().any(|b| b < 0x20));
            let mut cc1_text = String::new();
            for op in &frame.ops {
                if let Cea608Op::Text { channel, text } = op {
                    prop_assert!(!text.bytes().any(|b| b < 0x20));
                    if *channel == Cea608Channel::Cc1 {
                        cc1_text.push_str(text);
                    }
                }
            }
            // Non-whitespace characters in frame.text must match CC1 Text ops only (zero CC2 leakage).
            let frame_non_ws: String = frame.text.chars().filter(|c| !c.is_whitespace()).collect();
            let cc1_non_ws: String = cc1_text.chars().filter(|c| !c.is_whitespace()).collect();
            prop_assert_eq!(frame_non_ws, cc1_non_ws);
        }
    }

    #[test]
    fn cea608_null_gap_resets_duplicate_suppression(
        mode_byte in prop_oneof![Just(0x20u8), Just(0x25u8), Just(0x29u8)],
        cc2 in any::<bool>(),
    ) {
        let ctrl_hi = if cc2 { 0x1Cu8 } else { 0x14u8 };
        let expected_ch = if cc2 { Cea608Channel::Cc2 } else { Cea608Channel::Cc1 };
        let expected_mode = match mode_byte {
            0x20 => Cea608Mode::PopOn,
            0x25 => Cea608Mode::RollUp(2),
            _ => Cea608Mode::PaintOn,
        };
        let mut dec = Cea608Decoder::default();

        let target_op = Cea608Op::Mode {
            channel: expected_ch,
            mode: expected_mode,
        };
        // First emission delivers the mode.
        let f1 = dec.decode_picture(&[(ctrl_hi, mode_byte)]).expect("first mode");
        prop_assert!(f1.ops.contains(&target_op));

        // Immediate duplicate without null gap emits zero decoded ops (lossless raw_pairs preserved).
        let f2 = dec.decode_picture(&[(ctrl_hi, mode_byte)]);
        prop_assert!(f2.as_ref().is_none_or(|f| f.ops.is_empty()));

        // Null padding frame resets duplicate suppression so the next command emits again.
        prop_assert!(dec.decode_picture(&[(0x00, 0x00)]).is_none());
        let f3 = dec.decode_picture(&[(ctrl_hi, mode_byte)]).expect("emitted after null gap");
        prop_assert!(f3.null_gap_before);
        prop_assert!(f3.ops.contains(&target_op));
    }

    #[test]
    fn dtg1_afd_is_invariant_to_trailing_zero_stuffing(
        flag in any::<bool>(),
        code in 0u8..=15u8,
        trailing_zeros in 0usize..=64usize,
    ) {
        let mut payload = vec![b'D', b'T', b'G', b'1', if flag { 0x41 } else { 0x01 }];
        if flag {
            payload.push(0xF0 | code);
        }
        let base = parse_dtg1_afd(&payload).expect("valid canonical DTG1");
        let mut stuffed = payload.clone();
        stuffed.resize(stuffed.len() + trailing_zeros, 0x00);
        let parsed = parse_dtg1_afd(&stuffed).expect("stuffed DTG1");
        prop_assert!(parsed.raw.len() <= 6);
        prop_assert_eq!(parsed, base);
    }

    #[test]
    fn ac3_header_parser_matches_bsmod_and_never_panics(
        fscod in 0u8..=2u8,
        frmsizecod in 0u8..=37u8,
        bsid in 0u8..=10u8,
        bsmod in 0u8..=7u8,
        acmod in 0u8..=7u8,
        lfeon in any::<bool>(),
        dialnorm in 1u8..=31u8,
        extra in prop::collection::vec(any::<u8>(), 0..24),
    ) {
        // Pack byte 6..9 according to ATSC A/52 BSI layout.
        let mut bits: u64 = 0;
        let mut nbits: usize = 0;
        let mut push = |val: u64, count: usize| {
            bits = (bits << count) | (val & ((1u64 << count) - 1));
            nbits += count;
        };
        push(u64::from(acmod), 3);
        if (acmod & 1) != 0 && acmod != 1 {
            push(0, 2); // cmixlev
        }
        if (acmod & 4) != 0 {
            push(0, 2); // surmixlev
        }
        if acmod == 2 {
            push(0, 2); // dsurmod
        }
        push(u64::from(lfeon), 1);
        push(u64::from(dialnorm), 5);
        // Left-align into 6 bytes (48 bits).
        let aligned = bits << (48 - nbits);
        let bsi = aligned.to_be_bytes();

        let mut frame = vec![
            0x0B,
            0x77,
            0x00,
            0x00,
            (fscod << 6) | frmsizecod,
            (bsid << 3) | bsmod,
            bsi[2],
            bsi[3],
            bsi[4],
            bsi[5],
            bsi[6],
            bsi[7],
        ];
        frame.extend_from_slice(&extra);

        let (hdr, raw) = parse_ac3_syncframe_header(&frame).expect("valid AC-3 syncframe");
        prop_assert_eq!(raw.len(), 12);
        prop_assert_eq!(hdr.bsmod, bsmod);
        prop_assert_eq!(hdr.dialnorm, dialnorm);
        prop_assert_eq!(hdr.lfeon, lfeon);
        prop_assert_eq!(hdr.is_audio_description(), bsmod == 2);
    }

    #[test]
    fn xds_checksum_detects_single_bit_corruption(
        rating_bits in 0u8..=7u8,
        flip_bit in 0u8..7u8,
    ) {
        // Valid XDS Class 0x01 Type 0x05 US TV rating packet:
        // start=(0x01, 0x05), data=(0x48, 0x40 | rating_bits), end=(0x0F, checksum)
        let b1 = 0x48u8;
        let b2 = 0x40u8 | rating_bits;
        let sum = (0x01u16 + 0x05 + u16::from(b1) + u16::from(b2) + 0x0F) & 0x7F;
        let checksum = ((0x80 - sum) & 0x7F) as u8;

        let mut dec = XdsDecoder::default();
        let valid = dec.push_pair(0x01, 0x05)
            .or_else(|| dec.push_pair(b1, b2))
            .or_else(|| dec.push_pair(0x0F, checksum))
            .expect("finalized valid XDS");
        prop_assert!(valid.checksum_valid);

        // Flip one bit in checksum (within 7-bit ASCII payload) -> must fail checksum.
        let bad_cs = checksum ^ (1u8 << flip_bit);
        let mut dec2 = XdsDecoder::default();
        let invalid = dec2.push_pair(0x01, 0x05)
            .or_else(|| dec2.push_pair(b1, b2))
            .or_else(|| dec2.push_pair(0x0F, bad_cs))
            .expect("finalized corrupted XDS");
        prop_assert!(!invalid.checksum_valid);
    }

    #[test]
    fn mpeg2_anchor_reorder_preserves_display_order_across_open_gop_and_tr_wrap(
        base_tr in 0u16..1024u16,
        b_count in 1usize..=4usize,
    ) {
        // Build an Open-GOP-style decode stream: I(anchor_tr) followed by B frames, then P(next_tr).
        // Anchor-interval reordering must emit every B frame before its future I anchor!
        let anchor_tr = (base_tr + b_count as u16) & 0x3FF;
        let next_tr = (anchor_tr + 1) & 0x3FF;

        let make_pic = |tr: u16, coding_type: u8, tag_byte: u8| -> Vec<u8> {
            let mut v = Vec::new();
            // Picture start code: 00 00 01 00 + 10-bit TR + 3-bit coding_type
            v.extend_from_slice(&[0x00, 0x00, 0x01, 0x00]);
            let b0 = (tr >> 2) as u8;
            let b1 = (((tr & 0x03) as u8) << 6) | ((coding_type & 0x07) << 3);
            v.extend_from_slice(&[b0, b1, 0x00, 0x00]);
            // User data GA94\x03 carrying 1 valid CC1 triplet tagged with `tag_byte`
            v.extend_from_slice(&[0x00, 0x00, 0x01, 0xB2]);
            v.extend_from_slice(b"GA94");
            v.extend_from_slice(&[0x03, 0x41, 0xFF, 0xFC, tag_byte, 0x20, 0xFF]);
            v
        };

        let mut scanner = Mpeg2VideoScanner::default();
        let mut emitted = Vec::new();

        // Feed anchor I first (decode order), then B frames, then next anchor P.
        scanner.push(&make_pic(anchor_tr, 1, b'I'), Some(90_000), 0, &mut emitted);
        for i in 0..b_count {
            let b_tr = (base_tr + i as u16) & 0x3FF;
            let tag = b'A' + (i as u8);
            scanner.push(
                &make_pic(b_tr, 3, tag),
                Some(90_000 + (i as u64) * 3003),
                100,
                &mut emitted,
            );
        }
        scanner.push(&make_pic(next_tr, 2, b'P'), Some(120_000), 200, &mut emitted);
        scanner.flush_eof(&mut emitted);

        let tags: Vec<u8> = emitted.iter().map(|p| p.cc_triplets[0].data1).collect();
        let mut expected: Vec<u8> = (0..b_count).map(|i| b'A' + (i as u8)).collect();
        expected.push(b'I');
        expected.push(b'P');
        prop_assert_eq!(tags, expected);
    }
}
