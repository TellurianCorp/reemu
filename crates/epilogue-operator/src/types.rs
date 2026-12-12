//! Tipos públicos do Epilogue Operator SDK (Wire Protocol v1).
//!
//! Referência oficial:
//! - <https://www.epilogue.co/developers/wire-protocol>
//! - <https://www.epilogue.co/developers/sdk/c>
//! - <https://www.epilogue.co/developers/operations/peripherals>
//! - <https://www.epilogue.co/developers/operations/rtc>

use serde::{Deserialize, Serialize};
use std::io;
use thiserror::Error;

/// Versão do protocolo SDK implementada por esta crate.
pub const PROTOCOL_VERSION: u16 = 1;
/// Alinhamento de offset/comprimento para leituras e CRCs (512 bytes).
pub const ALIGN: u32 = 512;
/// Tamanho do pacote de comando / bloco de upload (64 bytes).
pub const COMMAND_SIZE: usize = 64;
/// Tamanho do pacote de resposta/dados (512 bytes).
pub const PACKET_SIZE: usize = 512;
/// Tamanho da assinatura de cartucho (512 bytes).
pub const SIGNATURE_SIZE: usize = 512;
/// Tamanho do buffer de registradores do relógio RTC (64 bytes).
pub const RTC_SIZE: usize = 64;
/// Tamanho de um quadro cru da Pocket Camera (128x112 2bpp em tiles = 3584 bytes).
pub const CAMERA_FRAME_SIZE: usize = 3584;
/// Largura em pixels de um quadro da Pocket Camera.
pub const CAMERA_WIDTH: u32 = 128;
/// Altura em pixels de um quadro da Pocket Camera.
pub const CAMERA_HEIGHT: u32 = 112;

/// USB Vendor ID compartilhado pelos Operators da Epilogue (`0x16D0`).
pub const USB_VENDOR_ID: u16 = 0x16D0;
/// USB Product ID do GB Operator (`0x123D`).
pub const USB_PRODUCT_ID_GB_OPERATOR: u16 = 0x123D;
/// USB Product ID do SN Operator (`0x123E`).
pub const USB_PRODUCT_ID_SN_OPERATOR: u16 = 0x123E;
/// USB Product ID reservado (próximo Operator, `0x134D`).
pub const USB_PRODUCT_ID_RESERVED: u16 = 0x134D;

/// Opcodes do SDK (espaço `0xA0..=0xBF`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum Op {
    Ping = 0xA0,
    GetInfo = 0xA1,
    CartStatus = 0xA2,
    SessionBegin = 0xA4,
    SessionEnd = 0xA5,
    RomRead = 0xA8,
    RomCrc32 = 0xA9,
    SaveRead = 0xB1,
    SaveWrite = 0xB2,
    SaveCrc32 = 0xB3,
    RtcRead = 0xB4,
    RtcWrite = 0xB5,
    LedSet = 0xB8,
    LedRelease = 0xB9,
    CameraStart = 0xBA,
    CameraCapture = 0xBB,
    CameraStop = 0xBC,
    SensorRead = 0xBD,
    RumbleSet = 0xBE,
}

impl Op {
    pub const fn code(self) -> u8 {
        self as u8
    }

    /// Bit correspondente na máscara `capabilities` de `GET_INFO` (bit `n` = `0xA0 + n`).
    pub const fn capability_bit(self) -> u32 {
        1u32 << (self as u8 - 0xA0)
    }

    /// Comandos somente-leitura que o SDK pode reenviar uma única vez se encontrar
    /// resposta obsoleta antes de `READY`. Comandos mutáveis NUNCA são reenviados.
    pub const fn is_read_only(self) -> bool {
        matches!(
            self,
            Self::Ping
                | Self::GetInfo
                | Self::CartStatus
                | Self::RomRead
                | Self::RomCrc32
                | Self::SaveRead
                | Self::SaveCrc32
                | Self::RtcRead
                | Self::SensorRead
        )
    }
}

/// Códigos de status devolvidos pelo Operator no pacote `DONE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Status {
    Ok,
    UnknownCommand,
    Unsupported,
    BadArgument,
    NoCartridge,
    CartUnstable,
    Aborted,
    Timeout,
    NotPermitted,
    NoSession,
    CartError,
    Unknown(u8),
}

