//! Framing, codificação e decodificação do Wire Protocol v1 do Epilogue Operator SDK.
//!
//! Referência oficial: <https://www.epilogue.co/developers/wire-protocol>

use crate::crc::crc32_mpeg2;
use crate::types::{
    CameraSettings, Cartridge, DeviceKind, LedConfig, Op, OperatorError, OperatorInfo, Platform,
    Rtc4513, SensorKind, SensorReading, Status, COMMAND_SIZE, PACKET_SIZE, RTC_SIZE,
    SIGNATURE_SIZE,
};

pub const PKT_READY: u8 = 0x00;
pub const PKT_DONE: u8 = 0x01;
pub const PKT_PROCEED: u8 = 0x02;

pub const REPLY_MAGIC_1: u8 = 0xC0;
pub const REPLY_MAGIC_2: u8 = 0xDE;
pub const REPLY_TYPE: usize = 0x02;
pub const REPLY_OP: usize = 0x03;
pub const REPLY_OP_INVERSE: usize = 0x04;
pub const REPLY_STATUS: usize = 0x05;
pub const REPLY_REQUEST_ID: usize = 0x06;

pub const ERROR_MAGIC_1: u8 = 0x55;
pub const ERROR_MAGIC_2: u8 = 0xAA;
pub const ERROR_CODE: usize = 0x02;

pub const DATA_OFFSET: usize = 0x0A;
pub const REQUEST_ID_OFFSET: usize = 0x3B;
pub const CMD_CRC_OFFSET: usize = 0x3C;

pub const CART_STATUS_REQUIRE_SESSION: u8 = 0x01;

pub const UNSTABLE_MAGIC: [u8; 8] = [0x55, 0xDE, 0xC0, 0xDE, 0xDB, 0xA1, 0x1A, 0xD5];
pub const ABORT_MAGIC: [u8; 8] = *b"EPIABORT";

const SIG_TYPE: usize = 0x02;
const SIG_HEADER_VALID: usize = 0x03;
const SIG_CHECKSUM: usize = 0x04;
const SIG_ROM_SHIFT: usize = 0x05;
const SIG_SAVE_SHIFT: usize = 0x06;
const SIG_SAVE_CHIP: usize = 0x07;
const SIG_REVISION: usize = 0x08;
const SIG_REGION: usize = 0x09;
const SIG_ROM_CODED: usize = 0x0A;
const SIG_HEADER: usize = 0x0D;
const SAVE_CHIP_SRAM_96K: u8 = 0x24;
const SAVE_SIZE_SRAM_96K: u32 = 98_304;
const PLATFORM_MASK: u8 = 0xF0;
const FLAGS_MASK: u8 = 0x0F;
const FLAG_FLASHCART: u8 = 0x0B;
const FLAG_COUNTERFEIT: u8 = 0x04;

const INFO_PROTOCOL: usize = 0x04;
const INFO_DEVICE_ID: usize = 0x06;
const INFO_BOARD: usize = 0x07;
const INFO_APP_VERSION: usize = 0x08;
const INFO_SYS_VERSION: usize = 0x0B;
const INFO_CAPABILITIES: usize = 0x0E;
const INFO_SERIAL: usize = 0x12;
const INFO_IDLE_TIMEOUT: usize = 0x22;
const INFO_MIN_SIZE: usize = 0x24;

const SN_RTC_TYPE_RTC4513: u8 = 2;
const RTC4513_SECOND: usize = 0;
const RTC4513_MINUTE: usize = 2;
const RTC4513_HOUR: usize = 4;
const RTC4513_DAY: usize = 6;
const RTC4513_MONTH: usize = 8;
const RTC4513_YEAR: usize = 10;
const RTC4513_WEEKDAY: usize = 12;
const RTC4513_CONTROL_D: usize = 13;
const RTC4513_CONTROL_E: usize = 14;
const RTC4513_CONTROL_F: usize = 15;
const RTC4513_LOST_POWER: u8 = 0x08;
const RTC4513_PM: u8 = 0x04;
const RTC4513_CALENDAR: u8 = 0x02;
const RTC4513_INTERRUPT_MASKED: u8 = 0x0F;
const RTC4513_24_HOUR: u8 = 0x04;
const RTC4513_STOP: u8 = 0x02;

