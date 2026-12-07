//! A transmissão inteira de um jogo: o alimentador (imagem e som do jogo até o FFmpeg), o
//! publicador (o RTP do FFmpeg até o servidor de mídia) e a troca WHIP que os apresenta.
//!
//! A ordem da partida foi medida e não muda: o FFmpeg sobe e abre as entradas antes do POST do
//! WHIP, porque o servidor encerra uma sessão sem mídia pouco depois de conectar. Daí em diante
//! uma thread própria é dona do alimentador, do publicador e das portas locais de RTP: lê os
//! eventos dos dois e os repassa como eventos da transmissão.
//!
//! A URL do WHIP e a credencial chegam prontas de quem chama e nunca vão para log, erro nem
//! evento; por isso os tipos que as guardam não derivam `Debug`. Tudo o que bloqueia (subir o
//! FFmpeg, parar o alimentador ou o publicador, esperar a thread) roda numa tarefa bloqueante do
//! runtime do app ou na própria thread da transmissão, nunca numa thread assíncrona.

use std::io::ErrorKind;
use std::net::{IpAddr, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use audio_desktop::tap::{set_live_audio_hook, StreamAudioHook};
use live_feed::{
    AudioInput, FeedEnd, FeedError, FeedEvent, FeedParams, FeedStats, Feeder, FeederConfig,
};
use live_publish::{
    FailReason, PendingPublisher, PublishError, PublishStats, Publisher, PublisherConfig,
    PublisherEvent, RtpIntake,
};
use log::{info, warn};

use super::whip::{self, WhipAnswer, WhipError};

/// De quanto em quanto tempo a thread da transmissão olha os eventos dos dois lados.
const OWNER_TICK: Duration = Duration::from_millis(50);
/// Intervalo dos `Stats` do alimentador. O `Stats` da transmissão sai no ritmo do publicador e
/// leva o último número do alimentador; medido a cada segundo, esse número nunca está velho.
const FEED_STATS_INTERVAL: Duration = Duration::from_secs(1);

/// Como iniciar uma transmissão. Guarda a URL do WHIP e a credencial: não deriva `Debug`.
pub struct PipelineConfig {
    /// O executável do FFmpeg.
    pub ffmpeg: PathBuf,
    /// O recurso WHIP do servidor de mídia (o alvo do POST da oferta).
    pub whip_url: String,
    /// A credencial de publicação, enviada só no cabeçalho `Authorization`.
    pub bearer: Option<String>,
    /// Tamanho, ritmo e taxas da transmissão.
    pub params: FeedParams,
}

/// Por que a transmissão acabou sem ninguém pedir.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipelineEnd {
    /// O alimentador acabou (o FFmpeg saiu ou travou, ou o jogo passou a desenhar pela placa).
    Feed(FeedEnd),
    /// A publicação acabou (o servidor encerrou a sessão ou a biblioteca WebRTC falhou).
    Publish(FailReason),
}

/// O que a transmissão conta a quem a dirige.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipelineEvent {
    /// A mídia está chegando ao servidor (a primeira vez, ou a volta de um `Disconnected`).
    Connected,
    /// O caminho até o servidor parou de responder; a publicação continua tentando.
    Disconnected,
    /// A cada medida do publicador, com o último diagnóstico do alimentador. Não é sinal de
    /// progresso: antes do `Connected` o publicador também mede, com nada enviado.
    Stats {
        publish: PublishStats,
        feed: FeedStats,
    },
    /// A transmissão acabou. É o último evento.
    Ended(PipelineEnd),
}

