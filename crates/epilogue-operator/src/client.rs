//! Cliente principal do Epilogue Operator SDK (`Operator<T>`).
//!
//! Implementa todas as 19 operações do Wire Protocol v1 e os fluxos seguros
//! recomendados pela documentação oficial:
//! - <https://www.epilogue.co/developers/core-concepts>
//! - <https://www.epilogue.co/developers/operations/load-game>
//! - <https://www.epilogue.co/developers/operations/load-save>
//! - <https://www.epilogue.co/developers/operations/write-save>
//! - <https://www.epilogue.co/developers/operations/peripherals>
//! - <https://www.epilogue.co/developers/operations/rtc>

use crate::crc::crc32_zlib;
use crate::header::{parse_gb_header, parse_gba_header, parse_snes_header_from_block, CartHeaderInfo};
use crate::protocol::{
    build_abort_packet, build_camera_capture_command, build_command, build_led_block,
    check_done_status, is_control_reply, is_done_packet, is_unstable_packet,
    parse_device_error_packet, parse_info_packet, parse_sensor_packet, parse_signature,
    CART_STATUS_REQUIRE_SESSION, PKT_DONE, PKT_PROCEED, PKT_READY,
};
use crate::transport::{list_operator_ports, SerialTransport, Transport};
use crate::types::{
    CameraSettings, Cartridge, LedConfig, Op, OperatorError, OperatorInfo, Platform, SensorReading,
    Status, ALIGN, CAMERA_FRAME_SIZE, COMMAND_SIZE, PACKET_SIZE, PROTOCOL_VERSION, RTC_SIZE,
    SIGNATURE_SIZE,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const DEFAULT_TIMEOUT_MS: u64 = 5_000;
const PROBE_TIMEOUT_MS: u64 = 500;
const READY_TIMEOUT_MS: u64 = 3_000;
const DONE_WRITE_TIMEOUT_MS: u64 = 120_000;
const CRC_BASE_MS: u64 = 5_000;
const CRC_MS_PER_KIB: u64 = 10;
const RTC_WRITE_TIMEOUT_MS: u64 = 10_000;
const STALE_QUIET_MS: u64 = 300;
/// Tamanho padrão de leitura em blocos (64 KiB, conforme `operations/load-game`).
pub const DEFAULT_ROM_CHUNK_SIZE: u32 = 64 * 1024;

/// Resultado verificado da leitura de uma ROM completa do cartucho.
#[derive(Debug, Clone)]
pub struct LoadedCartridgeRom {
    pub cart: Cartridge,
    pub bytes: Vec<u8>,
    pub crc32: u32,
}

/// Resultado verificado da leitura de um save completo do cartucho.
#[derive(Debug, Clone)]
pub struct LoadedCartridgeSave {
    pub cart: Cartridge,
    pub bytes: Vec<u8>,
    pub crc32: u32,
}

struct Xfer<'a> {
    op: Op,
    save_chip: u8,
    rom_size: u32,
    save_size: u32,
    args: &'a [u8],
    raw_cmd: Option<[u8; COMMAND_SIZE]>,
    out: Option<&'a mut [u8]>,
    expect: usize,
    upload: Option<&'a [u8]>,
    done_timeout_ms: Option<u64>,
    skip_wait_ms: u64,
}

/// Conexão ativa com um Epilogue Operator (GB Operator ou SN Operator).
pub struct Operator<T: Transport> {
    transport: T,
    timeout_ms: u64,
    request_id: u8,
    last_error: u8,
    stale: bool,
    cancel: Arc<AtomicBool>,
}

impl Operator<SerialTransport> {
    /// Abre automaticamente o primeiro Operator conectado que responder ao `PING` do SDK.
    pub fn open_auto() -> Result<Self, OperatorError> {
        let ports = list_operator_ports();
        if ports.is_empty() {
            return Err(OperatorError::NoDevice);
        }
        let mut saw_old_firmware = false;
        for port in ports {
            let Ok(transport) = SerialTransport::open(&port.port_name) else {
                continue;
            };
            let mut op = Self::from_transport(transport);
            op.timeout_ms = PROBE_TIMEOUT_MS;
            match op.ping(0x5A) {
                Ok(()) => {
                    op.timeout_ms = DEFAULT_TIMEOUT_MS;
                    return Ok(op);
                }
                Err(OperatorError::FirmwareWithoutSdk) => {
                    saw_old_firmware = true;
                }
                Err(_) => {}
            }
        }
        if saw_old_firmware {
            Err(OperatorError::FirmwareWithoutSdk)
        } else {
            Err(OperatorError::NoDevice)
        }
    }

    /// Abre um Operator em uma porta serial explícita (ex.: `COM3`, `/dev/ttyACM0`).
    pub fn open_port(port_name: &str) -> Result<Self, OperatorError> {
        let transport = SerialTransport::open(port_name)?;
        Ok(Self::from_transport(transport))
    }
}

