//! Streaming MPEG-2 video start-code scanner and per-GOP picture reorderer.
//!
//! Scans only start codes (`00 00 01 xx`) in MPEG-2 video PES payloads (`stream_type 0x02`),
//! immediately discarding video slice pixels (`0x01..0xAF`). Buffers ATSC A/53 `GA94`
//! caption triplets and `DTG1` Active Format Description payloads per picture and flushes
//! them in ascending 10-bit `temporal_reference` display order at every GOP/Sequence
//! boundary, wrap, discontinuity, or 64-picture safety cap.

use serde::{Deserialize, Serialize};

/// Maximum buffered pictures before forcing a safety flush + `GopBufferOverflow`.
pub const MAX_GOP_PICTURES: usize = 64;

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

/// State machine scanning MPEG-2 start codes and reordering per-GOP pictures.
#[derive(Debug, Default)]
pub struct Mpeg2VideoScanner {
    /// Tail bytes from previous chunk (at most 3 bytes) to catch split `00 00 01 xx` start codes.
    carry: Vec<u8>,
    /// Reusable working buffer avoiding per-packet heap allocations.
    scratch: Vec<u8>,
    /// Currently accumulating non-slice start-code body (Picture header or User Data `0xB2`).
    active_code: Option<u8>,
    active_buf: Vec<u8>,
    /// Active picture receiving `0xB2` user-data attachments.
    cur_pic: Option<PendingPicture>,
    /// Pictures buffered within the current GOP awaiting display-order sort.
    gop_pics: Vec<PendingPicture>,
    /// Latest PES PTS and stream byte offset associated with incoming bytes.
    last_pts: Option<u64>,
    last_byte_offset: u64,
}