/// Sela os últimos 4 bytes de um pacote de comando de 64 bytes com CRC-32/MPEG-2.
pub fn seal_command(packet: &mut [u8; COMMAND_SIZE]) {
    let crc = crc32_mpeg2(&packet[..CMD_CRC_OFFSET]);
    packet[CMD_CRC_OFFSET..COMMAND_SIZE].copy_from_slice(&crc.to_le_bytes());
}

/// Monta um pacote de comando padrão de 64 bytes (`opsdk_build_command`).
pub fn build_command(
    op: Op,
    save_chip: u8,
    rom_size: u32,
    save_size: u32,
    data: &[u8],
    request_id: u8,
) -> [u8; COMMAND_SIZE] {
    let mut pkt = [0u8; COMMAND_SIZE];
    pkt[0] = op.code();
    pkt[1] = save_chip;
    pkt[2..6].copy_from_slice(&rom_size.to_le_bytes());
    pkt[6..10].copy_from_slice(&save_size.to_le_bytes());
    let copy_len = data.len().min(REQUEST_ID_OFFSET - DATA_OFFSET);
    pkt[DATA_OFFSET..DATA_OFFSET + copy_len].copy_from_slice(&data[..copy_len]);
    pkt[REQUEST_ID_OFFSET] = request_id;
    seal_command(&mut pkt);
    pkt
}

/// Monta o pacote de captura de câmera (usa os offsets `0x01..=0x3A` do pacote).
pub fn build_camera_capture_command(
    settings: &CameraSettings,
    request_id: u8,
) -> [u8; COMMAND_SIZE] {
    let mut pkt = [0u8; COMMAND_SIZE];
    pkt[0] = Op::CameraCapture.code();
    pkt[1..3].copy_from_slice(&settings.exposure.to_le_bytes());
    pkt[3] = settings.gain;
    pkt[4] = u8::from(settings.vertical_edge);
    pkt[5] = settings.edge_operation;
    pkt[6] = settings.edge_ratio;
    pkt[7] = u8::from(settings.invert);
    pkt[8] = settings.vref;
    pkt[9] = u8::from(settings.zero_calibration);
    pkt[10] = settings.output_ref_voltage;
    let mlen = settings.matrix.len().min(48);
    pkt[11..11 + mlen].copy_from_slice(&settings.matrix[..mlen]);
    pkt[REQUEST_ID_OFFSET] = request_id;
    seal_command(&mut pkt);
    pkt
}

/// Monta o pacote de cancelamento (`EPIABORT` + complemento + zeros).
pub fn build_abort_packet() -> [u8; COMMAND_SIZE] {
    let mut pkt = [0u8; COMMAND_SIZE];
    pkt[..8].copy_from_slice(&ABORT_MAGIC);
    for i in 0..8 {
        pkt[8 + i] = !ABORT_MAGIC[i];
    }
    pkt
}

/// Monta o bloco de 32 bytes de `LED_SET` (`opsdk_build_led`).
pub fn build_led_block(led: &LedConfig) -> [u8; 32] {
    let mut block = [0u8; 32];
    block[0] = Op::LedSet.code();
    let colors = [led.primary, led.secondary];
    for (c, rgb) in colors.iter().enumerate() {
        let mut lin = [0.0f64; 3];
        let mut sum = 0.0f64;
        for i in 0..3 {
            lin[i] = (rgb[i] as f64 / 255.0).powf(2.2);
            sum += lin[i];
        }
        let base = 0x01 + c * 12;
        for i in 0..4 {
            let v = if i < 3 { lin[i] } else { sum.powf(1.0 / 2.2) };
            let fx = (v * 65_536.0) as u32;
            block[base + i * 3] = fx as u8;
            block[base + i * 3 + 1] = (fx >> 8) as u8;
            block[base + i * 3 + 2] = (fx >> 16) as u8;
        }
    }
    block[0x19] = led.color_effect.code();
    block[0x1A] = led.color_duty;
    block[0x1B] = led.light_effect.code();
    block[0x1C] = led.light_duty;
    block[0x1D] = led.offset;
    block[0x1E..0x20].copy_from_slice(&led.period_ms.to_le_bytes());
    block
}

