//! EIA-608 (Field 1 CC1 + Field 2 XDS) and CEA-708 DTVCC decoders.

use serde::{Deserialize, Serialize};

/// EIA-608 Field 1 data channel (`CC1` = `0x10..=0x17`, `CC2` = `0x18..=0x1F`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cea608Channel {
    #[default]
    Cc1,
    Cc2,
}

impl Cea608Channel {
    fn index(self) -> usize {
        match self {
            Self::Cc1 => 0,
            Self::Cc2 => 1,
        }
    }
}

/// EIA-608 caption presentation mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cea608Mode {
    PopOn,
    RollUp(u8),
    PaintOn,
}

/// Decoded EIA-608 Preamble Address Code (`row` 1..=15, optional 4-col `indent` 0..=28).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cea608Pac {
    #[serde(default)]
    pub channel: Cea608Channel,
    pub row: u8,
    pub indent: Option<u8>,
    pub underline: bool,
}

/// Individual decoded EIA-608 Field 1 operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Cea608Op {
    Mode {
        #[serde(default)]
        channel: Cea608Channel,
        mode: Cea608Mode,
    },
    Pac(Cea608Pac),
    TabOffset {
        #[serde(default)]
        channel: Cea608Channel,
        cols: u8,
    },
    EraseDisplayedMemory {
        #[serde(default)]
        channel: Cea608Channel,
    },
    EraseNonDisplayedMemory {
        #[serde(default)]
        channel: Cea608Channel,
    },
    EndOfCaption {
        #[serde(default)]
        channel: Cea608Channel,
    },
    CarriageReturn {
        #[serde(default)]
        channel: Cea608Channel,
    },
    Backspace {
        #[serde(default)]
        channel: Cea608Channel,
    },
    Text {
        #[serde(default)]
        channel: Cea608Channel,
        text: String,
    },
}

/// Display-ordered EIA-608 Field 1 event for one picture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cea608Frame {
    pub ops: Vec<Cea608Op>,
    pub text: String,
    pub raw_pairs: Vec<[u8; 2]>,
}

/// Decoded XDS payload for well-known classes (always paired with raw bytes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum XdsDecoded {
    UsTvRating {
        rating: String,
        suggestive_dialogue: bool,
        coarse_language: bool,
        sexual_content: bool,
        violence: bool,
    },
    MpaaRating {
        rating: String,
    },
    ProgramName {
        name: String,
    },
    NetworkName {
        name: String,
    },
    CallLetters {
        call_sign: String,
    },
    Raw,
}

/// Finalized EIA-608 Field 2 XDS packet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct XdsPacket {
    pub class: u8,
    pub packet_type: u8,
    pub checksum_valid: bool,
    pub decoded: XdsDecoded,
    pub raw: Vec<u8>,
}

/// Decoded CEA-708 `DefineWindow` (`0x98..=0x9F`) geometry command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cea708WindowDef {
    pub window_id: u8,
    pub visible: bool,
    pub relative_positioning: bool,
    pub anchor_vertical: u8,
    pub anchor_horizontal: u8,
    pub anchor_id: u8,
    pub row_count: u8,
    pub col_count: u8,
    pub window_style: u8,
    pub pen_style: u8,
}

/// Decoded CEA-708 service-block command subset (paired with complete raw service bytes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Cea708Command {
    DefineWindow(Cea708WindowDef),
    SetCurrentWindow { window_id: u8 },
    ClearWindows { mask: u8 },
    DisplayWindows { mask: u8 },
    HideWindows { mask: u8 },
    DeleteWindows { mask: u8 },
    Reset,
    Text { text: String },
}

/// One CEA-708 service block extracted from a DTVCC packet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cea708ServiceBlock {
    pub service_number: u8,
    pub commands: Vec<Cea708Command>,
    pub raw: Vec<u8>,
}

/// Complete reassembled CEA-708 DTVCC packet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cea708Packet {
    pub sequence_number: u8,
    pub services: Vec<Cea708ServiceBlock>,
    pub raw: Vec<u8>,
}

