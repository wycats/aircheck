//! Streaming MPEG-2 video start-code scanner and 1-reference-frame (anchor-interval)
//! picture reorderer.
//!
//! Scans only start codes (`00 00 01 xx`) in MPEG-2 video PES payloads (`stream_type 0x02`),
//! immediately discarding video slice pixels (`0x01..0xAF`). Extracts ATSC A/53 `GA94`
//! caption triplets and `DTG1` Active Format Description payloads (at Sequence, GOP, or
//! Picture level) and emits pictures in exact display order using MPEG-2's structural
//! anchor-interval invariant:
//!
//! - In MPEG-2 (ISO/IEC 13818-2), B-pictures (`coding_type == 3`) are never referenced by
//!   other pictures and always arrive in display order immediately after the future
//!   reference anchor (`I` or `P`) they depend on.
//! - Therefore we only ever buffer the current reference anchor frame (1 frame, or 2
//!   complementary field pictures sharing a `temporal_reference`), emitting B-pictures
//!   immediately and flushing the held anchor as soon as the next distinct reference anchor
//!   (or a `0xB3`/`0xB8` Sequence/GOP header or EOF) arrives.
//!
//! This handles Closed GOPs, Open GOPs (`I(2), B(0), B(1)`), field-coded 1080i, long
//! 90+-picture GOPs, and intra-refresh streams with 10-bit `temporal_reference` wraparound
//! in O(1) memory and ~33–100 ms latency—with zero GOP buffer cap or wraparound sorting.

use serde::{Deserialize, Serialize};

/// A single validated ATSC A/53 `cc_data` triplet (`GA94\x03`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CcTriplet {
    /// 2-bit `cc_type` (`0` = 608-F1, `1` = 608-F2/XDS, `2` = 708-data, `3` = 708-start).
    pub cc_type: u8,
    pub data1: u8,
    pub data2: u8,
}

/// Decoded `DTG1` Active Format Description payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AfdPayload {
    pub active_format_flag: bool,
    pub active_format: Option<u8>,
    pub raw: Vec<u8>,
}

/// Parses a canonical `DTG1` Active Format Description payload (5 or 6 bytes),
/// ignoring any trailing MPEG-2 zero-byte stuffing before the next start code.
pub fn parse_dtg1_afd(buf: &[u8]) -> Option<AfdPayload> {
    if !buf.starts_with(b"DTG1") || buf.len() < 5 {
        return None;
    }
    let active_format_flag = (buf[4] & 0x40) != 0;
    let active_format = if active_format_flag && buf.len() >= 6 {
        Some(buf[5] & 0x0F)
    } else {
        None
    };
    let raw_len = if active_format_flag && buf.len() >= 6 {
        6
    } else {
        5
    };
    Some(AfdPayload {
        active_format_flag,
        active_format,
        raw: buf[..raw_len].to_vec(),
    })
}

/// Display-ordered metadata flushed for one MPEG-2 video picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderedPicture {
    pub temporal_reference: u16,
    pub picture_coding_type: u8,
    pub pts_90khz: Option<u64>,
    pub byte_offset: u64,
    pub cc_triplets: Vec<CcTriplet>,
    pub afd: Option<AfdPayload>,
}

#[derive(Debug, Clone)]
struct PendingPicture {
    temporal_reference: u16,
    picture_coding_type: u8,
    pts_90khz: Option<u64>,
    byte_offset: u64,
    cc_triplets: Vec<CcTriplet>,
    afd: Option<AfdPayload>,
}

impl PendingPicture {
    fn into_ordered(self) -> Option<OrderedPicture> {
        if self.cc_triplets.is_empty() && self.afd.is_none() {
            return None;
        }
        Some(OrderedPicture {
            temporal_reference: self.temporal_reference,
            picture_coding_type: self.picture_coding_type,
            pts_90khz: self.pts_90khz,
            byte_offset: self.byte_offset,
            cc_triplets: self.cc_triplets,
            afd: self.afd,
        })
    }
}