/// Verifica se `pkt` é um pacote de controle (`READY`, `DONE` ou `PROCEED`) para `op`.
pub fn is_control_reply(pkt: &[u8; PACKET_SIZE], kind: u8, op: Op) -> bool {
    let code = op.code();
    pkt[0] == REPLY_MAGIC_1
        && pkt[1] == REPLY_MAGIC_2
        && pkt[REPLY_TYPE] == kind
        && pkt[REPLY_OP] == code
        && pkt[REPLY_OP_INVERSE] == !code
}

/// Verifica se `pkt` é um pacote `DONE` válido (incluindo os 505 bytes de padding zerados,
/// evitando falso positivo em dados de ROM que comecem com `C0 DE 01`).
pub fn is_done_packet(pkt: &[u8; PACKET_SIZE], op: Op) -> bool {
    is_control_reply(pkt, PKT_DONE, op) && pkt[REPLY_REQUEST_ID + 1..].iter().all(|&b| b == 0)
}

/// Verifica se `pkt` é o pacote especial de contato instável (`55 DE C0 DE DB A1 1A D5` + 504 zeros).
pub fn is_unstable_packet(pkt: &[u8; PACKET_SIZE]) -> bool {
    pkt[..8] == UNSTABLE_MAGIC && pkt[8..].iter().all(|&b| b == 0)
}

/// Verifica se um bloco de 64 bytes é um pacote de erro do dispositivo (`55 AA <code...>`).
pub fn parse_device_error_packet(chunk: &[u8; COMMAND_SIZE]) -> Option<u8> {
    if chunk[0] == ERROR_MAGIC_1 && chunk[1] == ERROR_MAGIC_2 {
        Some(chunk[ERROR_CODE])
    } else {
        None
    }
}

/// Converte o código detalhado de chip de save (`raw[0x07]`) no código de requisição do comando.
pub const fn protocol_save_chip(detailed: u8) -> u8 {
    match detailed {
        0x40 => 0x40,
        0x41 => 0x02,
        0x42 => 0x01,
        0x43 => 0x03,
        other => match other & 0xF0 {
            0x10 => 0x01,
            0x20 => 0x02,
            0x30 => 0x03,
            _ => 0x00,
        },
    }
}

/// Decodifica a assinatura de 512 bytes de `CART_STATUS` (`opsdk_parse_signature`).
pub fn parse_signature(raw: &[u8; SIGNATURE_SIZE]) -> Cartridge {
    let type_byte = raw[SIG_TYPE];
    let platform = Platform::from_masked(type_byte & PLATFORM_MASK);
    let flags = type_byte & FLAGS_MASK;
    let flashcart = (flags & FLAG_FLASHCART) != 0;
    let counterfeit = (flags & FLAG_COUNTERFEIT) != 0;
    let header_valid = raw[SIG_HEADER_VALID] != 0;
    let checksum_valid = raw[SIG_CHECKSUM] != 0;

    let rom_shift = raw[SIG_ROM_SHIFT];
    let pow2 = if rom_shift > 0 && rom_shift < 32 {
        1u32 << rom_shift
    } else {
        0
    };
    let coded = raw[SIG_ROM_CODED];
    let mut exact = if coded != 0 && (coded >> 2) < 29 {
        (2u32 * (coded & 3) as u32 + 1) << (coded >> 2)
    } else {
        0
    };
    if exact != 0 && pow2 != 0 && exact > pow2 {
        exact = pow2;
    }
    let rom_size = if exact != 0 { exact } else { pow2 };

    let save_shift = raw[SIG_SAVE_SHIFT];
    let mut save_size = if save_shift > 0 && save_shift < 32 {
        1u32 << save_shift
    } else {
        0
    };
    let save_chip_type = raw[SIG_SAVE_CHIP];
    if save_chip_type == SAVE_CHIP_SRAM_96K {
        save_size = SAVE_SIZE_SRAM_96K;
    }
    let save_chip = protocol_save_chip(save_chip_type);

    let mut header_bytes = [0u8; 7];
    header_bytes.copy_from_slice(&raw[SIG_HEADER..SIG_HEADER + 7]);

    Cartridge {
        raw: *raw,
        platform,
        type_byte,
        flashcart,
        counterfeit,
        header_valid,
        checksum_valid,
        rom_size,
        save_size,
        save_chip_type,
        save_chip,
        revision: raw[SIG_REVISION],
        region: raw[SIG_REGION],
        header_bytes,
    }
}

