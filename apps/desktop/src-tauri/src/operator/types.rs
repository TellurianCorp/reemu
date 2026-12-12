//! DTOs e preferências da integração com o Epilogue Operator (GB Operator / SN Operator).

use serde::{Deserialize, Serialize};

/// Preferências persistidas em `<dados>/operator-settings.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS), ts(export, rename = "OperatorPrefs"))]
pub struct OperatorPrefs {
    /// Controla automaticamente o LED do Operator durante leitura, jogo e gravação.
    pub led_feedback: bool,
    /// Cria uma cópia de segurança local do save do cartucho antes de abrir o jogo.
    pub auto_backup_on_play: bool,
    /// Mantém a sessão aberta durante o jogo para rumble, sensores e Pocket Camera (GB Operator).
    pub enable_peripherals: bool,
    /// Porta serial preferida (`None` = detecção automática).
    pub preferred_port: Option<String>,
}

impl Default for OperatorPrefs {
    fn default() -> Self {
        Self {
            led_feedback: true,
            auto_backup_on_play: true,
            enable_peripherals: true,
            preferred_port: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS), ts(export, rename = "OperatorPort"))]
pub struct OperatorPortDto {
    pub port_name: String,
    pub device_hint: Option<String>,
    pub serial_number: Option<String>,
    pub product: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS), ts(export, rename = "OperatorCapabilities"))]
pub struct OperatorCapabilitiesDto {
    pub rom_read: bool,
    pub save_read: bool,
    pub save_write: bool,
    pub rtc_read: bool,
    pub rtc_write: bool,
    pub led: bool,
    pub camera: bool,
    pub sensor: bool,
    pub rumble: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS), ts(export, rename = "OperatorCartridge"))]
pub struct CartridgeStatusDto {
    pub platform: String,
    pub system_id: Option<String>,
    pub title: String,
    pub game_code: Option<String>,
    pub header_valid: bool,
    pub checksum_valid: bool,
    pub rom_size: u32,
    pub save_size: u32,
    pub flashcart: bool,
    pub counterfeit: bool,
    pub writable: bool,
    pub has_rtc: bool,
    pub has_rumble: bool,
    pub has_sensor: bool,
    pub is_pocket_camera: bool,
    pub fingerprint: String,
    pub recommended_core_id: Option<String>,
    pub available_cores: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS), ts(export, rename = "OperatorActivePlay"))]
pub struct ActiveCartridgePlayDto {
    pub title: String,
    pub system_id: String,
    pub core_id: String,
    pub fingerprint: String,
    pub rom_crc32: String,
    pub has_save: bool,
    pub save_writable: bool,
    pub peripherals_active: bool,
    pub working_save_path: String,
    pub backup_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS), ts(export, rename = "OperatorStatus"))]
pub struct OperatorStatusDto {
    pub connected: bool,
    pub port_name: Option<String>,
    pub detected_ports: Vec<OperatorPortDto>,
    pub device_kind: Option<String>,
    pub device_name: Option<String>,
    pub serial: Option<String>,
    pub firmware: Option<String>,
    pub sys_firmware: Option<String>,
    pub protocol_version: Option<u16>,
    pub firmware_outdated: bool,
    pub capabilities: OperatorCapabilitiesDto,
    pub cartridge: Option<CartridgeStatusDto>,
    pub active_play: Option<ActiveCartridgePlayDto>,
    pub busy: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS), ts(export, rename = "OperatorProgress"))]
pub struct OperatorProgressDto {
    pub phase: String,
    pub done: u32,
    pub total: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS), ts(export, rename = "OperatorLaunchResult"))]
pub struct OperatorLaunchResultDto {
    pub title: String,
    pub system_id: String,
    pub core_id: String,
    pub base_width: u32,
    pub base_height: u32,
    pub fps: f64,
    pub sample_rate: f64,
    pub aspect_ratio: f32,
    pub rom_crc32: String,
    pub save_loaded: bool,
    pub backup_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS), ts(export, rename = "OperatorBackupResult"))]
pub struct OperatorBackupResultDto {
    pub rom_path: Option<String>,
    pub save_path: Option<String>,
    pub rom_crc32: Option<String>,
    pub save_crc32: Option<String>,
    pub imported_rom_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS), ts(export, rename = "OperatorWriteSaveResult"))]
pub struct OperatorWriteSaveResultDto {
    pub bytes_written: u32,
    pub backup_path: String,
    pub verified: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS), ts(export, rename = "OperatorRtc4513"))]
pub struct OperatorRtc4513Dto {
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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS), ts(export, rename = "OperatorRtcInfo"))]
pub struct OperatorRtcInfoDto {
    pub supported: bool,
    pub kind: String,
    pub raw_hex: String,
    pub rtc4513: Option<OperatorRtc4513Dto>,
    pub can_sync_system_time: bool,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS), ts(export, rename = "OperatorBackupEntry"))]
pub struct OperatorBackupEntryDto {
    pub file_name: String,
    pub path: String,
    pub size_bytes: u64,
    pub modified_unix: i64,
    pub kind: String,
}
