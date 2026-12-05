//! Publicador WebRTC (WHIP) da transmissão ao vivo do ReEmu.
//!
//! Esta crate recebe RTP local (vídeo H.264 e áudio Opus) e o envia a um servidor de mídia
//! por WebRTC. Ela não captura, não codifica e não fala HTTP: quem a usa entrega pacotes RTP
//! prontos e a oferta/resposta SDP é trocada por quem chama.
//!
//! A API pública não expõe o str0m: nenhum tipo da biblioteca aparece em assinaturas públicas,
//! de modo que trocá-la não quebra os chamadores.

mod error;
mod events;
mod negotiate;
mod rtp;

// Ainda sem chamador fora dos testes: o primeiro chega com o publicador.
#[allow(dead_code)]
mod intake;

// Ainda sem chamador fora dos testes: o primeiro chega com o publicador.
#[allow(dead_code)]
mod net;

// Ainda sem chamador fora dos testes: o primeiro chega com o publicador.
#[allow(dead_code)]
mod session;

#[cfg(test)]
mod testkit;

pub use error::PublishError;
pub use events::{FailReason, PublishStats, PublisherEvent};
pub use intake::RtpIntake;

/// Uma das duas trilhas de mídia que a crate publica.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Track {
    /// A trilha de vídeo (H.264).
    Video,
    /// A trilha de áudio (Opus).
    Audio,
}

/// Instala o provedor de criptografia do processo (DTLS/SRTP).
///
/// Pode ser chamada várias vezes: a segunda instalação é ignorada.
// Ainda sem chamador fora dos testes: o primeiro chega com o publicador.
#[allow(dead_code)]
pub(crate) fn ensure_crypto() {
    str0m::crypto::from_feature_flags().install_process_default();
}
