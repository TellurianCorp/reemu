//! Som do jogo: um anel pequeno e a conversão para blocos fixos de 48 kHz.
//!
//! A thread de áudio do emulador entrega amostras em qualquer taxa e em rajadas
//! irregulares; o escritor do som pede, a cada 20 ms, exatamente 960 quadros estéreo
//! em 48 kHz. O relógio do emulador e o de parede discordam por frações de por cento,
//! então a razão de conversão é corrigida pelo nível do anel, para mantê-lo perto de
//! 60 ms sem secar nem transbordar. Não há relógio nem thread aqui: quem chama marca
//! os 20 ms.
//!
//! A correção soma uma parte proporcional ao erro do nível e uma parte integral. Só
//! com a proporcional, o nível de repouso dependeria do desvio do relógio (uma fonte
//! 0,4% lenta repousa perto de 36 ms, onde um quadro atrasado já corta o som); a
//! integral acumula o desvio e devolve o nível aos 60 ms com qualquer desvio dentro
//! do limite de correção.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};

use audio_desktop::{RateControl, Resampler};

use crate::{
    AUDIO_CHUNK_FRAMES, AUDIO_RATE, RATE_CORRECTION_MAX, RATE_INTEGRAL_GAIN, RING_CAPACITY_MS,
    RING_TARGET_MS,
};

/// Amostras intercaladas (dois canais) de um bloco de saída.
const CHUNK_SAMPLES: usize = AUDIO_CHUNK_FRAMES * 2;

