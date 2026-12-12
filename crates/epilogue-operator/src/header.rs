//! Leitura rápida de cabeçalhos de ROM (GB/GBC, GBA e SNES) para extrair
//! título legível, diferenciação GB vs GBC e código de jogo antes do dump completo.

use crate::types::Platform;
use serde::{Deserialize, Serialize};

/// Metadados básicos extraídos diretamente do cabeçalho da ROM no cartucho.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CartHeaderInfo {
    /// Título ASCII limpo extraído do cabeçalho.
    pub title: String,
    /// `true` quando um cartucho GB declara suporte/modo Game Boy Color (`0x143` = `0x80`/`0xC0`).
    pub is_gbc: bool,
    /// Código de 4 letras (GBA / GBC mais novos) quando disponível.
    pub game_code: Option<String>,
    /// `true` quando o cabeçalho indica presença de RTC (GB MBC3+Timer `0x0F`/`0x10`,
    /// SNES SPC7110/S-RTC ou códigos GBA conhecidos).
    pub has_rtc: bool,
    /// `true` quando o cabeçalho indica Pocket Camera (`0x147 == 0xFC`).
    pub is_pocket_camera: bool,
    /// `true` quando o cabeçalho indica motor de vibração (GB MBC5+Rumble `0x1C..=0x1E` ou MBC7).
    pub has_rumble: bool,
    /// `true` quando o cabeçalho indica sensor físico (GB MBC7 `0x22`, GBA tilt/gyro/solar).
    pub has_sensor: bool,
}

fn clean_ascii(bytes: &[u8]) -> String {
    let mut s = String::new();
    for &b in bytes {
        if b == 0 {
            break;
        }
        if (0x20..=0x7E).contains(&b) {
            s.push(b as char);
        }
    }
    s.trim().to_owned()
}

/// Analisa os primeiros 512 bytes de um cartucho Game Boy / Game Boy Color.
pub fn parse_gb_header(bytes: &[u8]) -> Option<CartHeaderInfo> {
    if bytes.len() < 0x150 {
        return None;
    }
    let cgb_flag = bytes[0x143];
    let is_gbc = cgb_flag == 0x80 || cgb_flag == 0xC0;
    let title_end = if is_gbc { 0x13F } else { 0x144 };
    let title = clean_ascii(&bytes[0x134..title_end]);
    let game_code = if is_gbc {
        let code = clean_ascii(&bytes[0x13F..0x143]);
        if code.len() == 4 {
            Some(code)
        } else {
            None
        }
    } else {
        None
    };
    let cart_type = bytes[0x147];
    let has_rtc = matches!(cart_type, 0x0F | 0x10);
    let is_pocket_camera = cart_type == 0xFC;
    let has_rumble = matches!(cart_type, 0x1C | 0x1D | 0x1E | 0x22);
    let has_sensor = cart_type == 0x22;
    Some(CartHeaderInfo {
        title,
        is_gbc,
        game_code,
        has_rtc,
        is_pocket_camera,
        has_rumble,
        has_sensor,
    })
}

/// Analisa os primeiros 512 bytes de um cartucho Game Boy Advance.
pub fn parse_gba_header(bytes: &[u8]) -> Option<CartHeaderInfo> {
    if bytes.len() < 0xC0 {
        return None;
    }
    let title = clean_ascii(&bytes[0xA0..0xAC]);
    let code = clean_ascii(&bytes[0xAC..0xB0]);
    let game_code = if code.len() == 4 { Some(code.clone()) } else { None };
    let prefix = code.get(0..3).unwrap_or("");
    // Códigos GBA conhecidos com RTC (Pokémon Ruby/Sapphire/Emerald, Boktai, etc.),
    // Gyro/Tilt (WarioWare Twisted, Yoshi Topsy-Turvy, Koro Koro Puzzle),
    // Solar (Boktai 1/2/3) e Rumble (Drill Dozer, WarioWare Twisted).
    let has_rtc = matches!(
        prefix,
        "AXV" | "AXP" | "BPE" | "U3I" | "U32" | "U33" | "BKA" | "BLJ" | "BPJ"
    );
    let has_rumble = matches!(prefix, "V49" | "RZW" | "KYG");
    let has_sensor = matches!(prefix, "RZW" | "KYG" | "KHP" | "U3I" | "U32" | "U33");
    Some(CartHeaderInfo {
        title,
        is_gbc: false,
        game_code,
        has_rtc,
        is_pocket_camera: false,
        has_rumble,
        has_sensor,
    })
}

fn score_snes_header(header: &[u8]) -> i32 {
    if header.len() < 0x30 {
        return -1;
    }
    let checksum_comp = u16::from_le_bytes([header[0x1C], header[0x1D]]);
    let checksum = u16::from_le_bytes([header[0x1E], header[0x1F]]);
    let mut score = 0i32;
    if (checksum ^ checksum_comp) == 0xFFFF {
        score += 8;
    }
    let printable = header[0x00..0x15]
        .iter()
        .filter(|&&b| (0x20..=0x7E).contains(&b))
        .count();
    if printable >= 12 {
        score += 4;
    }
    let map_mode = header[0x15];
    if (map_mode & 0x20) != 0 {
        score += 2;
    }
    score
}