/// Stateful EIA-608 Field 1 decoder (separates CC1 vs. CC2, deduplicates per-channel
/// error-resilience repeats, and resets duplicate tracking on null padding pairs).
#[derive(Debug, Default)]
pub struct Cea608Decoder {
    active_channel: Cea608Channel,
    last_ctrl: [Option<(u8, u8)>; 2],
}

impl Cea608Decoder {
    pub fn reset(&mut self) {
        self.active_channel = Cea608Channel::Cc1;
        self.last_ctrl = [None, None];
    }

    pub fn decode_picture(&mut self, pairs: &[(u8, u8)]) -> Option<Cea608Frame> {
        let mut ops = Vec::new();
        let mut raw_pairs = Vec::new();
        let mut text_all = String::new();
        let mut cur_text = String::new();
        let mut cur_text_channel = self.active_channel;

        let flush_text = |cur: &mut String,
                          ch: Cea608Channel,
                          ops: &mut Vec<Cea608Op>,
                          all: &mut String| {
            if !cur.is_empty() {
                if ch == Cea608Channel::Cc1 {
                    all.push_str(cur);
                }
                ops.push(Cea608Op::Text {
                    channel: ch,
                    text: std::mem::take(cur),
                });
            }
        };

        for &(raw1, raw2) in pairs {
            let b1 = raw1 & 0x7F;
            let b2 = raw2 & 0x7F;
            if b1 == 0 && b2 == 0 {
                // EIA-608 null padding ends consecutive control-code error-resilience runs.
                self.last_ctrl = [None, None];
                continue;
            }
            if b1 < 0x20 {
                // CEA-608 rule: NEVER emit b2 as printable text when b1 < 0x20.
                // Determine Field 1 channel (CC1: 0x10..=0x17, CC2: 0x18..=0x1F) and
                // deduplicate consecutive repeats independently per channel.
                let channel = if b1 >= 0x18 {
                    Cea608Channel::Cc2
                } else {
                    Cea608Channel::Cc1
                };
                self.active_channel = channel;

                let slot = &mut self.last_ctrl[channel.index()];
                if *slot == Some((b1, b2)) {
                    continue;
                }
                *slot = Some((b1, b2));
                raw_pairs.push([b1, b2]);

                // Preamble Address Codes (Channel 1: 0x10..=0x17, Channel 2: 0x18..=0x1F; b2 >= 0x40)
                if (0x10..=0x1F).contains(&b1) && b2 >= 0x40 {
                    if let Some(pac) = decode_pac(b1, b2) {
                        flush_text(&mut cur_text, cur_text_channel, &mut ops, &mut text_all);
                        if channel == Cea608Channel::Cc1
                            && !text_all.is_empty()
                            && !text_all.ends_with(' ')
                        {
                            text_all.push(' ');
                        }
                        ops.push(Cea608Op::Pac(pac));
                    }
                    continue;
                }

                // Miscellaneous control codes (0x14 for CC1, 0x1C for CC2)
                if b1 == 0x14 || b1 == 0x1C {
                    flush_text(&mut cur_text, cur_text_channel, &mut ops, &mut text_all);
                    match b2 {
                        0x20 => ops.push(Cea608Op::Mode {
                            channel,
                            mode: Cea608Mode::PopOn,
                        }),
                        0x21 => ops.push(Cea608Op::Backspace { channel }),
                        0x25 => ops.push(Cea608Op::Mode {
                            channel,
                            mode: Cea608Mode::RollUp(2),
                        }),
                        0x26 => ops.push(Cea608Op::Mode {
                            channel,
                            mode: Cea608Mode::RollUp(3),
                        }),
                        0x27 => ops.push(Cea608Op::Mode {
                            channel,
                            mode: Cea608Mode::RollUp(4),
                        }),
                        0x29 => ops.push(Cea608Op::Mode {
                            channel,
                            mode: Cea608Mode::PaintOn,
                        }),
                        0x2C => ops.push(Cea608Op::EraseDisplayedMemory { channel }),
                        0x2D => {
                            if channel == Cea608Channel::Cc1
                                && !text_all.is_empty()
                                && !text_all.ends_with(' ')
                            {
                                text_all.push(' ');
                            }
                            ops.push(Cea608Op::CarriageReturn { channel });
                        }
                        0x2E => ops.push(Cea608Op::EraseNonDisplayedMemory { channel }),
                        0x2F => {
                            if channel == Cea608Channel::Cc1
                                && !text_all.is_empty()
                                && !text_all.ends_with(' ')
                            {
                                text_all.push(' ');
                            }
                            ops.push(Cea608Op::EndOfCaption { channel });
                        }
                        _ => {}
                    }
                    continue;
                }

                // Tab Offsets (0x17 for CC1, 0x1F for CC2; b2 in 0x21..=0x23)
                if (b1 == 0x17 || b1 == 0x1F) && (0x21..=0x23).contains(&b2) {
                    flush_text(&mut cur_text, cur_text_channel, &mut ops, &mut text_all);
                    ops.push(Cea608Op::TabOffset {
                        channel,
                        cols: b2 - 0x20,
                    });
                }
                continue;
            }

            // Printable ASCII pair belongs to active_channel
            let ch = self.active_channel;
            if !cur_text.is_empty() && cur_text_channel != ch {
                flush_text(&mut cur_text, cur_text_channel, &mut ops, &mut text_all);
            }
            cur_text_channel = ch;
            self.last_ctrl[ch.index()] = None;
            raw_pairs.push([b1, b2]);
            if (0x20..=0x7E).contains(&b1) {
                cur_text.push(char::from(b1));
            }
            if (0x20..=0x7E).contains(&b2) {
                cur_text.push(char::from(b2));
            }
        }

        flush_text(&mut cur_text, cur_text_channel, &mut ops, &mut text_all);
        if ops.is_empty() && raw_pairs.is_empty() {
            None
        } else {
            Some(Cea608Frame {
                ops,
                text: text_all.trim().to_string(),
                raw_pairs,
            })
        }
    }
}

