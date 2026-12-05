//! Publicador WebRTC (WHIP) da transmissão ao vivo do ReEmu.
//!
//! Esta crate recebe RTP local (vídeo H.264 e áudio Opus) e o envia a um servidor de mídia
//! por WebRTC. Ela não captura, não codifica e não fala HTTP: quem a usa entrega pacotes RTP
//! prontos e a oferta/resposta SDP é trocada por quem chama.
//!
//! A API pública não expõe o str0m: nenhum tipo da biblioteca aparece em assinaturas públicas,
//! de modo que trocá-la não quebra os chamadores.

// Ainda sem chamador fora dos testes: o primeiro chega com a sessão.
#[allow(dead_code)]
mod rtp;

mod error;

// Ainda sem chamador fora dos testes: o primeiro chega com o publicador.
#[allow(dead_code)]
mod intake;

// Ainda sem chamador fora dos testes: o primeiro chega com a sessão.
#[allow(dead_code)]
mod negotiate;

// Ainda sem chamador fora dos testes: o primeiro chega com o publicador.
#[allow(dead_code)]
mod net;

pub use error::PublishError;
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

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use str0m::media::{Direction, MediaKind};
    use str0m::{Candidate, Rtc};

    use super::ensure_crypto;

    #[test]
    fn crypto_provider_builds_an_offer() {
        ensure_crypto();
        ensure_crypto();

        let mut rtc = Rtc::builder()
            .set_rtp_mode(true)
            .clear_codecs()
            .enable_h264(true)
            .enable_opus(true, false)
            .build(Instant::now());
        let addr = "127.0.0.1:5000".parse().unwrap();
        rtc.add_local_candidate(Candidate::host(addr, "udp").unwrap());

        let mut api = rtc.sdp_api();
        api.add_media(MediaKind::Video, Direction::SendOnly, None, None, None);
        api.add_media(MediaKind::Audio, Direction::SendOnly, None, None, None);
        let (offer, _pending) = api.apply().unwrap();
        let sdp = offer.to_sdp_string();

        assert!(sdp.contains("m=video"));
        assert!(sdp.contains("m=audio"));
        assert!(sdp.contains("a=fingerprint:sha-256"));
        assert_eq!(sdp.lines().filter(|l| l.trim() == "a=sendonly").count(), 2);
    }
}