/// Maior taxa declarada aceita. Acima disso a taxa não tem sentido, e aceitá-la faria
/// a thread de áudio reservar um anel do tamanho dela.
const MAX_DECLARED_RATE: u32 = 384_000;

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
        if rate == 0 || rate > MAX_DECLARED_RATE || frames == 0 {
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
    /// Parte integral da correção de ritmo: o desvio do relógio aprendido até aqui.
    integral: f32,
    /// Taxa declarada a que a parte integral se refere; zero antes da primeira tomada.
    rate: u32,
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
        integral: 0.0,
        rate: 0,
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
        // A parte integral anda uma vez por bloco, na primeira tomada.
        let mut first_take = true;
        while self.pending.len() < CHUNK_SAMPLES {
            let missing = (CHUNK_SAMPLES - self.pending.len()) / 2;
            let Some(ratio) = self.take(missing, first_take) else {
                break;
            };
            first_take = false;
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
        // O anel secou no meio do bloco: o resto é silêncio e o anel volta a encher. A
        // parte integral fica: o desvio do relógio não mudou.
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
        // Duas tomadas da trava. Um `push` que troque a taxa entre elas faz `level_ms` dividir
        // um nível da taxa antiga pela nova, e o número pode sair muito errado (5292 quadros
        // de 44100 Hz lidos a 32040 Hz dão 165 ms). É só diagnóstico; a leitura seguinte sai certa.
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
    /// razão de conversão a usar com ela. `None` com o anel vazio. Com `integrate`, a
    /// parte integral da correção dá o passo deste bloco.
    fn take(&mut self, missing: usize, integrate: bool) -> Option<f64> {
        let mut guard = lock(&self.ring);
        let ring = &mut *guard;
        let level = ring.frames.len();
        if level == 0 || ring.rate == 0 {
            return None;
        }
        if ring.rate != self.rate {
            // Outra taxa declarada é outra fonte: o desvio aprendido não vale para ela.
            self.rate = ring.rate;
            self.integral = 0.0;
        }
        // Anel acima do alvo (metade da capacidade): correção negativa, cada quadro de
        // saída consome mais entrada.
        let fill = level as f32 / ring.capacity as f32;
        let proportional = self.control.factor(fill) - 1.0;
        if integrate {
            self.integral = (self.integral + RATE_INTEGRAL_GAIN * (0.5 - fill))
                .clamp(-RATE_CORRECTION_MAX, RATE_CORRECTION_MAX);
        }
        let correction =
            (proportional + self.integral).clamp(-RATE_CORRECTION_MAX, RATE_CORRECTION_MAX);
        let ratio = f64::from(AUDIO_RATE) / f64::from(ring.rate) * f64::from(1.0 + correction);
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
        input.push(&[5, 6], 384_001);
        input.push(&[5, 6], u32::MAX);
        input.push(&[], 48_000);
        assert_eq!(pacer.level_frames(), 1);
        assert_eq!(pacer.counters(), before);
        // 384 kHz ainda vale: a taxa nova descarta o quadro antigo e guarda o que chegou.
        input.push(&[5, 6], 384_000);
        assert_eq!(pacer.level_frames(), 1);
        assert_eq!(pacer.counters().dropped_frames, before.dropped_frames + 1);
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
        /// Recebe os mesmos `push` que `input`, para comparar com outro ritmo.
        mirror: Option<AudioInput>,
        /// Um `push` segurado: o índice dele e o instante em que chega de fato.
        late: Option<(u64, u64)>,
        pushes: u64,
        chunks: u64,
        samples: Vec<i16>,
        out: [i16; CHUNK],
        /// Nível lido logo antes do último bloco, em milissegundos na taxa nominal.
        before_take_ms: f64,
    }

    impl Sim {
        fn new() -> Self {
            let (input, pacer) = audio_pair();
            Self {
                input,
                pacer,
                mirror: None,
                late: None,
                pushes: 0,
                chunks: 0,
                samples: Vec::new(),
                out: [0; CHUNK],
                before_take_ms: 0.0,
            }
        }

        /// Faz os `push` devidos até o instante do próximo bloco e pede o bloco. A fonte
        /// declara `nominal` Hz e entrega de fato `nominal × factor` quadros por segundo.
        fn step(&mut self, nominal: u32, factor: f64) -> AudioCounters {
            let now = self.chunks * 20_000;
            let r = f64::from(nominal) * factor;
            loop {
                let regular = self.pushes * 16_667;
                match self.late {
                    Some((index, at)) if at <= now && at < regular => {
                        self.push(index, r, nominal);
                        self.late = None;
                    }
                    _ if regular <= now => {
                        if self.late.map(|(index, _)| index) != Some(self.pushes) {
                            self.push(self.pushes, r, nominal);
                        }
                        self.pushes += 1;
                    }
                    _ => break,
                }
            }
            self.chunk(nominal)
        }

        /// Um bloco sem `push` nenhum: a fonte parou.
        fn starve(&mut self, nominal: u32) -> AudioCounters {
            let now = self.chunks * 20_000;
            while self.pushes * 16_667 <= now {
                self.pushes += 1;
            }
            self.chunk(nominal)
        }

        /// O `push` de índice `k`, com `floor((k + 1) × r / 60) - floor(k × r / 60)` quadros.
        fn push(&mut self, k: u64, r: f64, nominal: u32) {
            let k = k as f64;
            let frames = ((k + 1.0) * r / 60.0).floor() - (k * r / 60.0).floor();
            self.samples.clear();
            self.samples.resize(frames as usize * 2, 1000);
            self.input.push(&self.samples, nominal);
            if let Some(mirror) = &self.mirror {
                mirror.push(&self.samples, nominal);
            }
        }

        fn chunk(&mut self, nominal: u32) -> AudioCounters {
            self.before_take_ms = self.pacer.level_frames() as f64 * 1000.0 / f64::from(nominal);
            self.pacer.next_chunk(&mut self.out);
            self.chunks += 1;
            self.pacer.counters()
        }
    }

    /// Média de `window` leituras seguidas.
    fn mean(window: &[f64]) -> f64 {
        window.iter().sum::<f64>() / window.len() as f64
    }

    /// Quantos blocos até a média de 250 leituras antes da tomada entrar em 55 a 65 ms e
    /// não sair mais até o fim da série. `None` se ela termina fora da faixa.
    fn settling_chunks(levels: &[f64]) -> Option<usize> {
        const WINDOW: usize = 250;
        let inside = |end: usize| (55.0..=65.0).contains(&mean(&levels[end - WINDOW..end]));
        let last = levels.len();
        if last < WINDOW || !inside(last) {
            return None;
        }
        let mut end = last;
        while end > WINDOW && inside(end - 1) {
            end -= 1;
        }
        Some(end)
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

    #[test]
    fn level_returns_to_the_target_under_drift() {
        for factor in [0.996, 1.004, 0.992, 1.008] {
            let mut sim = Sim::new();
            let mut tail = Vec::with_capacity(500);
            let mut first_underrun = None;
            for chunk in 0..6000 {
                let c = sim.step(44_100, factor);
                if c.underruns > 0 && first_underrun.is_none() {
                    first_underrun = Some(chunk);
                }
                if chunk >= 5500 {
                    tail.push(sim.before_take_ms);
                }
            }
            let end = sim.pacer.counters();
            let level = mean(&tail);
            let seen = format!(
                "fator {factor}: nível médio antes da tomada {level:.1} ms nos últimos 500 \
                 blocos, primeiro underrun no bloco {first_underrun:?}, {end:?}"
            );
            assert_eq!(end.underruns, 0, "{seen}");
            assert_eq!(end.dropped_frames, 0, "{seen}");
            assert!((55.0..=65.0).contains(&level), "{seen}");
        }
    }

    #[test]
    fn a_late_frame_does_not_cut_the_sound() {
        for factor in [0.996, 1.0, 1.004] {
            // Seis `push` seguidos cobrem todas as fases do ciclo de 100 ms (6 `push`, 5 blocos).
            for phase in 0..6 {
                let mut sim = Sim::new();
                for _ in 0..3000 {
                    sim.step(44_100, factor);
                }
                let index = sim.pushes + phase;
                sim.late = Some((index, index * 16_667 + 25_000));
                let held = sim.pacer.counters();
                for _ in 0..500 {
                    sim.step(44_100, factor);
                }
                let end = sim.pacer.counters();
                let seen =
                    format!("fator {factor}, push {index} 25 ms atrasado: {held:?} -> {end:?}");
                assert_eq!(sim.late, None, "{seen}");
                assert_eq!(end.underruns, held.underruns, "{seen}");
                assert_eq!(end.dropped_frames, held.dropped_frames, "{seen}");
            }
        }
    }

    #[test]
    fn integral_is_kept_across_an_underrun_and_reset_on_a_rate_change() {
        let mut sim = Sim::new();
        let mut levels = Vec::new();
        for _ in 0..3000 {
            sim.step(44_100, 0.996);
            levels.push(sim.before_take_ms);
        }
        let first = settling_chunks(&levels);
        assert!(
            first.is_some(),
            "não assentou em 3000 blocos: {:?}",
            sim.pacer.counters()
        );

        // A fonte para até o anel secar uma vez; depois volta no mesmo ritmo.
        let starved = sim.pacer.counters().underruns;
        for _ in 0..50 {
            if sim.starve(44_100).underruns > starved {
                break;
            }
        }
        assert_eq!(sim.pacer.counters().underruns, starved + 1);
        levels.clear();
        for _ in 0..2000 {
            sim.step(44_100, 0.996);
            levels.push(sim.before_take_ms);
        }
        let again = settling_chunks(&levels);
        assert!(
            again.is_some_and(|n| n <= 1000 && Some(n) < first),
            "assentou em {first:?} blocos no começo e em {again:?} depois do underrun"
        );

        // Seca de novo e volta declarando outra taxa: a parte integral recomeça do zero,
        // e o ritmo passa a se comportar igual a um novo que recebe os mesmos `push`.
        let starved = sim.pacer.counters().underruns;
        for _ in 0..50 {
            if sim.starve(44_100).underruns > starved {
                break;
            }
        }
        assert_eq!(sim.pacer.counters().underruns, starved + 1);
        let (mirror, mut fresh) = audio_pair();
        sim.mirror = Some(mirror);
        let mut fresh_out = [0i16; CHUNK];
        for chunk in 0..500 {
            sim.step(48_000, 0.996);
            fresh.next_chunk(&mut fresh_out);
            assert_eq!(
                sim.pacer.level_frames(),
                fresh.level_frames(),
                "bloco {chunk} depois da troca de taxa"
            );
            assert_eq!(sim.out, fresh_out, "bloco {chunk} depois da troca de taxa");
        }
    }
}