fn decode_pac(b1: u8, b2: u8) -> Option<Cea608Pac> {
    let channel = if b1 >= 0x18 {
        Cea608Channel::Cc2
    } else {
        Cea608Channel::Cc1
    };
    let base = if b1 >= 0x18 { b1 - 8 } else { b1 };
    let hi = b2 >= 0x60;
    let row = match (base, hi) {
        (0x11, false) => 1,
        (0x11, true) => 2,
        (0x12, false) => 3,
        (0x12, true) => 4,
        (0x15, false) => 5,
        (0x15, true) => 6,
        (0x16, false) => 7,
        (0x16, true) => 8,
        (0x17, false) => 9,
        (0x17, true) => 10,
        (0x10, false) => 11,
        (0x13, false) => 12,
        (0x13, true) => 13,
        (0x14, false) => 14,
        (0x14, true) => 15,
        _ => return None,
    };
    let indent = if (b2 & 0x10) != 0 {
        Some(((b2 >> 1) & 0x07) * 4)
    } else {
        None
    };
    Some(Cea608Pac {
        channel,
        row,
        indent,
        underline: (b2 & 0x01) != 0,
    })
}

/// Stateful EIA-608 Field 2 XDS decoder supporting start/continue/end and 7-bit checksums.
#[derive(Debug, Default)]
pub struct XdsDecoder {
    active_key: Option<(u8, u8)>,
    in_flight: Vec<((u8, u8), Vec<u8>)>,
}

impl XdsDecoder {
    pub fn reset(&mut self) {
        self.active_key = None;
        self.in_flight.clear();
    }

