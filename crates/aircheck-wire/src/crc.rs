//! CRC-32 verification for MPEG-2 PSI/PSIP sections (polynomial 0x04C11DB7).

const fn build_mpeg2_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = (i as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            if (c & 0x8000_0000) != 0 {
                c = (c << 1) ^ 0x04C1_1DB7;
            } else {
                c <<= 1;
            }
            bit += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
}

const MPEG2_CRC32_TABLE: [u32; 256] = build_mpeg2_table();

/// Computes the ISO/IEC 13818-1 MPEG-2 CRC-32 (MSB-first, init 0xFFFFFFFF, no final XOR).
pub fn mpeg2_crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        let idx = ((crc >> 24) as u8 ^ byte) as usize;
        crc = (crc << 8) ^ MPEG2_CRC32_TABLE[idx];
    }
    crc
}

/// Returns `true` if `section` (including its trailing 4-byte CRC-32) passes CRC validation.
/// Under MPEG-2 CRC-32, running the CRC across payload + trailing big-endian CRC yields 0.
pub fn verify_mpeg2_section_crc(section: &[u8]) -> bool {
    section.len() >= 8 && mpeg2_crc32(section) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_valid_and_corrupted_section() {
        let mut section = vec![0x00, 0xB0, 0x0D, 0x00, 0x01, 0xC1, 0x00, 0x00, 0x00, 0x01, 0xE0, 0x30];
        let crc = mpeg2_crc32(&section);
        section.extend_from_slice(&crc.to_be_bytes());
        assert!(verify_mpeg2_section_crc(&section));

        section[5] ^= 0x01;
        assert!(!verify_mpeg2_section_crc(&section));
    }
}
