//! O que vai sair pela caixa de som (jogo e voz dos outros), para o
//! cancelamento de eco.

use crate::{FRAME, RATE};
use std::collections::VecDeque;

pub const MAX_REF_MS: usize = 200;

pub struct Reference {
    game: VecDeque<i16>,
    voice: VecDeque<i16>,
}

impl Reference {
    pub fn new() -> Self {
        Self {
            game: VecDeque::new(),
            voice: VecDeque::new(),
        }
    }

    pub fn push_game(&mut self, mono_48k: &[i16]) {
        Self::push(&mut self.game, mono_48k);
    }

    pub fn push_voice(&mut self, mono_48k: &[i16]) {
        Self::push(&mut self.voice, mono_48k);
    }

    /// Proximo quadro de 10 ms: soma saturada de jogo e voz; o que faltar em
    /// qualquer das duas filas conta como silencio.
    pub fn pop_frame(&mut self) -> [i16; FRAME] {
        let mut frame = [0i16; FRAME];
        for slot in frame.iter_mut() {
            let g = self.game.pop_front().unwrap_or(0);
            let v = self.voice.pop_front().unwrap_or(0);
            *slot = g.saturating_add(v);
        }
        frame
    }

    /// Deixa no maximo `max_ms` em cada fila, descartando o mais antigo. Jogo e
    /// voz chegam em relogios diferentes do microfone que os consome; sem este
    /// teto a fila que anda mais rapido acumula atraso ate os 200 ms.
    pub fn limit(&mut self, max_ms: usize) {
        let cap = max_ms * (RATE as usize / 1000);
        for q in [&mut self.game, &mut self.voice] {
            if q.len() > cap {
                q.drain(..q.len() - cap);
            }
        }
    }

    fn push(q: &mut VecDeque<i16>, samples: &[i16]) {
        let cap = MAX_REF_MS * (RATE as usize / 1000);
        q.extend(samples);
        if q.len() > cap {
            q.drain(..q.len() - cap);
        }
    }
}

impl Default for Reference {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reference_mixes_game_and_voice_with_saturation() {
        let mut r = Reference::new();
        r.push_game(&[30_000; FRAME]);
        r.push_voice(&[30_000; FRAME]);
        assert!(r.pop_frame().iter().all(|&s| s == i16::MAX));
        r.push_game(&[-30_000; FRAME]);
        r.push_voice(&[-30_000; FRAME]);
        assert!(r.pop_frame().iter().all(|&s| s == i16::MIN));
        r.push_game(&[100; FRAME]);
        r.push_voice(&[23; FRAME]);
        assert!(r.pop_frame().iter().all(|&s| s == 123));
    }

    #[test]
    fn reference_drops_the_oldest_past_200ms() {
        let mut r = Reference::new();
        let cap = MAX_REF_MS * 48;
        // 300 ms de jogo numerado: so os ultimos 200 ms ficam.
        let input: Vec<i16> = (0..cap + 100 * 48).map(|i| (i % 30_000) as i16).collect();
        r.push_game(&input);
        let first = r.pop_frame();
        assert_eq!(first[0], input[100 * 48]);
        let mut popped = 1;
        while r.pop_frame().iter().any(|&s| s != 0) {
            popped += 1;
        }
        assert!(popped <= MAX_REF_MS / 10);
    }

    #[test]
    fn limit_keeps_the_newest_of_each_queue() {
        let mut r = Reference::new();
        let game: Vec<i16> = (0..100 * 48).map(|i| i as i16).collect();
        r.push_game(&game);
        r.push_voice(&[7; 5 * 48]);
        r.limit(30);
        let first = r.pop_frame();
        // jogo: sobram os ultimos 30 ms (1440 amostras); voz: 240 < 1440, intacta.
        assert_eq!(first[0], game[70 * 48] + 7);
        assert_eq!(first[300], game[70 * 48 + 300]);
        r.pop_frame();
        r.pop_frame();
        assert_eq!(r.pop_frame(), [0i16; FRAME]);
    }

    #[test]
    fn reference_gives_silence_when_empty() {
        let mut r = Reference::new();
        assert_eq!(r.pop_frame(), [0i16; FRAME]);
        r.push_game(&[9; 10]);
        let f = r.pop_frame();
        assert_eq!(&f[..10], &[9; 10]);
        assert!(f[10..].iter().all(|&s| s == 0));
    }
}