    pub fn push_pair(&mut self, raw1: u8, raw2: u8) -> Option<XdsPacket> {
        let b1 = raw1 & 0x7F;
        let b2 = raw2 & 0x7F;
        if b1 == 0 && b2 == 0 {
            return None;
        }

        // Non-XDS Field 2 caption control code interrupts active XDS cleanly (can resume on even class).
        if (0x10..=0x1F).contains(&b1) {
            self.active_key = None;
            return None;
        }

        // XDS Start (odd 0x01..=0x0D) or Continue (even 0x02..=0x0E)
        if (0x01..=0x0E).contains(&b1) {
            let is_start = (b1 & 0x01) != 0;
            let base_class = if is_start { b1 } else { b1 - 1 };
            let key = (base_class, b2);
            if is_start {
                self.in_flight.retain(|(k, _)| *k != key);
                if self.in_flight.len() >= 16 {
                    self.in_flight.remove(0);
                }
                self.in_flight.push((key, Vec::new()));
                self.active_key = Some(key);
            } else if self.in_flight.iter().any(|(k, _)| *k == key) {
                self.active_key = Some(key);
            } else {
                self.active_key = None;
            }
            return None;
        }

        // XDS End (0x0F, checksum = b2)
        if b1 == 0x0F {
            let key = self.active_key.take()?;
            let pos = self.in_flight.iter().position(|(k, _)| *k == key)?;
            let ((class, packet_type), payload) = self.in_flight.remove(pos);

            let mut sum: u32 = u32::from(class) + u32::from(packet_type) + 0x0F + u32::from(b2);
            for &b in &payload {
                sum += u32::from(b);
            }
            let checksum_valid = (sum & 0x7F) == 0;
            let decoded = decode_xds_payload(class, packet_type, &payload);
            return Some(XdsPacket {
                class,
                packet_type,
                checksum_valid,
                decoded,
                raw: payload,
            });
        }

        // Informational bytes (0x20..=0x7F)
        if b1 >= 0x20 {
            if let Some(key) = self.active_key {
                if let Some((_, buf)) = self.in_flight.iter_mut().find(|(k, _)| *k == key) {
                    if buf.len() < 64 {
                        buf.push(b1);
                        if b2 != 0 && buf.len() < 64 {
                            buf.push(b2);
                        }
                    }
                }
            }
        }
        None
    }
}

pub fn decode_xds_payload(class: u8, packet_type: u8, payload: &[u8]) -> XdsDecoded {
    match (class, packet_type) {
        (0x01, 0x05) if payload.len() >= 2 => {
            let b1 = payload[0];
            let b2 = payload[1];
            let system = (b1 >> 3) & 0x03;
            match system {
                1 => {
                    let ratings = ["None", "TV-Y", "TV-Y7", "TV-G", "TV-PG", "TV-14", "TV-MA", "None"];
                    XdsDecoded::UsTvRating {
                        rating: ratings[(b2 & 0x07) as usize].to_string(),
                        suggestive_dialogue: (b1 & 0x20) != 0,
                        coarse_language: (b2 & 0x20) != 0,
                        sexual_content: (b2 & 0x10) != 0,
                        violence: (b2 & 0x08) != 0,
                    }
                }
                0 => {
                    let mpaa = ["N/A", "G", "PG", "PG-13", "R", "NC-17", "X", "Not Rated"];
                    XdsDecoded::MpaaRating {
                        rating: mpaa[(b1 & 0x07) as usize].to_string(),
                    }
                }
                _ => XdsDecoded::Raw,
            }
        }
        (0x01, 0x03) => XdsDecoded::ProgramName {
            name: String::from_utf8_lossy(payload).trim().to_string(),
        },
        (0x05, 0x01) => XdsDecoded::NetworkName {
            name: String::from_utf8_lossy(payload).trim().to_string(),
        },
        (0x05, 0x02) => XdsDecoded::CallLetters {
            call_sign: String::from_utf8_lossy(payload).trim().to_string(),
        },
        _ => XdsDecoded::Raw,
    }
}

/// Stateful CEA-708 DTVCC packet reassembler and service-block decoder.
#[derive(Debug, Default)]
pub struct Cea708Decoder {
    expected_seq: Option<u8>,
    cur_seq: Option<u8>,
    target_len: usize,
    buf: Vec<u8>,
}

/// Outcome of pushing one `cc_type == 2` or `cc_type == 3` triplet into `Cea708Decoder`.
#[derive(Debug, Default)]
pub struct Cea708Step {
    pub packet: Option<Cea708Packet>,
    pub sequence_gap: Option<(u8, u8)>,
}

