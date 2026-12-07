//! Gatilho de desenvolvimento da transmissão ao vivo: com a variável `REEMU_LIVE_DEV_WHIP_URL`
//! num build de depuração, o app transmite sozinho o jogo que estiver rodando para esse
//! endereço. Existe para exercitar o caminho inteiro (captura, FFmpeg, WHIP) com um jogo de
//! verdade antes de haver interface. Num build de lançamento a variável é ignorada.
//!
//! Um vigia olha a sessão a cada meio segundo. Quando o jogo está há 2 s fora de `Idle` (tempo
//! para quadros de verdade terem passado pela torneira) e a torneira não marca a sessão como de
//! placa de vídeo, ele começa a transmissão; depois de uma falha ou de um fim, só tenta de novo
//! no jogo seguinte. As duas esperas da conexão, que a `Pipeline` deixa para quem chama, são dele: sem
//! o primeiro `Connected` em 15 s, ou sem um novo `Connected` 10 s depois de um `Disconnected`,
//! ele encerra a transmissão. O endereço pode levar a credencial de publicação: nunca vai para
//! o log.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use emu_session::SessionState;
use live_feed::{FeedParams, FeedStats};
use live_publish::PublishStats;
use log::{debug, info, warn};
use tauri::Manager;

use super::pipeline::{Pipeline, PipelineConfig, PipelineEvent};
use crate::commands::AppState;

/// A variável com o recurso WHIP do gatilho.
pub const DEV_WHIP_URL_ENV: &str = "REEMU_LIVE_DEV_WHIP_URL";

/// De quanto em quanto tempo o vigia olha a sessão e a transmissão.
const TICK: Duration = Duration::from_millis(500);
/// Quanto tempo o jogo fica fora de `Idle` antes de a transmissão começar.
const SETTLE: Duration = Duration::from_secs(2);
/// Quanto a transmissão espera o primeiro `Connected` depois de começar.
const FIRST_CONNECTION_WAIT: Duration = Duration::from_secs(15);
/// Quanto a transmissão espera um novo `Connected` depois de um `Disconnected`.
const RECONNECTION_WAIT: Duration = Duration::from_secs(10);

/// A transmissão de desenvolvimento no ar, se houver.
static RUNNING: tokio::sync::Mutex<Option<Live>> = tokio::sync::Mutex::const_new(None);
/// Conta os jogos: muda a cada descarregamento, sempre com `RUNNING` travado.
static GAME: AtomicU64 = AtomicU64::new(0);

/// A URL do gatilho, só em build de depuração e só `http://` ou `https://`.
pub(crate) fn requested_url(debug_build: bool, value: Option<&str>) -> Option<String> {
    if !debug_build {
        return None;
    }
    let value = value?.trim();
    let url = url::Url::parse(value).ok()?;
    matches!(url.scheme(), "http" | "https").then(|| value.to_owned())
}

/// Liga o vigia do gatilho, se pedido. Chamado uma vez no `setup`.
pub fn spawn_if_requested(app: &tauri::AppHandle) {
    let value = std::env::var(DEV_WHIP_URL_ENV).ok();
    let Some(url) = requested_url(cfg!(debug_assertions), value.as_deref()) else {
        return;
    };
    info!(target: "live", "gatilho de desenvolvimento da transmissão ligado ({DEV_WHIP_URL_ENV})");
    tauri::async_runtime::spawn(watch(app.clone(), url));
}

/// Encerra a transmissão de desenvolvimento, se houver uma.
pub(crate) async fn stop_if_running() {
    let mut running = RUNNING.lock().await;
    // Um descarregamento é o fim do jogo: o próximo pode tentar de novo.
    GAME.fetch_add(1, Ordering::SeqCst);
    if let Some(live) = running.take() {
        info!(target: "live", "transmissão de desenvolvimento encerrada: o jogo foi descarregado");
        live.pipeline.stop().await;
    }
}