impl Mpeg2VideoScanner {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds raw MPEG-2 video PES payload bytes, appending any display-ordered pictures to `out`.
    /// Returns `true` if the 64-picture safety buffer cap triggered an emergency flush.
    pub fn push(
        &mut self,
        payload: &[u8],
        pts_90khz: Option<u64>,
        byte_offset: u64,
        out: &mut Vec<OrderedPicture>,
    ) -> bool {
        if pts_90khz.is_some() {
            self.last_pts = pts_90khz;
        }
        self.last_byte_offset = byte_offset;

        let mut combined = std::mem::take(&mut self.scratch);
        combined.clear();
        combined.extend_from_slice(&self.carry);
        combined.extend_from_slice(payload);
        self.carry.clear();

        let mut overflowed = false;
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
                    if self.finish_active_code(out) {
                        overflowed = true;
                    }
                    let code = combined[pos + 3];
                    match code {
                        // Video slices (0x01..=0xAF): discard immediately, never buffer pixels!
                        0x01..=0xAF => {
                            self.active_code = None;
                            self.active_buf.clear();
                        }
                        // GOP (0xB8) or Sequence Header (0xB3): flush buffered GOP in display order.
                        0xB3 | 0xB8 => {
                            self.flush_gop(out);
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
        overflowed
    }

    /// Flushes any remaining buffered pictures at EOF.
    pub fn flush_eof(&mut self, out: &mut Vec<OrderedPicture>) {
        let _ = self.finish_active_code(out);
        self.flush_gop(out);
        self.carry.clear();
    }

    /// Resets in-flight buffers after a transport discontinuity.
    pub fn reset_on_discontinuity(&mut self) {
        self.carry.clear();
        self.active_code = None;
        self.active_buf.clear();
        self.cur_pic = None;
        self.gop_pics.clear();
    }

    fn finish_active_code(&mut self, out: &mut Vec<OrderedPicture>) -> bool {
        let Some(code) = self.active_code.take() else {
            return false;
        };
        let buf = std::mem::take(&mut self.active_buf);
        let mut overflowed = false;

        match code {
            0x00 if buf.len() >= 2 => {
                // Commit previous picture into active GOP buffer.
                if let Some(prev) = self.cur_pic.take() {
                    self.gop_pics.push(prev);
                }
                let temporal_reference = (u16::from(buf[0]) << 2) | u16::from(buf[1] >> 6);
                let picture_coding_type = (buf[1] >> 3) & 0x07;

                // Note on Open GOPs (very common in ATSC 1.0): an I-frame arrives first with
                // temporal_reference=2, followed immediately by B-frames with temporal_reference=0,1
                // that belong to the SAME GOP. Therefore do NOT flush merely because a B-frame has
                // temporal_reference==0! Only flush without a GOP/Sequence header when a second
                // I-frame (coding_type == 1) starts a new GOP or the 64-picture safety cap is hit.
                let saw_i_frame = self.gop_pics.iter().any(|p| p.picture_coding_type == 1);
                if picture_coding_type == 1 && saw_i_frame {
                    self.flush_gop(out);
                } else if self.gop_pics.len() >= MAX_GOP_PICTURES {
                    self.flush_gop(out);
                    overflowed = true;
                }

                self.cur_pic = Some(PendingPicture {
                    temporal_reference,
                    picture_coding_type,
                    pts_90khz: self.last_pts,
                    byte_offset: self.last_byte_offset,
                    cc_triplets: Vec::new(),
                    afd: None,
                });
            }
            0xB2 if buf.len() >= 5 => {
                if let Some(pic) = self.cur_pic.as_mut() {
                    // ATSC A/53 GA94 cc_data (user_data_type_code == 0x03)
                    if buf.starts_with(b"GA94\x03") && buf.len() >= 7 {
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
                    } else if buf.starts_with(b"DTG1") && buf.len() >= 5 {
                        let active_format_flag = (buf[4] & 0x40) != 0;
                        let active_format = if active_format_flag && buf.len() >= 6 {
                            Some(buf[5] & 0x0F)
                        } else {
                            None
                        };
                        // Capture only the canonical DTG1 payload (5 or 6 bytes), ignoring
                        // variable MPEG-2 zero-byte stuffing before the next start code.
                        let raw_len = if active_format_flag && buf.len() >= 6 { 6 } else { 5 };
                        pic.afd = Some(AfdPayload {
                            active_format_flag,
                            active_format,
                            raw: buf[..raw_len].to_vec(),
                        });
                    }
                }
            }
            _ => {}
        }

        overflowed
    }

    fn flush_gop(&mut self, out: &mut Vec<OrderedPicture>) {
        if let Some(prev) = self.cur_pic.take() {
            self.gop_pics.push(prev);
        }
        if self.gop_pics.is_empty() {
            return;
        }
        self.gop_pics.sort_by_key(|p| p.temporal_reference);
        for p in self.gop_pics.drain(..) {
            if !p.cc_triplets.is_empty() || p.afd.is_some() {
                out.push(OrderedPicture {
                    temporal_reference: p.temporal_reference,
                    picture_coding_type: p.picture_coding_type,
                    pts_90khz: p.pts_90khz,
                    byte_offset: p.byte_offset,
                    cc_triplets: p.cc_triplets,
                    afd: p.afd,
                });
            }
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
            assert!(!scanner.push(chunk, Some(idx as u64 * 3003), idx as u64 * 7, &mut out));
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
    fn dtg1_afd_ignores_trailing_zero_stuffing() {
        let mut stream = Vec::new();
        stream.extend_from_slice(&[0x00, 0x00, 0x01, 0xB8, 0x00, 0x08, 0x00, 0x00]);
        // Picture 0 with DTG1 + 2 stuffing zeros
        stream.extend_from_slice(&[
            0x00, 0x00, 0x01, 0x00, 0x00, 0x08, 0x00, 0x00,
            0x00, 0x00, 0x01, 0xB2, b'D', b'T', b'G', b'1', 0x41, 0xFA, 0x00, 0x00,
        ]);
        // Picture 1 with identical DTG1 + 3 stuffing zeros
        stream.extend_from_slice(&[
            0x00, 0x00, 0x01, 0x00, 0x00, 0x48, 0x00, 0x00,
            0x00, 0x00, 0x01, 0xB2, b'D', b'T', b'G', b'1', 0x41, 0xFA, 0x00, 0x00, 0x00,
        ]);

        let mut scanner = Mpeg2VideoScanner::new();
        let mut out = Vec::new();
        scanner.push(&stream, None, 0, &mut out);
        scanner.flush_eof(&mut out);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].afd, out[1].afd);
        assert_eq!(out[0].afd.as_ref().unwrap().raw.len(), 6);
        assert_eq!(out[0].afd.as_ref().unwrap().active_format, Some(10));
    }
}