impl Cea708Decoder {
    pub fn reset(&mut self) {
        self.expected_seq = None;
        self.cur_seq = None;
        self.target_len = 0;
        self.buf.clear();
    }

    pub fn push_triplet(&mut self, cc_type: u8, d1: u8, d2: u8) -> Cea708Step {
        let mut step = Cea708Step::default();
        if cc_type == 3 {
            // DTVCC Packet Start: byte 0 = [seq:2][size_code:6], byte 1 = first payload byte.
            let seq = (d1 >> 6) & 0x03;
            let size_code = (d1 & 0x3F) as usize;
            let packet_size = if size_code == 0 { 128 } else { size_code * 2 };

            if let Some(exp) = self.expected_seq {
                if seq != exp {
                    step.sequence_gap = Some((exp, seq));
                }
            }
            self.expected_seq = Some((seq + 1) & 0x03);
            self.cur_seq = Some(seq);
            self.target_len = packet_size.saturating_sub(1);
            self.buf.clear();
            if self.target_len > 0 {
                self.buf.push(d2);
            }
        } else if cc_type == 2 {
            if self.cur_seq.is_none() {
                return step;
            }
            if self.buf.len() < self.target_len {
                self.buf.push(d1);
            }
            if self.buf.len() < self.target_len {
                self.buf.push(d2);
            }
        }

        if let Some(seq) = self.cur_seq {
            if self.target_len > 0 && self.buf.len() >= self.target_len {
                let raw = std::mem::take(&mut self.buf);
                self.cur_seq = None;
                self.target_len = 0;
                let services = parse_dtvcc_service_blocks(&raw);
                if !services.is_empty() {
                    step.packet = Some(Cea708Packet {
                        sequence_number: seq,
                        services,
                        raw,
                    });
                }
            }
        }

        step
    }
}

pub fn parse_dtvcc_service_blocks(data: &[u8]) -> Vec<Cea708ServiceBlock> {
    let mut off = 0;
    let mut out = Vec::new();
    while off < data.len() {
        let header = data[off];
        off += 1;
        if header == 0x00 {
            break;
        }
        let mut service_number = (header >> 5) & 0x07;
        let block_size = (header & 0x1F) as usize;
        if service_number == 7 && block_size > 0 {
            if off >= data.len() {
                break;
            }
            service_number = data[off] & 0x3F;
            off += 1;
        }
        if block_size == 0 || off + block_size > data.len() {
            break;
        }
        let block = &data[off..off + block_size];
        off += block_size;
        let commands = parse_cea708_commands(block);
        out.push(Cea708ServiceBlock {
            service_number,
            commands,
            raw: block.to_vec(),
        });
    }
    out
}