/// State machine scanning MPEG-2 start codes and reordering pictures per reference-anchor interval.
#[derive(Debug, Default)]
pub struct Mpeg2VideoScanner {
    /// Tail bytes from previous chunk (at most 3 bytes) to catch split `00 00 01 xx` start codes.
    carry: Vec<u8>,
    /// Reusable working buffer avoiding per-packet heap allocations.
    scratch: Vec<u8>,
    /// Currently accumulating non-slice start-code body (Picture header `0x00` or User Data `0xB2`).
    active_code: Option<u8>,
    active_buf: Vec<u8>,
    /// Active picture receiving `0xB2` user-data attachments.
    cur_pic: Option<PendingPicture>,
    /// Sequence- or GOP-level `DTG1` AFD seen before the next `0x00` Picture Start.
    pending_header_afd: Option<AfdPayload>,
    /// Held future reference anchor (1 frame picture, or up to 2 complementary field pictures
    /// sharing `temporal_reference`), awaiting intervening B-pictures before display.
    pending_anchor: Vec<PendingPicture>,
    /// Unconsumed PES PTS for the next `0x00` Picture Start (consumed once per picture).
    pending_pts: Option<u64>,
    last_byte_offset: u64,
}

impl Mpeg2VideoScanner {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds raw MPEG-2 video PES payload bytes, appending display-ordered pictures to `out`.
    pub fn push(
        &mut self,
        payload: &[u8],
        pts_90khz: Option<u64>,
        byte_offset: u64,
        out: &mut Vec<OrderedPicture>,
    ) {
        if pts_90khz.is_some() {
            self.pending_pts = pts_90khz;
        }
        self.last_byte_offset = byte_offset;

        let mut combined = std::mem::take(&mut self.scratch);
        combined.clear();
        combined.extend_from_slice(&self.carry);
        combined.extend_from_slice(payload);
        self.carry.clear();

        let mut i = 0;
        let n = combined.len();

        while i < n {
            // Find next `00 00 01` start-code prefix.
            let mut found = None;
            let mut j = i;
            while j + 3 < n {
                if combined[j] == 0x00 && combined[j + 1] == 0x00 && combined[j + 2] == 0x01 {
                    found = Some(j);
                    break;
                }
                j += 1;
            }

            match found {
                Some(pos) => {
                    if self.active_code.is_some() && pos > i {
                        let remaining = 2048usize.saturating_sub(self.active_buf.len());
                        let take = (pos - i).min(remaining);
                        self.active_buf.extend_from_slice(&combined[i..i + take]);
                    }
                    self.finish_active_code(out);
                    let code = combined[pos + 3];
                    match code {
                        // Video slices (0x01..=0xAF): discard immediately, never buffer pixels!
                        0x01..=0xAF => {
                            self.active_code = None;
                            self.active_buf.clear();
                        }
                        // Sequence Header (0xB3) or GOP Header (0xB8): flush trailing reference anchor.
                        0xB3 | 0xB8 => {
                            self.flush_anchor(out);
                            self.active_code = None;
                            self.active_buf.clear();
                        }
                        // Picture Start (0x00) and User Data (0xB2): capture header bytes only.
                        0x00 | 0xB2 => {
                            self.active_code = Some(code);
                            self.active_buf.clear();
                        }
                        _ => {
                            self.active_code = None;
                            self.active_buf.clear();
                        }
                    }
                    i = pos + 4;
                }
                None => {
                    // Keep last 3 bytes in carry so a start code split across PES/TS packets is never missed.
                    let safe_end = n.saturating_sub(3);
                    if self.active_code.is_some() && safe_end > i {
                        let remaining = 2048usize.saturating_sub(self.active_buf.len());
                        let take = (safe_end - i).min(remaining);
                        self.active_buf.extend_from_slice(&combined[i..i + take]);
                    }
                    self.carry.extend_from_slice(&combined[safe_end.max(i)..]);
                    break;
                }
            }
        }

        self.scratch = combined;
    }

