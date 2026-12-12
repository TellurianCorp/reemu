//! Simulador virtual de Epilogue Operator (`MockTransport`) para testes unitários
//! e de integração completos do Wire Protocol v1 sem hardware físico.

use crate::crc::{crc32_mpeg2, crc32_zlib};
use crate::protocol::{
    ABORT_MAGIC, CMD_CRC_OFFSET, DATA_OFFSET, ERROR_MAGIC_1, ERROR_MAGIC_2, PKT_DONE, PKT_PROCEED,
    PKT_READY, REPLY_MAGIC_1, REPLY_MAGIC_2, REPLY_OP, REPLY_OP_INVERSE, REPLY_REQUEST_ID,
    REPLY_STATUS, REPLY_TYPE, REQUEST_ID_OFFSET, UNSTABLE_MAGIC,
};
use crate::transport::Transport;
use crate::types::{
    DeviceKind, Op, Platform, SensorKind, Status, CAMERA_FRAME_SIZE, COMMAND_SIZE, PACKET_SIZE,
    PROTOCOL_VERSION, RTC_SIZE, SIGNATURE_SIZE,
};
use std::collections::VecDeque;
use std::io;
use std::time::Duration;

/// Estado interno configurável de um GB/SN Operator simulado.
#[derive(Debug, Clone)]
pub struct MockDeviceState {
    pub device_kind: DeviceKind,
    pub app_version: [u8; 3],
    pub sys_version: [u8; 3],
    pub serial: String,
    pub capabilities: u32,
    pub session_open: bool,
    pub platform: Platform,
    pub flags: u8,
    pub header_valid: bool,
    pub rom: Vec<u8>,
    pub save: Vec<u8>,
    pub save_chip_type: u8,
    pub rtc: Option<[u8; RTC_SIZE]>,
    pub camera_active: bool,
    pub camera_frame: [u8; CAMERA_FRAME_SIZE],
    pub sensor: (SensorKind, u16, u16, u16),
    pub rumble_on: bool,
    pub last_led_block: Option<[u8; 32]>,
    pub led_released: bool,
    /// Injeta um pacote de lixo antes do próximo READY para testar retry somente-leitura.
    pub inject_stale_before_next_ready: bool,
    /// Injeta um pacote `CART_UNSTABLE` durante a próxima leitura de ROM.
    pub inject_unstable_on_rom_read: bool,
    /// Se `Some(n)`, remove o cartucho após `n` pacotes `ROM_READ`.
    pub eject_after_rom_reads: Option<usize>,
    /// Se `true`, corrompe 1 byte na resposta de `ROM_CRC32`.
    pub corrupt_rom_crc: bool,
    /// Se `true`, envia pacote de erro de dispositivo antes do DONE.
    pub inject_device_error: Option<u8>,
    rom_read_count: usize,
}