/// Analisa um bloco de 512 bytes contendo o cabeçalho interno SNES (o cabeçalho começa em
/// `0x1C0` dentro do bloco alinhado em 512 bytes em `0x7E00` para LoROM ou `0xFE00` para HiROM).
pub fn parse_snes_header_from_block(block_512: &[u8]) -> Option<(CartHeaderInfo, i32)> {
    if block_512.len() < 0x200 {
        return None;
    }
    // Em LoROM o cabeçalho fica em 0x7FC0 (offset 0x1C0 dentro do bloco 0x7E00..0x8000).
    // Em HiROM fica em 0xFFC0 (offset 0x1C0 dentro do bloco 0xFE00..0x10000).
    let hdr = &block_512[0x1C0..0x200];
    let score = score_snes_header(hdr);
    if score < 4 {
        return None;
    }
    let title = clean_ascii(&hdr[0x00..0x15]);
    let chipset = hdr[0x16];
    // S-RTC (0x55) ou SPC7110+RTC (0xF9).
    let has_rtc = matches!(chipset, 0x55 | 0xF9);
    Some((
        CartHeaderInfo {
            title,
            is_gbc: false,
            game_code: None,
            has_rtc,
            is_pocket_camera: false,
            has_rumble: false,
            has_sensor: false,
        },
        score,
    ))
}

/// Extrai informações de cabeçalho diretamente de uma ROM inteira em memória.
pub fn parse_rom_header(platform: Platform, rom: &[u8]) -> Option<CartHeaderInfo> {
    match platform {
        Platform::Gb => parse_gb_header(rom),
        Platform::Gba => parse_gba_header(rom),
        Platform::Snes => {
            let candidates = [0x7E00usize, 0xFE00usize, 0x40FE00usize];
            let mut best: Option<(CartHeaderInfo, i32)> = None;
            for off in candidates {
                if rom.len() >= off + 0x200 {
                    if let Some((info, score)) = parse_snes_header_from_block(&rom[off..off + 0x200])
                    {
                        if best.as_ref().is_none_or(|(_, s)| score > *s) {
                            best = Some((info, score));
                        }
                    }
                }
            }
            best.map(|(info, _)| info)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gbc_mbc3_rtc_header() {
        let mut hdr = vec![0u8; 512];
        hdr[0x134..0x13F].copy_from_slice(b"POKEMON_SLV");
        hdr[0x13F..0x143].copy_from_slice(b"AAXE");
        hdr[0x143] = 0x80; // CGB compatible
        hdr[0x147] = 0x10; // MBC3+TIMER+RAM+BATTERY
        let info = parse_gb_header(&hdr).unwrap();
        assert_eq!(info.title, "POKEMON_SLV");
        assert!(info.is_gbc);
        assert_eq!(info.game_code.as_deref(), Some("AAXE"));
        assert!(info.has_rtc);
        assert!(!info.is_pocket_camera);
    }

    #[test]
    fn parses_pocket_camera_header() {
        let mut hdr = vec![0u8; 512];
        hdr[0x134..0x142].copy_from_slice(b"GAMEBOYCAMERA ");
        hdr[0x147] = 0xFC;
        let info = parse_gb_header(&hdr).unwrap();
        assert!(info.is_pocket_camera);
        assert!(!info.is_gbc);
    }

    #[test]
    fn parses_gba_header_with_sensor_and_rumble() {
        let mut hdr = vec![0u8; 512];
        hdr[0xA0..0xAC].copy_from_slice(b"WARIOTWISTED");
        hdr[0xAC..0xB0].copy_from_slice(b"RZWE");
        let info = parse_gba_header(&hdr).unwrap();
        assert_eq!(info.title, "WARIOTWISTED");
        assert_eq!(info.game_code.as_deref(), Some("RZWE"));
        assert!(info.has_rumble);
        assert!(info.has_sensor);
    }

    #[test]
    fn parses_snes_lorom_header() {
        let mut block = vec![0u8; 512];
        block[0x1C0..0x1D5].copy_from_slice(b"SUPER METROID        ");
        block[0x1D5] = 0x30; // Fast LoROM
        block[0x1D6] = 0x02; // ROM+RAM+Battery
        block[0x1DC..0x1DE].copy_from_slice(&0x1234u16.to_le_bytes());
        block[0x1DE..0x1E0].copy_from_slice(&(!0x1234u16).to_le_bytes());
        let (info, score) = parse_snes_header_from_block(&block).unwrap();
        assert_eq!(info.title, "SUPER METROID");
        assert!(score >= 12);
        assert!(!info.has_rtc);
    }
}
