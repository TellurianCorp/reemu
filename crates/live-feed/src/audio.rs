//! Som do jogo: um anel pequeno e a conversão para blocos fixos de 48 kHz.
//!
//! A thread de áudio do emulador entrega amostras em qualquer taxa e em rajadas
//! irregulares; o escritor do som pede, a cada 20 ms, exatamente 960 quadros estéreo
//! em 48 kHz. O relógio do emulador e o de parede discordam por frações de por cento,
//! então a razão de conversão é corrigida pelo nível do anel, para mantê-lo perto de
//! 60 ms sem secar nem transbordar. Não há relógio nem thread aqui: quem chama marca
//! os 20 ms.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};

use audio_desktop::{RateControl, Resampler};

use crate::{
    AUDIO_CHUNK_FRAMES, AUDIO_RATE, RATE_CORRECTION_MAX, RING_CAPACITY_MS, RING_TARGET_MS,
};

/// Amostras intercaladas (dois canais) de um bloco de saída.
const CHUNK_SAMPLES: usize = AUDIO_CHUNK_FRAMES * 2;

/// Quadros que cabem em `ms` milissegundos na taxa `rate`.
fn frames_in(rate: u32, ms: u32) -> usize {
    (u64::from(rate) * u64::from(ms) / 1000) as usize
}

/// O anel dividido entre a thread de áudio e o escritor do som.
struct Ring {
    /// Quadros estéreo, do mais antigo ao mais novo.
    frames: VecDeque<[i16; 2]>,
    /// Taxa declarada no último `push`; zero antes do primeiro.
    rate: u32,
    /// `RING_CAPACITY_MS` na taxa declarada, em quadros (pelo menos um).
    capacity: usize,
    /// Quadros jogados fora por anel cheio ou troca de taxa.
    dropped: u64,
}

/// Toma a trava do anel. Ninguém entra em pânico com ela tomada, mas uma trava
/// envenenada não pode calar o som: o anel continua válido.
fn lock(ring: &Mutex<Ring>) -> MutexGuard<'_, Ring> {
    ring.lock().unwrap_or_else(|p| p.into_inner())
}

/// Entrada do som do jogo. É o que o gancho chama. `Send + Sync`, clonável.
#[derive(Clone)]
pub struct AudioInput {
    ring: Arc<Mutex<Ring>>,
}

impl AudioInput {
    /// Amostras estéreo intercaladas na taxa `rate`. Nunca espera por E/S.
    pub fn push(&self, samples: &[i16], rate: u32) {
        let frames = samples.len() / 2;
        if rate == 0 || frames == 0 {
            return;
        }
        let mut guard = lock(&self.ring);
        let ring = &mut *guard;
        if ring.rate != rate {
            // O que havia era de outra taxa e não se mistura com o que chegou.
            ring.dropped += ring.frames.len() as u64;
            ring.frames.clear();
            ring.rate = rate;
            ring.capacity = frames_in(rate, RING_CAPACITY_MS).max(1);
            ring.frames.reserve(ring.capacity);
        }
        // Do que chegou, só os últimos `capacity` quadros podem ficar; para eles
        // caberem, saem os mais antigos do anel.
        let keep = frames.min(ring.capacity);
        let overflow = (ring.frames.len() + keep).saturating_sub(ring.capacity);
        ring.frames.drain(..overflow);
        ring.dropped += (overflow + frames - keep) as u64;
        let fresh = &samples[(frames - keep) * 2..frames * 2];
        ring.frames
            .extend(fresh.chunks_exact(2).map(|pair| [pair[0], pair[1]]));
    }
}

/// O que o som fez até agora, para o diagnóstico da transmissão.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AudioCounters {
    /// Quadros de silêncio entregues (anel vazio ou ainda enchendo).
    pub silence_frames: u64,
    /// Vezes em que o anel secou depois de já estar tocando.
    pub underruns: u64,
    /// Quadros jogados fora (anel cheio ou troca de taxa).
    pub dropped_frames: u64,
    /// Som guardado no anel agora, em milissegundos na taxa declarada.
    pub level_ms: u32,
}

/// Entrega blocos de exatamente 960 quadros estéreo em 48 kHz. Sem relógio: quem chama marca os 20 ms.
pub struct AudioPacer {
    ring: Arc<Mutex<Ring>>,
    /// Enchendo (`false`, o estado inicial) ou tocando (`true`).
    playing: bool,
    control: RateControl,
    resampler: Resampler,
    /// Quadros tirados do anel na passada corrente.
    taken: Vec<[i16; 2]>,
    /// Os mesmos quadros em `f32`, na escala de `i16`.
    converted: Vec<[f32; 2]>,
    /// Saída do conversor ainda não entregue, intercalada; o que passa de um bloco fica para o seguinte.
    pending: Vec<f32>,
    silence_frames: u64,
    underruns: u64,
}

