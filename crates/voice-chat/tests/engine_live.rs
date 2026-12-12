//! Motor de voz contra um `livekit-server --dev` local.
//!
//! Sobe com `REEMU_VOICE_TEST_URL=ws://127.0.0.1:7880` (chave `devkey`, segredo
//! `secret`, os do modo dev). Sem a variavel, cada teste escreve PULADO no stderr
//! (fora da captura do libtest, aparece na saida normal do `cargo test`) e passa.
//! O audio entra e sai pela costura `test_io` (feature `test-io`): uma fonte e
//! um destino em memoria no lugar do `cpal`, com o mesmo caminho de
//! processamento do aplicativo.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};
use voice_chat::test_io::{self, song, TestInput, TestOutput};
use voice_chat::{EngineEvent, VoiceSession, FRAME, RATE};

const SECRET_KEY: &str = "devkey";
const SECRET: &str = "secret";

fn server_url(test: &str) -> Option<String> {
    match std::env::var("REEMU_VOICE_TEST_URL") {
        Ok(url) if !url.trim().is_empty() => Some(url),
        _ => {
            // Direto no stderr do processo: o libtest so captura `print!` e
            // `eprint!`, entao o aviso aparece mesmo com o teste passando (sem
            // ele, `cargo test` mostraria "ok" sem ter rodado nada).
            use std::io::Write;
            let _ = writeln!(
                std::io::stderr(),
                "{test}: PULADO, sem REEMU_VOICE_TEST_URL (ex.: ws://127.0.0.1:7880 com livekit-server --dev)"
            );
            None
        }
    }
}

/// Entrada como a do servidor do Alvanista: so publica a fonte microfone.
fn token(room: &str, identity: &str) -> String {
    use livekit_api::access_token::{AccessToken, VideoGrants};
    AccessToken::with_api_key(SECRET_KEY, SECRET)
        .with_identity(identity)
        .with_name(identity)
        .with_grants(VideoGrants {
            room_join: true,
            room: room.to_owned(),
            can_publish: Some(true),
            can_subscribe: Some(true),
            can_publish_sources: vec!["microphone".to_owned()],
            ..Default::default()
        })
        .to_jwt()
        .expect("assinar a entrada")
}

fn room_name(test: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("reemu-voice-{test}-{nanos}")
}

struct Peer {
    session: VoiceSession,
    input: TestInput,
    output: TestOutput,
    events: UnboundedReceiver<EngineEvent>,
}

async fn join(url: &str, room: &str, identity: &str, game_hook: bool) -> Peer {
    let (io, input, output) = test_io::devices(game_hook);
    let (tx, events) = unbounded_channel();
    let session = tokio::time::timeout(
        Duration::from_secs(20),
        VoiceSession::connect_test_io(url, &token(room, identity), io, tx),
    )
    .await
    .expect("conectar dentro de 20 s")
    .expect("conectar");
    Peer {
        session,
        input,
        output,
        events,
    }
}

/// Empurra 10 ms por vez em tempo real, como um microfone. `mic(k)` devolve o
/// quadro `k`; `each(k)` roda antes de cada quadro (o eco usa para tocar o jogo).
struct Feeder {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Feeder {
    fn start(
        input: TestInput,
        mut mic: impl FnMut(usize) -> [i16; FRAME] + Send + 'static,
        mut each: impl FnMut(usize) + Send + 'static,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let s = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            let start = Instant::now();
            let mut k = 0usize;
            while !s.load(Ordering::Relaxed) {
                each(k);
                input.push(&mic(k));
                k += 1;
                let due = start + Duration::from_millis(10 * k as u64);
                if let Some(wait) = due.checked_duration_since(Instant::now()) {
                    std::thread::sleep(wait);
                }
            }
            drop(input);
        });
        Self {
            stop,
            handle: Some(handle),
        }
    }

    fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            h.join().unwrap();
        }
    }
}

fn tone_frame(freq: f32, amp: f32, k: usize) -> [i16; FRAME] {
    let mut f = [0i16; FRAME];
    for (i, s) in f.iter_mut().enumerate() {
        let n = (k * FRAME + i) as f32;
        *s = ((2.0 * std::f32::consts::PI * freq * n / RATE as f32).sin() * amp * 32767.0) as i16;
    }
    f
}

fn rms(s: &[i16]) -> f64 {
    if s.is_empty() {
        return 0.0;
    }
    (s.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>() / s.len() as f64).sqrt()
}