impl Status {
    pub const fn from_byte(b: u8) -> Self {
        match b {
            0x00 => Self::Ok,
            0x01 => Self::UnknownCommand,
            0x02 => Self::Unsupported,
            0x03 => Self::BadArgument,
            0x04 => Self::NoCartridge,
            0x05 => Self::CartUnstable,
            0x06 => Self::Aborted,
            0x07 => Self::Timeout,
            0x09 => Self::NotPermitted,
            0x0B => Self::NoSession,
            0x0C => Self::CartError,
            other => Self::Unknown(other),
        }
    }

    pub const fn code(self) -> u8 {
        match self {
            Self::Ok => 0x00,
            Self::UnknownCommand => 0x01,
            Self::Unsupported => 0x02,
            Self::BadArgument => 0x03,
            Self::NoCartridge => 0x04,
            Self::CartUnstable => 0x05,
            Self::Aborted => 0x06,
            Self::Timeout => 0x07,
            Self::NotPermitted => 0x09,
            Self::NoSession => 0x0B,
            Self::CartError => 0x0C,
            Self::Unknown(v) => v,
        }
    }
}

/// Erros da camada de comunicação ou validação do Operator.
#[derive(Debug, Error)]
pub enum OperatorError {
    #[error("nenhum Epilogue Operator encontrado")]
    NoDevice,
    #[error("firmware do Operator sem suporte ao SDK (atualize pelo Epilogue Playback)")]
    FirmwareWithoutSdk,
    #[error("versão de protocolo do SDK não suportada: {0} (esperado {PROTOCOL_VERSION})")]
    UnsupportedProtocol(u16),
    #[error("status do Operator: {status:?} (erro interno: {device_error:#04x})")]
    DeviceStatus { status: Status, device_error: u8 },
    #[error("pacote de erro do dispositivo: {0:#04x}")]
    DeviceError(u8),
    #[error("tempo esgotado aguardando resposta do Operator")]
    Timeout,
    #[error("erro de protocolo: {0}")]
    Protocol(String),
    #[error("argumento inválido: {0}")]
    Argument(String),
    #[error("o cartucho mudou ou perdeu contato durante a operação")]
    CartridgeChanged,
    #[error("falha na verificação de integridade CRC-32 (esperado {expected:#010x}, lido {actual:#010x})")]
    CrcMismatch { expected: u32, actual: u32 },
    #[error("verificação pós-gravação falhou; o backup local foi preservado")]
    WriteVerificationFailed,
    #[error("operação recusada: cartucho não gravável (falso, flashcart ou sem save)")]
    NotWritable,
    #[error("operação cancelada pelo usuário")]
    Cancelled,
    #[error("erro de I/O: {0}")]
    Io(#[from] io::Error),
}

impl OperatorError {
    pub fn is_status(&self, expected: Status) -> bool {
        matches!(self, Self::DeviceStatus { status, .. } if *status == expected)
    }
}

/// Modelo do hardware Operator reportado em `GET_INFO`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DeviceKind {
    GbOperator,
    SnOperator,
    N64Operator,
    Unknown(u8),
}

impl DeviceKind {
    pub const fn from_device_id(id: u8) -> Self {
        match id {
            0 => Self::GbOperator,
            1 => Self::SnOperator,
            2 => Self::N64Operator,
            other => Self::Unknown(other),
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::GbOperator => "GB Operator",
            Self::SnOperator => "SN Operator",
            Self::N64Operator => "N64 Operator",
            Self::Unknown(_) => "Epilogue Operator",
        }
    }
}

/// Informações retornadas por `SDK_GET_INFO` (`0xA1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OperatorInfo {
    pub protocol_version: u16,
    pub device_id: u8,
    pub device_kind: DeviceKind,
    pub board_revision: u8,
    pub app_version: [u8; 3],
    pub sys_version: [u8; 3],
    pub capabilities: u32,
    pub serial: String,
    pub session_idle_timeout_secs: u16,
}

impl OperatorInfo {
    /// Verdadeiro quando o firmware declara suporte ao comando `op`.
    pub const fn has(&self, op: Op) -> bool {
        (self.capabilities & op.capability_bit()) != 0
    }

