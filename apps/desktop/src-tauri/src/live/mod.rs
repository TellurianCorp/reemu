//! Transmissão ao vivo do jogo, lado do app: guarda a torneira de quadros única
//! do processo e os pontos por onde o resto do app a alimenta e a zera.
//! A torneira é uma só porque o jogo é apresentado por dois caminhos (a bomba de
//! vídeo e o `poll_frame`) e os dois precisam enxergar a mesma marca de placa de vídeo.

// O consumidor vem na camada de sessão; até lá nada fora dos testes usa o cliente.
#[allow(dead_code)]
pub mod api;
pub mod dev;
// O consumidor vem na camada de sessão; até lá nada fora dos testes usa a máquina.
#[allow(dead_code)]
pub mod machine;
pub mod pipeline;
pub mod whip;

use std::sync::OnceLock;

use live_feed::FrameTap;

static TAP: OnceLock<FrameTap> = OnceLock::new();

/// Os testes que mexem na torneira única do app (a marca de placa de vídeo, a captura)
/// seguram esta trava para não se atropelarem. É do `tokio` porque fica segura através
/// de `.await`.
#[cfg(test)]
pub(crate) static TAP_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A torneira do app. Uma só, para os dois pontos de captura.
pub fn tap() -> &'static FrameTap {
    TAP.get_or_init(FrameTap::new)
}

/// Chamado nos pontos de captura, na thread que apresenta o jogo.
pub fn offer_frame(frame: &domain::frame_source::Frame) {
    tap().offer(frame);
}

/// Um jogo está sendo descarregado: encerra a transmissão de desenvolvimento, se houver, e
/// zera a marca de placa de vídeo. Um quadro de placa de vídeo do jogo antigo que chegue
/// depois liga a marca de novo; ela se desfaz sozinha depois de
/// `live_feed::GPU_MARK_HEAL_FRAMES` quadros de CPU seguidos do jogo seguinte (cerca de 1,5 s
/// a 60 quadros por segundo).
pub async fn on_game_unloaded() {
    dev::stop_if_running().await;
    tap().reset_session();
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::frame_source::{
        DmabufPlaneInfo, Frame, FrameMetadata, FrameOrigin, GpuTextureHandle,
    };

    struct FakeGpu;

    impl GpuTextureHandle for FakeGpu {
        fn slot(&self) -> u32 {
            0
        }
        fn take_plane(&self) -> Option<DmabufPlaneInfo> {
            None
        }
    }

    #[tokio::test]
    async fn the_app_has_one_tap_and_unloading_resets_it() {
        let _tap = TAP_TEST_LOCK.lock().await;
        tap().reset_session();
        let frame = Frame {
            origin: FrameOrigin::HardwareTexture(Box::new(FakeGpu)),
            metadata: FrameMetadata {
                native_width: 640,
                native_height: 480,
                aspect_ratio: 4.0 / 3.0,
                rotation_degrees: 0,
            },
        };
        assert!(!tap().gpu_session());
        offer_frame(&frame);
        assert!(tap().gpu_session());
        assert!(
            tap().gpu_session(),
            "a segunda chamada de tap() é o mesmo objeto"
        );
        assert!(std::ptr::eq(tap(), tap()));

        on_game_unloaded().await;
        assert!(!tap().gpu_session());
    }
}