/// Decodifica o pacote de 512 bytes devolvido por `GET_INFO`.
pub fn parse_info_packet(raw: &[u8]) -> Result<OperatorInfo, OperatorError> {
    if raw.len() < INFO_MIN_SIZE || &raw[0..4] != b"OPSD" {
        return Err(OperatorError::FirmwareWithoutSdk);
    }
    let protocol_version = u16::from_le_bytes([raw[INFO_PROTOCOL], raw[INFO_PROTOCOL + 1]]);
    let device_id = raw[INFO_DEVICE_ID];
    let board_revision = raw[INFO_BOARD];
    let app_version = [
        raw[INFO_APP_VERSION],
        raw[INFO_APP_VERSION + 1],
        raw[INFO_APP_VERSION + 2],
    ];
    let sys_version = [
        raw[INFO_SYS_VERSION],
        raw[INFO_SYS_VERSION + 1],
        raw[INFO_SYS_VERSION + 2],
    ];
    let capabilities = u32::from_le_bytes([
        raw[INFO_CAPABILITIES],
        raw[INFO_CAPABILITIES + 1],
        raw[INFO_CAPABILITIES + 2],
        raw[INFO_CAPABILITIES + 3],
    ]);
    let serial_bytes = &raw[INFO_SERIAL..INFO_SERIAL + 16];
    let nul_pos = serial_bytes
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(serial_bytes.len());
    let serial = String::from_utf8_lossy(&serial_bytes[..nul_pos]).into_owned();
    let session_idle_timeout_secs =
        u16::from_le_bytes([raw[INFO_IDLE_TIMEOUT], raw[INFO_IDLE_TIMEOUT + 1]]);

    Ok(OperatorInfo {
        protocol_version,
        device_id,
        device_kind: DeviceKind::from_device_id(device_id),
        board_revision,
        app_version,
        sys_version,
        capabilities,
        serial,
        session_idle_timeout_secs,
    })
}

/// Decodifica a leitura de sensor (`SDK_SENSOR_READ`).
pub fn parse_sensor_packet(raw: &[u8]) -> Result<SensorReading, OperatorError> {
    if raw.len() < 8 {
        return Err(OperatorError::Protocol(
            "pacote de sensor menor que 8 bytes".into(),
        ));
    }
    Ok(SensorReading {
        kind: SensorKind::from_byte(raw[0]),
        x: u16::from_le_bytes([raw[2], raw[3]]),
        y: u16::from_le_bytes([raw[4], raw[5]]),
        z: u16::from_le_bytes([raw[6], raw[7]]),
    })
}

fn rtc4513_pair(reg: &[u8], index: usize, tens_mask: u8) -> u8 {
    (reg[index] & 0x0F) + ((reg[index + 1] & 0x0F) & tens_mask) * 10
}

fn rtc4513_put(reg: &mut [u8], index: usize, value: u8) {
    reg[index] = value % 10;
    reg[index + 1] = value / 10;
}

