//! Costura de teste: fonte e destino de audio em memoria no lugar do `cpal`.
//!
//! So existe com a feature `test-io`, que o app nunca liga; os testes do
//! proprio crate a ligam pela dev-dependency de si mesmo no `Cargo.toml`. O
//! resto do caminho (quadros de 10 ms, referencia, APM, fonte do SDK, mistura
//! e referencia da voz recebida) e o mesmo do aplicativo.

use ringbuf::traits::{Producer, Split};
use ringbuf::{HeapCons, HeapProd, HeapRb};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::RATE;

/// O que tocou fica guardado ate 30 s; o mais antigo sai primeiro.
const MAX_PLAYED: usize = 30 * RATE as usize;

/// Pontas que o motor consome (`VoiceSession::connect_test_io`).
pub struct TestIo {
    pub(crate) input: TestSource,
    pub(crate) output: TestSink,
    pub(crate) game_hook: bool,
}

pub(crate) struct TestSource {
    pub(crate) samples: HeapCons<i16>,
    pub(crate) open: Arc<AtomicBool>,
}

pub(crate) struct TestSink {
    pub(crate) played: Arc<Mutex<Vec<i16>>>,
    pub(crate) open: Arc<AtomicBool>,
}

/// O "microfone": o teste empurra PCM mono 48 kHz no ritmo que quiser.
#[derive(Clone)]
pub struct TestInput {
    samples: Arc<Mutex<HeapProd<i16>>>,
    open: Arc<AtomicBool>,
}

impl TestInput {
    /// Devolve quantas amostras couberam (o resto e descartado, como num
    /// microfone cujo leitor atrasou).
    pub fn push(&self, mono_48k: &[i16]) -> usize {
        self.samples
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push_slice(mono_48k)
    }

    /// Verdadeiro entre o motor abrir a fonte e solta-la.
    pub fn is_open(&self) -> bool {
        self.open.load(Ordering::Acquire)
    }
}

/// A "caixa de som": guarda o PCM mono 48 kHz que o motor tocou.
#[derive(Clone)]
pub struct TestOutput {
    played: Arc<Mutex<Vec<i16>>>,
    open: Arc<AtomicBool>,
}

impl TestOutput {
    /// Tudo o que tocou desde a ultima chamada.
    pub fn take(&self) -> Vec<i16> {
        std::mem::take(&mut *self.played.lock().unwrap_or_else(|p| p.into_inner()))
    }

    pub fn is_open(&self) -> bool {
        self.open.load(Ordering::Acquire)
    }
}

impl TestSink {
    pub(crate) fn play(&self, frame: &[i16]) {
        let mut played = self.played.lock().unwrap_or_else(|p| p.into_inner());
        played.extend_from_slice(frame);
        if played.len() > MAX_PLAYED {
            let excess = played.len() - MAX_PLAYED;
            played.drain(..excess);
        }
    }
}

/// Uma fonte e um destino novos. `game_hook` liga o gancho do som do jogo
/// (`audio_desktop::tap::set_voice_audio_hook`), que e global no processo: so
/// uma sessao por vez deve pedi-lo.
pub fn devices(game_hook: bool) -> (TestIo, TestInput, TestOutput) {
    let (prod, cons) = HeapRb::<i16>::new(RATE as usize).split();
    let in_open = Arc::new(AtomicBool::new(false));
    let played = Arc::new(Mutex::new(Vec::new()));
    let out_open = Arc::new(AtomicBool::new(false));
    (
        TestIo {
            input: TestSource {
                samples: cons,
                open: Arc::clone(&in_open),
            },
            output: TestSink {
                played: Arc::clone(&played),
                open: Arc::clone(&out_open),
            },
            game_hook,
        },
        TestInput {
            samples: Arc::new(Mutex::new(prod)),
            open: in_open,
        },
        TestOutput {
            played,
            open: out_open,
        },
    )
}

fn noise(n: u64) -> f32 {
    let mut x = n.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 31;
    (x >> 11) as f32 / (1u64 << 53) as f32 * 2.0 - 1.0
}

/// Musica sintetica de jogo, deterministica e funcao pura da amostra `n` a
/// 48 kHz (uma copia atrasada e exatamente a mesma musica): 120 bpm, baixo e
/// acorde em dente de serra, melodia em onda quadrada, bumbo, caixa e chimbal.
/// Pico perto de 0,8 da escala cheia. `n < 0` e silencio.
pub fn song(n: i64) -> f32 {
    if n < 0 {
        return 0.0;
    }
    let sr = RATE as f32;
    let tau = std::f32::consts::TAU;
    let beat = i64::from(RATE / 2);
    let eighth = beat / 2;
    let tb = (n % beat) as f32 / sr;
    let te = (n % eighth) as f32 / sr;
    let t = n as f32 / sr;
    const ROOTS: [f32; 4] = [110.0, 87.31, 130.81, 98.0];
    const MELODY: [f32; 8] = [4.0, 5.04, 6.0, 7.55, 6.0, 5.04, 4.49, 5.04];
    let root = ROOTS[((n / (beat * 4)) % 4) as usize];
    let saw = |f: f32, harmonics: u32| -> f32 {
        (1..=harmonics)
            .map(|h| (tau * f * h as f32 * t).sin() / h as f32)
            .sum()
    };
    let square = |f: f32, odd: u32| -> f32 {
        (0..odd)
            .map(|j| {
                let h = (2 * j + 1) as f32;
                (tau * f * h * t).sin() / h
            })
            .sum()
    };
    let bass = saw(root, 6) * 0.18 * (-tb * 2.0).exp();
    let pad = (saw(root * 2.0, 5) + saw(root * 2.52, 5) + saw(root * 3.0, 5)) * 0.05;
    let step = ((n / eighth) % 8) as usize;
    let lead = square(root * MELODY[step], 5) * 0.08 * (-te * 4.0).exp();
    let kick = (tau * (50.0 + 70.0 * (-tb * 30.0).exp()) * tb).sin() * 0.35 * (-tb * 12.0).exp();
    let snare = if (n / beat) % 2 == 1 {
        noise(n as u64) * 0.18 * (-tb * 15.0).exp()
    } else {
        0.0
    };
    let hat = (noise(n as u64) - noise(n as u64 + 1)) * 0.05 * (-te * 60.0).exp();
    0.8 * (bass + pad + lead + kick + snare + hat)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn song_is_deterministic_and_within_full_scale() {
        let peak = (0..RATE as i64 * 4)
            .map(|n| song(n).abs())
            .fold(0.0f32, f32::max);
        assert!(peak > 0.3 && peak < 1.0, "pico {peak}");
        assert_eq!(song(12_345).to_bits(), song(12_345).to_bits());
        assert_eq!(song(-1), 0.0);
    }

    #[test]
    fn output_keeps_what_was_played_until_taken() {
        let (io, _input, output) = devices(false);
        io.output.play(&[1, 2, 3]);
        assert_eq!(output.take(), vec![1, 2, 3]);
        assert!(output.take().is_empty());
    }
}