impl<T: Transport> Operator<T> {
    /// Cria um cliente sobre qualquer implementação de [`Transport`].
    pub fn from_transport(transport: T) -> Self {
        Self {
            transport,
            timeout_ms: DEFAULT_TIMEOUT_MS,
            request_id: 0,
            last_error: 0,
            stale: true,
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn port_name(&self) -> &str {
        self.transport.port_name()
    }

    pub fn set_timeout_ms(&mut self, ms: u64) {
        self.timeout_ms = ms.max(100);
    }

    pub fn last_device_error(&self) -> u8 {
        self.last_error
    }

    /// Sinalizador compartilhável para cancelar transferências longas a partir de outra thread.
    pub fn cancel_handle(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancel)
    }

    pub fn clear_cancel(&self) {
        self.cancel.store(false, Ordering::Release);
    }

    pub fn transport_mut(&mut self) -> &mut T {
        &mut self.transport
    }

    fn next_request_id(&mut self) -> u8 {
        self.request_id = self.request_id.wrapping_add(1);
        if self.request_id == 0 {
            self.request_id = 1;
        }
        self.request_id
    }

    fn read_exact(&mut self, buf: &mut [u8], timeout_ms: u64) -> Result<(), OperatorError> {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        let mut got = 0usize;
        while got < buf.len() {
            let now = Instant::now();
            if now >= deadline {
                self.stale = true;
                return Err(OperatorError::Timeout);
            }
            let remaining = deadline - now;
            let n = self.transport.read_timeout(&mut buf[got..], remaining)?;
            if n == 0 {
                self.stale = true;
                return Err(OperatorError::Timeout);
            }
            got += n;
        }
        Ok(())
    }

    fn drain(&mut self, quiet_ms: u64) -> Result<(), OperatorError> {
        let mut junk = [0u8; PACKET_SIZE];
        loop {
            let n = self
                .transport
                .read_timeout(&mut junk, Duration::from_millis(quiet_ms))?;
            if n == 0 {
                break;
            }
        }
        Ok(())
    }

    /// Envia o pacote de aborto (`EPIABORT`).
    pub fn send_abort(&mut self) -> Result<(), OperatorError> {
        let pkt = build_abort_packet();
        self.transport.write_all(&pkt)?;
        Ok(())
    }

    fn transact_with_progress<F>(
        &mut self,
        mut x: Xfer<'_>,
        mut on_progress: Option<&mut F>,
    ) -> Result<usize, OperatorError>
    where
        F: FnMut(u32, u32) -> bool,
    {
        self.transact_once(&mut x, &mut on_progress, false)
    }

    fn transact_once<F>(
        &mut self,
        x: &mut Xfer<'_>,
        on_progress: &mut Option<&mut F>,
        retried: bool,
    ) -> Result<usize, OperatorError>
    where
        F: FnMut(u32, u32) -> bool,
    {
        let id = self.next_request_id();
        let cmd = if let Some(mut raw) = x.raw_cmd {
            raw[0] = x.op.code();
            raw[crate::protocol::REQUEST_ID_OFFSET] = id;
            crate::protocol::seal_command(&mut raw);
            raw
        } else {
            build_command(x.op, x.save_chip, x.rom_size, x.save_size, x.args, id)
        };
        self.last_error = 0;

        let quiet = if self.stale { STALE_QUIET_MS } else { 0 };
        self.drain(quiet)?;
        self.stale = false;

        self.transport.write_all(&cmd)?;

        let mut pkt = [0u8; PACKET_SIZE];
        self.read_exact(&mut pkt, READY_TIMEOUT_MS)?;
        if !is_control_reply(&pkt, PKT_READY, x.op) {
            let _ = self.send_abort();
            self.drain(STALE_QUIET_MS)?;
            if !retried && x.op.is_read_only() {
                return self.transact_once(x, on_progress, true);
            }
            self.stale = true;
            return Err(OperatorError::Protocol(format!(
                "resposta inesperada no lugar de READY para {:?}",
                x.op
            )));
        }

        let mut done_seen = false;
        if let Some(upload) = x.upload {
            self.read_exact(&mut pkt, self.timeout_ms)?;
            if is_control_reply(&pkt, PKT_DONE, x.op) {
                done_seen = true;
            } else {
                if !is_control_reply(&pkt, PKT_PROCEED, x.op) {
                    self.stale = true;
                    return Err(OperatorError::Protocol(format!(
                        "resposta inesperada no lugar de PROCEED para {:?}",
                        x.op
                    )));
                }
                let total = upload.len();
                let mut sent = 0usize;
                while sent < total {
                    let n = (total - sent).min(COMMAND_SIZE);
                    let mut chunk = [0xFFu8; COMMAND_SIZE];
                    chunk[..n].copy_from_slice(&upload[sent..sent + n]);
                    self.transport.write_all(&chunk)?;
                    sent += n;
                    let cancelled = self.cancel.load(Ordering::Acquire)
                        || on_progress
                            .as_deref_mut()
                            .is_some_and(|cb| !cb(sent as u32, total as u32));
                    if cancelled {
                        let _ = self.send_abort();
                        break;
                    }
                }
            }
        }

        let mut got = 0usize;
        let mut aborted = false;
        let data_wait = if let Some(done_t) = x.done_timeout_ms {
            if x.expect <= PACKET_SIZE {
                done_t
            } else {
                self.timeout_ms.saturating_add(x.skip_wait_ms)
            }
        } else {
            self.timeout_ms.saturating_add(x.skip_wait_ms)
        };

        while !done_seen && got < x.expect {
            self.read_exact(&mut pkt, data_wait)?;
            if is_done_packet(&pkt, x.op) {
                done_seen = true;
                break;
            }
            if is_unstable_packet(&pkt) {
                continue;
            }
            let n = (x.expect - got).min(PACKET_SIZE);
            if let Some(out) = x.out.as_deref_mut() {
                out[got..got + n].copy_from_slice(&pkt[..n]);
            }
            got += n;
            if !aborted {
                let cancelled = self.cancel.load(Ordering::Acquire)
                    || on_progress
                        .as_deref_mut()
                        .is_some_and(|cb| !cb(got as u32, x.expect as u32));
                if cancelled {
                    let _ = self.send_abort();
                    aborted = true;
                }
            }
        }

        if !done_seen {
            let wait = x.done_timeout_ms.unwrap_or(self.timeout_ms);
            loop {
                let mut head = [0u8; COMMAND_SIZE];
                self.read_exact(&mut head, wait)?;
                if let Some(err_code) = parse_device_error_packet(&head) {
                    self.last_error = err_code;
                    continue;
                }
                pkt[..COMMAND_SIZE].copy_from_slice(&head);
                self.read_exact(&mut pkt[COMMAND_SIZE..], self.timeout_ms)?;
                if is_control_reply(&pkt, PKT_DONE, x.op) {
                    break;
                }
            }
        }

        check_done_status(&pkt, id, self.last_error)?;
        Ok(got)
    }

    fn transact(&mut self, x: Xfer<'_>) -> Result<usize, OperatorError> {
        let mut none_cb: Option<&mut fn(u32, u32) -> bool> = None;
        self.transact_once(&mut { x }, &mut none_cb, false)
    }

    /// `SDK_PING` (`0xA0`): verifica comunicação sem ler o cartucho.
    pub fn ping(&mut self, challenge: u8) -> Result<(), OperatorError> {
        let mut reply = [0u8; 1];
        let got = self.transact(Xfer {
            op: Op::Ping,
            save_chip: 0,
            rom_size: 0,
            save_size: 0,
            args: &[challenge],
            raw_cmd: None,
            out: Some(&mut reply),
            expect: 1,
            upload: None,
            done_timeout_ms: None,
            skip_wait_ms: 0,
        })?;
        if got == 0 {
            return Err(OperatorError::FirmwareWithoutSdk);
        }
        if reply[0] != !challenge {
            return Err(OperatorError::Protocol(format!(
                "resposta de ping inválida: esperado {:#04x}, recebido {:#04x}",
                !challenge, reply[0]
            )));
        }
        Ok(())
    }

    /// `SDK_GET_INFO` (`0xA1`): versão do protocolo, firmware, modelo, serial e capacidades.
    pub fn info(&mut self) -> Result<OperatorInfo, OperatorError> {
        let mut raw = [0u8; PACKET_SIZE];
        let got = self.transact(Xfer {
            op: Op::GetInfo,
            save_chip: 0,
            rom_size: 0,
            save_size: 0,
            args: &[0],
            raw_cmd: None,
            out: Some(&mut raw),
            expect: PACKET_SIZE,
            upload: None,
            done_timeout_ms: None,
            skip_wait_ms: 0,
        })?;
        parse_info_packet(&raw[..got])
    }

    fn cart_status_inner(&mut self, require_session: bool) -> Result<Cartridge, OperatorError> {
        let mut raw = [0u8; SIGNATURE_SIZE];
        let flag = if require_session {
            CART_STATUS_REQUIRE_SESSION
        } else {
            0
        };
        let got = self.transact(Xfer {
            op: Op::CartStatus,
            save_chip: 0,
            rom_size: 0,
            save_size: 0,
            args: &[flag],
            raw_cmd: None,
            out: Some(&mut raw),
            expect: SIGNATURE_SIZE,
            upload: None,
            done_timeout_ms: None,
            skip_wait_ms: 0,
        })?;
        if got != SIGNATURE_SIZE {
            return Err(OperatorError::Protocol(format!(
                "assinatura de cartucho incompleta: {got} bytes"
            )));
        }
        Ok(parse_signature(&raw))
    }

    /// `SDK_CART_STATUS` (`0xA2`): lê a assinatura do cartucho no slot.
    pub fn cart_status(&mut self) -> Result<Cartridge, OperatorError> {
        self.cart_status_inner(false)
    }

    /// `SDK_SESSION_BEGIN` (`0xA4`): abre sessão no firmware e devolve a assinatura
    /// verificada dentro da sessão (encerra automaticamente se o status falhar).
    pub fn session_begin(&mut self) -> Result<Cartridge, OperatorError> {
        self.transact(Xfer {
            op: Op::SessionBegin,
            save_chip: 0,
            rom_size: 0,
            save_size: 0,
            args: &[],
            raw_cmd: None,
            out: None,
            expect: 0,
            upload: None,
            done_timeout_ms: None,
            skip_wait_ms: 0,
        })?;
        match self.cart_status_inner(true) {
            Ok(cart) => Ok(cart),
            Err(err) => {
                let _ = self.session_end();
                Err(err)
            }
        }
    }

    /// `SDK_SESSION_END` (`0xA5`): encerra a sessão ativa no Operator.
    pub fn session_end(&mut self) -> Result<(), OperatorError> {
        self.transact(Xfer {
            op: Op::SessionEnd,
            save_chip: 0,
            rom_size: 0,
            save_size: 0,
            args: &[],
            raw_cmd: None,
            out: None,
            expect: 0,
            upload: None,
            done_timeout_ms: None,
            skip_wait_ms: 0,
        })?;
        Ok(())
    }

    fn check_aligned_range(offset: u32, length: u32) -> Result<(), OperatorError> {
        if length == 0 || !offset.is_multiple_of(ALIGN) || !length.is_multiple_of(ALIGN) {
            return Err(OperatorError::Argument(format!(
                "offset ({offset}) e length ({length}) precisam ser múltiplos de {ALIGN} com length > 0"
            )));
        }
        if offset.checked_add(length).is_none() {
            return Err(OperatorError::Argument("overflow em offset + length".into()));
        }
        Ok(())
    }

    /// `SDK_ROM_READ` (`0xA8`): lê uma faixa alinhada em 512 bytes da ROM do cartucho.
    pub fn read_rom_range<F>(
        &mut self,
        cart: &Cartridge,
        offset: u32,
        length: u32,
        mut on_progress: Option<&mut F>,
    ) -> Result<Vec<u8>, OperatorError>
    where
        F: FnMut(u32, u32) -> bool,
    {
        Self::check_aligned_range(offset, length)?;
        let mut args = [0u8; 8];
        args[0..4].copy_from_slice(&offset.to_le_bytes());
        args[4..8].copy_from_slice(&length.to_le_bytes());
        let mut buf = vec![0u8; length as usize];
        let skip_wait_ms = ((offset as u64).div_ceil(1024)) * CRC_MS_PER_KIB;
        let got = self.transact_with_progress(
            Xfer {
                op: Op::RomRead,
                save_chip: cart.save_chip,
                rom_size: cart.rom_size,
                save_size: cart.save_size,
                args: &args,
                raw_cmd: None,
                out: Some(&mut buf),
                expect: length as usize,
                upload: None,
                done_timeout_ms: None,
                skip_wait_ms,
            },
            on_progress.as_deref_mut(),
        )?;
        if got < length as usize {
            return Err(OperatorError::Protocol(format!(
                "ROM_READ truncado: {got} de {length} bytes"
            )));
        }
        Ok(buf)
    }

    /// `SDK_ROM_CRC32` (`0xA9`): calcula CRC-32 refletido no próprio Operator para uma faixa da ROM.
    pub fn rom_crc32(
        &mut self,
        cart: &Cartridge,
        offset: u32,
        length: u32,
    ) -> Result<u32, OperatorError> {
        Self::check_aligned_range(offset, length)?;
        let mut args = [0u8; 8];
        args[0..4].copy_from_slice(&offset.to_le_bytes());
        args[4..8].copy_from_slice(&length.to_le_bytes());
        let mut raw_crc = [0u8; 4];
        let total_kib = (offset as u64 + length as u64).div_ceil(1024);
        let done_timeout = CRC_BASE_MS + total_kib * CRC_MS_PER_KIB;
        let skip_wait_ms = (offset as u64).div_ceil(1024) * CRC_MS_PER_KIB;
        let got = self.transact(Xfer {
            op: Op::RomCrc32,
            save_chip: cart.save_chip,
            rom_size: cart.rom_size,
            save_size: cart.save_size,
            args: &args,
            raw_cmd: None,
            out: Some(&mut raw_crc),
            expect: 4,
            upload: None,
            done_timeout_ms: Some(done_timeout),
            skip_wait_ms,
        })?;
        if got < 4 {
            return Err(OperatorError::Protocol("ROM_CRC32 truncado".into()));
        }
        Ok(u32::from_le_bytes(raw_crc))
    }

    fn is_save_tail(cart: &Cartridge, offset: u32, length: u32) -> bool {
        !length.is_multiple_of(ALIGN)
            && offset.is_multiple_of(ALIGN)
            && offset < cart.save_size
            && length == cart.save_size - offset
    }

    /// `SDK_SAVE_READ` (`0xB1`): lê faixa (ou save inteiro, inclusive < 512 B como MBC7/TAMA5).
    pub fn read_save_range(
        &mut self,
        cart: &Cartridge,
        offset: u32,
        length: u32,
    ) -> Result<Vec<u8>, OperatorError> {
        let aligned_len = if Self::is_save_tail(cart, offset, length) {
            ((length / ALIGN) + 1) * ALIGN
        } else {
            Self::check_aligned_range(offset, length)?;
            length
        };
        let mut args = [0u8; 8];
        args[0..4].copy_from_slice(&offset.to_le_bytes());
        args[4..8].copy_from_slice(&aligned_len.to_le_bytes());
        let mut buf = vec![0u8; aligned_len as usize];
        let skip_wait_ms = (offset as u64).div_ceil(1024) * CRC_MS_PER_KIB;
        let got = self.transact(Xfer {
            op: Op::SaveRead,
            save_chip: cart.save_chip,
            rom_size: cart.rom_size,
            save_size: cart.save_size,
            args: &args,
            raw_cmd: None,
            out: Some(&mut buf),
            expect: aligned_len as usize,
            upload: None,
            done_timeout_ms: None,
            skip_wait_ms,
        })?;
        if got < aligned_len as usize {
            return Err(OperatorError::Protocol(format!(
                "SAVE_READ truncado: {got} de {aligned_len} bytes"
            )));
        }
        buf.truncate(length as usize);
        Ok(buf)
    }

    /// Lê o save completo do cartucho (`0..cart.save_size`).
    pub fn read_save(&mut self, cart: &Cartridge) -> Result<Vec<u8>, OperatorError> {
        if cart.save_size == 0 {
            return Err(OperatorError::DeviceStatus {
                status: Status::Unsupported,
                device_error: 0,
            });
        }
        self.read_save_range(cart, 0, cart.save_size)
    }

    /// `SDK_SAVE_CRC32` (`0xB3`): CRC-32 do save; para saves não múltiplos de 512 B,
    /// relê o save e calcula o CRC no host (comportamento oficial do SDK).
    pub fn save_crc32(
        &mut self,
        cart: &Cartridge,
        offset: u32,
        length: u32,
    ) -> Result<u32, OperatorError> {
        if Self::is_save_tail(cart, offset, length) {
            let reread = self.read_save_range(cart, offset, length)?;
            return Ok(crc32_zlib(&reread));
        }
        Self::check_aligned_range(offset, length)?;
        let mut args = [0u8; 8];
        args[0..4].copy_from_slice(&offset.to_le_bytes());
        args[4..8].copy_from_slice(&length.to_le_bytes());
        let mut raw_crc = [0u8; 4];
        let total_kib = (offset as u64 + length as u64).div_ceil(1024);
        let done_timeout = CRC_BASE_MS + total_kib * CRC_MS_PER_KIB;
        let skip_wait_ms = (offset as u64).div_ceil(1024) * CRC_MS_PER_KIB;
        let got = self.transact(Xfer {
            op: Op::SaveCrc32,
            save_chip: cart.save_chip,
            rom_size: cart.rom_size,
            save_size: cart.save_size,
            args: &args,
            raw_cmd: None,
            out: Some(&mut raw_crc),
            expect: 4,
            upload: None,
            done_timeout_ms: Some(done_timeout),
            skip_wait_ms,
        })?;
        if got < 4 {
            return Err(OperatorError::Protocol("SAVE_CRC32 truncado".into()));
        }
        Ok(u32::from_le_bytes(raw_crc))
    }

    /// `SDK_SAVE_WRITE` (`0xB2`): grava o save inteiro no cartucho (exige sessão aberta).
    /// Espera até 120 s (saves flash são apagados primeiro). Nunca reenvia automaticamente.
    pub fn write_save<F>(
        &mut self,
        cart: &Cartridge,
        data: &[u8],
        mut on_progress: Option<&mut F>,
    ) -> Result<(), OperatorError>
    where
        F: FnMut(u32, u32) -> bool,
    {
        if data.is_empty() {
            return Err(OperatorError::Argument("save vazio".into()));
        }
        self.transact_with_progress(
            Xfer {
                op: Op::SaveWrite,
                save_chip: cart.save_chip,
                rom_size: cart.rom_size,
                save_size: data.len() as u32,
                args: &[],
                raw_cmd: None,
                out: None,
                expect: 0,
                upload: Some(data),
                done_timeout_ms: Some(DONE_WRITE_TIMEOUT_MS),
                skip_wait_ms: 0,
            },
            on_progress.as_deref_mut(),
        )?;
        Ok(())
    }

    /// `SDK_RTC_READ` (`0xB4`): lê 64 bytes de registradores de relógio do cartucho.
    pub fn read_rtc(&mut self, cart: Option<&Cartridge>) -> Result<[u8; RTC_SIZE], OperatorError> {
        let mut pkt = [0u8; PACKET_SIZE];
        let got = self.transact(Xfer {
            op: Op::RtcRead,
            save_chip: cart.map_or(0, |c| c.save_chip),
            rom_size: 0,
            save_size: 0,
            args: &[],
            raw_cmd: None,
            out: Some(&mut pkt),
            expect: PACKET_SIZE,
            upload: None,
            done_timeout_ms: None,
            skip_wait_ms: 0,
        })?;
        if got == 0 {
            return Err(OperatorError::DeviceStatus {
                status: Status::Unsupported,
                device_error: 0,
            });
        }
        let mut out = [0u8; RTC_SIZE];
        out.copy_from_slice(&pkt[..RTC_SIZE]);
        Ok(out)
    }

    /// `SDK_RTC_WRITE` (`0xB5`): grava 64 bytes de registradores de relógio (exige sessão aberta).
    pub fn write_rtc(
        &mut self,
        cart: Option<&Cartridge>,
        raw: &[u8; RTC_SIZE],
    ) -> Result<(), OperatorError> {
        self.transact(Xfer {
            op: Op::RtcWrite,
            save_chip: cart.map_or(0, |c| c.save_chip),
            rom_size: 0,
            save_size: 0,
            args: &[],
            raw_cmd: None,
            out: None,
            expect: 0,
            upload: Some(raw),
            done_timeout_ms: Some(RTC_WRITE_TIMEOUT_MS),
            skip_wait_ms: 0,
        })?;
        Ok(())
    }

    /// `SDK_LED_SET` (`0xB8`): sobrescreve o LED do Operator (não exige sessão nem cartucho).
    pub fn set_led(&mut self, led: &LedConfig) -> Result<(), OperatorError> {
        let block = build_led_block(led);
        self.transact(Xfer {
            op: Op::LedSet,
            save_chip: 0,
            rom_size: 0,
            save_size: 0,
            args: &block,
            raw_cmd: None,
            out: None,
            expect: 0,
            upload: None,
            done_timeout_ms: None,
            skip_wait_ms: 0,
        })?;
        Ok(())
    }

    /// `SDK_LED_RELEASE` (`0xB9`): devolve o controle do LED ao firmware do Operator.
    pub fn release_led(&mut self) -> Result<(), OperatorError> {
        self.transact(Xfer {
            op: Op::LedRelease,
            save_chip: 0,
            rom_size: 0,
            save_size: 0,
            args: &[],
            raw_cmd: None,
            out: None,
            expect: 0,
            upload: None,
            done_timeout_ms: None,
            skip_wait_ms: 0,
        })?;
        Ok(())
    }

    /// `SDK_CAMERA_START` (`0xBA`): inicia captura da Pocket Camera (exige sessão, GB Operator).
    pub fn camera_start(&mut self) -> Result<(), OperatorError> {
        self.transact(Xfer {
            op: Op::CameraStart,
            save_chip: 0,
            rom_size: 0,
            save_size: 0,
            args: &[],
            raw_cmd: None,
            out: None,
            expect: 0,
            upload: None,
            done_timeout_ms: None,
            skip_wait_ms: 0,
        })?;
        Ok(())
    }

    /// `SDK_CAMERA_CAPTURE` (`0xBB`): captura um quadro 128x112 2bpp (3584 bytes).
    pub fn camera_capture(
        &mut self,
        settings: &CameraSettings,
    ) -> Result<[u8; CAMERA_FRAME_SIZE], OperatorError> {
        let raw_cmd = build_camera_capture_command(settings, 0);
        let mut frame = [0u8; CAMERA_FRAME_SIZE];
        let got = self.transact(Xfer {
            op: Op::CameraCapture,
            save_chip: 0,
            rom_size: 0,
            save_size: 0,
            args: &[],
            raw_cmd: Some(raw_cmd),
            out: Some(&mut frame),
            expect: CAMERA_FRAME_SIZE,
            upload: None,
            done_timeout_ms: None,
            skip_wait_ms: 0,
        })?;
        if got < CAMERA_FRAME_SIZE {
            return Err(OperatorError::Protocol(format!(
                "CAMERA_CAPTURE truncado: {got} de {CAMERA_FRAME_SIZE} bytes"
            )));
        }
        Ok(frame)
    }

    /// `SDK_CAMERA_STOP` (`0xBC`): encerra captura da Pocket Camera.
    pub fn camera_stop(&mut self) -> Result<(), OperatorError> {
        self.transact(Xfer {
            op: Op::CameraStop,
            save_chip: 0,
            rom_size: 0,
            save_size: 0,
            args: &[],
            raw_cmd: None,
            out: None,
            expect: 0,
            upload: None,
            done_timeout_ms: None,
            skip_wait_ms: 0,
        })?;
        Ok(())
    }

    /// `SDK_SENSOR_READ` (`0xBD`): lê sensor do cartucho (MBC7, GBA tilt/gyro/solar).
    pub fn read_sensor(&mut self) -> Result<SensorReading, OperatorError> {
        let mut raw = [0u8; PACKET_SIZE];
        let got = self.transact(Xfer {
            op: Op::SensorRead,
            save_chip: 0,
            rom_size: 0,
            save_size: 0,
            args: &[],
            raw_cmd: None,
            out: Some(&mut raw),
            expect: PACKET_SIZE,
            upload: None,
            done_timeout_ms: None,
            skip_wait_ms: 0,
        })?;
        parse_sensor_packet(&raw[..got])
    }

    /// `SDK_RUMBLE_SET` (`0xBE`): liga/desliga o motor de vibração do cartucho (exige sessão).
    pub fn set_rumble(&mut self, on: bool) -> Result<(), OperatorError> {
        let v = u8::from(on);
        self.transact(Xfer {
            op: Op::RumbleSet,
            save_chip: 0,
            rom_size: 0,
            save_size: 0,
            args: &[v],
            raw_cmd: None,
            out: None,
            expect: 0,
            upload: None,
            done_timeout_ms: None,
            skip_wait_ms: 0,
        })?;
        Ok(())
    }

    // -------------------------------------------------------------------------
    // Operações de alto nível seguindo exatamente os guias oficiais da Epilogue
    // -------------------------------------------------------------------------

    /// Verifica se o firmware fala o protocolo SDK v1 e possui o comando `op`.
    pub fn ensure_supported(&mut self, op: Op) -> Result<OperatorInfo, OperatorError> {
        let info = self.info()?;
        if info.protocol_version != PROTOCOL_VERSION {
            return Err(OperatorError::UnsupportedProtocol(info.protocol_version));
        }
        if !info.has(op) {
            return Err(OperatorError::DeviceStatus {
                status: Status::Unsupported,
                device_error: 0,
            });
        }
        Ok(info)
    }

    /// Lê apenas os blocos de cabeçalho da ROM (512 bytes) para identificar título,
    /// GB vs GBC e periféricos antes de fazer o dump completo.
    pub fn read_header_info(&mut self, cart: &Cartridge) -> Result<Option<CartHeaderInfo>, OperatorError> {
        if !cart.is_readable() || cart.rom_size < ALIGN {
            return Ok(None);
        }
        let mut no_cb: Option<&mut fn(u32, u32) -> bool> = None;
        match cart.platform {
            Platform::Gb => {
                let bytes = self.read_rom_range(cart, 0, ALIGN, no_cb.as_deref_mut())?;
                Ok(parse_gb_header(&bytes))
            }
            Platform::Gba => {
                let bytes = self.read_rom_range(cart, 0, ALIGN, no_cb.as_deref_mut())?;
                Ok(parse_gba_header(&bytes))
            }
            Platform::Snes => {
                let mut best: Option<(CartHeaderInfo, i32)> = None;
                for offset in [0x7E00u32, 0xFE00u32, 0x40FE00u32] {
                    if offset + ALIGN <= cart.rom_size {
                        if let Ok(block) =
                            self.read_rom_range(cart, offset, ALIGN, no_cb.as_deref_mut())
                        {
                            if let Some((info, score)) = parse_snes_header_from_block(&block) {
                                if best.as_ref().is_none_or(|(_, s)| score > *s) {
                                    best = Some((info, score));
                                }
                            }
                        }
                    }
                }
                Ok(best.map(|(i, _)| i))
            }
            _ => Ok(None),
        }
    }

    /// Carrega a ROM inteira do cartucho seguindo `operations/load-game`:
    /// 1. `session_begin()`
    /// 2. Lê em faixas de 64 KiB, chamando `cart_status()` + `same_cartridge()` após cada faixa
    /// 3. Compara CRC-32 local com `rom_crc32()` do Operator
    /// 4. `session_end()` em todos os caminhos (inclusive erro)
    pub fn load_game_verified<F>(
        &mut self,
        mut on_progress: F,
    ) -> Result<LoadedCartridgeRom, OperatorError>
    where
        F: FnMut(u32, u32) -> bool,
    {
        self.clear_cancel();
        let cart = self.session_begin()?;
        if !cart.is_readable() {
            let _ = self.session_end();
            return Err(OperatorError::DeviceStatus {
                status: Status::NoCartridge,
                device_error: 0,
            });
        }

        let res = (|| -> Result<LoadedCartridgeRom, OperatorError> {
            let total = cart.rom_size;
            let mut game = Vec::with_capacity(total as usize);
            let mut offset = 0u32;
            while offset < total {
                if self.cancel.load(Ordering::Acquire) {
                    return Err(OperatorError::Cancelled);
                }
                let len = (total - offset).min(DEFAULT_ROM_CHUNK_SIZE);
                let mut no_inner: Option<&mut fn(u32, u32) -> bool> = None;
                let chunk = self.read_rom_range(&cart, offset, len, no_inner.as_deref_mut())?;
                game.extend_from_slice(&chunk);

                let current = self.cart_status()?;
                if !current.header_valid || !cart.same_cartridge(&current) {
                    return Err(OperatorError::CartridgeChanged);
                }
                offset += len;
                if !on_progress(offset, total) {
                    return Err(OperatorError::Cancelled);
                }
            }
            let expected_crc = self.rom_crc32(&cart, 0, total)?;
            let actual_crc = crc32_zlib(&game);
            if actual_crc != expected_crc {
                return Err(OperatorError::CrcMismatch {
                    expected: expected_crc,
                    actual: actual_crc,
                });
            }
            Ok(LoadedCartridgeRom {
                cart: cart.clone(),
                bytes: game,
                crc32: actual_crc,
            })
        })();

        let end_res = self.session_end();
        match res {
            Ok(loaded) => {
                end_res?;
                Ok(loaded)
            }
            Err(err) => Err(err),
        }
    }

    /// Lê e verifica o save do cartucho seguindo `operations/load-save`:
    /// `cart_status` → `read_save` → `save_crc32` → `cart_status` + `same_cartridge` → CRC check.
    pub fn load_save_verified(&mut self) -> Result<LoadedCartridgeSave, OperatorError> {
        let cart = self.cart_status()?;
        if !cart.header_valid || cart.save_size == 0 {
            return Err(OperatorError::DeviceStatus {
                status: Status::Unsupported,
                device_error: 0,
            });
        }
        let bytes = self.read_save(&cart)?;
        let expected_crc = self.save_crc32(&cart, 0, cart.save_size)?;
        let after = self.cart_status()?;
        let actual_crc = crc32_zlib(&bytes);
        if bytes.len() != cart.save_size as usize
            || !after.header_valid
            || !cart.same_cartridge(&after)
        {
            return Err(OperatorError::CartridgeChanged);
        }
        if actual_crc != expected_crc {
            return Err(OperatorError::CrcMismatch {
                expected: expected_crc,
                actual: actual_crc,
            });
        }
        Ok(LoadedCartridgeSave {
            cart,
            bytes,
            crc32: actual_crc,
        })
    }

    /// Grava um save no cartucho seguindo todos os 9 passos de `operations/write-save`:
    /// 1. Recusa cartucho falso/flashcart/sem save ou tamanho incompatível.
    /// 2. Lê e verifica o save atual do cartucho (backup) + checa assinatura.
    /// 3. Persiste a cópia de recuperação (`persist_backup`).
    /// 4. Pede confirmação explícita (`confirm`), ANTES de abrir a sessão.
    /// 5. Abre sessão (`session_begin`) e confirma `same_cartridge`.
    /// 6. Relê o save dentro da sessão e compara byte a byte com o backup (protege contra
    ///    troca por outra cópia do mesmo jogo com a mesma assinatura).
    /// 7. Checa status novamente, grava (`write_save`), relê o save gravado, checa status
    ///    novamente e compara byte a byte com `replacement`.
    /// 8. Encerra a sessão em todos os caminhos (preservando o primeiro erro).
    pub fn restore_save_safe<PB, CF, PR>(
        &mut self,
        expected: &Cartridge,
        replacement: &[u8],
        mut persist_backup: PB,
        mut confirm: CF,
        mut on_progress: PR,
    ) -> Result<Vec<u8>, OperatorError>
    where
        PB: FnMut(&[u8]) -> Result<(), OperatorError>,
        CF: FnMut(&Cartridge, usize) -> bool,
        PR: FnMut(u32, u32) -> bool,
    {
        if !expected.is_save_writable() {
            return Err(OperatorError::NotWritable);
        }
        if replacement.len() != expected.save_size as usize {
            return Err(OperatorError::Argument(format!(
                "tamanho do save incompatível: esperado {} bytes, recebido {} bytes",
                expected.save_size,
                replacement.len()
            )));
        }

        self.clear_cancel();
        let now = self.cart_status()?;
        if !now.is_save_writable() || !expected.same_cartridge(&now) {
            return Err(OperatorError::CartridgeChanged);
        }

        // Passo 1-2: lê e verifica o save atual e persiste a cópia de segurança.
        let backup = self.read_save(expected)?;
        let expected_crc = self.save_crc32(expected, 0, expected.save_size)?;
        let actual_crc = crc32_zlib(&backup);
        if actual_crc != expected_crc {
            return Err(OperatorError::CrcMismatch {
                expected: expected_crc,
                actual: actual_crc,
            });
        }
        let after_backup = self.cart_status()?;
        if !after_backup.is_save_writable() || !expected.same_cartridge(&after_backup) {
            return Err(OperatorError::CartridgeChanged);
        }
        persist_backup(&backup)?;

        // Passo 3: confirmação ANTES de abrir a sessão.
        if !confirm(expected, replacement.len()) {
            return Err(OperatorError::Cancelled);
        }

        // Passo 4: abre a sessão.
        let cart = self.session_begin()?;
        let write_res = (|| -> Result<(), OperatorError> {
            if !cart.is_save_writable() || !expected.same_cartridge(&cart) {
                return Err(OperatorError::CartridgeChanged);
            }
            // Passo 5: confirma byte a byte que o cartucho ainda tem o mesmo save do backup.
            let current_save = self.read_save(&cart)?;
            if current_save != backup {
                return Err(OperatorError::CartridgeChanged);
            }
            // Passo 6: checa status e cancelamento imediatamente antes da gravação.
            let pre_write = self.cart_status()?;
            if !pre_write.is_save_writable() || !expected.same_cartridge(&pre_write) {
                return Err(OperatorError::CartridgeChanged);
            }
            if self.cancel.load(Ordering::Acquire) {
                return Err(OperatorError::Cancelled);
            }

            // Passo 7: grava o save completo.
            self.write_save(&cart, replacement, Some(&mut on_progress))?;

            // Passo 8: relê e compara byte a byte o que foi gravado.
            let written = self.read_save(&cart)?;
            let post_write = self.cart_status()?;
            if !post_write.header_valid || !expected.same_cartridge(&post_write) {
                return Err(OperatorError::CartridgeChanged);
            }
            if written != replacement {
                return Err(OperatorError::WriteVerificationFailed);
            }
            Ok(())
        })();

        // Passo 9: encerra a sessão mesmo em erro (preservando o primeiro erro).
        let end_res = self.session_end();
        match write_res {
            Ok(()) => {
                end_res?;
                Ok(backup)
            }
            Err(err) => Err(err),
        }
    }
}
