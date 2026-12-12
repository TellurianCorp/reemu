//! Integração desktop com o Epilogue Operator SDK (GB Operator / SN Operator).
//!
//! Referências oficiais:
//! - <https://www.epilogue.co/developers>
//! - <https://www.epilogue.co/developers/core-concepts>
//! - <https://www.epilogue.co/developers/operations/load-game>
//! - <https://www.epilogue.co/developers/operations/load-save>
//! - <https://www.epilogue.co/developers/operations/write-save>
//! - <https://www.epilogue.co/developers/operations/rtc>
//! - <https://www.epilogue.co/developers/operations/peripherals>

pub mod peripherals;
pub mod types;

use crate::app_error::AppError;
use crate::commands::AppState;
use chrono::{Datelike, Local, Timelike};
use domain::core_options::CoreOptionsStore;
use domain::library::RomRepository;
use emu_session::CartridgeLoadOptions;
use epilogue_operator::{
    crc32_zlib, decode_rtc4513, encode_rtc4513, list_operator_ports, CartHeaderInfo, Cartridge,
    DeviceKind, LedConfig, LedEffect, Op, Operator, OperatorError, OperatorInfo, Platform, Rtc4513,
    SerialTransport, Status, PROTOCOL_VERSION, RTC_SIZE,
};
use peripherals::PeripheralBridgeHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter, Manager, State};
use types::*;

const PREFS_FILE: &str = "operator-settings.json";
pub const OPERATOR_EVENT_PROGRESS: &str = "operator-progress";
pub const OPERATOR_EVENT_STATUS: &str = "operator-status-changed";

struct ActiveCartridgeSession {
    port_name: String,
    cart: Cartridge,
    title: String,
    system_id: String,
    core_id: String,
    rom_crc32: u32,
    fingerprint: String,
    temp_rom_dir: PathBuf,
    working_save_path: PathBuf,
    backup_path: Option<PathBuf>,
    bridge: Option<PeripheralBridgeHandle>,
}

/// Estado gerenciado pelo Tauri para o subsistema do Epilogue Operator.
pub struct OperatorState {
    busy: AtomicBool,
    cancel: Mutex<Option<Arc<AtomicBool>>>,
    active: Mutex<Option<ActiveCartridgeSession>>,
    prefs: Mutex<Option<OperatorPrefs>>,
}

impl Default for OperatorState {
    fn default() -> Self {
        Self::new()
    }
}

impl OperatorState {
    pub fn new() -> Self {
        Self {
            busy: AtomicBool::new(false),
            cancel: Mutex::new(None),
            active: Mutex::new(None),
            prefs: Mutex::new(None),
        }
    }

    fn try_begin_busy(&self) -> Result<BusyGuard<'_>, AppError> {
        if self
            .busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(AppError::from(
                "O Epilogue Operator já está ocupado em outra operação.",
            ));
        }
        Ok(BusyGuard { state: self })
    }
}

struct BusyGuard<'a> {
    state: &'a OperatorState,
}

impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        *self
            .state
            .cancel
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = None;
        self.state.busy.store(false, Ordering::Release);
    }
}

fn data_root(state: &AppState) -> PathBuf {
    state
        .save_dir
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| state.save_dir.clone())
}

fn operator_dir(state: &AppState) -> PathBuf {
    data_root(state).join("operator")
}

fn backups_dir(state: &AppState) -> PathBuf {
    operator_dir(state).join("backups")
}

fn working_saves_dir(state: &AppState) -> PathBuf {
    operator_dir(state).join("working")
}

fn dumps_dir(state: &AppState) -> PathBuf {
    operator_dir(state).join("dumps")
}

fn load_prefs(app: &AppHandle) -> OperatorPrefs {
    let op_state = app.state::<OperatorState>();
    if let Some(cached) = op_state
        .prefs
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
    {
        return cached;
    }
    let path = data_root(app.state::<AppState>().inner()).join(PREFS_FILE);
    let prefs = std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str::<OperatorPrefs>(&s).ok())
        .unwrap_or_default();
    *op_state.prefs.lock().unwrap_or_else(|p| p.into_inner()) = Some(prefs.clone());
    prefs
}

fn save_prefs(app: &AppHandle, prefs: &OperatorPrefs) -> Result<(), AppError> {
    let path = data_root(app.state::<AppState>().inner()).join(PREFS_FILE);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| AppError::from(e.to_string()))?;
    }
    let json = serde_json::to_string_pretty(prefs).map_err(|e| AppError::from(e.to_string()))?;
    std::fs::write(&path, json).map_err(|e| AppError::from(e.to_string()))?;
    *app.state::<OperatorState>()
        .prefs
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = Some(prefs.clone());
    Ok(())
}

fn open_operator(prefs: &OperatorPrefs) -> Result<Operator<SerialTransport>, OperatorError> {
    if let Some(port) = prefs
        .preferred_port
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Operator::open_port(port)
    } else {
        Operator::open_auto()
    }
}

fn sanitize_filename(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = clean.trim().trim_matches('.');
    if trimmed.is_empty() {
        "cartridge".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn candidate_cores_for_system(system_id: &str) -> &'static [&'static str] {
    match system_id {
        "gb" | "gbc" => &[
            "sameboy_libretro",
            "gambatte_libretro",
            "mgba_libretro",
            "gearboy_libretro",
            "tgbdual_libretro",
        ],
        "gba" => &[
            "mgba_libretro",
            "vbam_libretro",
            "vba_next_libretro",
            "gpsp_libretro",
            "mednafen_gba_libretro",
        ],
        "snes" => &[
            "snes9x_libretro",
            "bsnes_libretro",
            "bsnes_mercury_balanced_libretro",
            "mesen-s_libretro",
            "snes9x2010_libretro",
            "snes9x2005_plus_libretro",
        ],
        "n64" => &["mupen64plus_next_libretro", "parallel_n64_libretro"],
        _ => &[],
    }
}

fn installed_cores_for_system(cores_dir: &Path, system_id: &str) -> (Option<String>, Vec<String>) {
    let installed = emu_session::installed_core_ids(cores_dir);
    let candidates = candidate_cores_for_system(system_id);
    let mut available: Vec<String> = candidates
        .iter()
        .filter(|c| installed.iter().any(|i| i == **c))
        .map(|c| (*c).to_owned())
        .collect();
    if available.is_empty() {
        // Fallback: qualquer core instalado que aceite o sistema via nome aproximado.
        for id in &installed {
            let lower = id.to_ascii_lowercase();
            let matches_sys = match system_id {
                "gb" | "gbc" => lower.contains("sameboy") || lower.contains("gambatte") || lower.contains("gb"),
                "gba" => lower.contains("mgba") || lower.contains("vba") || lower.contains("gpsp") || lower.contains("gba"),
                "snes" => lower.contains("snes") || lower.contains("bsnes") || lower.contains("mesen-s"),
                _ => false,
            };
            if matches_sys && !available.contains(id) {
                available.push(id.clone());
            }
        }
    }
    let recommended = available.first().cloned();
    (recommended, available)
}

fn capabilities_dto(info: &OperatorInfo) -> OperatorCapabilitiesDto {
    OperatorCapabilitiesDto {
        rom_read: info.has(Op::RomRead),
        save_read: info.has(Op::SaveRead),
        save_write: info.has(Op::SaveWrite),
        rtc_read: info.has(Op::RtcRead),
        rtc_write: info.has(Op::RtcWrite),
        led: info.has(Op::LedSet) && info.has(Op::LedRelease),
        camera: info.has(Op::CameraStart)
            && info.has(Op::CameraCapture)
            && info.has(Op::CameraStop),
        sensor: info.has(Op::SensorRead),
        rumble: info.has(Op::RumbleSet),
    }
}

fn device_kind_str(kind: DeviceKind) -> &'static str {
    match kind {
        DeviceKind::GbOperator => "gbOperator",
        DeviceKind::SnOperator => "snOperator",
        DeviceKind::N64Operator => "n64Operator",
        DeviceKind::Unknown(_) => "unknown",
    }
}