/// Amplitude da componente em `freq` (Goertzel), na mesma escala das amostras.
fn tone_amplitude(s: &[i16], freq: f64) -> f64 {
    let w = 2.0 * std::f64::consts::PI * freq / f64::from(RATE);
    let coeff = 2.0 * w.cos();
    let (mut s1, mut s2) = (0.0f64, 0.0f64);
    for &x in s {
        let s0 = f64::from(x) + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    let power = s1 * s1 + s2 * s2 - coeff * s1 * s2;
    2.0 * power.max(0.0).sqrt() / s.len().max(1) as f64
}

fn db(ratio: f64) -> f64 {
    20.0 * ratio.max(1e-9).log10()
}

/// Descarta o que o destino ja tocou e devolve os proximos `ms` milissegundos.
async fn listen(output: &TestOutput, ms: u64) -> Vec<i16> {
    output.take();
    tokio::time::sleep(Duration::from_millis(ms)).await;
    output.take()
}

/// Espera ate `limit` o destino tocar o tom de 1 kHz acima de -30 dBFS.
async fn wait_for_tone(output: &TestOutput, limit: Duration) -> Option<f64> {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        let heard = listen(output, 300).await;
        let amp = tone_amplitude(&heard, 1000.0);
        if amp > 1000.0 {
            return Some(amp);
        }
    }
    None
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tone_spoken_by_one_is_heard_by_the_other() {
    let Some(url) = server_url("a_tone_spoken_by_one_is_heard_by_the_other") else {
        return;
    };
    let room = room_name("tone");
    let b = join(&url, &room, "gamer-b", false).await;
    let a = join(&url, &room, "gamer-a", false).await;
    let feeder = Feeder::start(a.input, |k| tone_frame(1000.0, 0.3, k), |_| {});

    let amp = wait_for_tone(&b.output, Duration::from_secs(10)).await;
    let heard = listen(&b.output, 1000).await;
    feeder.stop();
    let amp = amp.expect("B devia ouvir o tom de 1 kHz de A");
    let total = rms(&heard) * std::f64::consts::SQRT_2;
    let tone = tone_amplitude(&heard, 1000.0);
    eprintln!(
        "tom: amplitude em 1 kHz {tone:.0} (pico de deteccao {amp:.0}), rms*sqrt2 {total:.0}, enviado {:.0}",
        0.3 * 32767.0
    );
    // O tom domina o que chega: a energia em 1 kHz e a maior parte do sinal.
    assert!(tone > 1000.0, "energia em 1 kHz baixa demais: {tone:.0}");
    assert!(
        tone > 0.7 * total,
        "1 kHz nao domina: {tone:.0} de {total:.0}"
    );

    a.session.leave().await;
    b.session.leave().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mic_off_sends_silence_and_mic_on_resumes() {
    let Some(url) = server_url("mic_off_sends_silence_and_mic_on_resumes") else {
        return;
    };
    let room = room_name("mute");
    let b = join(&url, &room, "gamer-b", false).await;
    let a = join(&url, &room, "gamer-a", false).await;
    let feeder = Feeder::start(a.input, |k| tone_frame(1000.0, 0.3, k), |_| {});

    assert!(
        wait_for_tone(&b.output, Duration::from_secs(10))
            .await
            .is_some(),
        "B devia ouvir A antes do mute"
    );

    a.session.set_mic(false);
    tokio::time::sleep(Duration::from_millis(700)).await;
    let muted = listen(&b.output, 1500).await;
    let muted_rms = rms(&muted);
    eprintln!(
        "mute: rms {muted_rms:.1} ({:.1} dBFS)",
        db(muted_rms / 32767.0)
    );
    assert!(
        muted_rms < 100.0,
        "com o microfone desligado B devia ouvir silencio, rms {muted_rms:.1}"
    );

    a.session.set_mic(true);
    let back = wait_for_tone(&b.output, Duration::from_secs(5)).await;
    feeder.stop();
    assert!(back.is_some(), "B devia voltar a ouvir A depois de religar");

    a.session.leave().await;
    b.session.leave().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn game_audio_fed_as_reference_is_removed_from_the_captured_signal() {
    let Some(url) = server_url("game_audio_fed_as_reference_is_removed_from_the_captured_signal")
    else {
        return;
    };
    const ECHO_DELAY: i64 = 40 * (RATE as i64 / 1000);
    const ECHO_GAIN: f32 = 0.5;
    let room = room_name("echo");
    let b = join(&url, &room, "gamer-b", false).await;
    let a = join(&url, &room, "gamer-a", true).await;

    // O jogo so passa pelo gancho quando `game_on`; o microfone ouve a musica
    // da caixa de som sempre, 40 ms depois e 6 dB abaixo.
    let game_on = Arc::new(AtomicBool::new(false));
    let on = Arc::clone(&game_on);
    let feeder = Feeder::start(
        a.input,
        |k| {
            let mut f = [0i16; FRAME];
            for (i, s) in f.iter_mut().enumerate() {
                let n = (k * FRAME + i) as i64 - ECHO_DELAY;
                *s = (song(n) * ECHO_GAIN * 32767.0) as i16;
            }
            f
        },
        move |k| {
            if on.load(Ordering::Relaxed) {
                let mut stereo = [0i16; FRAME * 2];
                for i in 0..FRAME {
                    let v = (song((k * FRAME + i) as i64) * 32767.0) as i16;
                    stereo[2 * i] = v;
                    stereo[2 * i + 1] = v;
                }
                audio_desktop::tap::push_game_samples(&stereo, RATE);
            }
        },
    );

    // Controle: sem referencia, o que entra no microfone chega a B.
    assert!(
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if rms(&listen(&b.output, 300).await) > 300.0 {
                    break;
                }
            }
        })
        .await
        .is_ok(),
        "B devia ouvir a musica sem a referencia"
    );
    let without = rms(&listen(&b.output, 2000).await);

    // Com a referencia: espera o cancelamento convergir e mede.
    game_on.store(true, Ordering::Relaxed);
    tokio::time::sleep(Duration::from_secs(5)).await;
    let with = rms(&listen(&b.output, 3000).await);

    // Prova de que foi a referencia: sem ela de novo, a musica volta a passar.
    game_on.store(false, Ordering::Relaxed);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let again = rms(&listen(&b.output, 1500).await);
    feeder.stop();

    let sent = {
        let mic: Vec<i16> = (0..RATE as i64 * 3)
            .map(|n| (song(n) * ECHO_GAIN * 32767.0) as i16)
            .collect();
        rms(&mic)
    };
    let vs_control = db(without / with.max(1e-9));
    let vs_mic = db(sent / with.max(1e-9));
    eprintln!(
        "eco: microfone rms {sent:.0}, B sem referencia {without:.0}, B com referencia {with:.1}, \
         B depois de tirar a referencia {again:.0}; atenuacao {vs_control:.1} dB contra o controle, \
         {vs_mic:.1} dB contra o microfone"
    );
    assert!(
        vs_control >= 15.0,
        "a musica devia cair pelo menos 15 dB com a referencia; caiu {vs_control:.1} dB"
    );
    assert!(
        again > without / 4.0,
        "sem a referencia a musica devia voltar (rms {again:.0}, controle {without:.0})"
    );

    a.session.leave().await;
    b.session.leave().await;
}