/// Cria a entrada e o ritmo do som, ligados pelo mesmo anel, vazio.
pub fn audio_pair() -> (AudioInput, AudioPacer) {
    let ring = Arc::new(Mutex::new(Ring {
        frames: VecDeque::new(),
        rate: 0,
        capacity: 1,
        dropped: 0,
    }));
    let pacer = AudioPacer {
        ring: Arc::clone(&ring),
        playing: false,
        control: RateControl::new(RATE_CORRECTION_MAX, true),
        resampler: Resampler::default(),
        taken: Vec::new(),
        converted: Vec::new(),
        pending: Vec::with_capacity(CHUNK_SAMPLES * 2),
        silence_frames: 0,
        underruns: 0,
    };
    (AudioInput { ring }, pacer)
}

impl AudioPacer {
    /// Preenche `out` com o próximo bloco de 20 ms.
    pub fn next_chunk(&mut self, out: &mut [i16; AUDIO_CHUNK_FRAMES * 2]) {
        if !self.playing {
            let ring = lock(&self.ring);
            let level = ring.frames.len();
            self.playing = level > 0 && level >= frames_in(ring.rate, RING_TARGET_MS);
            drop(ring);
            if !self.playing {
                out.fill(0);
                self.silence_frames += AUDIO_CHUNK_FRAMES as u64;
                return;
            }
        }
        while self.pending.len() < CHUNK_SAMPLES {
            let missing = (CHUNK_SAMPLES - self.pending.len()) / 2;
            let Some(ratio) = self.take(missing) else {
                break;
            };
            // Fora da trava: converter e reamostrar.
            self.converted.clear();
            self.converted.extend(
                self.taken
                    .iter()
                    .map(|&[l, r]| [f32::from(l), f32::from(r)]),
            );
            self.resampler
                .process(&self.converted, ratio, &mut self.pending);
        }
        let ready = self.pending.len().min(CHUNK_SAMPLES);
        for (dst, &src) in out.iter_mut().zip(&self.pending[..ready]) {
            *dst = saturate(src);
        }
        if ready == CHUNK_SAMPLES {
            self.pending.drain(..CHUNK_SAMPLES);
            return;
        }
        // O anel secou no meio do bloco: o resto é silêncio e o anel volta a encher.
        out[ready..].fill(0);
        self.silence_frames += ((CHUNK_SAMPLES - ready) / 2) as u64;
        self.underruns += 1;
        self.resampler = Resampler::default();
        self.pending.clear();
        self.playing = false;
    }

    /// O que o som fez até agora.
    pub fn counters(&self) -> AudioCounters {
        let level = self.level_frames();
        // Duas tomadas da trava: um `push` entre elas só move o diagnóstico de um passo.
        let (rate, dropped) = {
            let ring = lock(&self.ring);
            (ring.rate, ring.dropped)
        };
        let level_ms = match rate {
            0 => 0,
            rate => u32::try_from(level as u64 * 1000 / u64::from(rate)).unwrap_or(u32::MAX),
        };
        AudioCounters {
            silence_frames: self.silence_frames,
            underruns: self.underruns,
            dropped_frames: dropped,
            level_ms,
        }
    }

    /// Quadros guardados no anel agora, na taxa declarada.
    pub(crate) fn level_frames(&self) -> usize {
        lock(&self.ring).frames.len()
    }

    /// Tira do anel a entrada para `missing` quadros de saída, para `taken`, e devolve a
    /// razão de conversão a usar com ela. `None` com o anel vazio.
    fn take(&mut self, missing: usize) -> Option<f64> {
        let mut guard = lock(&self.ring);
        let ring = &mut *guard;
        let level = ring.frames.len();
        if level == 0 || ring.rate == 0 {
            return None;
        }
        // Anel acima do alvo: fator menor que 1, cada quadro de saída consome mais entrada.
        let fill = level as f32 / ring.capacity as f32;
        let ratio =
            f64::from(AUDIO_RATE) / f64::from(ring.rate) * f64::from(self.control.factor(fill));
        // Duas a mais cobrem o quadro que o conversor segura para interpolar.
        let wanted = (missing as f64 / ratio).ceil() as usize + 2;
        self.taken.clear();
        self.taken.extend(ring.frames.drain(..wanted.min(level)));
        Some(ratio)
    }
}