    pub fn firmware_string(&self) -> String {
        format!(
            "{}.{}.{}",
            self.app_version[0], self.app_version[1], self.app_version[2]
        )
    }

    pub fn sys_firmware_string(&self) -> String {
        format!(
            "{}.{}.{}",
            self.sys_version[0], self.sys_version[1], self.sys_version[2]
        )
    }
}

/// Plataforma física do cartucho reportada no nibble alto de `raw[0x02]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Platform {
    Empty,
    Gb,
    Gba,
    Snes,
    N64,
    Unknown,
}

impl Platform {
    pub const fn from_masked(val: u8) -> Self {
        match val {
            0x00 => Self::Empty,
            0x20 => Self::Gb,
            0x30 => Self::Gba,
            0x50 => Self::Snes,
            0x60 => Self::N64,
            _ => Self::Unknown,
        }
    }

    pub const fn to_masked(self) -> u8 {
        match self {
            Self::Empty => 0x00,
            Self::Gb => 0x20,
            Self::Gba => 0x30,
            Self::Snes => 0x50,
            Self::N64 => 0x60,
            Self::Unknown => 0xE0,
        }
    }

    /// Extensão padrão de arquivo de ROM usada pelo ReEmu/libretro.
    pub const fn default_extension(self, is_gbc: bool) -> &'static str {
        match self {
            Self::Gb => {
                if is_gbc {
                    "gbc"
                } else {
                    "gb"
                }
            }
            Self::Gba => "gba",
            Self::Snes => "sfc",
            Self::N64 => "z64",
            Self::Empty | Self::Unknown => "bin",
        }
    }

    /// `system_id` canônico do catálogo do ReEmu.
    pub const fn reemu_system_id(self, is_gbc: bool) -> Option<&'static str> {
        match self {
            Self::Gb => Some(if is_gbc { "gbc" } else { "gb" }),
            Self::Gba => Some("gba"),
            Self::Snes => Some("snes"),
            Self::N64 => Some("n64"),
            Self::Empty | Self::Unknown => None,
        }
    }
}

/// Assinatura de cartucho decodificada de `SDK_CART_STATUS` (`0xA2`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cartridge {
    pub raw: [u8; SIGNATURE_SIZE],
    pub platform: Platform,
    pub type_byte: u8,
    pub flashcart: bool,
    pub counterfeit: bool,
    pub header_valid: bool,
    pub checksum_valid: bool,
    pub rom_size: u32,
    pub save_size: u32,
    pub save_chip_type: u8,
    pub save_chip: u8,
    pub revision: u8,
    pub region: u8,
    pub header_bytes: [u8; 7],
}

impl Cartridge {
    /// Compara duas assinaturas exatamente como `opsdk_same_cartridge()`.
    pub fn same_cartridge(&self, other: &Self) -> bool {
        self.type_byte == other.type_byte
            && self.rom_size == other.rom_size
            && self.save_size == other.save_size
            && self.save_chip_type == other.save_chip_type
            && self.revision == other.revision
            && self.region == other.region
            && self.header_bytes == other.header_bytes
    }

    /// Verdadeiro quando o cartucho está pronto para leitura de ROM.
    pub fn is_readable(&self) -> bool {
        self.header_valid
            && self.rom_size > 0
            && matches!(
                self.platform,
                Platform::Gb | Platform::Gba | Platform::Snes | Platform::N64
            )
    }

    /// Verdadeiro quando o cartucho aceita gravação segura de save (não falso,
    /// não flashcart, cabeçalho válido, save > 0).
    pub fn is_save_writable(&self) -> bool {
        self.header_valid && !self.flashcart && !self.counterfeit && self.save_size > 0
    }

    /// Chave estável em hex identificando a assinatura do jogo (não a cópia física individual).
    pub fn signature_fingerprint(&self) -> String {
        format!(
            "{:02x}-{:08x}-{:08x}-{:02x}-{:02x}-{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            self.type_byte,
            self.rom_size,
            self.save_size,
            self.save_chip_type,
            self.revision,
            self.region,
            self.header_bytes[0],
            self.header_bytes[1],
            self.header_bytes[2],
            self.header_bytes[3],
            self.header_bytes[4],
            self.header_bytes[5],
            self.header_bytes[6],
        )
    }
}