/// Decodifica o buffer de 64 bytes de um relógio SNES SPC7110 Epson RTC-4513 (`opsdk_rtc4513_decode`).
pub fn decode_rtc4513(raw: &[u8; RTC_SIZE]) -> Result<Rtc4513, OperatorError> {
    if raw[0] != SN_RTC_TYPE_RTC4513 {
        return Err(OperatorError::Argument(format!(
            "tipo de RTC SN inválido para RTC-4513: {:#04x}",
            raw[0]
        )));
    }
    let reg = &raw[1..];
    let control_f = reg[RTC4513_CONTROL_F] & 0x0F;
    let hour12 = (control_f & RTC4513_24_HOUR) == 0;
    let pm = (reg[RTC4513_HOUR + 1] & RTC4513_PM) != 0;
    let counted = rtc4513_pair(reg, RTC4513_HOUR, if hour12 { 0x01 } else { 0x03 });
    let hour = if hour12 {
        (counted % 12) + if pm { 12 } else { 0 }
    } else {
        counted
    };
    let mut clock = Rtc4513 {
        year: rtc4513_pair(reg, RTC4513_YEAR, 0x0F),
        month: rtc4513_pair(reg, RTC4513_MONTH, 0x01),
        day: rtc4513_pair(reg, RTC4513_DAY, 0x03),
        weekday: reg[RTC4513_WEEKDAY] & 0x07,
        hour,
        minute: rtc4513_pair(reg, RTC4513_MINUTE, 0x07),
        second: rtc4513_pair(reg, RTC4513_SECOND, 0x07),
        hour12,
        stopped: (control_f & RTC4513_STOP) != 0,
        calendar: (reg[RTC4513_CONTROL_D] & RTC4513_CALENDAR) != 0,
        lost_power: (reg[RTC4513_SECOND + 1] & RTC4513_LOST_POWER) != 0,
        valid: false,
    };
    const ONES: [usize; 7] = [
        RTC4513_SECOND,
        RTC4513_MINUTE,
        RTC4513_HOUR,
        RTC4513_DAY,
        RTC4513_MONTH,
        RTC4513_YEAR,
        RTC4513_YEAR + 1,
    ];
    let mut valid = clock.in_range() && (!hour12 || (1..=12).contains(&counted));
    for &idx in &ONES {
        if (reg[idx] & 0x0F) > 9 {
            valid = false;
        }
    }
    clock.valid = valid;
    Ok(clock)
}

/// Codifica `Rtc4513` no formato de escrita (64 bytes, sem o byte de tipo inicial) (`opsdk_rtc4513_encode`).
pub fn encode_rtc4513(clock: &Rtc4513) -> Result<[u8; RTC_SIZE], OperatorError> {
    if !clock.in_range() {
        return Err(OperatorError::Argument(
            "valores de data/hora fora do intervalo do RTC-4513".into(),
        ));
    }
    let mut raw = [0u8; RTC_SIZE];
    rtc4513_put(&mut raw, RTC4513_SECOND, clock.second);
    rtc4513_put(&mut raw, RTC4513_MINUTE, clock.minute);
    let counted = if clock.hour12 {
        let m = clock.hour % 12;
        if m == 0 {
            12
        } else {
            m
        }
    } else {
        clock.hour
    };
    rtc4513_put(&mut raw, RTC4513_HOUR, counted);
    if clock.hour12 && clock.hour >= 12 {
        raw[RTC4513_HOUR + 1] |= RTC4513_PM;
    }
    rtc4513_put(&mut raw, RTC4513_DAY, clock.day);
    rtc4513_put(&mut raw, RTC4513_MONTH, clock.month);
    rtc4513_put(&mut raw, RTC4513_YEAR, clock.year);
    raw[RTC4513_WEEKDAY] = clock.weekday;
    raw[RTC4513_CONTROL_D] = RTC4513_CALENDAR;
    raw[RTC4513_CONTROL_E] = RTC4513_INTERRUPT_MASKED;
    raw[RTC4513_CONTROL_F] = (if clock.hour12 { 0 } else { RTC4513_24_HOUR })
        | (if clock.stopped { RTC4513_STOP } else { 0 });
    Ok(raw)
}

