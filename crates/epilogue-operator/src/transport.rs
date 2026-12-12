//! Camada de transporte USB Serial (CDC ACM) e abstração `Transport` para testes.
//!
//! Referência oficial: <https://www.epilogue.co/developers/wire-protocol#transports>

use crate::types::{
    DetectedPort, DeviceKind, OperatorError, USB_PRODUCT_ID_GB_OPERATOR, USB_PRODUCT_ID_RESERVED,
    USB_PRODUCT_ID_SN_OPERATOR, USB_VENDOR_ID,
};
use serialport::{SerialPort, SerialPortType};
use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

/// Abstração de transporte de bytes com timeout por leitura.
pub trait Transport: Send {
    /// Lê até `buf.len()` bytes dentro de `timeout`.
    /// Retorna `Ok(0)` em timeout (sem erro de I/O).
    fn read_timeout(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize>;

    /// Envia todos os bytes de `buf` para o dispositivo.
    fn write_all(&mut self, buf: &[u8]) -> io::Result<()>;

    /// Identificador legível da porta/transporte (ex.: `COM4`, `/dev/ttyACM0`, `mock`).
    fn port_name(&self) -> &str;
}

/// Lista portas seriais candidatas a Epilogue Operator no sistema.
///
/// - No Windows e Linux, filtra portas USB com VID `0x16D0` e PIDs conhecidos
///   (`0x123D` GB Operator, `0x123E` SN Operator, `0x134D` reservado).
/// - No Linux, também inclui `/dev/ttyACM*` cujos IDs USB não puderem ser lidos
///   (mesmo comportamento de `opsdk_list_ports()`).
/// - No macOS, inclui portas `/dev/cu.usbmodem*` quando os IDs USB coincidem ou
///   estão ausentes.
pub fn list_operator_ports() -> Vec<DetectedPort> {
    let Ok(ports) = serialport::available_ports() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for info in ports {
        match info.port_type {
            SerialPortType::UsbPort(usb) => {
                if usb.vid != USB_VENDOR_ID {
                    continue;
                }
                let hint = match usb.pid {
                    USB_PRODUCT_ID_GB_OPERATOR => Some(DeviceKind::GbOperator),
                    USB_PRODUCT_ID_SN_OPERATOR => Some(DeviceKind::SnOperator),
                    USB_PRODUCT_ID_RESERVED => Some(DeviceKind::N64Operator),
                    _ => None,
                };
                if hint.is_none() {
                    continue;
                }
                out.push(DetectedPort {
                    port_name: info.port_name,
                    vid: Some(usb.vid),
                    pid: Some(usb.pid),
                    device_hint: hint,
                    serial_number: usb.serial_number,
                    product: usb.product,
                });
            }
            _ => {
                #[cfg(target_os = "linux")]
                if info.port_name.starts_with("/dev/ttyACM") {
                    out.push(DetectedPort {
                        port_name: info.port_name,
                        vid: None,
                        pid: None,
                        device_hint: None,
                        serial_number: None,
                        product: None,
                    });
                }
                #[cfg(target_os = "macos")]
                if info.port_name.starts_with("/dev/cu.usbmodem") {
                    out.push(DetectedPort {
                        port_name: info.port_name,
                        vid: None,
                        pid: None,
                        device_hint: None,
                        serial_number: None,
                        product: None,
                    });
                }
            }
        }
    }
    out
}

/// Transporte real sobre porta serial CDC ACM (115200 baud, sem controle de fluxo).
pub struct SerialTransport {
    port: Box<dyn SerialPort>,
    name: String,
    current_timeout: Duration,
}

impl SerialTransport {
    /// Abre uma porta serial específica pelo caminho/nome (ex.: `COM3`, `/dev/ttyACM0`).
    pub fn open(port_name: &str) -> Result<Self, OperatorError> {
        let initial_timeout = Duration::from_millis(500);
        let mut port = serialport::new(port_name, 115_200)
            .timeout(initial_timeout)
            .open()
            .map_err(|e| match e.kind() {
                serialport::ErrorKind::NoDevice => OperatorError::NoDevice,
                _ => OperatorError::Io(io::Error::other(e)),
            })?;
        // Algumas placas CDC ACM exigem DTR ligado para transmitir (mesmo que opsdk_serial_win32).
        let _ = port.write_data_terminal_ready(true);
        Ok(Self {
            port,
            name: port_name.to_owned(),
            current_timeout: initial_timeout,
        })
    }
}

impl Transport for SerialTransport {
    fn read_timeout(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        let effective = if timeout.is_zero() {
            Duration::from_millis(1)
        } else {
            timeout
        };
        if self.current_timeout != effective {
            self.port
                .set_timeout(effective)
                .map_err(io::Error::other)?;
            self.current_timeout = effective;
        }
        let deadline = Instant::now() + effective;
        loop {
            match self.port.read(buf) {
                Ok(n) => return Ok(n),
                Err(e) if e.kind() == io::ErrorKind::TimedOut => return Ok(0),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                    if Instant::now() >= deadline {
                        return Ok(0);
                    }
                    continue;
                }
                Err(e) => return Err(e),
            }
        }
    }

    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        self.port.write_all(buf)?;
        self.port.flush()
    }

    fn port_name(&self) -> &str {
        &self.name
    }
}