/// O vigia: vive o app inteiro.
async fn watch(app: tauri::AppHandle, url: String) {
    let mut watch = Watch::default();
    loop {
        tokio::time::sleep(TICK).await;
        let streaming = report_events().await;
        let idle = match app.try_state::<AppState>() {
            Some(state) => matches!(state.session.state(), SessionState::Idle),
            None => true,
        };
        let game = GAME.load(Ordering::SeqCst);
        // A marca é lida na hora de decidir: ela vale para a sessão e só se desfaz sozinha
        // depois de uma sequência longa de quadros de CPU (`live_feed::GPU_MARK_HEAL_FRAMES`).
        let gpu = super::tap().gpu_session();
        match watch.step(Instant::now(), game, idle, gpu, streaming) {
            Step::Wait => {}
            Step::NoteGpu => {
                info!(target: "live", "este jogo desenha pela placa de vídeo e não transmite")
            }
            Step::Start => start(&app, &url, game).await,
        }
    }
}

/// Registra o que a transmissão no ar contou e a encerra se ela acabou ou se uma das esperas
/// da conexão venceu. `true` se ainda há uma transmissão.
async fn report_events() -> bool {
    let mut running = RUNNING.lock().await;
    let Some(live) = running.as_mut() else {
        return false;
    };
    let now = Instant::now();
    let mut finished = false;
    while let Some(event) = live.pipeline.try_event() {
        match event {
            PipelineEvent::Connected => {
                if live.link.connected() {
                    info!(target: "live", "transmissão de desenvolvimento no ar");
                } else {
                    info!(target: "live", "transmissão de desenvolvimento reconectada");
                }
            }
            PipelineEvent::Disconnected => {
                warn!(target: "live", "transmissão de desenvolvimento desconectada");
                live.link.disconnected(now);
            }
            PipelineEvent::Stats { publish, feed } => {
                info!(target: "live", "{}", stats_line(&publish, &feed))
            }
            PipelineEvent::Ended(end) => {
                // O motivo já está na linha da `Pipeline`.
                debug!(target: "live", "transmissão de desenvolvimento acabou: {end:?}");
                finished = true;
                break;
            }
        }
    }
    if !finished {
        if let LinkStep::Stop(deadline) = live.link.check(now) {
            match deadline {
                Deadline::FirstConnection => warn!(
                    target: "live",
                    "transmissão de desenvolvimento encerrada: sem conexão {} s depois de começar",
                    FIRST_CONNECTION_WAIT.as_secs()
                ),
                Deadline::Reconnection => warn!(
                    target: "live",
                    "transmissão de desenvolvimento encerrada: a conexão não voltou em {} s",
                    RECONNECTION_WAIT.as_secs()
                ),
            }
            finished = true;
        }
    }
    if finished {
        if let Some(live) = running.take() {
            live.pipeline.stop().await;
        }
        return false;
    }
    true
}

/// Uma tentativa de transmitir o jogo `game`.
async fn start(app: &tauri::AppHandle, url: &str, game: u64) {
    info!(target: "live", "transmissão de desenvolvimento: começando");
    let app_for_dir = app.clone();
    // Achar o FFmpeg roda o executável (`-version`): fica fora do runtime assíncrono.
    let ffmpeg = tauri::async_runtime::spawn_blocking(move || {
        crate::gamelog::discover_ffmpeg_bin(&crate::data_dir(&app_for_dir))
    })
    .await
    .ok()
    .flatten();
    let Some(ffmpeg) = ffmpeg else {
        warn!(target: "live", "transmissão de desenvolvimento: FFmpeg não encontrado");
        return;
    };
    let config = PipelineConfig {
        ffmpeg,
        whip_url: url.to_owned(),
        bearer: None,
        params: FeedParams::recommended(),
    };
    match Pipeline::start(config).await {
        Ok(pipeline) => {
            let mut running = RUNNING.lock().await;
            if GAME.load(Ordering::SeqCst) == game {
                info!(
                    target: "live",
                    "transmissão de desenvolvimento: oferta aceita, esperando a conexão"
                );
                *running = Some(Live {
                    pipeline,
                    link: Link::started(Instant::now()),
                });
            } else {
                // O jogo foi descarregado durante a partida: esta transmissão já não é dele.
                pipeline.stop().await;
            }
        }
        Err(e) => warn!(target: "live", "transmissão de desenvolvimento não começou: {e}"),
    }
}