/// Tipo de sensor físico reportado por `SDK_SENSOR_READ` (`0xBD`, GB Operator).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SensorKind {
    Mbc7Accel,
    GbaTilt,
    GbaGyro,
    GbaSolar,
    Unknown(u8),
}

impl SensorKind {
    pub const fn from_byte(b: u8) -> Self {
        match b {
            0x01 => Self::Mbc7Accel,
            0x02 => Self::GbaTilt,
            0x03 => Self::GbaGyro,
            0x04 => Self::GbaSolar,
            other => Self::Unknown(other),
        }
    }

    pub const fn to_byte(self) -> u8 {
        match self {
            Self::Mbc7Accel => 0x01,
            Self::GbaTilt => 0x02,
            Self::GbaGyro => 0x03,
            Self::GbaSolar => 0x04,
            Self::Unknown(v) => v,
        }
    }
}

/// Leitura crua de sensor de cartucho (`SDK_SENSOR_READ`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SensorReading {
    pub kind: SensorKind,
    pub x: u16,
    pub y: u16,
    pub z: u16,
}

/// Efeitos de cor/luminosidade suportados por `SDK_LED_SET` (`0xB8`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LedEffect {
    Off,
    Constant,
    Square,
    Sawtooth,
    Triangle,
    Sine,
    AlwaysOn,
}

impl LedEffect {
    pub const fn code(self) -> u8 {
        match self {
            Self::Off => 0x00,
            Self::Constant => 0x10,
            Self::Square => 0x20,
            Self::Sawtooth => 0x21,
            Self::Triangle => 0x22,
            Self::Sine => 0x30,
            Self::AlwaysOn => 0xFF,
        }
    }
}

/// Configuração completa do LED do Operator (`opsdk_led_t`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LedConfig {
    pub primary: [u8; 3],
    pub secondary: [u8; 3],
    pub color_effect: LedEffect,
    pub color_duty: u8,
    pub light_effect: LedEffect,
    pub light_duty: u8,
    pub offset: u8,
    pub period_ms: u16,
}

impl LedConfig {
    /// LED azul pulsante suave (leitura de cartucho).
    pub const fn reading() -> Self {
        Self {
            primary: [40, 120, 255],
            secondary: [0, 0, 0],
            color_effect: LedEffect::Constant,
            color_duty: 0,
            light_effect: LedEffect::Sine,
            light_duty: 0,
            offset: 0,
            period_ms: 1400,
        }
    }

    /// LED âmbar pulsante (gravação de save em andamento — não remover!).
    pub const fn writing() -> Self {
        Self {
            primary: [255, 160, 20],
            secondary: [0, 0, 0],
            color_effect: LedEffect::Constant,
            color_duty: 0,
            light_effect: LedEffect::Triangle,
            light_duty: 0,
            offset: 0,
            period_ms: 800,
        }
    }

    /// LED verde constante suave (jogo rodando / pronto).
    pub const fn playing() -> Self {
        Self {
            primary: [32, 200, 110],
            secondary: [0, 0, 0],
            color_effect: LedEffect::Constant,
            color_duty: 0,
            light_effect: LedEffect::AlwaysOn,
            light_duty: 0,
            offset: 0,
            period_ms: 0,
        }
    }

    /// LED vermelho rápido (erro de leitura/gravação).
    pub const fn error() -> Self {
        Self {
            primary: [240, 48, 48],
            secondary: [0, 0, 0],
            color_effect: LedEffect::Constant,
            color_duty: 0,
            light_effect: LedEffect::Square,
            light_duty: 128,
            offset: 0,
            period_ms: 500,
        }
    }
}

/// Parâmetros de captura da Game Boy Pocket Camera (`opsdk_camera_t`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CameraSettings {
    pub exposure: u16,
    pub gain: u8,
    pub vertical_edge: bool,
    pub edge_operation: u8,
    pub edge_ratio: u8,
    pub invert: bool,
    pub vref: u8,
    pub zero_calibration: bool,
    pub output_ref_voltage: u8,
    pub matrix: Vec<u8>,
}