/// Espera o observador ver a faixa de microfone de `identity` mudar para
/// `muted` (evento `TrackMuted` ou `TrackUnmuted` vindo do servidor).
async fn wait_for_mute(
    seen: &mut UnboundedReceiver<livekit::RoomEvent>,
    identity: &str,
    muted: bool,
    limit: Duration,
) -> bool {
    tokio::time::timeout(limit, async {
        while let Some(ev) = seen.recv().await {
            let (participant, is_muted) = match ev {
                livekit::RoomEvent::TrackMuted { participant, .. } => (participant, true),
                livekit::RoomEvent::TrackUnmuted { participant, .. } => (participant, false),
                _ => continue,
            };
            if participant.identity().as_str() == identity && is_muted == muted {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false)
}

/// Espera o observador ver `identity` publicar uma faixa.
async fn wait_for_publication(
    seen: &mut UnboundedReceiver<livekit::RoomEvent>,
    identity: &str,
    limit: Duration,
) -> bool {
    tokio::time::timeout(limit, async {
        while let Some(ev) = seen.recv().await {
            if let livekit::RoomEvent::TrackPublished { participant, .. } = ev {
                if participant.identity().as_str() == identity {
                    return true;
                }
            }
        }
        false
    })
    .await
    .unwrap_or(false)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn set_mic_mutes_the_published_track_even_after_a_full_reconnect() {
    let Some(url) = server_url("set_mic_mutes_the_published_track_even_after_a_full_reconnect")
    else {
        return;
    };
    let room = room_name("republish");
    // Observador cru do SDK: ve o mute da faixa de A como a sala ve.
    let (observer, mut seen) = livekit::Room::connect(
        &url,
        &token(&room, "observer"),
        livekit::RoomOptions::default(),
    )
    .await
    .expect("observador conecta");
    let mut a = join(&url, &room, "gamer-a", false).await;
    assert!(
        wait_for_publication(&mut seen, "gamer-a", Duration::from_secs(10)).await,
        "o observador devia ver a faixa de A"
    );

    // Antes da reconexao: prova que o observador enxerga o mute.
    a.session.set_mic(false);
    assert!(
        wait_for_mute(&mut seen, "gamer-a", true, Duration::from_secs(5)).await,
        "antes da reconexao a sala devia ver a faixa silenciada"
    );
    a.session.set_mic(true);
    assert!(
        wait_for_mute(&mut seen, "gamer-a", false, Duration::from_secs(5)).await,
        "antes da reconexao a sala devia ver a faixa religada"
    );

    // Reconexao completa: o SDK republica a mesma faixa com outro sid.
    a.session
        .simulate_full_reconnect()
        .await
        .expect("simular reconexao completa");
    let back = tokio::time::timeout(Duration::from_secs(20), async {
        let mut reconnecting = false;
        while let Some(ev) = a.events.recv().await {
            match ev {
                EngineEvent::Reconnecting => reconnecting = true,
                EngineEvent::Connected if reconnecting => return true,
                _ => {}
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(back, "A devia anunciar Reconnecting e depois Connected");
    assert!(
        wait_for_publication(&mut seen, "gamer-a", Duration::from_secs(10)).await,
        "o observador devia ver a faixa republicada"
    );

    a.session.set_mic(false);
    assert!(
        wait_for_mute(&mut seen, "gamer-a", true, Duration::from_secs(5)).await,
        "depois da reconexao completa a sala devia ver a faixa silenciada"
    );
    a.session.set_mic(true);
    assert!(
        wait_for_mute(&mut seen, "gamer-a", false, Duration::from_secs(5)).await,
        "depois da reconexao completa a sala devia ver a faixa religada"
    );

    a.session.leave().await;
    let _ = observer.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn speakers_event_names_the_identity_that_talks() {
    let Some(url) = server_url("speakers_event_names_the_identity_that_talks") else {
        return;
    };
    let room = room_name("speakers");
    let mut b = join(&url, &room, "gamer-b", false).await;
    let a = join(&url, &room, "gamer-a", false).await;
    let feeder = Feeder::start(a.input, |k| tone_frame(440.0, 0.3, k), |_| {});

    let named = tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(ev) = b.events.recv().await {
            if let EngineEvent::Speakers(ids) = ev {
                if ids.iter().any(|id| id == "gamer-a") {
                    return ids;
                }
            }
        }
        Vec::new()
    })
    .await;
    feeder.stop();
    let ids = named.expect("B devia receber um Speakers com gamer-a em 10 s");
    assert!(ids.contains(&"gamer-a".to_owned()));
    assert!(
        !ids.contains(&"gamer-b".to_owned()),
        "B nao falou e nao devia aparecer: {ids:?}"
    );

    a.session.leave().await;
    b.session.leave().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn leave_disconnects_and_releases_the_devices() {
    let Some(url) = server_url("leave_disconnects_and_releases_the_devices") else {
        return;
    };
    let room = room_name("leave");
    let b = join(&url, &room, "gamer-b", false).await;
    let mut a = join(&url, &room, "gamer-a", false).await;

    let got_connected = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(ev) = a.events.recv().await {
            if matches!(ev, EngineEvent::Connected) {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(got_connected, "A devia anunciar Connected");
    assert!(a.input.is_open(), "o microfone abre ao conectar");
    assert!(a.output.is_open(), "a saida abre ao conectar");

    let input = a.input;
    let output = a.output;
    let feeder_input = input.clone();
    let feeder = Feeder::start(feeder_input, |k| tone_frame(1000.0, 0.3, k), |_| {});
    assert!(
        wait_for_tone(&b.output, Duration::from_secs(10))
            .await
            .is_some(),
        "B devia ouvir A antes de A sair"
    );

    tokio::time::timeout(Duration::from_secs(10), a.session.leave())
        .await
        .expect("leave termina em 10 s");
    feeder.stop();

    assert!(!input.is_open(), "leave devia soltar o microfone");
    assert!(!output.is_open(), "leave devia soltar a saida");

    let mut reason = None;
    while let Ok(ev) = a.events.try_recv() {
        if let EngineEvent::Disconnected { reason: r } = ev {
            reason = Some(r);
        }
    }
    let reason = reason.expect("leave devia anunciar Disconnected");
    eprintln!("leave: motivo {reason}");
    assert_eq!(reason, "CLIENT_INITIATED");

    // B deixa de ouvir A.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let after = rms(&listen(&b.output, 1000).await);
    assert!(
        after < 100.0,
        "B ainda ouve A depois do leave: rms {after:.1}"
    );

    b.session.leave().await;
}