/// Verifica status + request ID ecoado no pacote `DONE`.
pub fn check_done_status(
    pkt: &[u8; PACKET_SIZE],
    expected_id: u8,
    last_device_error: u8,
) -> Result<(), OperatorError> {
    let status = Status::from_byte(pkt[REPLY_STATUS]);
    let echoed_id = pkt[REPLY_REQUEST_ID];
    if echoed_id != expected_id {
        if pkt[REPLY_STATUS] == 0 && echoed_id == 0 {
            return Err(OperatorError::FirmwareWithoutSdk);
        }
        if status != Status::UnknownCommand {
            return Err(OperatorError::Protocol(format!(
                "request_id divergente: esperado {expected_id}, recebido {echoed_id}"
            )));
        }
    }
    if status == Status::UnknownCommand {
        return Err(OperatorError::FirmwareWithoutSdk);
    }
    if status != Status::Ok {
        return Err(OperatorError::DeviceStatus {
            status,
            device_error: last_device_error,
        });
    }
    if last_device_error != 0 {
        return Err(OperatorError::DeviceError(last_device_error));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::LedEffect;

    #[test]
    fn signature_parses_coded_3mib_and_96k_sram() {
        let mut raw = [0u8; SIGNATURE_SIZE];
        raw[SIG_TYPE] = 0x50; // SNES, sem flags
        raw[SIG_HEADER_VALID] = 1;
        raw[SIG_CHECKSUM] = 1;
        raw[SIG_ROM_SHIFT] = 22; // 4 MiB cap
        // 3 MiB = 3 << 20 => (2*(1) + 1) << 20 => coded = (20 << 2) | 1 = 0x51
        raw[SIG_ROM_CODED] = (20 << 2) | 1;
        raw[SIG_SAVE_SHIFT] = 15;
        raw[SIG_SAVE_CHIP] = SAVE_CHIP_SRAM_96K;
        raw[SIG_REVISION] = 2;
        raw[SIG_REGION] = 1;
        raw[SIG_HEADER..SIG_HEADER + 7].copy_from_slice(b"CHRONOT");

        let cart = parse_signature(&raw);
        assert_eq!(cart.platform, Platform::Snes);
        assert!(!cart.flashcart);
        assert!(!cart.counterfeit);
        assert!(cart.header_valid);
        assert_eq!(cart.rom_size, 3 * 1024 * 1024);
        assert_eq!(cart.save_size, 98_304);
        assert_eq!(cart.save_chip, 0x02);
        assert_eq!(&cart.header_bytes, b"CHRONOT");
    }

    #[test]
    fn signature_flags_counterfeit_and_flashcart() {
        let mut raw = [0u8; SIGNATURE_SIZE];
        raw[SIG_TYPE] = 0x20 | 0x04; // GB + counterfeit
        raw[SIG_HEADER_VALID] = 1;
        raw[SIG_ROM_SHIFT] = 20;
        raw[SIG_SAVE_SHIFT] = 15;
        let cart = parse_signature(&raw);
        assert!(cart.counterfeit);
        assert!(!cart.flashcart);
        assert!(!cart.is_save_writable());

        raw[SIG_TYPE] = 0x30 | 0x01; // GBA + flashcart
        let cart2 = parse_signature(&raw);
        assert!(cart2.flashcart);
        assert!(!cart2.counterfeit);
        assert!(!cart2.is_save_writable());
    }

    #[test]
    fn rtc4513_round_trip() {
        let clock = Rtc4513 {
            year: 26,
            month: 12,
            day: 11,
            weekday: 5,
            hour: 21,
            minute: 45,
            second: 33,
            hour12: false,
            stopped: false,
            calendar: true,
            lost_power: false,
            valid: true,
        };
        let encoded = encode_rtc4513(&clock).unwrap();
        let mut read_buf = [0u8; RTC_SIZE];
        read_buf[0] = SN_RTC_TYPE_RTC4513;
        read_buf[1..17].copy_from_slice(&encoded[..16]);
        let decoded = decode_rtc4513(&read_buf).unwrap();
        assert_eq!(decoded, clock);
    }

    #[test]
    fn led_block_encodes_opcode_and_period() {
        let led = LedConfig {
            primary: [40, 120, 255],
            secondary: [0, 0, 0],
            color_effect: LedEffect::Constant,
            color_duty: 0,
            light_effect: LedEffect::Sine,
            light_duty: 0,
            offset: 0,
            period_ms: 1500,
        };
        let block = build_led_block(&led);
        assert_eq!(block[0], Op::LedSet.code());
        assert_eq!(block[0x19], LedEffect::Constant.code());
        assert_eq!(block[0x1B], LedEffect::Sine.code());
        assert_eq!(u16::from_le_bytes([block[0x1E], block[0x1F]]), 1500);
        // Canal B = 255 => 1.0^2.2 = 1.0 => 65536 = 0x010000 LE
        assert_eq!(&block[0x01 + 6..0x01 + 9], &[0x00, 0x00, 0x01]);
    }
}