impl Default for CameraSettings {
    /// Valores exatos de `opsdk_camera_defaults()` (`operator-sdk-c/src/opsdk.c`).
    fn default() -> Self {
        Self {
            exposure: 0x1000,
            gain: 0,
            vertical_edge: false,
            edge_operation: 0,
            edge_ratio: 0x40,
            invert: false,
            vref: 0x03,
            zero_calibration: true,
            output_ref_voltage: 0,
            matrix: build_camera_matrix(0x12, 0x82).to_vec(),
        }
    }
}

/// Constrói a matriz de dither 4x4x3 (48 bytes) da Pocket Camera (`cameraMatrix(slope, offset)`).
pub fn build_camera_matrix(slope: u8, offset: u8) -> [u8; 48] {
    const LAYOUT: [usize; 16] = [
        0, 30, 24, 6, 15, 45, 39, 21, 12, 42, 36, 18, 3, 33, 27, 9,
    ];
    let mut matrix = [0u8; 48];
    let mut q = [0u8; 4];
    for (i, slot) in q.iter_mut().enumerate() {
        let v = (offset as u16) + (i as u16) * (slope as u16);
        *slot = v.min(255) as u8;
    }
    for comp in 0..3 {
        let mut acc = (q[comp] as u16) << 4;
        let inc = (q[comp + 1].saturating_sub(q[comp])) as u16;
        for &pos in &LAYOUT {
            matrix[comp + pos] = (acc >> 4) as u8;
            acc = acc.wrapping_add(inc);
        }
    }
    matrix
}

/// Decodifica um quadro 2bpp em tiles da Pocket Camera (3584 bytes, 16x14 tiles de 8x8)
/// para 128x112 pixels em escala de cinza (`255` = branco, `0` = preto).
pub fn decode_camera_frame(raw: &[u8; CAMERA_FRAME_SIZE]) -> Vec<u8> {
    const SHADES: [u8; 4] = [255, 170, 85, 0];
    let mut out = vec![0u8; (CAMERA_WIDTH * CAMERA_HEIGHT) as usize];
    for tile_y in 0..14usize {
        for tile_x in 0..16usize {
            let tile_idx = tile_y * 16 + tile_x;
            let base = tile_idx * 16;
            for row in 0..8usize {
                let lo = raw[base + row * 2];
                let hi = raw[base + row * 2 + 1];
                let y = tile_y * 8 + row;
                for col in 0..8usize {
                    let bit = 7 - col;
                    let color = (((hi >> bit) & 1) << 1) | ((lo >> bit) & 1);
                    let x = tile_x * 8 + col;
                    out[y * (CAMERA_WIDTH as usize) + x] = SHADES[color as usize];
                }
            }
        }
    }
    out
}

/// Converte um quadro decodificado da Pocket Camera (128x112 cinza) em XRGB8888
/// pronto para `retro_camera_frame_raw_framebuffer_t` (libretro.h).
pub fn camera_gray_to_xrgb8888(gray: &[u8]) -> Vec<u32> {
    gray.iter()
        .map(|&v| {
            let c = v as u32;
            0xFF00_0000 | (c << 16) | (c << 8) | c
        })
        .collect()
}

/// Relógio Epson RTC-4513 de cartuchos SNES SPC7110 (`opsdk_rtc4513_t`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rtc4513 {
    pub year: u8,
    pub month: u8,
    pub day: u8,
    pub weekday: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub hour12: bool,
    pub stopped: bool,
    pub calendar: bool,
    pub lost_power: bool,
    pub valid: bool,
}

impl Rtc4513 {
    pub fn in_range(&self) -> bool {
        self.year <= 99
            && (1..=12).contains(&self.month)
            && (1..=31).contains(&self.day)
            && self.weekday <= 6
            && self.hour <= 23
            && self.minute <= 59
            && self.second <= 59
    }
}

/// Porta serial detectada como candidata a Epilogue Operator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DetectedPort {
    pub port_name: String,
    pub vid: Option<u16>,
    pub pid: Option<u16>,
    pub device_hint: Option<DeviceKind>,
    pub serial_number: Option<String>,
    pub product: Option<String>,
}