/// A linha de diagnóstico de cada `Stats`.
fn stats_line(publish: &PublishStats, feed: &FeedStats) -> String {
    format!(
        "transmissão: {} kbps; pacotes de vídeo {}, de som {}; quadros entregues {}, \
         repetidos {}, misturados {}, descartados {}; som: silêncio {} quadros, descartes {}; \
         atraso do codificador {} ms; pedidos de quadro-chave {}; \
         pacotes locais descartados {}, faltando {}, envios recusados {}, \
         carimbados pela chegada {}",
        publish.kbps,
        publish.video_packets,
        publish.audio_packets,
        feed.frames_out,
        feed.frames_repeated,
        feed.frames_blended,
        feed.frames_dropped,
        feed.sound.silence_frames,
        feed.sound.dropped_frames,
        feed.backlog_ms,
        publish.keyframe_requests,
        publish.dropped,
        publish.missing,
        publish.send_failures,
        publish.arrival_stamped,
    )
}

/// O que o vigia lembra do jogo atual.
#[derive(Default)]
struct Watch {
    /// O jogo a que o resto se refere.
    game: u64,
    /// Desde quando a sessão está fora de `Idle`.
    since: Option<Instant>,
    /// Já houve uma tentativa neste jogo.
    tried: bool,
    /// O aviso de jogo de placa de vídeo já saiu neste jogo.
    gpu_noted: bool,
}

/// O que o vigia faz nesta volta.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Wait,
    NoteGpu,
    Start,
}

impl Watch {
    fn step(&mut self, now: Instant, game: u64, idle: bool, gpu: bool, streaming: bool) -> Step {
        if game != self.game {
            *self = Watch {
                game,
                ..Watch::default()
            };
        }
        if idle {
            self.since = None;
            return Step::Wait;
        }
        let since = *self.since.get_or_insert(now);
        if streaming || self.tried || now.saturating_duration_since(since) < SETTLE {
            return Step::Wait;
        }
        if gpu {
            if self.gpu_noted {
                return Step::Wait;
            }
            self.gpu_noted = true;
            return Step::NoteGpu;
        }
        self.tried = true;
        Step::Start
    }
}

/// A transmissão no ar e as esperas da conexão dela.
struct Live {
    pipeline: Pipeline,
    link: Link,
}

/// As duas esperas da conexão, que a `Pipeline` deixa para quem chama.
struct Link {
    /// A espera em curso e desde quando.
    waiting: Option<(Deadline, Instant)>,
    /// Já houve um `Connected`.
    connected_once: bool,
}

/// Qual espera venceu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Deadline {
    /// Nenhum `Connected` desde o começo.
    FirstConnection,
    /// Nenhum `Connected` depois de um `Disconnected`.
    Reconnection,
}

impl Deadline {
    fn limit(self) -> Duration {
        match self {
            Deadline::FirstConnection => FIRST_CONNECTION_WAIT,
            Deadline::Reconnection => RECONNECTION_WAIT,
        }
    }
}

/// O que fazer com a transmissão nesta volta.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LinkStep {
    Keep,
    Stop(Deadline),
}

impl Link {
    /// A transmissão acabou de começar: espera o primeiro `Connected`.
    fn started(now: Instant) -> Link {
        Link {
            waiting: Some((Deadline::FirstConnection, now)),
            connected_once: false,
        }
    }

    /// Chegou um `Connected`. `true` se foi o primeiro.
    fn connected(&mut self) -> bool {
        self.waiting = None;
        !std::mem::replace(&mut self.connected_once, true)
    }

    /// Chegou um `Disconnected`. Uma espera em curso continua contando de quando começou.
    fn disconnected(&mut self, now: Instant) {
        if self.waiting.is_none() {
            self.waiting = Some((Deadline::Reconnection, now));
        }
    }