/// Falhas ao iniciar a transmissão. Nenhuma leva a URL, a credencial ou o SDP.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)] // sem `Copy`: `PublishError` não é
pub enum PipelineError {
    #[error("endereço do servidor de mídia inválido")]
    BadUrl,
    #[error("o endereço do servidor de mídia não resolveu")]
    NoAddress,
    #[error(transparent)]
    Feed(#[from] FeedError),
    #[error("{0}")]
    Publish(PublishError),
    #[error(transparent)]
    Whip(#[from] WhipError),
}

/// Alimentador + publicador + troca WHIP. Não conhece o Alvanista: recebe a URL e a credencial prontas.
///
/// A `Pipeline` não tem prazo próprio para a conexão: as duas esperas são de quem chama.
///
/// - Do `start` até o primeiro `Connected`. Sem ele nada chega ao servidor (a rede pode estar
///   bloqueada mesmo com a troca WHIP aceita) e o FFmpeg codifica à toa; os `Stats` continuam
///   saindo nesse tempo e não contam como progresso.
/// - Depois de um `Disconnected`. Um novo `Connected` pode vir; se não vier, quem chama para a
///   transmissão, e uma nova tentativa é outra `Pipeline`.
///
/// Não deriva `Debug`: guarda o recurso WHIP e a credencial. Soltar sem `stop` encerra tudo do
/// mesmo jeito, menos o DELETE do recurso, e espera o publicador e o alimentador pararem: em
/// código assíncrono, chame `stop`.
pub struct Pipeline {
    events: Receiver<PipelineEvent>,
    hook: HookTicket,
    /// Soltar este lado pede à thread da transmissão que pare.
    wake: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
    /// O alvo do DELETE, se o servidor deu um recurso da mesma origem.
    whip: Option<WhipSession>,
}

impl Pipeline {
    /// Sobe o FFmpeg, liga o som do jogo, faz a troca WHIP e começa a publicar. Numa falha,
    /// desfaz o que já tinha ligado: o gancho de som sai, o alimentador para (o que mata o FFmpeg
    /// e solta a torneira) e, se o servidor já tinha aceitado a oferta, o recurso é apagado.
    ///
    /// Voltar `Ok` quer dizer que o servidor aceitou a oferta, não que a mídia chega lá: a
    /// espera até o primeiro `Connected`, e a de depois de um `Disconnected`, são de quem chama
    /// (ver o tipo).
    pub async fn start(config: PipelineConfig) -> Result<Pipeline, PipelineError> {
        let PipelineConfig {
            ffmpeg,
            whip_url,
            bearer,
            params,
        } = config;
        // 1. O endereço do servidor, para o publicador escolher a interface de rede.
        let ip = resolve_server_ip(&whip_url).await?;
        // 2 e 3. As portas locais de RTP e o FFmpeg, que tem até 10 s para abrir as entradas.
        // Se o alimentador não sobe, as portas fecham ali mesmo, fora do runtime assíncrono.
        let (intake, feeder) = blocking(move || {
            let intake = RtpIntake::bind().map_err(PipelineError::Publish)?;
            let mut feed = FeederConfig::new(ffmpeg, intake.video_port(), intake.audio_port());
            feed.params = params;
            feed.stats_interval = FEED_STATS_INTERVAL;
            let feeder = Feeder::start(feed, super::tap())?;
            // O publicador carimba os pacotes pelo tempo de mídia, contado do tempo zero do
            // alimentador.
            intake.set_media_origin(feeder.time_zero());
            Ok((intake, feeder))
        })
        .await
        .unwrap_or(Err(PipelineError::Feed(FeedError::Spawn(ErrorKind::Other))))?;
        // 4. O som do jogo passa a entrar no alimentador.
        let hook = HookTicket::install(feeder.audio_input());
        // 5. A oferta, o POST do WHIP e a resposta.
        let pending = match PendingPublisher::new(PublisherConfig::new(ip)) {
            Ok(pending) => pending,
            Err(e) => {
                undo(hook, feeder, intake).await;
                return Err(PipelineError::Publish(e));
            }
        };
        let offer = pending.offer_sdp().to_owned();
        let posted = match whip::http_client() {
            Ok(http) => whip::post_offer(&http, &whip_url, bearer.as_deref(), &offer)
                .await
                .map(|answer| (http, answer)),
            Err(e) => Err(e),
        };
        let (http, WhipAnswer { sdp, resource }) = match posted {
            Ok(posted) => posted,
            Err(e) => {
                undo(hook, feeder, intake).await;
                return Err(PipelineError::Whip(e));
            }
        };
        let hook_id = hook.id();
        let launched = blocking(move || launch(pending, &sdp, intake, feeder, hook_id))
            .await
            .unwrap_or(Err(PipelineError::Publish(PublishError::Socket(
                ErrorKind::Other,
            ))));
        let whip = resource.map(|resource| WhipSession {
            http,
            resource,
            bearer,
        });
        match launched {
            Ok(running) => {
                info!(target: "live", "transmissão iniciada");
                Ok(Pipeline {
                    events: running.events,
                    hook,
                    wake: Some(running.wake),
                    thread: Some(running.thread),
                    whip,
                })
            }
            Err(e) => {
                drop(hook);
                if let Some(session) = whip {
                    session.delete().await;
                }
                Err(e)
            }
        }
    }

    /// Próximo evento, sem esperar.
    pub fn try_event(&self) -> Option<PipelineEvent> {
        self.events.try_recv().ok()
    }

    /// Encerra a transmissão, nesta ordem: tira o gancho de som, para o publicador, para o
    /// alimentador (o que mata o FFmpeg e solta a torneira), espera a thread e apaga o recurso
    /// WHIP (melhor esforço: o servidor pode já ter soltado a sessão).
    pub async fn stop(mut self) {
        release_hook(self.hook.id());
        // A thread para o publicador e depois o alimentador, e termina.
        drop(self.wake.take());
        if let Some(thread) = self.thread.take() {
            let _ = blocking(move || thread.join()).await;
        }
        if let Some(session) = self.whip.take() {
            session.delete().await;
        }
    }
}

impl Drop for Pipeline {
    /// O caminho de quem soltou sem `stop`: a mesma parada, sem o DELETE, esperando aqui.
    fn drop(&mut self) {
        release_hook(self.hook.id());
        drop(self.wake.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// IP do servidor a partir da URL, preferindo IPv4.
pub(crate) async fn resolve_server_ip(url: &str) -> Result<IpAddr, PipelineError> {
    let parsed = url::Url::parse(url).map_err(|_| PipelineError::BadUrl)?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(PipelineError::BadUrl);
    }
    let name = match parsed.host() {
        Some(url::Host::Ipv4(ip)) => return Ok(IpAddr::V4(ip)),
        Some(url::Host::Ipv6(ip)) => return Ok(IpAddr::V6(ip)),
        Some(url::Host::Domain(name)) => name.to_owned(),
        None => return Err(PipelineError::BadUrl),
    };
    let port = parsed.port_or_known_default().unwrap_or(80);
    // O resolvedor do sistema bloqueia: roda numa tarefa bloqueante.
    let found = blocking(move || {
        (name.as_str(), port)
            .to_socket_addrs()
            .map(|addrs| addrs.map(|addr| addr.ip()).collect::<Vec<_>>())
    })
    .await;
    let Some(Ok(ips)) = found else {
        return Err(PipelineError::NoAddress);
    };
    ips.iter()
        .copied()
        .find(IpAddr::is_ipv4)
        .or_else(|| ips.first().copied())
        .ok_or(PipelineError::NoAddress)
}

/// Roda `work` numa tarefa bloqueante do runtime do app. `None` se a tarefa não chegou ao fim
/// (um pânico, ou o runtime encerrando).
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tauri::async_runtime::spawn_blocking(work).await.ok()
}

/// Desfaz uma partida que já tinha o alimentador e o gancho de som: o gancho sai primeiro, e o
/// alimentador para e as portas fecham numa tarefa bloqueante.
async fn undo(hook: HookTicket, feeder: Feeder, intake: RtpIntake) {
    drop(hook);
    let _ = blocking(move || {
        feeder.stop();
        drop(intake);
    })
    .await;
}

/// A thread da transmissão no ar.
struct Running {
    events: Receiver<PipelineEvent>,
    wake: Sender<()>,
    thread: JoinHandle<()>,
}

/// Último passo da partida, fora do runtime assíncrono: aplica a resposta do servidor e entrega
/// o publicador, o alimentador e as portas à thread da transmissão. Se a resposta é recusada,
/// desfaz a partida aqui mesmo, na ordem da parada.
fn launch(
    pending: PendingPublisher,
    answer: &str,
    intake: RtpIntake,
    feeder: Feeder,
    hook: u64,
) -> Result<Running, PipelineError> {
    let publisher = match pending.start(answer, &intake) {
        Ok(publisher) => publisher,
        Err(e) => {
            release_hook(hook);
            feeder.stop();
            drop(intake);
            return Err(PipelineError::Publish(e));
        }
    };
    let (events_tx, events) = mpsc::channel();
    let (wake, wake_rx) = mpsc::channel();
    let owner = Owner {
        publisher,
        feeder,
        intake,
        hook,
        events: events_tx,
        wake: wake_rx,
    };
    // Se a thread não nasce, o `Owner` é solto dentro do `spawn`, o que para o publicador e o
    // alimentador; o gancho sai quando quem chamou solta o bilhete.
    let thread = thread::Builder::new()
        .name("live-pipeline".into())
        .spawn(move || owner.run())
        .map_err(|e| PipelineError::Publish(PublishError::Socket(e.kind())))?;
    Ok(Running {
        events,
        wake,
        thread,
    })
}

/// O que a thread da transmissão possui. O `Publisher` é `Send` e não é `Sync`: uma thread só
/// cuida dele.
struct Owner {
    publisher: Publisher,
    feeder: Feeder,
    intake: RtpIntake,
    hook: u64,
    events: Sender<PipelineEvent>,
    wake: Receiver<()>,
}

impl Owner {
    /// Repassa os eventos até alguém pedir a parada ou um dos lados acabar; então para tudo,
    /// na ordem da parada, e, se foi um fim, o conta como último evento.
    fn run(self) {
        let mut feed = FeedStats::default();
        let end = loop {
            match self.wake.recv_timeout(OWNER_TICK) {
                Err(RecvTimeoutError::Timeout) => {}
                // `stop` ou o `Drop` da `Pipeline` soltaram o outro lado.
                Ok(()) | Err(RecvTimeoutError::Disconnected) => break None,
            }
            if let Some(end) = self.feed_events(&mut feed) {
                break Some(end);
            }
            if let Some(end) = self.publish_events(&feed) {
                break Some(end);
            }
        };
        let Owner {
            publisher,
            feeder,
            intake,
            hook,
            events,
            ..
        } = self;
        release_hook(hook);
        publisher.stop();
        feeder.stop();
        drop(intake);
        if let Some(end) = end {
            // A única linha que diz por que uma transmissão acabou sozinha.
            warn!(target: "live", "transmissão encerrada: {end:?}");
            // Ninguém lendo (a `Pipeline` já foi solta): nada a fazer.
            let _ = events.send(PipelineEvent::Ended(end));
        }
    }

    /// Guarda o último diagnóstico do alimentador. `Some` se ele acabou.
    fn feed_events(&self, latest: &mut FeedStats) -> Option<PipelineEnd> {
        loop {
            match self.feeder.events().try_recv() {
                Ok(FeedEvent::Stats(stats)) => *latest = stats,
                Ok(FeedEvent::Ended(end)) => return Some(PipelineEnd::Feed(end)),
                Err(TryRecvError::Empty) => return None,
                // Canal fechado sem `Ended`: o alimentador acabou do mesmo jeito.
                Err(TryRecvError::Disconnected) => return Some(PipelineEnd::Feed(FeedEnd::Io)),
            }
        }
    }

    /// Repassa os eventos do publicador. `Some` se ele acabou.
    fn publish_events(&self, feed: &FeedStats) -> Option<PipelineEnd> {
        loop {
            let event = match self.publisher.events().try_recv() {
                Ok(PublisherEvent::Connected) => PipelineEvent::Connected,
                Ok(PublisherEvent::Disconnected) => PipelineEvent::Disconnected,
                Ok(PublisherEvent::Stats(publish)) => PipelineEvent::Stats {
                    publish,
                    feed: *feed,
                },
                Ok(PublisherEvent::Failed(reason)) => return Some(PipelineEnd::Publish(reason)),
                Err(TryRecvError::Empty) => return None,
                // Canal fechado sem `Failed`: a publicação acabou (ver `Publisher::events`).
                Err(TryRecvError::Disconnected) => {
                    return Some(PipelineEnd::Publish(FailReason::Engine))
                }
            };
            // Ninguém lendo (a `Pipeline` já foi solta): nada a fazer.
            let _ = self.events.send(event);
        }
    }
}

/// O que o DELETE do recurso precisa. Guarda a credencial: não deriva `Debug`.
struct WhipSession {
    /// O cliente sem redirecionamento do POST.
    http: reqwest::Client,
    /// O recurso que o servidor deu, da mesma origem da oferta.
    resource: String,
    bearer: Option<String>,
}

impl WhipSession {
    /// Melhor esforço: um 404 (sessão já solta pelo servidor) conta como feito.
    async fn delete(self) {
        if let Err(e) = whip::delete(&self.http, &self.resource, self.bearer.as_deref()).await {
            warn!(target: "live", "transmissão: o recurso WHIP não foi apagado ({e})");
        }
    }
}

/// Quem instalou por último o gancho de som da transmissão (zero: ninguém). O gancho é um só
/// no processo; uma transmissão só o tira se ele ainda for dela, para que uma que acabou
/// sozinha não cale a seguinte.
static HOOK_OWNER: Mutex<u64> = Mutex::new(0);
/// O próximo bilhete; começa em 1 porque zero quer dizer ninguém.
static NEXT_TICKET: AtomicU64 = AtomicU64::new(1);

/// O gancho de som de uma transmissão. Soltar o bilhete tira o gancho, se ele ainda for dela.
struct HookTicket(u64);

impl HookTicket {
    /// Liga o som do jogo à entrada do alimentador. O fecho roda na thread de áudio e não faz
    /// nada além de entregar as amostras ao anel.
    fn install(input: AudioInput) -> HookTicket {
        Self::install_hook(Arc::new(move |samples: &[i16], rate: u32| {
            input.push(samples, rate)
        }))
    }

    /// Instala `hook` como o gancho de som da transmissão e fica dono dele.
    fn install_hook(hook: StreamAudioHook) -> HookTicket {
        let id = NEXT_TICKET.fetch_add(1, Ordering::Relaxed);
        let mut owner = lock(&HOOK_OWNER);
        set_live_audio_hook(Some(hook));
        *owner = id;
        HookTicket(id)
    }

    fn id(&self) -> u64 {
        self.0
    }
}

impl Drop for HookTicket {
    fn drop(&mut self) {
        release_hook(self.0);
    }
}

/// Tira o gancho de som se ele ainda é o do bilhete `id`. Pode ser chamada mais de uma vez.
fn release_hook(id: u64) {
    let mut owner = lock(&HOOK_OWNER);
    if *owner == id {
        set_live_audio_hook(None);
        *owner = 0;
    }
}

/// Toma uma trava; uma trava envenenada não pode impedir o gancho de sair.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

/// O bilhete dono do gancho de som agora, se houver.
#[cfg(test)]
fn hook_owner() -> Option<u64> {
    let owner = *lock(&HOOK_OWNER);
    (owner != 0).then_some(owner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[tokio::test]
    async fn resolves_an_ip_literal() {
        let ip = resolve_server_ip("http://127.0.0.1:8889/a/whip").await;
        assert_eq!(ip, Ok(IpAddr::from([127, 0, 0, 1])));
    }

    #[tokio::test]
    async fn prefers_ipv4_for_a_name() {
        let ip = resolve_server_ip("http://localhost:1/a")
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(ip.is_ipv4() && ip.is_loopback(), "{ip}");
    }

    #[tokio::test]
    async fn bad_urls_are_refused() {
        for url in ["nada", "ftp://x/y"] {
            assert_eq!(
                resolve_server_ip(url).await,
                Err(PipelineError::BadUrl),
                "{url}"
            );
        }
    }

    #[tokio::test]
    async fn missing_ffmpeg_fails_clean() {
        let _tap = crate::live::TAP_TEST_LOCK.lock().await;
        crate::live::tap().reset_session();
        let config = || PipelineConfig {
            ffmpeg: PathBuf::from("definitely-not-a-real-ffmpeg-binary"),
            whip_url: "http://127.0.0.1:9/whip".into(),
            bearer: None,
            params: FeedParams::recommended(),
        };
        let first = Pipeline::start(config()).await.err();
        assert_eq!(first, Some(PipelineError::Feed(FeedError::NoEncoder)));
        // Só isto: o erro do alimentador chega como `Feed`, e uma falha antes de a torneira ser
        // anexada e de o gancho ser instalado não deixa nada para trás. A limpeza de uma falha
        // depois desses passos é de `a_refused_offer_frees_the_tap_and_the_hook`.
        let second = Pipeline::start(config()).await.err();
        assert_eq!(second, Some(PipelineError::Feed(FeedError::NoEncoder)));
        assert_eq!(hook_owner(), None, "o gancho de som ficou instalado");
    }

    /// Um gancho que conta as chamadas com a taxa `rate`, que só o teste que o criou usa.
    fn counting_hook(rate: u32) -> (StreamAudioHook, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&calls);
        let hook: StreamAudioHook = Arc::new(move |_: &[i16], got: u32| {
            if got == rate {
                seen.fetch_add(1, Ordering::SeqCst);
            }
        });
        (hook, calls)
    }

    #[test]
    fn an_older_ticket_does_not_remove_a_newer_hook() {
        let _hook = crate::live::TAP_TEST_LOCK.blocking_lock();
        const RATE: u32 = 44_123;
        let (hook_a, calls_a) = counting_hook(RATE);
        let (hook_b, calls_b) = counting_hook(RATE);
        let a = HookTicket::install_hook(hook_a);
        let b = HookTicket::install_hook(hook_b);
        release_hook(a.id());
        drop(a);
        assert_eq!(hook_owner(), Some(b.id()));
        audio_desktop::tap::push_game_samples(&[1, 2, 3, 4], RATE);
        assert_eq!(calls_b.load(Ordering::SeqCst), 1, "o gancho novo saiu");
        assert_eq!(calls_a.load(Ordering::SeqCst), 0);
        drop(b);
        assert_eq!(hook_owner(), None);
    }

    #[test]
    fn dropping_a_ticket_releases_its_hook() {
        let _hook = crate::live::TAP_TEST_LOCK.blocking_lock();
        const RATE: u32 = 44_124;
        let (hook, calls) = counting_hook(RATE);
        let ticket = HookTicket::install_hook(hook);
        assert_eq!(hook_owner(), Some(ticket.id()));
        drop(ticket);
        assert_eq!(hook_owner(), None);
        audio_desktop::tap::push_game_samples(&[1, 2, 3, 4], RATE);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "o gancho continuou recebendo"
        );
    }

    fn ffmpeg_bin() -> PathBuf {
        std::env::var_os("FFMPEG_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("ffmpeg"))
    }

    /// Com um FFmpeg de verdade: a partida passa do alimentador e do gancho e só falha no POST.
    #[tokio::test]
    #[ignore]
    async fn a_refused_offer_frees_the_tap_and_the_hook() {
        let _tap = crate::live::TAP_TEST_LOCK.lock().await;
        crate::live::tap().reset_session();
        // Uma porta que acabou de ser solta: ninguém escuta nela.
        let closed = std::net::TcpListener::bind("127.0.0.1:0").expect("porta");
        let port = closed.local_addr().expect("endereço").port();
        drop(closed);
        let config = PipelineConfig {
            ffmpeg: ffmpeg_bin(),
            whip_url: format!("http://127.0.0.1:{port}/whip"),
            bearer: None,
            params: FeedParams::recommended(),
        };
        let result = Pipeline::start(config).await.err();
        assert_eq!(result, Some(PipelineError::Whip(WhipError::Network)));
        assert_eq!(hook_owner(), None, "o gancho de som ficou instalado");
        // A torneira está livre: um alimentador novo a anexa, e ao parar a solta de novo.
        let attached = blocking(|| {
            let intake = RtpIntake::bind().map_err(PipelineError::Publish)?;
            let config = FeederConfig::new(ffmpeg_bin(), intake.video_port(), intake.audio_port());
            let feeder = Feeder::start(config, crate::live::tap())?;
            feeder.stop();
            drop(intake);
            Ok::<(), PipelineError>(())
        })
        .await;
        assert_eq!(attached, Some(Ok(())), "a torneira ficou presa");
    }

    #[test]
    fn pipeline_errors_carry_no_url() {
        for e in [
            PipelineError::Whip(WhipError::Status(403)),
            PipelineError::BadUrl,
        ] {
            for text in [format!("{e}"), format!("{e:?}")] {
                assert!(!text.contains("http"), "{text}");
            }
        }
    }
}