fn platform_str(p: Platform) -> &'static str {
    match p {
        Platform::Empty => "empty",
        Platform::Gb => "gb",
        Platform::Gba => "gba",
        Platform::Snes => "snes",
        Platform::N64 => "n64",
        Platform::Unknown => "unknown",
    }
}

fn active_play_dto(active: &Option<ActiveCartridgeSession>) -> Option<ActiveCartridgePlayDto> {
    active.as_ref().map(|a| ActiveCartridgePlayDto {
        title: a.title.clone(),
        system_id: a.system_id.clone(),
        core_id: a.core_id.clone(),
        fingerprint: a.fingerprint.clone(),
        rom_crc32: format!("{:08x}", a.rom_crc32),
        has_save: a.cart.save_size > 0,
        save_writable: a.cart.is_save_writable(),
        peripherals_active: a.bridge.is_some(),
        working_save_path: a.working_save_path.to_string_lossy().into_owned(),
        backup_path: a
            .backup_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned()),
    })
}

fn build_cart_dto(
    cart: &Cartridge,
    header: Option<&CartHeaderInfo>,
    cores_dir: &Path,
) -> CartridgeStatusDto {
    let is_gbc = header.is_some_and(|h| h.is_gbc);
    let system_id = cart.platform.reemu_system_id(is_gbc).map(str::to_owned);
    let (recommended_core_id, available_cores) = system_id
        .as_deref()
        .map(|s| installed_cores_for_system(cores_dir, s))
        .unwrap_or((None, Vec::new()));
    let title = header
        .map(|h| h.title.trim())
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| {
            let fallback: String = cart
                .header_bytes
                .iter()
                .filter(|&&b| (0x20..=0x7E).contains(&b))
                .map(|&b| b as char)
                .collect();
            let trimmed = fallback.trim();
            if trimmed.is_empty() {
                format!("{} Cartridge", platform_str(cart.platform).to_uppercase())
            } else {
                trimmed.to_owned()
            }
        });
    CartridgeStatusDto {
        platform: platform_str(cart.platform).to_owned(),
        system_id,
        title,
        game_code: header.and_then(|h| h.game_code.clone()),
        header_valid: cart.header_valid,
        checksum_valid: cart.checksum_valid,
        rom_size: cart.rom_size,
        save_size: cart.save_size,
        flashcart: cart.flashcart,
        counterfeit: cart.counterfeit,
        writable: cart.is_save_writable(),
        has_rtc: header.is_some_and(|h| h.has_rtc),
        has_rumble: header.is_some_and(|h| h.has_rumble),
        has_sensor: header.is_some_and(|h| h.has_sensor),
        is_pocket_camera: header.is_some_and(|h| h.is_pocket_camera),
        fingerprint: cart.signature_fingerprint(),
        recommended_core_id,
        available_cores,
    }
}

fn emit_progress(app: &AppHandle, phase: &str, done: u32, total: u32) {
    let _ = app.emit(
        OPERATOR_EVENT_PROGRESS,
        OperatorProgressDto {
            phase: phase.to_owned(),
            done,
            total,
        },
    );
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("criar pasta: {e}"))?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes).map_err(|e| format!("gravar arquivo temporário: {e}"))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("renomear arquivo: {e}")
    })
}

fn persist_backup_copy(state: &AppState, title: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    let stamp = Local::now().format("%Y%m%d-%H%M%S");
    let safe = sanitize_filename(title);
    let file_name = format!("{safe}-{stamp}.sav");
    let path = backups_dir(state).join(file_name);
    write_atomic(&path, bytes)?;
    Ok(path)
}

fn error_message(err: &OperatorError) -> String {
    match err {
        OperatorError::NoDevice => {
            "Nenhum Epilogue Operator encontrado. Conecte por USB e feche o Epilogue Playback."
                .into()
        }
        OperatorError::FirmwareWithoutSdk => {
            "O firmware do Operator ainda não possui o SDK. Atualize pelo Epilogue Playback (GB Operator ≥ 10.1.0 ou SN Operator ≥ 1.1.0)."
                .into()
        }
        OperatorError::DeviceStatus {
            status: Status::NoCartridge,
            ..
        } => "Nenhum cartucho legível no slot. Insira ou limpe os contatos e tente novamente."
            .into(),
        OperatorError::DeviceStatus {
            status: Status::CartUnstable,
            ..
        } => "Contato instável durante a transferência. Limpe os contatos do cartucho e encaixe novamente."
            .into(),
        OperatorError::DeviceStatus {
            status: Status::NotPermitted,
            ..
        } => "Gravação recusada pelo firmware: cartucho identificado como não original ou protegido."
            .into(),
        other => other.to_string(),
    }
}

/// Chamado em `load_game`, `unload_game` e saída do aplicativo: encerra a ponte de
/// periféricos (desliga rumble/câmera/LED e fecha a sessão) e limpa a ROM temporária,
/// preservando o `.srm` de trabalho e todos os backups locais.
pub fn on_game_unloaded(app: &AppHandle) {
    let Some(op_state) = app.try_state::<OperatorState>() else {
        return;
    };
    let taken = op_state
        .active
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .take();
    if let Some(mut active) = taken {
        if let Some(bridge) = active.bridge.take() {
            if let Some(app_state) = app.try_state::<AppState>() {
                bridge.stop(&app_state.session);
            }
        }
        let _ = std::fs::remove_dir_all(&active.temp_rom_dir);
        log::info!(
            "epilogue: sessão de cartucho encerrada ('{}'; progresso local preservado em {})",
            active.title,
            active.working_save_path.display()
        );
    }
}