    /// Flushes any remaining buffered picture and held reference anchor at EOF.
    pub fn flush_eof(&mut self, out: &mut Vec<OrderedPicture>) {
        if self.active_code.is_some() && !self.carry.is_empty() {
            let remaining = 2048usize.saturating_sub(self.active_buf.len());
            let take = self.carry.len().min(remaining);
            self.active_buf.extend_from_slice(&self.carry[..take]);
        }
        self.carry.clear();
        self.finish_active_code(out);
        self.flush_anchor(out);
    }

    /// Resets in-flight buffers after a transport discontinuity.
    pub fn reset_on_discontinuity(&mut self) {
        self.carry.clear();
        self.active_code = None;
        self.active_buf.clear();
        self.cur_pic = None;
        self.pending_header_afd = None;
        self.pending_anchor.clear();
        self.pending_pts = None;
    }

    fn commit_cur_pic(&mut self, out: &mut Vec<OrderedPicture>) {
        let Some(pic) = self.cur_pic.take() else {
            return;
        };
        if pic.picture_coding_type == 3 {
            // B-pictures display immediately between the previously flushed anchor and the
            // currently held future reference anchor.
            if let Some(ordered) = pic.into_ordered() {
                out.push(ordered);
            }
        } else {
            // Reference picture (I=1, P=2, or rare D=4):
            // Keep complementary fields with identical temporal_reference paired (at most 2);
            // flush the prior reference anchor as soon as a new distinct reference arrives.
            let same_frame_field = self
                .pending_anchor
                .first()
                .is_some_and(|a| a.temporal_reference == pic.temporal_reference)
                && self.pending_anchor.len() < 2;
            if !same_frame_field {
                for a in self.pending_anchor.drain(..) {
                    if let Some(ordered) = a.into_ordered() {
                        out.push(ordered);
                    }
                }
            }
            self.pending_anchor.push(pic);
        }
    }

    fn flush_anchor(&mut self, out: &mut Vec<OrderedPicture>) {
        self.commit_cur_pic(out);
        for a in self.pending_anchor.drain(..) {
            if let Some(ordered) = a.into_ordered() {
                out.push(ordered);
            }
        }
    }