/// Volta para `i16`, arredondando e saturando nos extremos.
fn saturate(sample: f32) -> i16 {
    sample
        .round()
        .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHUNK: usize = AUDIO_CHUNK_FRAMES * 2;

    /// `frames` quadros estéreo com o mesmo valor nos dois canais.
    fn constant(frames: usize, value: i16) -> Vec<i16> {
        vec![value; frames * 2]
    }

    #[test]
    fn empty_ring_is_silence() {
        let (_input, mut pacer) = audio_pair();
        let mut out = [1i16; CHUNK];
        pacer.next_chunk(&mut out);
        assert!(out.iter().all(|&s| s == 0));
        let c = pacer.counters();
        assert_eq!(c.silence_frames, 960);
        assert_eq!(c.underruns, 0);
    }

    #[test]
    fn waits_for_the_target_level() {
        let (input, mut pacer) = audio_pair();
        let mut out = [1i16; CHUNK];
        input.push(&constant(1440, 1000), 48_000);
        pacer.next_chunk(&mut out);
        assert!(out.iter().all(|&s| s == 0), "30 ms ainda é enchimento");
        input.push(&constant(1920, 1000), 48_000);
        pacer.next_chunk(&mut out);
        let off = out.iter().find(|s| !(999..=1001).contains(*s));
        assert_eq!(off, None, "com 70 ms o bloco toca o que chegou");
    }

    #[test]
    fn full_ring_drops_the_oldest() {
        let (input, mut pacer) = audio_pair();
        let samples: Vec<i16> = (0..9600i16).flat_map(|i| [i, i]).collect();
        input.push(&samples, 48_000);
        assert_eq!(pacer.counters().dropped_frames, 3840);
        let mut out = [0i16; CHUNK];
        pacer.next_chunk(&mut out);
        assert!(
            (3839..=3841).contains(&out[0]),
            "primeira amostra {}",
            out[0]
        );
    }

    #[test]
    fn bad_input_is_ignored() {
        let (input, pacer) = audio_pair();
        input.push(&[1, 2, 3], 48_000);
        assert_eq!(pacer.level_frames(), 1);
        let before = pacer.counters();
        input.push(&[5, 6], 0);
        input.push(&[], 48_000);
        assert_eq!(pacer.level_frames(), 1);
        assert_eq!(pacer.counters(), before);
    }

    #[test]
    fn rate_change_restarts_the_ring() {
        let (input, pacer) = audio_pair();
        input.push(&constant(4800, 7), 48_000);
        input.push(&constant(441, 7), 44_100);
        assert_eq!(pacer.level_frames(), 441);
        assert_eq!(pacer.counters().dropped_frames, 4800);
    }

    #[test]
    fn halves_cross_threads() {
        fn shared<T: Send + Sync + Clone>() {}
        fn moved<T: Send>() {}
        shared::<AudioInput>();
        moved::<AudioPacer>();
    }

    /// Relógio simulado em microssegundos, a partir de zero: um `push` a cada 16_667 µs,
    /// um bloco a cada 20_000 µs, e o `push` vem antes quando os dois caem no mesmo instante.
    struct Sim {
        input: AudioInput,
        pacer: AudioPacer,
        pushes: u64,
        chunks: u64,
        samples: Vec<i16>,
        out: [i16; CHUNK],
    }

    impl Sim {
        fn new() -> Self {
            let (input, pacer) = audio_pair();
            Self {
                input,
                pacer,
                pushes: 0,
                chunks: 0,
                samples: Vec::new(),
                out: [0; CHUNK],
            }
        }

        /// Faz os `push` devidos até o instante do próximo bloco e pede o bloco. A fonte
        /// declara `nominal` Hz e entrega de fato `nominal × factor` quadros por segundo.
        fn step(&mut self, nominal: u32, factor: f64) -> AudioCounters {
            let now = self.chunks * 20_000;
            let r = f64::from(nominal) * factor;
            while self.pushes * 16_667 <= now {
                let k = self.pushes as f64;
                let frames = ((k + 1.0) * r / 60.0).floor() - (k * r / 60.0).floor();
                self.samples.clear();
                self.samples.resize(frames as usize * 2, 1000);
                self.input.push(&self.samples, nominal);
                self.pushes += 1;
            }
            self.pacer.next_chunk(&mut self.out);
            self.chunks += 1;
            self.pacer.counters()
        }
    }

    #[test]
    fn slow_and_fast_sources_last_a_minute() {
        for factor in [0.996, 1.004] {
            let mut sim = Sim::new();
            let mut settled = AudioCounters::default();
            let mut lowest = u32::MAX;
            let mut highest = 0;
            let mut first_underrun = None;
            for chunk in 0..3050 {
                let c = sim.step(44_100, factor);
                lowest = lowest.min(c.level_ms);
                highest = highest.max(c.level_ms);
                if c.underruns > 0 && first_underrun.is_none() {
                    first_underrun = Some(chunk);
                }
                if chunk == 49 {
                    settled = c;
                }
            }
            let end = sim.pacer.counters();
            let seen = format!(
                "fator {factor}: nível de {lowest} a {highest} ms, \
                 primeiro underrun no bloco {first_underrun:?}, {end:?}"
            );
            assert_eq!(end.underruns, 0, "{seen}");
            assert_eq!(end.dropped_frames, 0, "{seen}");
            assert_eq!(end.silence_frames, settled.silence_frames, "{seen}");
            assert!(lowest >= 1 && highest <= 119, "{seen}");
        }
    }

    #[test]
    fn declared_rate_change_keeps_the_output_whole() {
        let mut sim = Sim::new();
        let mut c = AudioCounters::default();
        for _ in 0..100 {
            c = sim.step(44_100, 1.0);
        }
        let before_switch = c;
        for _ in 0..100 {
            c = sim.step(32_040, 1.0);
        }
        let after_switch = c;
        assert!(
            after_switch.underruns - before_switch.underruns <= 1,
            "{before_switch:?} -> {after_switch:?}"
        );
        for _ in 0..200 {
            c = sim.step(32_040, 1.0);
        }
        assert_eq!(c.underruns, after_switch.underruns, "{c:?}");
        assert_eq!(c.dropped_frames, after_switch.dropped_frames, "{c:?}");
    }
}