/// Consulta portas USB, identifica o Operator conectado e o cartucho no slot.
#[tauri::command]
pub async fn operator_status(app: AppHandle) -> Result<OperatorStatusDto, AppError> {
    let op_state = app.state::<OperatorState>();
    let app_state = app.state::<AppState>();
    let prefs = load_prefs(&app);
    let cores_dir = app_state.cores_dir.clone();
    let busy = op_state.busy.load(Ordering::Acquire);
    let active_play = active_play_dto(&op_state.active.lock().unwrap_or_else(|p| p.into_inner()));
    let bridge_running = active_play.as_ref().is_some_and(|a| a.peripherals_active);

    // Se a ponte de periféricos ou uma transferência detém a porta serial, não disputamos a porta.
    if busy || bridge_running {
        let ports: Vec<OperatorPortDto> = list_operator_ports()
            .into_iter()
            .map(|p| OperatorPortDto {
                port_name: p.port_name,
                device_hint: p.device_hint.map(|d| device_kind_str(d).to_owned()),
                serial_number: p.serial_number,
                product: p.product,
            })
            .collect();
        let dto = OperatorStatusDto {
            connected: bridge_running || !ports.is_empty(),
            port_name: ports.first().map(|p| p.port_name.clone()),
            detected_ports: ports,
            device_kind: None,
            device_name: Some("Epilogue Operator".into()),
            serial: None,
            firmware: None,
            sys_firmware: None,
            protocol_version: Some(PROTOCOL_VERSION),
            firmware_outdated: false,
            capabilities: OperatorCapabilitiesDto::default(),
            cartridge: None,
            active_play,
            busy,
            error: None,
        };
        return Ok(dto);
    }

    let dto = tauri::async_runtime::spawn_blocking(move || {
        let detected_ports: Vec<OperatorPortDto> = list_operator_ports()
            .into_iter()
            .map(|p| OperatorPortDto {
                port_name: p.port_name,
                device_hint: p.device_hint.map(|d| device_kind_str(d).to_owned()),
                serial_number: p.serial_number,
                product: p.product,
            })
            .collect();

        match open_operator(&prefs) {
            Ok(mut op) => {
                let port_name = op.port_name().to_owned();
                match op.info() {
                    Ok(info) => {
                        let fw_outdated = info.protocol_version != PROTOCOL_VERSION;
                        let caps = capabilities_dto(&info);
                        let cartridge = if !fw_outdated && info.has(Op::CartStatus) {
                            match op.cart_status() {
                                Ok(cart) => {
                                    let header = if cart.is_readable() && info.has(Op::RomRead) {
                                        op.read_header_info(&cart).ok().flatten()
                                    } else {
                                        None
                                    };
                                    Some(build_cart_dto(&cart, header.as_ref(), &cores_dir))
                                }
                                Err(_) => None,
                            }
                        } else {
                            None
                        };
                        OperatorStatusDto {
                            connected: true,
                            port_name: Some(port_name),
                            detected_ports,
                            device_kind: Some(device_kind_str(info.device_kind).to_owned()),
                            device_name: Some(info.device_kind.display_name().to_owned()),
                            serial: Some(info.serial.clone()),
                            firmware: Some(info.firmware_string()),
                            sys_firmware: Some(info.sys_firmware_string()),
                            protocol_version: Some(info.protocol_version),
                            firmware_outdated: fw_outdated,
                            capabilities: caps,
                            cartridge,
                            active_play,
                            busy: false,
                            error: None,
                        }
                    }
                    Err(OperatorError::FirmwareWithoutSdk) => OperatorStatusDto {
                        connected: true,
                        port_name: Some(port_name),
                        detected_ports,
                        device_kind: None,
                        device_name: Some("Epilogue Operator".into()),
                        serial: None,
                        firmware: None,
                        sys_firmware: None,
                        protocol_version: None,
                        firmware_outdated: true,
                        capabilities: OperatorCapabilitiesDto::default(),
                        cartridge: None,
                        active_play,
                        busy: false,
                        error: Some(error_message(&OperatorError::FirmwareWithoutSdk)),
                    },
                    Err(e) => OperatorStatusDto {
                        connected: false,
                        port_name: Some(port_name),
                        detected_ports,
                        device_kind: None,
                        device_name: None,
                        serial: None,
                        firmware: None,
                        sys_firmware: None,
                        protocol_version: None,
                        firmware_outdated: false,
                        capabilities: OperatorCapabilitiesDto::default(),
                        cartridge: None,
                        active_play,
                        busy: false,
                        error: Some(error_message(&e)),
                    },
                }
            }
            Err(OperatorError::FirmwareWithoutSdk) => OperatorStatusDto {
                connected: true,
                port_name: detected_ports.first().map(|p| p.port_name.clone()),
                detected_ports,
                device_kind: None,
                device_name: Some("Epilogue Operator".into()),
                serial: None,
                firmware: None,
                sys_firmware: None,
                protocol_version: None,
                firmware_outdated: true,
                capabilities: OperatorCapabilitiesDto::default(),
                cartridge: None,
                active_play,
                busy: false,
                error: Some(error_message(&OperatorError::FirmwareWithoutSdk)),
            },
            Err(OperatorError::NoDevice) => OperatorStatusDto {
                connected: false,
                port_name: None,
                detected_ports,
                device_kind: None,
                device_name: None,
                serial: None,
                firmware: None,
                sys_firmware: None,
                protocol_version: None,
                firmware_outdated: false,
                capabilities: OperatorCapabilitiesDto::default(),
                cartridge: None,
                active_play,
                busy: false,
                error: None,
            },
            Err(e) => OperatorStatusDto {
                connected: false,
                port_name: None,
                detected_ports,
                device_kind: None,
                device_name: None,
                serial: None,
                firmware: None,
                sys_firmware: None,
                protocol_version: None,
                firmware_outdated: false,
                capabilities: OperatorCapabilitiesDto::default(),
                cartridge: None,
                active_play,
                busy: false,
                error: Some(error_message(&e)),
            },
        }
    })
    .await
    .map_err(AppError::from)?;

    let _ = app.emit(OPERATOR_EVENT_STATUS, &dto);
    Ok(dto)
}

/// Cancela uma leitura de ROM ou gravação de save em andamento.
#[tauri::command]
pub fn operator_cancel(state: State<'_, OperatorState>) -> bool {
    if let Some(flag) = state.cancel.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
        flag.store(true, Ordering::Release);
        true
    } else {
        false
    }
}