    fn finish_active_code(&mut self, out: &mut Vec<OrderedPicture>) {
        let Some(code) = self.active_code.take() else {
            return;
        };
        let buf = std::mem::take(&mut self.active_buf);

        match code {
            0x00 if buf.len() >= 2 => {
                self.commit_cur_pic(out);
                let temporal_reference = (u16::from(buf[0]) << 2) | u16::from(buf[1] >> 6);
                let picture_coding_type = (buf[1] >> 3) & 0x07;

                self.cur_pic = Some(PendingPicture {
                    temporal_reference,
                    picture_coding_type,
                    pts_90khz: self.pending_pts.take(),
                    byte_offset: self.last_byte_offset,
                    cc_triplets: Vec::new(),
                    afd: self.pending_header_afd.take(),
                });
            }
            0xB2 if buf.len() >= 5 => {
                if let Some(afd) = parse_dtg1_afd(&buf) {
                    if let Some(pic) = self.cur_pic.as_mut() {
                        pic.afd = Some(afd);
                    } else {
                        // Sequence- or GOP-level DTG1 user data before the first Picture Start
                        // applies to the upcoming picture.
                        self.pending_header_afd = Some(afd);
                    }
                } else if buf.starts_with(b"GA94\x03") && buf.len() >= 7 {
                    if let Some(pic) = self.cur_pic.as_mut() {
                        let process_cc_data = (buf[5] & 0x40) != 0;
                        let cc_count = (buf[5] & 0x1F) as usize;
                        if process_cc_data {
                            let mut off = 7;
                            for _ in 0..cc_count {
                                if off + 3 > buf.len() {
                                    break;
                                }
                                let marker = buf[off];
                                if (marker & 0x04) != 0 {
                                    pic.cc_triplets.push(CcTriplet {
                                        cc_type: marker & 0x03,
                                        data1: buf[off + 1],
                                        data2: buf[off + 2],
                                    });
                                }
                                off += 3;
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pic_with_cc(temp_ref: u16, coding_type: u8, c1: u8, c2: u8) -> Vec<u8> {
        let b0 = (temp_ref >> 2) as u8;
        let b1 = (((temp_ref & 0x03) as u8) << 6) | ((coding_type & 0x07) << 3);
        vec![
            0x00, 0x00, 0x01, 0x00, b0, b1, 0x00, 0x00, // Picture Start
            0x00, 0x00, 0x01, 0xB2, b'G', b'A', b'9', b'4', 0x03, 0xC1, 0xFF, 0xFC, c1, c2, // GA94
            0x00, 0x00, 0x01, 0x01, 0xAA, 0xBB, 0xCC, // Slice pixels (must be discarded)
        ]
    }

    #[test]
    fn reorders_closed_and_open_gops_into_display_order() {
        let mut stream = Vec::new();
        // Closed GOP: I(0), P(3), B(1), B(2)
        stream.extend_from_slice(&[0x00, 0x00, 0x01, 0xB8, 0x00, 0x08, 0x00, 0x00]);
        stream.extend_from_slice(&pic_with_cc(0, 1, b'A', b'B')); // I(0)
        stream.extend_from_slice(&pic_with_cc(3, 2, b'G', b'H')); // P(3)
        stream.extend_from_slice(&pic_with_cc(1, 3, b'C', b'D')); // B(1)
        stream.extend_from_slice(&pic_with_cc(2, 3, b'E', b'F')); // B(2)
        // Open GOP (standard ATSC 1.0!): I(2) arrives BEFORE B(0) and B(1)!
        stream.extend_from_slice(&[0x00, 0x00, 0x01, 0xB8, 0x00, 0x08, 0x00, 0x00]);
        stream.extend_from_slice(&pic_with_cc(2, 1, b'M', b'N')); // I(2)
        stream.extend_from_slice(&pic_with_cc(0, 3, b'I', b'J')); // B(0)
        stream.extend_from_slice(&pic_with_cc(1, 3, b'K', b'L')); // B(1)
        stream.extend_from_slice(&pic_with_cc(5, 2, b'S', b'T')); // P(5)
        stream.extend_from_slice(&pic_with_cc(3, 3, b'O', b'P')); // B(3)
        stream.extend_from_slice(&pic_with_cc(4, 3, b'Q', b'R')); // B(4)

        let mut scanner = Mpeg2VideoScanner::new();
        let mut out = Vec::new();
        // Feed in awkward 7-byte chunks to verify split start-code handling.
        for (idx, chunk) in stream.chunks(7).enumerate() {
            scanner.push(chunk, Some(idx as u64 * 3003), idx as u64 * 7, &mut out);
        }
        scanner.flush_eof(&mut out);

        let decoded: String = out
            .iter()
            .flat_map(|p| p.cc_triplets.iter())
            .flat_map(|t| [char::from(t.data1), char::from(t.data2)])
            .collect();
        assert_eq!(decoded, "ABCDEFGHIJKLMNOPQRST");
    }

    #[test]
    fn reorders_field_coded_1080i_with_paired_anchor_fields() {
        let mut stream = Vec::new();
        stream.extend_from_slice(&[0x00, 0x00, 0x01, 0xB8, 0x00, 0x08, 0x00, 0x00]);
        // Field-coded Open GOP: I(2)+P(2), B(0)f1+f2, B(1)f1+f2, P(5)f1+f2, B(3)f1+f2
        stream.extend_from_slice(&pic_with_cc(2, 1, b'E', b'F'));
        stream.extend_from_slice(&pic_with_cc(2, 2, b'G', b'H'));
        stream.extend_from_slice(&pic_with_cc(0, 3, b'A', b'B'));
        stream.extend_from_slice(&pic_with_cc(1, 3, b'C', b'D'));
        stream.extend_from_slice(&pic_with_cc(5, 2, b'K', b'L'));
        stream.extend_from_slice(&pic_with_cc(5, 2, b'M', b'N'));
        stream.extend_from_slice(&pic_with_cc(3, 3, b'I', b'J'));

        let mut scanner = Mpeg2VideoScanner::new();
        let mut out = Vec::new();
        scanner.push(&stream, None, 0, &mut out);
        scanner.flush_eof(&mut out);

        let decoded: String = out
            .iter()
            .flat_map(|p| p.cc_triplets.iter())
            .flat_map(|t| [char::from(t.data1), char::from(t.data2)])
            .collect();
        assert_eq!(decoded, "ABCDEFGHIJKLMN");
    }

    #[test]
    fn dtg1_afd_retains_sequence_and_gop_level_headers_and_ignores_stuffing() {
        let mut stream = Vec::new();
        // Sequence header (0xB3) followed immediately by Sequence-level DTG1 (before Picture 0!)
        stream.extend_from_slice(&[
            0x00, 0x00, 0x01, 0xB3, 0x50, 0x02, 0xD0, 0x34,
            0x00, 0x00, 0x01, 0xB2, b'D', b'T', b'G', b'1', 0x41, 0xF8, 0x00, 0x00, // AFD=8
            0x00, 0x00, 0x01, 0xB8, 0x00, 0x08, 0x00, 0x00,
            0x00, 0x00, 0x01, 0x00, 0x00, 0x08, 0x00, 0x00, // Picture 0 inherits sequence DTG1
        ]);
        // Picture 1 with picture-level DTG1 + 3 stuffing zeros
        stream.extend_from_slice(&[
            0x00, 0x00, 0x01, 0x00, 0x00, 0x48, 0x00, 0x00,
            0x00, 0x00, 0x01, 0xB2, b'D', b'T', b'G', b'1', 0x41, 0xFA, 0x00, 0x00, 0x00, // AFD=10
        ]);

        let mut scanner = Mpeg2VideoScanner::new();
        let mut out = Vec::new();
        scanner.push(&stream, None, 0, &mut out);
        scanner.flush_eof(&mut out);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].afd.as_ref().unwrap().active_format, Some(8));
        assert_eq!(out[0].afd.as_ref().unwrap().raw.len(), 6);
        assert_eq!(out[1].afd.as_ref().unwrap().active_format, Some(10));
        assert_eq!(out[1].afd.as_ref().unwrap().raw.len(), 6);
    }

    #[test]
    fn reorders_unbounded_long_gop_and_10bit_wrap_with_streaming_latency() {
        let mut stream = Vec::new();
        stream.extend_from_slice(&[0x00, 0x00, 0x01, 0xB8, 0x00, 0x08, 0x00, 0x00]);
        // 300-picture GOP crossing 10-bit temporal_reference wrap (1021..1023 -> 0..296)
        stream.extend_from_slice(&pic_with_cc(1023, 1, b'0', b'2'));
        stream.extend_from_slice(&pic_with_cc(1021, 3, b'0', b'0'));
        stream.extend_from_slice(&pic_with_cc(1022, 3, b'0', b'1'));
        for step in 0u16..99 {
            let base = (step * 3) & 0x3FF;
            let p_ref = (base + 2) & 0x3FF;
            stream.extend_from_slice(&pic_with_cc(p_ref, 2, b'P', b'0'));
            stream.extend_from_slice(&pic_with_cc(base, 3, b'B', b'0'));
            stream.extend_from_slice(&pic_with_cc((base + 1) & 0x3FF, 3, b'B', b'1'));
        }

        let mut scanner = Mpeg2VideoScanner::new();
        let mut out = Vec::new();
        scanner.push(&stream, None, 0, &mut out);
        // Almost all 300 pictures should ALREADY be emitted before flush_eof() (streaming!)
        assert!(out.len() >= 295);
        scanner.flush_eof(&mut out);
        assert_eq!(out.len(), 300);
        assert_eq!(out[0].temporal_reference, 1021);
        assert_eq!(out[1].temporal_reference, 1022);
        assert_eq!(out[2].temporal_reference, 1023);
        assert_eq!(out[3].temporal_reference, 0);
        assert_eq!(out[4].temporal_reference, 1);
        assert_eq!(out[5].temporal_reference, 2);
    }
}