impl Default for MockDeviceState {
    fn default() -> Self {
        let mut rom = vec![0xA5u8; 128 * 1024];
        // Cabeçalho GB/GBC válido de teste (MBC3+RTC+RAM+Battery)
        rom[0x134..0x13F].copy_from_slice(b"REEMU_TEST ");
        rom[0x13F..0x143].copy_from_slice(b"RMUE");
        rom[0x143] = 0x80; // GBC
        rom[0x147] = 0x10; // MBC3+TIMER+RAM+BATTERY
        let save = vec![0x5Au8; 32 * 1024];
        let all_caps = Op::Ping.capability_bit()
            | Op::GetInfo.capability_bit()
            | Op::CartStatus.capability_bit()
            | Op::SessionBegin.capability_bit()
            | Op::SessionEnd.capability_bit()
            | Op::RomRead.capability_bit()
            | Op::RomCrc32.capability_bit()
            | Op::SaveRead.capability_bit()
            | Op::SaveWrite.capability_bit()
            | Op::SaveCrc32.capability_bit()
            | Op::RtcRead.capability_bit()
            | Op::RtcWrite.capability_bit()
            | Op::LedSet.capability_bit()
            | Op::LedRelease.capability_bit()
            | Op::CameraStart.capability_bit()
            | Op::CameraCapture.capability_bit()
            | Op::CameraStop.capability_bit()
            | Op::SensorRead.capability_bit()
            | Op::RumbleSet.capability_bit();
        Self {
            device_kind: DeviceKind::GbOperator,
            app_version: [10, 1, 0],
            sys_version: [2, 0, 0],
            serial: "REEMU000MOCK1".into(),
            capabilities: all_caps,
            session_open: false,
            platform: Platform::Gb,
            flags: 0,
            header_valid: true,
            rom,
            save,
            save_chip_type: 0x20,
            rtc: Some([0x11u8; RTC_SIZE]),
            camera_active: false,
            camera_frame: [0x3Cu8; CAMERA_FRAME_SIZE],
            sensor: (SensorKind::Mbc7Accel, 0x81D0, 0x81D0, 0x81D0),
            rumble_on: false,
            last_led_block: None,
            led_released: false,
            inject_stale_before_next_ready: false,
            inject_unstable_on_rom_read: false,
            eject_after_rom_reads: None,
            corrupt_rom_crc: false,
            inject_device_error: None,
            rom_read_count: 0,
        }
    }
}

enum PendingUpload {
    Save {
        op: u8,
        req_id: u8,
        expected: usize,
        buf: Vec<u8>,
    },
    Rtc {
        op: u8,
        req_id: u8,
        buf: Vec<u8>,
    },
}

/// Transporte em memória que executa o Wire Protocol v1 do Epilogue Operator.
pub struct MockTransport {
    pub state: MockDeviceState,
    rx: VecDeque<u8>,
    pending_upload: Option<PendingUpload>,
}

impl MockTransport {
    pub fn new(state: MockDeviceState) -> Self {
        Self {
            state,
            rx: VecDeque::new(),
            pending_upload: None,
        }
    }

    fn push_control(&mut self, kind: u8, op: u8, status: Status, req_id: u8) {
        let mut pkt = [0u8; PACKET_SIZE];
        pkt[0] = REPLY_MAGIC_1;
        pkt[1] = REPLY_MAGIC_2;
        pkt[REPLY_TYPE] = kind;
        pkt[REPLY_OP] = op;
        pkt[REPLY_OP_INVERSE] = !op;
        if kind == PKT_DONE {
            pkt[REPLY_STATUS] = status.code();
            pkt[REPLY_REQUEST_ID] = req_id;
        }
        self.rx.extend(pkt);
    }

    fn push_packet(&mut self, data: &[u8]) {
        for chunk in data.chunks(PACKET_SIZE) {
            let mut pkt = [0u8; PACKET_SIZE];
            pkt[..chunk.len()].copy_from_slice(chunk);
            self.rx.extend(pkt);
        }
    }

    fn build_signature(&self) -> [u8; SIGNATURE_SIZE] {
        let mut raw = [0u8; SIGNATURE_SIZE];
        let plat = if self.state.header_valid {
            self.state.platform.to_masked()
        } else if self.state.device_kind == DeviceKind::SnOperator {
            Platform::Snes.to_masked()
        } else {
            Platform::Empty.to_masked()
        };
        raw[0x02] = plat | (self.state.flags & 0x0F);
        raw[0x03] = u8::from(self.state.header_valid);
        raw[0x04] = u8::from(self.state.header_valid);
        if self.state.header_valid {
            let rom_len = self.state.rom.len() as u32;
            if rom_len > 0 {
                raw[0x05] = rom_len.trailing_zeros() as u8;
            }
            let save_len = self.state.save.len() as u32;
            if save_len > 0 {
                raw[0x06] = save_len.trailing_zeros() as u8;
            }
            raw[0x07] = self.state.save_chip_type;
            raw[0x08] = 1;
            raw[0x09] = 1;
            raw[0x0D..0x14].copy_from_slice(b"MOCKCAR");
        }
        raw
    }