/// Lê a ROM (com verificação por bloco + CRC-32), o save (com CRC-32 + backup local)
/// e o RTC do cartucho físico e inicia o jogo diretamente no `EmuSession`.
#[tauri::command]
pub async fn operator_play_cartridge(
    app: AppHandle,
    core_id: Option<String>,
) -> Result<OperatorLaunchResultDto, AppError> {
    let op_state = app.state::<OperatorState>();
    let _busy = op_state.try_begin_busy()?;
    let app_state = app.state::<AppState>();
    let prefs = load_prefs(&app);

    // Encerra qualquer jogo anterior antes de abrir a porta para leitura do cartucho.
    crate::commands::unload_game(app.clone()).await?;

    let cores_dir = app_state.cores_dir.clone();
    let app_for_read = app.clone();
    let prefs_for_read = prefs.clone();

    let dumped = tauri::async_runtime::spawn_blocking(move || -> Result<_, String> {
        let mut op = open_operator(&prefs_for_read).map_err(|e| error_message(&e))?;
        let cancel_handle = op.cancel_handle();
        *app_for_read
            .state::<OperatorState>()
            .cancel
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(cancel_handle);

        let port_name = op.port_name().to_owned();
        let info = op.ensure_supported(Op::RomRead).map_err(|e| error_message(&e))?;
        let has_led = info.has(Op::LedSet) && info.has(Op::LedRelease);
        if prefs_for_read.led_feedback && has_led {
            let _ = op.set_led(&LedConfig::reading());
        }

        let cart_preview = op.cart_status().map_err(|e| error_message(&e))?;
        if !cart_preview.is_readable() {
            if prefs_for_read.led_feedback && has_led {
                let _ = op.release_led();
            }
            return Err(error_message(&OperatorError::DeviceStatus {
                status: Status::NoCartridge,
                device_error: 0,
            }));
        }
        let header = op.read_header_info(&cart_preview).ok().flatten();
        let cart_dto = build_cart_dto(&cart_preview, header.as_ref(), &cores_dir);
        let system_id = cart_dto
            .system_id
            .clone()
            .ok_or_else(|| "Plataforma do cartucho não suportada no ReEmu.".to_owned())?;
        let resolved_core = core_id
            .filter(|c| !c.trim().is_empty())
            .or_else(|| cart_dto.recommended_core_id.clone())
            .ok_or_else(|| {
                format!(
                    "Nenhum core instalado para '{}'. Instale um core em Configurações › Cores.",
                    system_id.to_uppercase()
                )
            })?;

        let app_prog = app_for_read.clone();
        emit_progress(&app_prog, "readingRom", 0, cart_preview.rom_size);
        let loaded_rom = match op.load_game_verified(|done, total| {
            emit_progress(&app_prog, "readingRom", done, total);
            true
        }) {
            Ok(r) => r,
            Err(e) => {
                if prefs_for_read.led_feedback && has_led {
                    let _ = op.set_led(&LedConfig::error());
                }
                return Err(error_message(&e));
            }
        };

        // Carrega e verifica o save antes de iniciar o core (se o cartucho tiver save).
        let loaded_save = if loaded_rom.cart.save_size > 0 && info.has(Op::SaveRead) {
            emit_progress(&app_for_read, "readingSave", 0, loaded_rom.cart.save_size);
            let s = op.load_save_verified().map_err(|e| error_message(&e))?;
            emit_progress(
                &app_for_read,
                "readingSave",
                loaded_rom.cart.save_size,
                loaded_rom.cart.save_size,
            );
            Some(s)
        } else {
            None
        };

        // Lê RTC inicial do cartucho (quando suportado), para alimentar `RETRO_MEMORY_RTC`.
        let initial_rtc = if info.has(Op::RtcRead) {
            op.read_rtc(Some(&loaded_rom.cart)).ok().map(|b| b.to_vec())
        } else {
            None
        };

        if prefs_for_read.led_feedback && has_led {
            let _ = op.release_led();
        }

        let is_gbc = header.as_ref().is_some_and(|h| h.is_gbc);
        let ext = loaded_rom.cart.platform.default_extension(is_gbc);
        Ok((
            port_name,
            info,
            loaded_rom,
            loaded_save,
            initial_rtc,
            cart_dto.title,
            system_id,
            resolved_core,
            ext.to_owned(),
            header,
        ))
    })
    .await
    .map_err(AppError::from)?
    .map_err(AppError::from)?;

    let (
        port_name,
        info,
        loaded_rom,
        loaded_save,
        initial_rtc,
        title,
        system_id,
        resolved_core,
        ext,
        header,
    ) = dumped;

    let fingerprint = loaded_rom.cart.signature_fingerprint();
    let safe_name = sanitize_filename(&title);

    // Grava cópia de recuperação automática do save lido do cartucho.
    let backup_path = if let Some(save) = &loaded_save {
        if prefs.auto_backup_on_play {
            let path = persist_backup_copy(app_state.inner(), &title, &save.bytes)
                .map_err(AppError::from)?;
            Some(path)
        } else {
            None
        }
    } else {
        None
    };

    // Grava a ROM verificada em pasta temporária efêmera (removida ao encerrar o jogo).
    let temp_dir = std::env::temp_dir().join(format!(
        "reemu-operator-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&temp_dir).map_err(|e| AppError::from(e.to_string()))?;
    let rom_file = temp_dir.join(format!("{safe_name}.{ext}"));
    std::fs::write(&rom_file, &loaded_rom.bytes).map_err(|e| AppError::from(e.to_string()))?;

    // Caminho `.srm` persistente de trabalho para nunca perder progresso se o Operator for desconectado.
    let working_save_path = working_saves_dir(app_state.inner()).join(format!("{fingerprint}.srm"));
    if let Some(save) = &loaded_save {
        write_atomic(&working_save_path, &save.bytes).map_err(AppError::from)?;
    }

    // Carrega opções salvas do core no banco.
    let initial_option_values = match app_state.db.clone() {
        Some(pool) => db::CoreOptionsRepo::new(pool)
            .values_for(&resolved_core)
            .await
            .unwrap_or_default(),
        None => Default::default(),
    };

    let want_peripherals = prefs.enable_peripherals
        && info.device_kind == DeviceKind::GbOperator
        && (info.has(Op::RumbleSet) || info.has(Op::SensorRead) || info.has(Op::CameraStart));

    let cart_opts = CartridgeLoadOptions {
        initial_save_ram: loaded_save.as_ref().map(|s| s.bytes.clone()),
        initial_rtc_data: initial_rtc,
        enable_operator_peripherals: want_peripherals,
        srm_override_path: Some(working_save_path.clone()),
    };

    app_state
        .loading_game
        .store(true, std::sync::atomic::Ordering::Relaxed);
    *app_state
        .video_menu
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = crate::commands::VideoMenu::Playing;
    *app_state
        .pause_bg
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = None;

    let session = Arc::clone(&app_state.session);
    let core_clone = resolved_core.clone();
    let rom_path_str = rom_file.to_string_lossy().into_owned();
    let av = tauri::async_runtime::spawn_blocking(move || {
        session.load_cartridge(&core_clone, &rom_path_str, initial_option_values, cart_opts)
    })
    .await
    .map_err(|e| {
        app_state
            .loading_game
            .store(false, std::sync::atomic::Ordering::Relaxed);
        let _ = std::fs::remove_dir_all(&temp_dir);
        AppError::from(e.to_string())
    })?
    .map_err(|e| {
        app_state
            .loading_game
            .store(false, std::sync::atomic::Ordering::Relaxed);
        let _ = std::fs::remove_dir_all(&temp_dir);
        AppError::from(e)
    })?;

    // Inicia ponte de periféricos em tempo real (GB Operator: rumble, sensores, câmera, LED).
    let needs_bridge = want_peripherals
        && (header
            .as_ref()
            .is_some_and(|h| h.has_rumble || h.has_sensor || h.is_pocket_camera)
            || prefs.led_feedback);
    let bridge = if needs_bridge {
        match PeripheralBridgeHandle::start(
            port_name.clone(),
            Arc::clone(&app_state.session),
            prefs.led_feedback,
        ) {
            Ok(h) => Some(h),
            Err(e) => {
                log::warn!("epilogue: ponte de periféricos não iniciada ({e}); jogo segue normalmente");
                None
            }
        }
    } else {
        None
    };

    *op_state.active.lock().unwrap_or_else(|p| p.into_inner()) = Some(ActiveCartridgeSession {
        port_name,
        cart: loaded_rom.cart.clone(),
        title: title.clone(),
        system_id: system_id.clone(),
        core_id: resolved_core.clone(),
        rom_crc32: loaded_rom.crc32,
        fingerprint,
        temp_rom_dir: temp_dir,
        working_save_path,
        backup_path: backup_path.clone(),
        bridge,
    });
    *app_state
        .current_rom
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = None;
    app_state
        .loading_game
        .store(false, std::sync::atomic::Ordering::Relaxed);

    let display_aspect = if av.geometry.aspect_ratio > 0.0 {
        av.geometry.aspect_ratio
    } else if av.geometry.base_height > 0 {
        av.geometry.base_width as f32 / av.geometry.base_height as f32
    } else {
        4.0 / 3.0
    };

    Ok(OperatorLaunchResultDto {
        title,
        system_id,
        core_id: resolved_core,
        base_width: av.geometry.base_width,
        base_height: av.geometry.base_height,
        fps: av.timing.fps,
        sample_rate: av.timing.sample_rate,
        aspect_ratio: display_aspect,
        rom_crc32: format!("{:08x}", loaded_rom.crc32),
        save_loaded: loaded_save.is_some(),
        backup_path: backup_path.map(|p| p.to_string_lossy().into_owned()),
    })
}

/// Grava o save atual do jogo rodando (ou o `.srm` de trabalho preservado em disco)
/// de volta no cartucho físico, seguindo todos os 9 passos seguros da Epilogue.
#[tauri::command]
pub async fn operator_write_active_save(
    app: AppHandle,
    confirmed: bool,
) -> Result<OperatorWriteSaveResultDto, AppError> {
    if !confirmed {
        return Err(AppError::from(
            "Confirmação explícita obrigatória antes de gravar no cartucho.",
        ));
    }
    let op_state = app.state::<OperatorState>();
    let _busy = op_state.try_begin_busy()?;
    let app_state = app.state::<AppState>();
    let prefs = load_prefs(&app);

    // Pausa temporariamente a ponte de periféricos para liberar a porta serial ao write.
    let (expected_cart, title, port_name, working_path, had_bridge) = {
        let mut guard = op_state.active.lock().unwrap_or_else(|p| p.into_inner());
        let active = guard.as_mut().ok_or_else(|| {
            AppError::from("Nenhum jogo de cartucho físico está ativo nesta sessão.")
        })?;
        let had = if let Some(bridge) = active.bridge.take() {
            bridge.stop(&app_state.session);
            true
        } else {
            false
        };
        (
            active.cart.clone(),
            active.title.clone(),
            active.port_name.clone(),
            active.working_save_path.clone(),
            had,
        )
    };

    // Obtém a SRAM viva do core (com fallback para o `.srm` persistido em disco).
    let session = Arc::clone(&app_state.session);
    let live_sram = tauri::async_runtime::spawn_blocking(move || session.get_save_ram())
        .await
        .ok()
        .and_then(|r| r.ok())
        .flatten();
    let replacement = match live_sram {
        Some(bytes) => {
            let _ = write_atomic(&working_path, &bytes);
            bytes
        }
        None => std::fs::read(&working_path).map_err(|_| {
            AppError::from("Save RAM indisponível no core e nenhum progresso salvo em disco.")
        })?,
    };

    let app_for_write = app.clone();
    let prefs_for_write = prefs.clone();
    let title_clone = title.clone();
    let write_res = tauri::async_runtime::spawn_blocking(move || -> Result<_, String> {
        let mut op = open_operator(&prefs_for_write).map_err(|e| error_message(&e))?;
        let cancel_handle = op.cancel_handle();
        *app_for_write
            .state::<OperatorState>()
            .cancel
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(cancel_handle);

        let info = op
            .ensure_supported(Op::SaveWrite)
            .map_err(|e| error_message(&e))?;
        let has_led = info.has(Op::LedSet) && info.has(Op::LedRelease);
        if prefs_for_write.led_feedback && has_led {
            let _ = op.set_led(&LedConfig::writing());
        }

        let mut backup_saved: Option<PathBuf> = None;
        let app_prog = app_for_write.clone();
        emit_progress(&app_prog, "writingSave", 0, replacement.len() as u32);
        let result = op.restore_save_safe(
            &expected_cart,
            &replacement,
            |backup_bytes| {
                let path = persist_backup_copy(
                    app_for_write.state::<AppState>().inner(),
                    &title_clone,
                    backup_bytes,
                )
                .map_err(|e| OperatorError::Io(std::io::Error::other(e)))?;
                backup_saved = Some(path);
                Ok(())
            },
            |_, _| true,
            |done, total| {
                emit_progress(&app_prog, "writingSave", done, total);
                true
            },
        );

        if prefs_for_write.led_feedback && has_led {
            match &result {
                Ok(_) => {
                    let _ = op.release_led();
                }
                Err(_) => {
                    let _ = op.set_led(&LedConfig::error());
                }
            }
        }
        result.map_err(|e| error_message(&e))?;
        Ok(OperatorWriteSaveResultDto {
            bytes_written: replacement.len() as u32,
            backup_path: backup_saved
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
            verified: true,
        })
    })
    .await
    .map_err(AppError::from)?
    .map_err(AppError::from);

    // Religa a ponte de periféricos se o jogo continuar ativo.
    if had_bridge {
        let mut guard = op_state.active.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(active) = guard.as_mut() {
            if let Ok(handle) = PeripheralBridgeHandle::start(
                port_name,
                Arc::clone(&app_state.session),
                prefs.led_feedback,
            ) {
                active.bridge = Some(handle);
            }
        }
    }

    write_res
}

/// Faz backup verificado da ROM e/ou do Save do cartucho para disco e, opcionalmente,
/// importa a ROM diretamente na biblioteca local do ReEmu.
#[tauri::command]
pub async fn operator_backup_cartridge(
    app: AppHandle,
    include_rom: bool,
    include_save: bool,
    import_to_library: bool,
    destination_dir: Option<String>,
) -> Result<OperatorBackupResultDto, AppError> {
    if !include_rom && !include_save {
        return Err(AppError::from("Escolha pelo menos ROM ou Save para o backup."));
    }
    let op_state = app.state::<OperatorState>();
    let _busy = op_state.try_begin_busy()?;
    let app_state = app.state::<AppState>();
    let prefs = load_prefs(&app);
    let cores_dir = app_state.cores_dir.clone();
    let dest = destination_dir
        .filter(|d| !d.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| dumps_dir(app_state.inner()));

    let app_bg = app.clone();
    let dest_clone = dest.clone();
    let (rom_path, save_path, rom_crc, save_crc, system_id) =
        tauri::async_runtime::spawn_blocking(move || -> Result<_, String> {
            let mut op = open_operator(&prefs).map_err(|e| error_message(&e))?;
            let cancel_handle = op.cancel_handle();
            *app_bg
                .state::<OperatorState>()
                .cancel
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = Some(cancel_handle);

            let info = op
                .ensure_supported(Op::CartStatus)
                .map_err(|e| error_message(&e))?;
            let has_led = info.has(Op::LedSet) && info.has(Op::LedRelease);
            if prefs.led_feedback && has_led {
                let _ = op.set_led(&LedConfig::reading());
            }

            let cart = op.cart_status().map_err(|e| error_message(&e))?;
            if !cart.is_readable() {
                if prefs.led_feedback && has_led {
                    let _ = op.release_led();
                }
                return Err(error_message(&OperatorError::DeviceStatus {
                    status: Status::NoCartridge,
                    device_error: 0,
                }));
            }
            let header = op.read_header_info(&cart).ok().flatten();
            let cart_dto = build_cart_dto(&cart, header.as_ref(), &cores_dir);
            let is_gbc = header.as_ref().is_some_and(|h| h.is_gbc);
            let ext = cart.platform.default_extension(is_gbc);
            let base = sanitize_filename(&cart_dto.title);
            std::fs::create_dir_all(&dest_clone).map_err(|e| format!("criar pasta: {e}"))?;

            let mut out_rom: Option<PathBuf> = None;
            let mut out_rom_crc: Option<String> = None;
            if include_rom {
                let app_prog = app_bg.clone();
                emit_progress(&app_prog, "readingRom", 0, cart.rom_size);
                let loaded = op
                    .load_game_verified(|done, total| {
                        emit_progress(&app_prog, "readingRom", done, total);
                        true
                    })
                    .map_err(|e| error_message(&e))?;
                let path = dest_clone.join(format!("{base}.{ext}"));
                write_atomic(&path, &loaded.bytes)?;
                out_rom = Some(path);
                out_rom_crc = Some(format!("{:08x}", loaded.crc32));
            }

            let mut out_save: Option<PathBuf> = None;
            let mut out_save_crc: Option<String> = None;
            if include_save && cart.save_size > 0 {
                emit_progress(&app_bg, "readingSave", 0, cart.save_size);
                let loaded = op.load_save_verified().map_err(|e| error_message(&e))?;
                emit_progress(&app_bg, "readingSave", cart.save_size, cart.save_size);
                let path = dest_clone.join(format!("{base}.sav"));
                write_atomic(&path, &loaded.bytes)?;
                // Se importando pra biblioteca, copia também para `save_dir/<base>.srm`
                // se ainda não existir um save lá.
                if import_to_library {
                    let srm = app_bg
                        .state::<AppState>()
                        .save_dir
                        .join(format!("{base}.srm"));
                    if !srm.exists() {
                        let _ = write_atomic(&srm, &loaded.bytes);
                    }
                }
                out_save = Some(path);
                out_save_crc = Some(format!("{:08x}", loaded.crc32));
            }

            if prefs.led_feedback && has_led {
                let _ = op.release_led();
            }

            Ok((
                out_rom,
                out_save,
                out_rom_crc,
                out_save_crc,
                cart_dto.system_id,
            ))
        })
        .await
        .map_err(AppError::from)?
        .map_err(AppError::from)?;

    let mut imported_rom_id: Option<String> = None;
    if import_to_library {
        if let (Some(rom_file), Some(pool)) = (&rom_path, app_state.db.clone()) {
            let repo = db::RomsRepo::new(pool);
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let _ = library_scan::scan_into(&repo, &dest, now, |_| {}).await;
            let rom_file_str = rom_file.to_string_lossy().into_owned();
            if let Ok(all) = repo.list().await {
                imported_rom_id = all
                    .into_iter()
                    .find(|r| r.file_path == rom_file_str)
                    .map(|r| r.id);
            }
            let _ = system_id;
            crate::catalog::trigger_in_background(&app, crate::catalog::PassScope::All);
        }
    }

    Ok(OperatorBackupResultDto {
        rom_path: rom_path.map(|p| p.to_string_lossy().into_owned()),
        save_path: save_path.map(|p| p.to_string_lossy().into_owned()),
        rom_crc32: rom_crc,
        save_crc32: save_crc,
        imported_rom_id,
    })
}

/// Restaura um arquivo `.sav`/`.srm` do disco no cartucho inserido, com backup prévio
/// automático, confirmação explícita e verificação byte a byte pós-gravação.
#[tauri::command]
pub async fn operator_restore_save_file(
    app: AppHandle,
    save_path: String,
    confirmed: bool,
) -> Result<OperatorWriteSaveResultDto, AppError> {
    if !confirmed {
        return Err(AppError::from(
            "Confirmação explícita obrigatória antes de restaurar um save no cartucho.",
        ));
    }
    let op_state = app.state::<OperatorState>();
    let _busy = op_state.try_begin_busy()?;
    let prefs = load_prefs(&app);
    let replacement = std::fs::read(&save_path)
        .map_err(|e| AppError::from(format!("não foi possível ler o arquivo de save: {e}")))?;

    let app_bg = app.clone();
    tauri::async_runtime::spawn_blocking(move || -> Result<_, String> {
        let mut op = open_operator(&prefs).map_err(|e| error_message(&e))?;
        let cancel_handle = op.cancel_handle();
        *app_bg
            .state::<OperatorState>()
            .cancel
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = Some(cancel_handle);

        let info = op
            .ensure_supported(Op::SaveWrite)
            .map_err(|e| error_message(&e))?;
        let has_led = info.has(Op::LedSet) && info.has(Op::LedRelease);
        let cart = op.cart_status().map_err(|e| error_message(&e))?;
        if !cart.is_save_writable() {
            return Err(error_message(&OperatorError::NotWritable));
        }
        let header = op.read_header_info(&cart).ok().flatten();
        let title = header
            .as_ref()
            .map(|h| h.title.as_str())
            .filter(|t| !t.is_empty())
            .unwrap_or("cartridge")
            .to_owned();

        if prefs.led_feedback && has_led {
            let _ = op.set_led(&LedConfig::writing());
        }

        let mut backup_saved: Option<PathBuf> = None;
        let app_prog = app_bg.clone();
        emit_progress(&app_prog, "writingSave", 0, replacement.len() as u32);
        let res = op.restore_save_safe(
            &cart,
            &replacement,
            |backup_bytes| {
                let path = persist_backup_copy(
                    app_bg.state::<AppState>().inner(),
                    &title,
                    backup_bytes,
                )
                .map_err(|e| OperatorError::Io(std::io::Error::other(e)))?;
                backup_saved = Some(path);
                Ok(())
            },
            |_, _| true,
            |done, total| {
                emit_progress(&app_prog, "writingSave", done, total);
                true
            },
        );

        if prefs.led_feedback && has_led {
            match &res {
                Ok(_) => {
                    let _ = op.release_led();
                }
                Err(_) => {
                    let _ = op.set_led(&LedConfig::error());
                }
            }
        }
        res.map_err(|e| error_message(&e))?;
        Ok(OperatorWriteSaveResultDto {
            bytes_written: replacement.len() as u32,
            backup_path: backup_saved
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
            verified: true,
        })
    })
    .await
    .map_err(AppError::from)?
    .map_err(AppError::from)
}

/// Lê o relógio interno (RTC) do cartucho inserido (GB MBC3, GBA ou SNES S-RTC/SPC7110).
#[tauri::command]
pub async fn operator_read_rtc(app: AppHandle) -> Result<OperatorRtcInfoDto, AppError> {
    let op_state = app.state::<OperatorState>();
    let _busy = op_state.try_begin_busy()?;
    let prefs = load_prefs(&app);

    tauri::async_runtime::spawn_blocking(move || -> Result<_, String> {
        let mut op = open_operator(&prefs).map_err(|e| error_message(&e))?;
        op.ensure_supported(Op::RtcRead)
            .map_err(|e| error_message(&e))?;
        let cart = op.cart_status().map_err(|e| error_message(&e))?;
        if !cart.header_valid {
            return Err(error_message(&OperatorError::DeviceStatus {
                status: Status::NoCartridge,
                device_error: 0,
            }));
        }
        match op.read_rtc(Some(&cart)) {
            Ok(raw) => {
                let raw_hex: String = raw.iter().map(|b| format!("{b:02x}")).collect();
                match cart.platform {
                    Platform::Snes if raw[0] == 2 => {
                        let clk = decode_rtc4513(&raw).map_err(|e| error_message(&e))?;
                        let summary = format!(
                            "20{:02}-{:02}-{:02} {:02}:{:02}:{:02}",
                            clk.year, clk.month, clk.day, clk.hour, clk.minute, clk.second
                        );
                        Ok(OperatorRtcInfoDto {
                            supported: true,
                            kind: "snesRtc4513".into(),
                            raw_hex,
                            rtc4513: Some(OperatorRtc4513Dto {
                                year: clk.year,
                                month: clk.month,
                                day: clk.day,
                                weekday: clk.weekday,
                                hour: clk.hour,
                                minute: clk.minute,
                                second: clk.second,
                                hour12: clk.hour12,
                                stopped: clk.stopped,
                                calendar: clk.calendar,
                                lost_power: clk.lost_power,
                                valid: clk.valid,
                            }),
                            can_sync_system_time: !cart.flashcart && !cart.counterfeit,
                            summary,
                        })
                    }
                    Platform::Snes => Ok(OperatorRtcInfoDto {
                        supported: true,
                        kind: "snesSRtc".into(),
                        raw_hex,
                        rtc4513: None,
                        can_sync_system_time: false,
                        summary: "SNES S-RTC".into(),
                    }),
                    Platform::Gb => Ok(OperatorRtcInfoDto {
                        supported: true,
                        kind: "gbMbc3".into(),
                        raw_hex,
                        rtc4513: None,
                        can_sync_system_time: false,
                        summary: "GB MBC3 RTC (48 B)".into(),
                    }),
                    Platform::Gba => {
                        // GBA BCD (8 bytes mGBA): [year, month, day, weekday, hour, min, sec, ctrl]
                        let bcd = |b: u8| ((b >> 4) * 10) + (b & 0x0F);
                        let summary = format!(
                            "20{:02}-{:02}-{:02} {:02}:{:02}:{:02}",
                            bcd(raw[0]),
                            bcd(raw[1]),
                            bcd(raw[2]),
                            bcd(raw[4] & 0x3F),
                            bcd(raw[5]),
                            bcd(raw[6])
                        );
                        Ok(OperatorRtcInfoDto {
                            supported: true,
                            kind: "gbaBcd".into(),
                            raw_hex,
                            rtc4513: None,
                            can_sync_system_time: !cart.flashcart && !cart.counterfeit,
                            summary,
                        })
                    }
                    _ => Ok(OperatorRtcInfoDto {
                        supported: true,
                        kind: "raw".into(),
                        raw_hex,
                        rtc4513: None,
                        can_sync_system_time: false,
                        summary: "RTC".into(),
                    }),
                }
            }
            Err(e) if e.is_status(Status::Unsupported) => Ok(OperatorRtcInfoDto {
                supported: false,
                kind: "none".into(),
                raw_hex: String::new(),
                rtc4513: None,
                can_sync_system_time: false,
                summary: String::new(),
            }),
            Err(e) => Err(error_message(&e)),
        }
    })
    .await
    .map_err(AppError::from)?
    .map_err(AppError::from)
}

/// Sincroniza o relógio do cartucho (SNES SPC7110 RTC-4513 ou GBA BCD) com a hora local.
#[tauri::command]
pub async fn operator_sync_rtc(
    app: AppHandle,
    confirmed: bool,
) -> Result<OperatorRtcInfoDto, AppError> {
    if !confirmed {
        return Err(AppError::from(
            "Confirmação obrigatória antes de ajustar o relógio do cartucho.",
        ));
    }
    let op_state = app.state::<OperatorState>();
    let _busy = op_state.try_begin_busy()?;
    let prefs = load_prefs(&app);

    tauri::async_runtime::spawn_blocking(move || -> Result<_, String> {
        let mut op = open_operator(&prefs).map_err(|e| error_message(&e))?;
        op.ensure_supported(Op::RtcWrite)
            .map_err(|e| error_message(&e))?;
        let preview = op.cart_status().map_err(|e| error_message(&e))?;
        if !preview.header_valid || preview.flashcart || preview.counterfeit {
            return Err(error_message(&OperatorError::NotWritable));
        }
        let existing = op.read_rtc(Some(&preview)).map_err(|e| error_message(&e))?;
        let now = Local::now();

        let to_write: [u8; RTC_SIZE] = match preview.platform {
            Platform::Snes if existing[0] == 2 => {
                let clock = Rtc4513 {
                    year: (now.year().rem_euclid(100)) as u8,
                    month: now.month() as u8,
                    day: now.day() as u8,
                    weekday: now.weekday().num_days_from_sunday() as u8,
                    hour: now.hour() as u8,
                    minute: now.minute() as u8,
                    second: now.second() as u8,
                    hour12: false,
                    stopped: false,
                    calendar: true,
                    lost_power: false,
                    valid: true,
                };
                encode_rtc4513(&clock).map_err(|e| error_message(&e))?
            }
            Platform::Gba => {
                let to_bcd = |v: u8| ((v / 10) << 4) | (v % 10);
                let mut raw = existing;
                raw[0] = to_bcd((now.year().rem_euclid(100)) as u8);
                raw[1] = to_bcd(now.month() as u8);
                raw[2] = to_bcd(now.day() as u8);
                raw[3] = now.weekday().num_days_from_sunday() as u8;
                raw[4] = to_bcd(now.hour() as u8);
                raw[5] = to_bcd(now.minute() as u8);
                raw[6] = to_bcd(now.second() as u8);
                raw
            }
            _ => {
                return Err(
                    "Sincronização automática de relógio disponível para SNES SPC7110 e GBA."
                        .into(),
                )
            }
        };

        let session_cart = op.session_begin().map_err(|e| error_message(&e))?;
        let write_res = (|| -> Result<[u8; RTC_SIZE], OperatorError> {
            if !preview.same_cartridge(&session_cart) {
                return Err(OperatorError::CartridgeChanged);
            }
            op.write_rtc(Some(&session_cart), &to_write)?;
            op.read_rtc(Some(&session_cart))
        })();
        let end_res = op.session_end();
        let after = match write_res {
            Ok(bytes) => {
                end_res.map_err(|e| error_message(&e))?;
                bytes
            }
            Err(e) => return Err(error_message(&e)),
        };

        let raw_hex: String = after.iter().map(|b| format!("{b:02x}")).collect();
        let summary = format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            now.year(),
            now.month(),
            now.day(),
            now.hour(),
            now.minute(),
            now.second()
        );
        let rtc4513 = if preview.platform == Platform::Snes && after[0] == 2 {
            decode_rtc4513(&after).ok().map(|clk| OperatorRtc4513Dto {
                year: clk.year,
                month: clk.month,
                day: clk.day,
                weekday: clk.weekday,
                hour: clk.hour,
                minute: clk.minute,
                second: clk.second,
                hour12: clk.hour12,
                stopped: clk.stopped,
                calendar: clk.calendar,
                lost_power: clk.lost_power,
                valid: clk.valid,
            })
        } else {
            None
        };
        Ok(OperatorRtcInfoDto {
            supported: true,
            kind: if rtc4513.is_some() {
                "snesRtc4513".into()
            } else {
                "gbaBcd".into()
            },
            raw_hex,
            rtc4513,
            can_sync_system_time: true,
            summary,
        })
    })
    .await
    .map_err(AppError::from)?
    .map_err(AppError::from)
}

/// Controla ou libera o LED do Operator (`"reading" | "playing" | "writing" | "custom" | "off" | "release"`).
#[tauri::command]
pub async fn operator_set_led(
    app: AppHandle,
    preset: String,
    rgb: Option<[u8; 3]>,
) -> Result<(), AppError> {
    let op_state = app.state::<OperatorState>();
    let _busy = op_state.try_begin_busy()?;
    let prefs = load_prefs(&app);

    tauri::async_runtime::spawn_blocking(move || -> Result<(), String> {
        let mut op = open_operator(&prefs).map_err(|e| error_message(&e))?;
        op.ensure_supported(Op::LedSet)
            .map_err(|e| error_message(&e))?;
        match preset.as_str() {
            "release" => op.release_led().map_err(|e| error_message(&e)),
            "off" => op
                .set_led(&LedConfig {
                    primary: [0, 0, 0],
                    secondary: [0, 0, 0],
                    color_effect: LedEffect::Constant,
                    color_duty: 0,
                    light_effect: LedEffect::Off,
                    light_duty: 0,
                    offset: 0,
                    period_ms: 0,
                })
                .map_err(|e| error_message(&e)),
            "reading" => op.set_led(&LedConfig::reading()).map_err(|e| error_message(&e)),
            "writing" => op.set_led(&LedConfig::writing()).map_err(|e| error_message(&e)),
            "playing" => op.set_led(&LedConfig::playing()).map_err(|e| error_message(&e)),
            _ => {
                let color = rgb.unwrap_or([90, 140, 255]);
                op.set_led(&LedConfig {
                    primary: color,
                    secondary: [0, 0, 0],
                    color_effect: LedEffect::Constant,
                    color_duty: 0,
                    light_effect: LedEffect::Sine,
                    light_duty: 0,
                    offset: 0,
                    period_ms: 1600,
                })
                .map_err(|e| error_message(&e))
            }
        }
    })
    .await
    .map_err(AppError::from)?
    .map_err(AppError::from)
}

#[tauri::command]
pub fn operator_get_prefs(app: AppHandle) -> OperatorPrefs {
    load_prefs(&app)
}

#[tauri::command]
pub fn operator_set_prefs(app: AppHandle, prefs: OperatorPrefs) -> Result<OperatorPrefs, AppError> {
    save_prefs(&app, &prefs)?;
    Ok(prefs)
}

/// Lista cópias de recuperação locais (`.sav`) e saves de trabalho (`.srm`) preservados pelo ReEmu.
#[tauri::command]
pub fn operator_list_backups(state: State<'_, AppState>) -> Vec<OperatorBackupEntryDto> {
    let mut entries = Vec::new();
    for (dir, kind) in [
        (backups_dir(state.inner()), "backup"),
        (working_saves_dir(state.inner()), "working"),
        (dumps_dir(state.inner()), "dump"),
    ] {
        let Ok(read_dir) = std::fs::read_dir(&dir) else {
            continue;
        };
        for item in read_dir.flatten() {
            let path = item.path();
            if !path.is_file() {
                continue;
            }
            let Ok(meta) = item.metadata() else {
                continue;
            };
            let modified_unix = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let file_name = item.file_name().to_string_lossy().into_owned();
            entries.push(OperatorBackupEntryDto {
                file_name,
                path: path.to_string_lossy().into_owned(),
                size_bytes: meta.len(),
                modified_unix,
                kind: kind.to_owned(),
            });
        }
    }
    entries.sort_by(|a, b| b.modified_unix.cmp(&a.modified_unix));
    entries.truncate(50);
    entries
}

/// Utilitário usado pelos testes para verificar CRC local de uma cópia de backup.
#[allow(dead_code)]
pub(crate) fn backup_crc_hex(bytes: &[u8]) -> String {
    format!("{:08x}", crc32_zlib(bytes))
}
