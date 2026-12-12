//! Checksums do Wire Protocol v1 do Epilogue Operator SDK.
//!
//! Referência oficial: <https://www.epilogue.co/developers/wire-protocol#crc>
//! - Pacotes de comando (60 bytes → 4 bytes LE): CRC-32/MPEG-2
//!   (polinômio `0x04C11DB7`, init `0xFFFFFFFF`, sem reflexão, sem XOR final).
//! - ROM_CRC32 e SAVE_CRC32: CRC-32 refletido compatível com zlib
//!   (polinômio refletido `0xEDB88320`, init `0xFFFFFFFF`, XOR final `0xFFFFFFFF`).

/// CRC-32/MPEG-2 (usado nos 60 primeiros bytes de cada pacote de comando).
pub fn crc32_mpeg2(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &byte in data {
        crc ^= (byte as u32) << 24;
        for _ in 0..8 {
            if (crc & 0x8000_0000) != 0 {
                crc = (crc << 1) ^ 0x04C1_1DB7;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

/// Atualiza um CRC-32 refletido compatível com zlib (`opsdk_crc32`).
pub fn crc32_zlib_update(crc: u32, data: &[u8]) -> u32 {
    let mut c = !crc;
    for &byte in data {
        c ^= byte as u32;
        for _ in 0..8 {
            let mask = 0u32.wrapping_sub(c & 1);
            c = (c >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !c
}

/// CRC-32 refletido compatível com zlib (`opsdk_crc32(0, data, len)`).
pub fn crc32_zlib(data: &[u8]) -> u32 {
    crc32_zlib_update(0, data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mpeg2_check_vector_matches_spec() {
        // Vetor oficial em https://www.epilogue.co/developers/wire-protocol#crc
        assert_eq!(crc32_mpeg2(b"123456789"), 0x0376_E6E7);
    }

    #[test]
    fn zlib_check_vector_and_streaming() {
        assert_eq!(crc32_zlib(b"123456789"), 0xCBF4_3926);
        let partial = crc32_zlib_update(0, b"1234");
        let full = crc32_zlib_update(partial, b"56789");
        assert_eq!(full, 0xCBF4_3926);
    }
}
