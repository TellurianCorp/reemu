//! Processamento de audio do libwebrtc exposto pelo SDK do LiveKit
//! (`livekit::webrtc::native::apm`): cancelamento de eco (AEC3), reducao de
//! ruido, ganho automatico (AGC2) e filtro de graves, todos ligados (D374).
//!
//! O SDK cria o modulo com `BuiltinAudioProcessingBuilder` e aplica so os
//! quatro interruptores (`webrtc-sys` 0.4.0, `include/livekit/apm.h`); o resto
//! da configuracao e o padrao do WebRTC.

use crate::FRAME;
use livekit::webrtc::native::apm::AudioProcessingModule;

/// Teto do atraso aceito pelo `set_stream_delay_ms` do WebRTC (0 a 500 ms).
const MAX_DELAY_MS: i32 = 500;

pub struct Apm {
    inner: AudioProcessingModule,
}

impl Apm {
    pub fn new() -> Self {
        Self {
            inner: AudioProcessingModule::new(true, true, true, true),
        }
    }

    /// Um quadro de 10 ms: `reference` e o que sai pela caixa de som neste
    /// instante (jogo mais voz recebida), `mic` e o que o microfone captou e
    /// sai limpo. `delay_ms` e o atraso entre a referencia chegar aqui e o eco
    /// dela chegar no microfone; o AEC3 usa como alinhamento inicial e refina
    /// sozinho.
    pub fn process(
        &mut self,
        reference: &mut [i16; FRAME],
        mic: &mut [i16; FRAME],
        delay_ms: i32,
    ) -> Result<(), String> {
        let rate = crate::RATE as i32;
        self.inner
            .process_reverse_stream(reference, rate, 1)
            .map_err(|e| e.message)?;
        self.inner
            .set_stream_delay_ms(delay_ms.clamp(0, MAX_DELAY_MS))
            .map_err(|e| e.message)?;
        self.inner
            .process_stream(mic, rate, 1)
            .map_err(|e| e.message)
    }
}

impl Default for Apm {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_io::song;
    use crate::RATE;

    fn rms(s: &[i16]) -> f64 {
        (s.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>() / s.len().max(1) as f64).sqrt()
    }

    /// `secs` segundos com o microfone ouvindo a musica 40 ms depois e 6 dB
    /// abaixo; devolve o rms dos ultimos 3 s do microfone e do que sai limpo.
    fn run(with_reference: bool, secs: usize) -> (f64, f64) {
        let mut apm = Apm::new();
        let delay = 40 * i64::from(RATE / 1000);
        let frames = secs * 100;
        let tail = frames - 300;
        let (mut mic_in, mut out) = (Vec::new(), Vec::new());
        for k in 0..frames {
            let mut reference = [0i16; FRAME];
            let mut mic = [0i16; FRAME];
            for i in 0..FRAME {
                let n = (k * FRAME + i) as i64;
                if with_reference {
                    reference[i] = (song(n) * 32767.0) as i16;
                }
                mic[i] = (song(n - delay) * 0.5 * 32767.0) as i16;
            }
            if k >= tail {
                mic_in.extend_from_slice(&mic);
            }
            apm.process(&mut reference, &mut mic, 0).unwrap();
            if k >= tail {
                out.extend_from_slice(&mic);
            }
        }
        (rms(&mic_in), rms(&out))
    }

    #[test]
    fn the_echo_of_the_reference_is_removed_from_the_microphone() {
        let (mic, without) = run(false, 6);
        let (_, with) = run(true, 6);
        let vs_control = 20.0 * (without / with.max(1e-9)).log10();
        let vs_mic = 20.0 * (mic / with.max(1e-9)).log10();
        eprintln!(
            "apm: microfone {mic:.0}, sem referencia {without:.0}, com referencia {with:.1}: \
             {vs_control:.1} dB contra o controle, {vs_mic:.1} dB contra o microfone"
        );
        assert!(vs_control >= 15.0, "atenuou so {vs_control:.1} dB");
    }

    #[test]
    fn process_accepts_a_delay_out_of_range() {
        let mut apm = Apm::new();
        let mut r = [0i16; FRAME];
        let mut m = [0i16; FRAME];
        apm.process(&mut r, &mut m, -5).unwrap();
        apm.process(&mut r, &mut m, 10_000).unwrap();
    }
}