fn parse_cea708_commands(block: &[u8]) -> Vec<Cea708Command> {
    let mut cmds = Vec::new();
    let mut text = String::new();
    let mut i = 0;

    let flush = |t: &mut String, out: &mut Vec<Cea708Command>| {
        if !t.is_empty() {
            out.push(Cea708Command::Text {
                text: std::mem::take(t),
            });
        }
    };

    while i < block.len() {
        let b = block[i];
        match b {
            // C0 control codes
            0x00..=0x1F => {
                if b == 0x0D {
                    text.push('\n');
                }
                i += match b {
                    0x10 => 2,      // EXT1 + 1 byte
                    0x11..=0x17 => 2,
                    0x18 => 3,      // P16
                    0x19..=0x1F => 4,
                    _ => 1,
                };
            }
            // G0 printable ASCII
            0x20..=0x7F => {
                text.push(if b == 0x7F { '♪' } else { char::from(b) });
                i += 1;
            }
            // C1 commands
            0x80..=0x87 => {
                flush(&mut text, &mut cmds);
                cmds.push(Cea708Command::SetCurrentWindow { window_id: b - 0x80 });
                i += 1;
            }
            0x88 if i + 1 < block.len() => {
                flush(&mut text, &mut cmds);
                cmds.push(Cea708Command::ClearWindows { mask: block[i + 1] });
                i += 2;
            }
            0x89 if i + 1 < block.len() => {
                flush(&mut text, &mut cmds);
                cmds.push(Cea708Command::DisplayWindows { mask: block[i + 1] });
                i += 2;
            }
            0x8A if i + 1 < block.len() => {
                flush(&mut text, &mut cmds);
                cmds.push(Cea708Command::HideWindows { mask: block[i + 1] });
                i += 2;
            }
            0x8C if i + 1 < block.len() => {
                flush(&mut text, &mut cmds);
                cmds.push(Cea708Command::DeleteWindows { mask: block[i + 1] });
                i += 2;
            }
            0x98..=0x9F if i + 6 < block.len() => {
                flush(&mut text, &mut cmds);
                let flags = block[i + 1];
                let av = block[i + 2];
                let ah = block[i + 3];
                let anchor_rows = block[i + 4];
                let cols = block[i + 5];
                let styles = block[i + 6];
                cmds.push(Cea708Command::DefineWindow(Cea708WindowDef {
                    window_id: b - 0x98,
                    visible: (flags & 0x20) != 0,
                    relative_positioning: (av & 0x80) != 0,
                    anchor_vertical: av & 0x7F,
                    anchor_horizontal: ah,
                    anchor_id: (anchor_rows >> 4) & 0x0F,
                    row_count: (anchor_rows & 0x0F) + 1,
                    col_count: (cols & 0x3F) + 1,
                    window_style: (styles >> 3) & 0x07,
                    pen_style: styles & 0x07,
                }));
                i += 7;
            }
            0x8F => {
                flush(&mut text, &mut cmds);
                cmds.push(Cea708Command::Reset);
                i += 1;
            }
            // Other C1 commands with known fixed parameter lengths per CEA-708-E Table 11
            0x8B | 0x8D => i += 2,
            0x8E => i += 1,
            0x90 | 0x92 => i += 3,
            0x91 => i += 4,
            0x97 => i += 5,
            _ => i += 1,
        }
    }
    flush(&mut text, &mut cmds);
    cmds
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cea608_never_leaks_control_second_byte_and_dedupes_repeats() {
        let mut dec = Cea608Decoder::default();
        // Pop-on RCL sent twice (0x14 0x20), PAC row 14 indent 4 sent twice (0x14 0x52 -> 'R'), then "Hi"
        let pairs = [
            (0x14, 0x20),
            (0x14, 0x20),
            (0x14, 0x52),
            (0x14, 0x52),
            (b'H', b'i'),
        ];
        let frame = dec.decode_picture(&pairs).expect("frame");
        assert_eq!(frame.text, "Hi");
        assert_eq!(frame.ops.len(), 3);
        assert_eq!(
            frame.ops[0],
            Cea608Op::Mode {
                channel: Cea608Channel::Cc1,
                mode: Cea608Mode::PopOn
            }
        );
        assert_eq!(
            frame.ops[1],
            Cea608Op::Pac(Cea608Pac {
                channel: Cea608Channel::Cc1,
                row: 14,
                indent: Some(4),
                underline: false,
            })
        );
    }

    #[test]
    fn cea608_separates_cc1_cc2_and_resets_on_null() {
        let mut dec = Cea608Decoder::default();
        // Interleaved CC1 + CC2 flush with error-resilience repeats, then null frame, then fresh CC1 EDM
        let f1 = dec
            .decode_picture(&[(0x14, 0x2C), (0x1C, 0x2C), (0x14, 0x2C), (0x1C, 0x2C)])
            .expect("frame 1");
        assert_eq!(
            f1.ops,
            vec![
                Cea608Op::EraseDisplayedMemory {
                    channel: Cea608Channel::Cc1
                },
                Cea608Op::EraseDisplayedMemory {
                    channel: Cea608Channel::Cc2
                },
            ]
        );
        // Null frame clears duplicate tracking so a subsequent CC1 EDM is NOT dropped
        assert!(dec.decode_picture(&[(0x00, 0x00)]).is_none());
        let f2 = dec.decode_picture(&[(0x14, 0x2C)]).expect("frame 2");
        assert_eq!(
            f2.ops,
            vec![Cea608Op::EraseDisplayedMemory {
                channel: Cea608Channel::Cc1
            }]
        );

        // CC2 text stays tagged Cc2 and does not leak into primary CC1 frame.text
        let f3 = dec
            .decode_picture(&[(0x1C, 0x20), (b'E', b'S')])
            .expect("frame 3");
        assert_eq!(f3.text, "");
        assert_eq!(
            f3.ops,
            vec![
                Cea608Op::Mode {
                    channel: Cea608Channel::Cc2,
                    mode: Cea608Mode::PopOn
                },
                Cea608Op::Text {
                    channel: Cea608Channel::Cc2,
                    text: "ES".to_string()
                }
            ]
        );
    }

    #[test]
    fn cea708_decodes_reset_0x8f() {
        let mut dec = Cea708Decoder::default();
        // Service 1, len=2: Reset (0x8F) + 'A' (0x41); packet_size = 4 (size_code=2)
        let payload = [0x22, 0x8F, b'A', 0x00];
        let _ = dec.push_triplet(3, (1 << 6) | 2, payload[0]);
        let step = dec.push_triplet(2, payload[1], payload[2]);
        let pkt = step.packet.expect("packet");
        assert_eq!(
            pkt.services[0].commands,
            vec![
                Cea708Command::Reset,
                Cea708Command::Text {
                    text: "A".to_string()
                }
            ]
        );
    }

    #[test]
    fn xds_decodes_tv_g_and_validates_checksum() {
        let mut xds = XdsDecoder::default();
        assert!(xds.push_pair(0x01, 0x05).is_none());
        assert!(xds.push_pair(0x48, 0x43).is_none()); // HC = TV-G
        // Checksum: (0x01 + 0x05 + 0x48 + 0x43 + 0x0F + c) & 0x7F == 0 -> sum=0xA0 (32 mod 128) -> c=96 (0x60)
        let pkt = xds.push_pair(0x0F, 0x60).expect("finalized XDS");
        assert!(pkt.checksum_valid);
        assert_eq!(
            pkt.decoded,
            XdsDecoded::UsTvRating {
                rating: "TV-G".to_string(),
                suggestive_dialogue: false,
                coarse_language: false,
                sexual_content: false,
                violence: false,
            }
        );
    }

    #[test]
    fn cea708_reassembles_define_window() {
        let mut dec = Cea708Decoder::default();
        // Service 1, len=9: DefineWindow win0 (0x98, flags=0x20, v=55, h=0, anchor=0/rows=2(1), cols=32(31), style=0) + "OK"
        // Total service block = 1 (hdr) + 7 (DW) + 2 ("OK") = 10 bytes; packet header = 1 byte => size_code = 6 (12 bytes)
        let payload = [0x29, 0x98, 0x20, 55, 0, 0x01, 31, 0x00, b'O', b'K', 0x00];
        let step0 = dec.push_triplet(3, (0 << 6) | 6, payload[0]);
        assert!(step0.packet.is_none());
        let mut out = None;
        for chunk in payload[1..].chunks(2) {
            let s = dec.push_triplet(2, chunk[0], *chunk.get(1).unwrap_or(&0));
            if s.packet.is_some() {
                out = s.packet;
            }
        }
        let pkt = out.expect("complete 708 packet");
        assert_eq!(pkt.services.len(), 1);
        assert_eq!(pkt.services[0].service_number, 1);
        assert_eq!(pkt.services[0].commands.len(), 2);
        match &pkt.services[0].commands[0] {
            Cea708Command::DefineWindow(w) => {
                assert_eq!(w.window_id, 0);
                assert!(w.visible);
                assert_eq!(w.anchor_vertical, 55);
                assert_eq!(w.row_count, 2);
                assert_eq!(w.col_count, 32);
            }
            other => panic!("expected DefineWindow, got {other:?}"),
        }
    }
}