    fn handle_command(&mut self, pkt: &[u8; COMMAND_SIZE]) {
        if pkt[..8] == ABORT_MAGIC {
            if let Some(up) = self.pending_upload.take() {
                let (op, req_id) = match up {
                    PendingUpload::Save { op, req_id, .. } => (op, req_id),
                    PendingUpload::Rtc { op, req_id, .. } => (op, req_id),
                };
                self.push_control(PKT_DONE, op, Status::Aborted, req_id);
            }
            return;
        }

        let expected_crc = crc32_mpeg2(&pkt[..CMD_CRC_OFFSET]);
        let actual_crc = u32::from_le_bytes([
            pkt[CMD_CRC_OFFSET],
            pkt[CMD_CRC_OFFSET + 1],
            pkt[CMD_CRC_OFFSET + 2],
            pkt[CMD_CRC_OFFSET + 3],
        ]);
        assert_eq!(expected_crc, actual_crc, "comando com CRC-32/MPEG-2 inválido");

        let op = pkt[0];
        let req_id = pkt[REQUEST_ID_OFFSET];
        let data = &pkt[DATA_OFFSET..REQUEST_ID_OFFSET];

        if self.state.inject_stale_before_next_ready {
            self.state.inject_stale_before_next_ready = false;
            self.rx.extend([0x99u8; PACKET_SIZE]);
            return;
        }

        self.push_control(PKT_READY, op, Status::Ok, 0);

        if let Some(dev_err) = self.state.inject_device_error.take() {
            let mut epkt = [0u8; COMMAND_SIZE];
            epkt[0] = ERROR_MAGIC_1;
            epkt[1] = ERROR_MAGIC_2;
            epkt[2] = dev_err;
            self.rx.extend(epkt);
            self.push_control(PKT_DONE, op, Status::Ok, req_id);
            return;
        }

        match op {
            0xA0 => {
                // PING
                let challenge = data[0];
                let mut reply = [0u8; PACKET_SIZE];
                reply[0] = !challenge;
                self.rx.extend(reply);
                self.push_control(PKT_DONE, op, Status::Ok, req_id);
            }
            0xA1 => {
                // GET_INFO
                let mut info = [0u8; PACKET_SIZE];
                info[0..4].copy_from_slice(b"OPSD");
                info[4..6].copy_from_slice(&PROTOCOL_VERSION.to_le_bytes());
                info[6] = match self.state.device_kind {
                    DeviceKind::GbOperator => 0,
                    DeviceKind::SnOperator => 1,
                    DeviceKind::N64Operator => 2,
                    DeviceKind::Unknown(v) => v,
                };
                info[7] = 1;
                info[8..11].copy_from_slice(&self.state.app_version);
                info[11..14].copy_from_slice(&self.state.sys_version);
                info[14..18].copy_from_slice(&self.state.capabilities.to_le_bytes());
                let sb = self.state.serial.as_bytes();
                let slen = sb.len().min(16);
                info[18..18 + slen].copy_from_slice(&sb[..slen]);
                info[34..36].copy_from_slice(&30u16.to_le_bytes());
                self.rx.extend(info);
                self.push_control(PKT_DONE, op, Status::Ok, req_id);
            }
            0xA2 => {
                // CART_STATUS
                let require_session = data[0] == 1;
                if require_session && !self.state.session_open {
                    self.push_control(PKT_DONE, op, Status::NoSession, req_id);
                    return;
                }
                if !self.state.header_valid {
                    self.state.session_open = false;
                    if require_session {
                        self.push_control(PKT_DONE, op, Status::NoCartridge, req_id);
                        return;
                    }
                }
                let sig = self.build_signature();
                self.rx.extend(sig);
                self.push_control(PKT_DONE, op, Status::Ok, req_id);
            }
            0xA4 => {
                // SESSION_BEGIN
                if !self.state.header_valid {
                    self.push_control(PKT_DONE, op, Status::NoCartridge, req_id);
                } else {
                    self.state.session_open = true;
                    self.push_control(PKT_DONE, op, Status::Ok, req_id);
                }
            }
            0xA5 => {
                // SESSION_END
                if !self.state.session_open {
                    self.push_control(PKT_DONE, op, Status::NoSession, req_id);
                } else {
                    self.state.session_open = false;
                    self.state.camera_active = false;
                    self.state.rumble_on = false;
                    self.push_control(PKT_DONE, op, Status::Ok, req_id);
                }
            }
            0xA8 => {
                // ROM_READ
                let offset = u32::from_le_bytes(data[0..4].try_into().unwrap()) as usize;
                let length = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
                if offset + length > self.state.rom.len() {
                    self.push_control(PKT_DONE, op, Status::BadArgument, req_id);
                    return;
                }
                self.state.rom_read_count += 1;
                if self.state.inject_unstable_on_rom_read {
                    self.state.inject_unstable_on_rom_read = false;
                    let mut unstable = [0u8; PACKET_SIZE];
                    unstable[..8].copy_from_slice(&UNSTABLE_MAGIC);
                    self.rx.extend(unstable);
                    self.push_control(PKT_DONE, op, Status::CartUnstable, req_id);
                    return;
                }
                let slice = self.state.rom[offset..offset + length].to_vec();
                self.push_packet(&slice);
                self.push_control(PKT_DONE, op, Status::Ok, req_id);
                if let Some(limit) = self.state.eject_after_rom_reads {
                    if self.state.rom_read_count >= limit {
                        self.state.header_valid = false;
                        self.state.session_open = false;
                    }
                }
            }
            0xA9 => {
                // ROM_CRC32
                let offset = u32::from_le_bytes(data[0..4].try_into().unwrap()) as usize;
                let length = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
                if offset + length > self.state.rom.len() {
                    self.push_control(PKT_DONE, op, Status::BadArgument, req_id);
                    return;
                }
                let mut crc = crc32_zlib(&self.state.rom[offset..offset + length]);
                if self.state.corrupt_rom_crc {
                    crc ^= 0xFF;
                }
                let mut reply = [0u8; PACKET_SIZE];
                reply[0..4].copy_from_slice(&crc.to_le_bytes());
                self.rx.extend(reply);
                self.push_control(PKT_DONE, op, Status::Ok, req_id);
            }
            0xB1 => {
                // SAVE_READ
                let offset = u32::from_le_bytes(data[0..4].try_into().unwrap()) as usize;
                let length = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
                if offset >= self.state.save.len() {
                    self.push_control(PKT_DONE, op, Status::BadArgument, req_id);
                    return;
                }
                let end = (offset + length).min(self.state.save.len());
                let mut out = vec![0xFFu8; length];
                out[..end - offset].copy_from_slice(&self.state.save[offset..end]);
                self.push_packet(&out);
                self.push_control(PKT_DONE, op, Status::Ok, req_id);
            }
            0xB2 => {
                // SAVE_WRITE
                if !self.state.session_open {
                    self.push_control(PKT_DONE, op, Status::NoSession, req_id);
                    return;
                }
                if (self.state.flags & 0x04) != 0 {
                    self.push_control(PKT_DONE, op, Status::NotPermitted, req_id);
                    return;
                }
                let upload_len = u32::from_le_bytes(pkt[6..10].try_into().unwrap()) as usize;
                self.push_control(PKT_PROCEED, op, Status::Ok, 0);
                self.pending_upload = Some(PendingUpload::Save {
                    op,
                    req_id,
                    expected: upload_len,
                    buf: Vec::with_capacity(upload_len),
                });
            }
            0xB3 => {
                // SAVE_CRC32
                let offset = u32::from_le_bytes(data[0..4].try_into().unwrap()) as usize;
                let length = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
                if offset + length > self.state.save.len() {
                    self.push_control(PKT_DONE, op, Status::BadArgument, req_id);
                    return;
                }
                let crc = crc32_zlib(&self.state.save[offset..offset + length]);
                let mut reply = [0u8; PACKET_SIZE];
                reply[0..4].copy_from_slice(&crc.to_le_bytes());
                self.rx.extend(reply);
                self.push_control(PKT_DONE, op, Status::Ok, req_id);
            }
            0xB4 => {
                // RTC_READ
                if let Some(rtc) = self.state.rtc {
                    let mut reply = [0u8; PACKET_SIZE];
                    reply[..RTC_SIZE].copy_from_slice(&rtc);
                    self.rx.extend(reply);
                    self.push_control(PKT_DONE, op, Status::Ok, req_id);
                } else {
                    self.push_control(PKT_DONE, op, Status::Unsupported, req_id);
                }
            }
            0xB5 => {
                // RTC_WRITE
                if !self.state.session_open {
                    self.push_control(PKT_DONE, op, Status::NoSession, req_id);
                    return;
                }
                if self.state.rtc.is_none() {
                    self.push_control(PKT_DONE, op, Status::Unsupported, req_id);
                    return;
                }
                self.push_control(PKT_PROCEED, op, Status::Ok, 0);
                self.pending_upload = Some(PendingUpload::Rtc {
                    op,
                    req_id,
                    buf: Vec::with_capacity(RTC_SIZE),
                });
            }
            0xB8 => {
                // LED_SET
                let mut block = [0u8; 32];
                block.copy_from_slice(&data[..32]);
                self.state.last_led_block = Some(block);
                self.state.led_released = false;
                self.push_control(PKT_DONE, op, Status::Ok, req_id);
            }
            0xB9 => {
                // LED_RELEASE
                self.state.led_released = true;
                self.push_control(PKT_DONE, op, Status::Ok, req_id);
            }
            0xBA => {
                // CAMERA_START
                if !self.state.session_open {
                    self.push_control(PKT_DONE, op, Status::NoSession, req_id);
                } else {
                    self.state.camera_active = true;
                    self.push_control(PKT_DONE, op, Status::Ok, req_id);
                }
            }
            0xBB => {
                // CAMERA_CAPTURE
                if !self.state.camera_active {
                    self.push_control(PKT_DONE, op, Status::Unsupported, req_id);
                } else {
                    let frame = self.state.camera_frame;
                    self.push_packet(&frame);
                    self.push_control(PKT_DONE, op, Status::Ok, req_id);
                }
            }
            0xBC => {
                // CAMERA_STOP
                self.state.camera_active = false;
                self.push_control(PKT_DONE, op, Status::Ok, req_id);
            }
            0xBD => {
                // SENSOR_READ
                let (kind, x, y, z) = self.state.sensor;
                let mut reply = [0u8; PACKET_SIZE];
                reply[0] = kind.to_byte();
                reply[2..4].copy_from_slice(&x.to_le_bytes());
                reply[4..6].copy_from_slice(&y.to_le_bytes());
                reply[6..8].copy_from_slice(&z.to_le_bytes());
                self.rx.extend(reply);
                self.push_control(PKT_DONE, op, Status::Ok, req_id);
            }
            0xBE => {
                // RUMBLE_SET
                if !self.state.session_open {
                    self.push_control(PKT_DONE, op, Status::NoSession, req_id);
                } else {
                    self.state.rumble_on = data[0] != 0;
                    self.push_control(PKT_DONE, op, Status::Ok, req_id);
                }
            }
            _ => {
                self.push_control(PKT_DONE, op, Status::UnknownCommand, req_id);
            }
        }
    }
}