    fn check(&self, now: Instant) -> LinkStep {
        match self.waiting {
            Some((deadline, since)) if now.saturating_duration_since(since) >= deadline.limit() => {
                LinkStep::Stop(deadline)
            }
            _ => LinkStep::Keep,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stats_line_shows_dropped_missing_and_refused_sends() {
        let publish = PublishStats {
            dropped: 28,
            missing: 3,
            send_failures: 2,
            arrival_stamped: 5,
            ..PublishStats::default()
        };
        let line = stats_line(&publish, &FeedStats::default());
        assert!(
            line.ends_with(
                "; pacotes locais descartados 28, faltando 3, envios recusados 2, \
                 carimbados pela chegada 5"
            ),
            "{line}"
        );
    }

    #[test]
    fn dev_trigger_needs_a_debug_build_and_a_url() {
        let url = "http://127.0.0.1:8889/x/whip";
        assert_eq!(requested_url(true, Some(url)), Some(url.to_owned()));
        assert_eq!(requested_url(false, Some(url)), None);
        assert_eq!(requested_url(true, None), None);
        assert_eq!(requested_url(true, Some("")), None);
        assert_eq!(requested_url(true, Some("ftp://x")), None);
    }

    #[test]
    fn dev_trigger_waits_for_the_game_and_tries_once_per_game() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut watch = Watch::default();
        // Sem jogo, nada.
        assert_eq!(watch.step(at(0), 0, true, false, false), Step::Wait);
        // O jogo começa: espera 2 s fora de `Idle`.
        assert_eq!(watch.step(at(500), 0, false, false, false), Step::Wait);
        assert_eq!(watch.step(at(2000), 0, false, false, false), Step::Wait);
        assert_eq!(watch.step(at(2500), 0, false, false, false), Step::Start);
        // Depois da tentativa (falha ou fim), só no jogo seguinte.
        assert_eq!(watch.step(at(3000), 0, false, false, false), Step::Wait);
        assert_eq!(watch.step(at(9000), 0, false, false, false), Step::Wait);
        assert_eq!(watch.step(at(9500), 1, false, false, false), Step::Wait);
        assert_eq!(watch.step(at(11500), 1, false, false, false), Step::Start);
        // Voltar a `Idle` zera a espera.
        assert_eq!(watch.step(at(12000), 2, false, false, false), Step::Wait);
        assert_eq!(watch.step(at(13000), 2, true, false, false), Step::Wait);
        assert_eq!(watch.step(at(13500), 2, false, false, false), Step::Wait);
        assert_eq!(watch.step(at(15000), 2, false, false, false), Step::Wait);
        assert_eq!(watch.step(at(15500), 2, false, false, false), Step::Start);
        // Jogo de placa de vídeo: avisa uma vez e não começa.
        assert_eq!(watch.step(at(16000), 3, false, true, false), Step::Wait);
        assert_eq!(watch.step(at(18000), 3, false, true, false), Step::NoteGpu);
        assert_eq!(watch.step(at(18500), 3, false, true, false), Step::Wait);
        assert_eq!(watch.step(at(30000), 3, false, true, false), Step::Wait);
        // Com uma transmissão no ar, não começa outra.
        assert_eq!(watch.step(at(31000), 4, false, false, true), Step::Wait);
        assert_eq!(watch.step(at(34000), 4, false, false, true), Step::Wait);
    }

    fn ms(t: Instant, ms: u64) -> Instant {
        t + Duration::from_millis(ms)
    }

    #[test]
    fn no_connection_in_time_stops_the_broadcast() {
        let t0 = Instant::now();
        let link = Link::started(t0);
        assert_eq!(link.check(ms(t0, 14_900)), LinkStep::Keep);
        assert_eq!(
            link.check(ms(t0, 15_000)),
            LinkStep::Stop(Deadline::FirstConnection)
        );
    }

    #[test]
    fn a_connection_in_time_keeps_the_broadcast() {
        let t0 = Instant::now();
        let mut link = Link::started(t0);
        assert_eq!(link.check(ms(t0, 2_000)), LinkStep::Keep);
        assert!(link.connected(), "o primeiro `Connected` é o que põe no ar");
        assert_eq!(link.check(ms(t0, 60_000)), LinkStep::Keep);
    }

    #[test]
    fn a_disconnection_that_does_not_come_back_stops_the_broadcast() {
        let t0 = Instant::now();
        let mut link = Link::started(t0);
        link.connected();
        let t1 = ms(t0, 30_000);
        link.disconnected(t1);
        assert_eq!(link.check(ms(t1, 9_900)), LinkStep::Keep);
        assert_eq!(
            link.check(ms(t1, 10_000)),
            LinkStep::Stop(Deadline::Reconnection)
        );
    }

    #[test]
    fn a_disconnection_that_comes_back_keeps_the_broadcast() {
        let t0 = Instant::now();
        let mut link = Link::started(t0);
        link.connected();
        let t1 = ms(t0, 30_000);
        link.disconnected(t1);
        assert_eq!(link.check(ms(t1, 5_000)), LinkStep::Keep);
        assert!(!link.connected(), "a volta não é um segundo \"no ar\"");
        assert_eq!(link.check(ms(t1, 60_000)), LinkStep::Keep);
    }
}
