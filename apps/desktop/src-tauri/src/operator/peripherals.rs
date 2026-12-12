//! Thread de periféricos em tempo real do Epilogue GB Operator durante o jogo.
//!
//! Mantém uma única sessão aberta no firmware enquanto o jogo roda (conforme
//! <https://www.epilogue.co/developers/core-concepts#connection-and-session>),
//! renovando o idle timeout (padrão 30 s) a cada 10 s com `cart_status()`,
//! acionando o motor de vibração (`set_rumble`), lendo sensores físicos
//! (`read_sensor` → `EmuSession::set_sensor_values`) e capturando quadros da
//! Pocket Camera (`camera_capture` → `EmuSession::push_camera_frame`).

use emu_session::{EmuSession, PeripheralEvent};
use epilogue_operator::{
    camera_gray_to_xrgb8888, decode_camera_frame, CameraSettings, LedConfig, Op, Operator,
    SensorKind, SerialTransport, CAMERA_HEIGHT, CAMERA_WIDTH,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(10);
const SENSOR_POLL_INTERVAL: Duration = Duration::from_millis(33); // ~30 Hz
const CAMERA_POLL_INTERVAL: Duration = Duration::from_millis(120);

pub struct PeripheralBridgeHandle {
    stop: Arc<AtomicBool>,
    tx: mpsc::Sender<PeripheralEvent>,
    thread: Option<JoinHandle<()>>,
}

impl PeripheralBridgeHandle {
    /// Inicia a thread de periféricos sobre a porta do Operator e conecta o sink na `EmuSession`.
    pub fn start(
        port_name: String,
        session: Arc<EmuSession>,
        led_feedback: bool,
    ) -> Result<Self, String> {
        let mut op = Operator::open_port(&port_name).map_err(|e| e.to_string())?;
        let info = op.info().map_err(|e| e.to_string())?;
        let has_rumble = info.has(Op::RumbleSet);
        let has_sensor = info.has(Op::SensorRead);
        let has_camera = info.has(Op::CameraStart)
            && info.has(Op::CameraCapture)
            && info.has(Op::CameraStop);
        let has_led = info.has(Op::LedSet) && info.has(Op::LedRelease);

        // Abre a sessão única para manter o cartucho energizado durante os periféricos.
        let _cart = op.session_begin().map_err(|e| e.to_string())?;
        if led_feedback && has_led {
            let _ = op.set_led(&LedConfig::playing());
        }

        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel::<PeripheralEvent>();
        let sink_tx = tx.clone();
        session.set_peripheral_sink(Some(Arc::new(move |ev| {
            let _ = sink_tx.send(ev);
        })));

        let stop_bg = Arc::clone(&stop);
        let session_bg = Arc::clone(&session);
        let thread = std::thread::Builder::new()
            .name("epilogue-peripherals".into())
            .spawn(move || {
                run_loop(
                    op,
                    session_bg,
                    rx,
                    stop_bg,
                    has_rumble,
                    has_sensor,
                    has_camera,
                    led_feedback && has_led,
                );
            })
            .map_err(|e| format!("falha ao iniciar thread de periféricos: {e}"))?;

        Ok(Self {
            stop,
            tx,
            thread: Some(thread),
        })
    }

    /// Para a thread com segurança, desligando motor de rumble/câmera e fechando a sessão.
    pub fn stop(mut self, session: &EmuSession) {
        session.set_peripheral_sink(None);
        self.stop.store(true, Ordering::Release);
        let _ = self.tx.send(PeripheralEvent::Rumble { strong: 0, weak: 0 });
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_loop(
    mut op: Operator<SerialTransport>,
    session: Arc<EmuSession>,
    rx: mpsc::Receiver<PeripheralEvent>,
    stop: Arc<AtomicBool>,
    has_rumble: bool,
    has_sensor: bool,
    has_camera: bool,
    release_led_on_exit: bool,
) {
    let mut rumble_on = false;
    let mut sensor_wanted = false;
    let mut camera_running = false;
    let mut last_activity = Instant::now();
    let mut last_sensor = Instant::now();
    let mut last_camera = Instant::now();
    let cam_settings = CameraSettings::default();

    while !stop.load(Ordering::Acquire) {
        let wait = if sensor_wanted || camera_running {
            Duration::from_millis(15)
        } else {
            Duration::from_millis(100)
        };
        match rx.recv_timeout(wait) {
            Ok(ev) => {
                handle_event(
                    &mut op,
                    ev,
                    &mut rumble_on,
                    &mut sensor_wanted,
                    &mut camera_running,
                    &mut last_activity,
                    has_rumble,
                    has_camera,
                );
                // Drena eventos acumulados sem atrasar o último estado.
                while let Ok(next) = rx.try_recv() {
                    handle_event(
                        &mut op,
                        next,
                        &mut rumble_on,
                        &mut sensor_wanted,
                        &mut camera_running,
                        &mut last_activity,
                        has_rumble,
                        has_camera,
                    );
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }

        if stop.load(Ordering::Acquire) {
            break;
        }

        if sensor_wanted && has_sensor && last_sensor.elapsed() >= SENSOR_POLL_INTERVAL {
            last_sensor = Instant::now();
            match op.read_sensor() {
                Ok(reading) => {
                    last_activity = Instant::now();
                    let values = map_sensor_to_libretro(reading.kind, reading.x, reading.y, reading.z);
                    session.set_sensor_values(values);
                }
                Err(e) => {
                    log::debug!("epilogue: leitura de sensor falhou: {e}");
                    sensor_wanted = false;
                }
            }
        }

        if camera_running && has_camera && last_camera.elapsed() >= CAMERA_POLL_INTERVAL {
            last_camera = Instant::now();
            match op.camera_capture(&cam_settings) {
                Ok(raw) => {
                    last_activity = Instant::now();
                    let gray = decode_camera_frame(&raw);
                    let xrgb = camera_gray_to_xrgb8888(&gray);
                    session.push_camera_frame(CAMERA_WIDTH, CAMERA_HEIGHT, xrgb);
                }
                Err(e) => {
                    log::warn!("epilogue: captura da Pocket Camera falhou: {e}");
                    let _ = op.camera_stop();
                    camera_running = false;
                }
            }
        }

        if last_activity.elapsed() >= KEEPALIVE_INTERVAL {
            last_activity = Instant::now();
            match op.cart_status() {
                Ok(cart) if !cart.header_valid => {
                    log::warn!("epilogue: cartucho removido durante o jogo; sessão de periféricos encerrada");
                    break;
                }
                Err(e) => {
                    log::warn!("epilogue: keepalive falhou ({e}); encerrando ponte de periféricos");
                    break;
                }
                Ok(_) => {}
            }
        }
    }

    if rumble_on {
        let _ = op.set_rumble(false);
    }
    if camera_running {
        let _ = op.camera_stop();
    }
    let _ = op.session_end();
    if release_led_on_exit {
        let _ = op.release_led();
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_event(
    op: &mut Operator<SerialTransport>,
    ev: PeripheralEvent,
    rumble_on: &mut bool,
    sensor_wanted: &mut bool,
    camera_running: &mut bool,
    last_activity: &mut Instant,
    has_rumble: bool,
    has_camera: bool,
) {
    match ev {
        PeripheralEvent::Rumble { strong, weak } => {
            let want = strong > 0 || weak > 0;
            if want != *rumble_on && has_rumble {
                if op.set_rumble(want).is_ok() {
                    *rumble_on = want;
                    *last_activity = Instant::now();
                }
            }
        }
        PeripheralEvent::SensorEnabled {
            accel,
            gyro,
            illuminance,
        } => {
            *sensor_wanted = accel || gyro || illuminance;
        }
        PeripheralEvent::CameraActive(active) => {
            if !has_camera || active == *camera_running {
                return;
            }
            if active {
                if op.camera_start().is_ok() {
                    *camera_running = true;
                    *last_activity = Instant::now();
                }
            } else {
                let _ = op.camera_stop();
                *camera_running = false;
                *last_activity = Instant::now();
            }
        }
    }
}

/// Converte os valores crus do GB Operator (<https://www.epilogue.co/developers/operations/peripherals#sensors>)
/// para as unidades padronizadas do `libretro.h`:
/// - Acelerômetro: g (gravidade padrão)
/// - Giroscópio: rad/s
/// - Iluminância: lux
pub(crate) fn map_sensor_to_libretro(kind: SensorKind, x: u16, y: u16, z: u16) -> [f32; 7] {
    let mut out = [0.0f32; 7];
    match kind {
        SensorKind::Mbc7Accel => {
            // Doc oficial: centro ~0x81D0, variação ~0x70 por 1 g.
            const CENTER: f32 = 0x81D0 as f32;
            const SCALE: f32 = 0x70 as f32;
            out[0] = (x as f32 - CENTER) / SCALE;
            out[1] = (y as f32 - CENTER) / SCALE;
            out[2] = 1.0;
        }
        SensorKind::GbaTilt => {
            // 12-bit X/Y centrado em ~0x3A0 (~0x100 por 1 g).
            const CENTER: f32 = 0x3A0 as f32;
            const SCALE: f32 = 0x100 as f32;
            out[0] = (x as f32 - CENTER) / SCALE;
            out[1] = (y as f32 - CENTER) / SCALE;
            out[2] = 1.0;
        }
        SensorKind::GbaGyro => {
            // Doc oficial: 12-bit Z em torno de 0x6C0 em repouso, sobe no sentido horário.
            const CENTER: f32 = 0x6C0 as f32;
            const SCALE: f32 = 0x100 as f32;
            out[5] = -((z as f32 - CENTER) / SCALE) * std::f32::consts::PI;
        }
        SensorKind::GbaSolar => {
            // Contagem do comparador solar → lux aproximado (Boktai lê RETRO_SENSOR_ILLUMINANCE).
            out[6] = (x as f32) * 50.0;
        }
        SensorKind::Unknown(_) => {}
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_mbc7_rest_and_1g_correctly() {
        let rest = map_sensor_to_libretro(SensorKind::Mbc7Accel, 0x81D0, 0x81D0, 0);
        assert!(rest[0].abs() < 1e-5);
        assert!(rest[1].abs() < 1e-5);
        let tilted = map_sensor_to_libretro(SensorKind::Mbc7Accel, 0x81D0 + 0x70, 0x81D0 - 0x70, 0);
        assert!((tilted[0] - 1.0).abs() < 1e-5);
        assert!((tilted[1] + 1.0).abs() < 1e-5);
    }

    #[test]
    fn maps_gba_gyro_rest_to_zero() {
        let rest = map_sensor_to_libretro(SensorKind::GbaGyro, 0, 0, 0x6C0);
        assert!(rest[5].abs() < 1e-5);
    }
}