impl Transport for MockTransport {
    fn read_timeout(&mut self, buf: &mut [u8], _timeout: Duration) -> io::Result<usize> {
        let n = buf.len().min(self.rx.len());
        for slot in buf.iter_mut().take(n) {
            *slot = self.rx.pop_front().unwrap();
        }
        Ok(n)
    }

    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        for chunk in buf.chunks(COMMAND_SIZE) {
            if chunk.len() != COMMAND_SIZE {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "write deve ser múltiplo de 64 bytes",
                ));
            }
            let pkt: [u8; COMMAND_SIZE] = chunk.try_into().unwrap();
            if pkt[..8] == ABORT_MAGIC {
                self.handle_command(&pkt);
                continue;
            }
            if let Some(mut up) = self.pending_upload.take() {
                match &mut up {
                    PendingUpload::Save {
                        op,
                        req_id,
                        expected,
                        buf: acc,
                    } => {
                        let need = (*expected).saturating_sub(acc.len());
                        let take = need.min(COMMAND_SIZE);
                        acc.extend_from_slice(&pkt[..take]);
                        if acc.len() >= *expected {
                            self.state.save = acc.clone();
                            let (o, r) = (*op, *req_id);
                            self.push_control(PKT_DONE, o, Status::Ok, r);
                        } else {
                            self.pending_upload = Some(up);
                        }
                    }
                    PendingUpload::Rtc {
                        op,
                        req_id,
                        buf: acc,
                    } => {
                        let need = RTC_SIZE.saturating_sub(acc.len());
                        let take = need.min(COMMAND_SIZE);
                        acc.extend_from_slice(&pkt[..take]);
                        if acc.len() >= RTC_SIZE {
                            let mut rtc = [0u8; RTC_SIZE];
                            rtc.copy_from_slice(&acc[..RTC_SIZE]);
                            self.state.rtc = Some(rtc);
                            let (o, r) = (*op, *req_id);
                            self.push_control(PKT_DONE, o, Status::Ok, r);
                        } else {
                            self.pending_upload = Some(up);
                        }
                    }
                }
            } else {
                self.handle_command(&pkt);
            }
        }
        Ok(())
    }

    fn port_name(&self) -> &str {
        "mock-epilogue-operator"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::Operator;
    use crate::types::{
        camera_gray_to_xrgb8888, decode_camera_frame, CameraSettings, LedConfig,
        OperatorError,
    };

    #[test]
    fn full_lifecycle_identify_load_game_save_and_restore() {
        let mut op = Operator::from_transport(MockTransport::new(MockDeviceState::default()));
        op.ping(0x5A).unwrap();
        let info = op.info().unwrap();
        assert_eq!(info.protocol_version, PROTOCOL_VERSION);
        assert_eq!(info.device_kind, DeviceKind::GbOperator);
        assert!(info.has(Op::RomRead));
        assert!(info.has(Op::SaveWrite));

        let cart = op.cart_status().unwrap();
        assert!(cart.is_readable());
        assert!(cart.is_save_writable());

        let header = op.read_header_info(&cart).unwrap().unwrap();
        assert_eq!(header.title, "REEMU_TEST");
        assert!(header.is_gbc);
        assert!(header.has_rtc);

        let mut progress_calls = 0usize;
        let loaded_rom = op
            .load_game_verified(|done, total| {
                progress_calls += 1;
                done <= total
            })
            .unwrap();
        assert_eq!(loaded_rom.bytes.len(), 128 * 1024);
        assert_eq!(progress_calls, 2); // 128 KiB / 64 KiB

        let loaded_save = op.load_save_verified().unwrap();
        assert_eq!(loaded_save.bytes.len(), 32 * 1024);

        let replacement = vec![0x77u8; 32 * 1024];
        let mut backup_saved = Vec::new();
        let mut confirmed = false;
        let backup = op
            .restore_save_safe(
                &cart,
                &replacement,
                |b| {
                    backup_saved = b.to_vec();
                    Ok(())
                },
                |_, sz| {
                    confirmed = sz == replacement.len();
                    true
                },
                |_, _| true,
            )
            .unwrap();
        assert!(confirmed);
        assert_eq!(backup, loaded_save.bytes);
        assert_eq!(backup_saved, loaded_save.bytes);

        let after_save = op.load_save_verified().unwrap();
        assert_eq!(after_save.bytes, replacement);
    }

    #[test]
    fn eject_mid_rom_load_aborts_and_ends_session() {
        let mut state = MockDeviceState::default();
        state.eject_after_rom_reads = Some(1);
        let mut op = Operator::from_transport(MockTransport::new(state));
        let err = op.load_game_verified(|_, _| true).unwrap_err();
        assert!(matches!(err, OperatorError::CartridgeChanged));
        assert!(!op.transport_mut().state.session_open);
    }

    #[test]
    fn crc_mismatch_rejects_corrupt_rom_read() {
        let mut state = MockDeviceState::default();
        state.corrupt_rom_crc = true;
        let mut op = Operator::from_transport(MockTransport::new(state));
        let err = op.load_game_verified(|_, _| true).unwrap_err();
        assert!(matches!(err, OperatorError::CrcMismatch { .. }));
    }

    #[test]
    fn counterfeit_cartridge_blocks_save_write() {
        let mut state = MockDeviceState::default();
        state.flags = 0x04; // counterfeit
        let mut op = Operator::from_transport(MockTransport::new(state));
        let cart = op.cart_status().unwrap();
        assert!(cart.counterfeit);
        assert!(!cart.is_save_writable());
        let err = op
            .restore_save_safe(&cart, &vec![0u8; 32 * 1024], |_| Ok(()), |_, _| true, |_, _| true)
            .unwrap_err();
        assert!(matches!(err, OperatorError::NotWritable));
    }

    #[test]
    fn read_only_retries_once_on_stale_packet_but_write_does_not() {
        let mut state = MockDeviceState::default();
        state.inject_stale_before_next_ready = true;
        let mut op = Operator::from_transport(MockTransport::new(state));
        // Read-only (GET_INFO) recupera automaticamente
        let info = op.info().unwrap();
        assert_eq!(info.serial, "REEMU000MOCK1");

        // Mutável (LED_SET) NÃO reenvia
        op.transport_mut().state.inject_stale_before_next_ready = true;
        let err = op.set_led(&LedConfig::reading()).unwrap_err();
        assert!(matches!(err, OperatorError::Protocol(_)));
    }

    #[test]
    fn peripherals_led_rumble_sensor_camera_and_rtc_work() {
        let mut op = Operator::from_transport(MockTransport::new(MockDeviceState::default()));
        op.set_led(&LedConfig::playing()).unwrap();
        assert!(op.transport_mut().state.last_led_block.is_some());
        op.release_led().unwrap();
        assert!(op.transport_mut().state.led_released);

        let cart = op.session_begin().unwrap();
        op.set_rumble(true).unwrap();
        assert!(op.transport_mut().state.rumble_on);
        op.set_rumble(false).unwrap();
        assert!(!op.transport_mut().state.rumble_on);

        let sensor = op.read_sensor().unwrap();
        assert_eq!(sensor.kind, SensorKind::Mbc7Accel);
        assert_eq!(sensor.x, 0x81D0);

        op.camera_start().unwrap();
        let raw_frame = op.camera_capture(&CameraSettings::default()).unwrap();
        op.camera_stop().unwrap();
        let gray = decode_camera_frame(&raw_frame);
        assert_eq!(gray.len(), 128 * 112);
        let xrgb = camera_gray_to_xrgb8888(&gray);
        assert_eq!(xrgb.len(), 128 * 112);

        let rtc = op.read_rtc(Some(&cart)).unwrap();
        assert_eq!(rtc, [0x11u8; RTC_SIZE]);
        let new_rtc = [0x22u8; RTC_SIZE];
        op.write_rtc(Some(&cart), &new_rtc).unwrap();
        assert_eq!(op.read_rtc(Some(&cart)).unwrap(), new_rtc);

        op.session_end().unwrap();
    }

    #[test]
    fn small_save_under_512_bytes_reads_and_crcs_cleanly() {
        let mut state = MockDeviceState::default();
        state.save = vec![0xABu8; 256]; // ex.: MBC7 256 bytes
        let mut op = Operator::from_transport(MockTransport::new(state));
        let loaded = op.load_save_verified().unwrap();
        assert_eq!(loaded.bytes.len(), 256);
        assert_eq!(loaded.crc32, crc32_zlib(&loaded.bytes));
    }
}
