//! A sonda que escolhe o caminho da partida entre os candidatos dos dois lados (D209).
//!
//! Os dois lados sondam ao mesmo tempo. A cada 200 ms vai um datagrama de 16 bytes, o nonce da
//! sessão, para cada candidato remoto de uma classe que os dois lados publicaram; quem recebe uma
//! sonda de um candidato remoto conhecido responde pelo mesmo caminho com os mesmos 16 bytes e o
//! primeiro XOR `0xff`. A primeira resposta abre uma espera de 300 ms por uma classe melhor, na
//! ordem IPv6 direto > IPv4 direto > relay; uma resposta da melhor classe ainda possível encerra a
//! espera na hora. Escolhido o caminho, o laço ainda responde sondas por 500 ms, para o lado mais
//! lento também escolher, e só então devolve.
//!
//! O relay só sonda relay com relay: o cliente TURN liga o canal ao candidato relay do outro lado
//! (o que também abre a permissão) e a sonda vai e volta dentro de ChannelData. Enquanto o laço lê
//! o socket, ele é o dono do socket para o cliente TURN: o STUN que chega do servidor vai para a
//! caixa de entrada do cliente com `try_send`.
//!
//! O laço lê o socket sozinho e separa o que chega pela origem, nunca pelo primeiro byte (o
//! cabeçalho curto do QUIC cai na mesma faixa do ChannelData). O que não é sonda, resposta ou STUN
//! do servidor TURN é descartado: um Initial do QUIC que chegue antes da hora é reenviado pelo
//! próprio QUIC. Ao devolver, o socket fica sem leitor nenhum, pronto para o próximo dono.

use std::net::SocketAddr;
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio::time::{interval, sleep_until, Instant, MissedTickBehavior};

use crate::candidates::{
    canonical, send_address, usable, Candidate, CandidateKind, Relay, MAX_CANDIDATES,
};
use crate::stun::{is_stale_receive_error, RECV_BUFFER};
use crate::turn::TurnClient;

/// Tamanho da sonda e da resposta: os 16 bytes do nonce da sessão.
pub const PROBE_BYTES: usize = 16;
/// Por quanto tempo a sonda procura a primeira resposta.
pub const PROBE_WINDOW: Duration = Duration::from_secs(3);
/// Intervalo entre as rodadas de sondas.
pub const PROBE_INTERVAL: Duration = Duration::from_millis(200);
/// Espera por uma classe melhor depois da primeira resposta (D209).
pub const BETTER_CLASS_WAIT: Duration = Duration::from_millis(300);
/// Quanto o laço segue respondendo sondas depois de escolher.
pub const PROBE_GRACE: Duration = Duration::from_millis(500);

/// O caminho escolhido: o candidato remoto que respondeu, o nosso candidato da mesma classe (o
/// nosso relay, quando a classe é relay) e o tempo de ida e volta medido desde a sonda mais recente
/// mandada a ele.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selected {
    pub local: Candidate,
    pub remote: Candidate,
    pub rtt: Duration,
}

/// Sonda os candidatos remotos e escolhe o caminho da partida; `None` se nada responder em
/// [`PROBE_WINDOW`], ou na hora se nenhuma classe puder ser sondada.
///
/// Uma classe só é sondada quando `local` e `remote` têm candidato dela: os dois lados escolhem
/// entre as mesmas classes. Candidatos que não recebem sonda (porta 0, não especificado, multicast,
/// broadcast) e os de família que o socket não alcança ficam de fora; os alvos diretos param em
/// [`MAX_CANDIDATES`]. O relay entra só com `relay` presente, um candidato relay em `local` e outro
/// em `remote` (o primeiro deles): o canal é ligado a ele durante a sonda, e a classe sai se a
/// ligação falhar.
///
/// Recepção: um erro que fala de envio anterior (ICMP de porta fechada no Windows) é pulado;
/// outro erro encerra com `None`.
pub async fn probe(
    socket: Arc<UdpSocket>,
    nonce: [u8; PROBE_BYTES],
    local: &[Candidate],
    remote: &[Candidate],
    relay: Option<&mut Relay>,
) -> Option<Selected> {
    let proprio = socket.local_addr().ok()?;
    let publicada = |kind: CandidateKind| local.iter().any(|c| c.kind == kind);
    let targets: Vec<Target> = remote
        .iter()
        .filter(|c| c.kind != CandidateKind::Relay && publicada(c.kind) && usable(c.addr))
        .filter_map(|c| {
            Some(Target {
                candidate: Candidate {
                    kind: c.kind,
                    addr: canonical(c.addr),
                },
                destination: send_address(proprio, c.addr)?,
                last_sent: None,
            })
        })
        .take(MAX_CANDIDATES)
        .collect();

    let (cliente, inbox, server) = match relay {
        Some(Relay {
            client,
            inbox,
            server,
            ..
        }) => (Some(client), Some(&*inbox), Some(*server)),
        None => (None, None, None),
    };
    let alvo_relay = remote
        .iter()
        .find(|c| c.kind == CandidateKind::Relay && usable(c.addr))
        .filter(|_| cliente.is_some() && publicada(CandidateKind::Relay))
        .map(|c| Candidate {
            kind: CandidateKind::Relay,
            addr: canonical(c.addr),
        });
    // A ligação do canal roda dentro do laço, que é quem alimenta a caixa de entrada do cliente.
    // O cliente entra na future e volta na saída dela, já com o canal ligado.
    let mut ligar = pin!(async move {
        let (cliente, par) = cliente.zip(alvo_relay)?;
        let resultado = cliente.channel_bind(par.addr).await;
        Some((cliente, resultado))
    });

    let mut resposta = nonce;
    resposta[0] ^= 0xff;
    let mut estado = Prober {
        socket: &socket,
        nonce,
        reply: resposta,
        local,
        remote,
        targets,
        relay: RelayPath {
            server,
            inbox,
            target: alvo_relay,
            last_sent: None,
            bind: if alvo_relay.is_some() {
                Bind::Pending
            } else {
                Bind::Unused
            },
            frame: Vec::new(),
        },
        best: None,
        phase: Phase::Searching(Instant::now() + PROBE_WINDOW),
    };
    let mut rodadas = interval(PROBE_INTERVAL);
    rodadas.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut buf = [0u8; RECV_BUFFER];
    loop {
        if let Step::Finish(escolha) = estado.settle() {
            return escolha;
        }
        let sondando = !matches!(estado.phase, Phase::Grace(_));
        tokio::select! {
            () = sleep_until(estado.phase.deadline()) => {
                if let Step::Finish(escolha) = estado.expire() {
                    return escolha;
                }
            }
            _ = rodadas.tick(), if sondando => estado.send_round().await,
            ligado = &mut ligar, if matches!(estado.relay.bind, Bind::Pending) => {
                estado.relay.bind = match ligado {
                    Some((cliente, Ok(canal))) => Bind::Bound(cliente, canal),
                    Some((_, Err(erro))) => {
                        log::debug!("sonda: channel bind no relay falhou: {erro}");
                        Bind::Failed
                    }
                    None => Bind::Failed,
                };
                if sondando {
                    estado.send_relay_probe().await;
                }
            }
            recebido = socket.recv_from(&mut buf) => match recebido {
                Ok((n, origem)) => estado.receive(&buf[..n], origem).await,
                Err(erro) if is_stale_receive_error(&erro) => {}
                Err(erro) => {
                    log::debug!("sonda: recepção falhou: {erro}");
                    return None;
                }
            },
        }
    }
}

/// Um candidato remoto direto que recebe sondas.
struct Target {
    candidate: Candidate,
    /// O endereço como o socket o alcança (IPv4 mapeado num socket dual-stack).
    destination: SocketAddr,
    last_sent: Option<Instant>,
}

/// Fase do laço, cada uma com o instante em que acaba.
#[derive(Debug, Clone, Copy)]
enum Phase {
    /// Sem resposta ainda; no fim da janela a sonda desiste.
    Searching(Instant),
    /// Já há resposta; espera uma classe melhor até o instante.
    Waiting(Instant),
    /// Caminho escolhido; só responde sondas até o instante, e então devolve.
    Grace(Instant),
}

impl Phase {
    fn deadline(self) -> Instant {
        match self {
            Phase::Searching(fim) | Phase::Waiting(fim) | Phase::Grace(fim) => fim,
        }
    }
}

/// O que o laço faz depois de uma transição de fase.
enum Step {
    Continue,
    /// Devolve isto e larga o socket.
    Finish(Option<Selected>),
}

/// A ligação do canal TURN ao candidato relay do outro lado.
#[derive(Clone, Copy)]
enum Bind<'a> {
    /// A classe relay não é sondada.
    Unused,
    Pending,
    Bound(&'a TurnClient, u16),
    Failed,
}

/// O caminho pelo relay: o servidor (e a caixa de entrada do cliente, que o laço alimenta), o
/// candidato relay do outro lado e a ligação do canal a ele.
struct RelayPath<'a> {
    /// O servidor TURN como o socket o alcança.
    server: Option<SocketAddr>,
    inbox: Option<&'a mpsc::Sender<Vec<u8>>>,
    target: Option<Candidate>,
    last_sent: Option<Instant>,
    bind: Bind<'a>,
    /// Buffer do ChannelData, reaproveitado a cada envio.
    frame: Vec<u8>,
}

/// O caminho por onde um datagrama chegou e por onde a resposta volta.
#[derive(Clone, Copy)]
enum Via {
    /// Direto, da origem dada (na forma em que o socket a entregou).
    Direct(SocketAddr),
    /// Dentro de ChannelData, pelo servidor TURN.
    Relay,
}

/// Estado da sonda entre um evento e outro.
struct Prober<'a> {
    socket: &'a UdpSocket,
    nonce: [u8; PROBE_BYTES],
    reply: [u8; PROBE_BYTES],
    local: &'a [Candidate],
    remote: &'a [Candidate],
    targets: Vec<Target>,
    relay: RelayPath<'a>,
    best: Option<Selected>,
    phase: Phase,
}

impl Prober<'_> {
    /// A melhor classe que ainda pode responder; `None` quando não sobra nenhuma.
    fn best_possible(&self) -> Option<u8> {
        let relay = matches!(self.relay.bind, Bind::Pending | Bind::Bound(..))
            .then_some(rank(CandidateKind::Relay));
        self.targets
            .iter()
            .map(|alvo| rank(alvo.candidate.kind))
            .chain(relay)
            .min()
    }

    /// Antes de cada espera: sem resposta e sem classe possível, desiste; com uma resposta que
    /// nenhuma classe ainda possível supera, a escolha fecha na hora.
    fn settle(&mut self) -> Step {
        let possivel = self.best_possible();
        match (self.phase, self.best) {
            (Phase::Searching(_), None) if possivel.is_none() => return Step::Finish(None),
            (Phase::Waiting(_), Some(melhor))
                if possivel.is_none_or(|classe| rank(melhor.remote.kind) <= classe) =>
            {
                self.phase = Phase::Grace(Instant::now() + PROBE_GRACE);
            }
            _ => {}
        }
        Step::Continue
    }

    /// O prazo da fase chegou: a janela sem resposta desiste, a espera por classe melhor fecha a
    /// escolha e o fim da carência devolve o escolhido.
    fn expire(&mut self) -> Step {
        match self.phase {
            Phase::Searching(_) => Step::Finish(None),
            Phase::Waiting(_) => {
                self.phase = Phase::Grace(Instant::now() + PROBE_GRACE);
                Step::Continue
            }
            Phase::Grace(_) => Step::Finish(self.best),
        }
    }

    /// Uma rodada: a sonda crua para cada alvo direto e, com o canal ligado, dentro de ChannelData
    /// para o relay do outro lado.
    async fn send_round(&mut self) {
        for alvo in &mut self.targets {
            alvo.last_sent = Some(Instant::now());
            if let Err(erro) = self.socket.send_to(&self.nonce, alvo.destination).await {
                log::debug!("sonda: envio a {} falhou: {erro}", alvo.candidate);
            }
        }
        self.send_relay_probe().await;
    }

    /// A sonda pelo relay, se o canal já está ligado.
    async fn send_relay_probe(&mut self) {
        if matches!(self.relay.bind, Bind::Bound(..)) {
            self.relay.last_sent = Some(Instant::now());
            let sonda = self.nonce;
            self.send_through_relay(&sonda).await;
        }
    }

    /// Enquadra `carga` no canal ligado e manda ao servidor TURN.
    async fn send_through_relay(&mut self, carga: &[u8]) {
        let (Bind::Bound(cliente, _), Some(servidor)) = (self.relay.bind, self.relay.server) else {
            return;
        };
        cliente.frame_channel_data(carga, &mut self.relay.frame);
        if self.relay.frame.is_empty() {
            return;
        }
        if let Err(erro) = self.socket.send_to(&self.relay.frame, servidor).await {
            log::debug!("sonda: envio pelo relay falhou: {erro}");
        }
    }

    /// Um datagrama do socket, separado pela origem: do servidor TURN, STUN vai para a caixa de
    /// entrada do cliente e ChannelData no canal ligado é sonda ou resposta pelo relay; de um
    /// candidato remoto direto é sonda ou resposta direta; o resto é descartado.
    async fn receive(&mut self, dados: &[u8], origem: SocketAddr) {
        let origem_canonica = canonical(origem);
        if self.relay.server.map(canonical) == Some(origem_canonica) {
            if TurnClient::is_stun(dados) {
                if let Some(caixa) = self.relay.inbox {
                    let _ = caixa.try_send(dados.to_vec());
                }
                return;
            }
            let Bind::Bound(_, ligado) = self.relay.bind else {
                return;
            };
            if let Some((canal, carga)) = TurnClient::unframe_channel_data(dados) {
                if canal == ligado {
                    self.payload(carga, Via::Relay).await;
                }
            }
            return;
        }
        let conhecido = self
            .remote
            .iter()
            .any(|c| c.kind != CandidateKind::Relay && canonical(c.addr) == origem_canonica);
        if conhecido {
            self.payload(dados, Via::Direct(origem)).await;
        }
    }

    /// A carga de um datagrama de um caminho conhecido: a sonda do outro lado é respondida pelo
    /// mesmo caminho; a resposta a uma sonda nossa conta para a escolha, enquanto ela está aberta.
    async fn payload(&mut self, carga: &[u8], via: Via) {
        if carga == self.nonce {
            let resposta = self.reply;
            match via {
                Via::Direct(origem) => {
                    if let Err(erro) = self.socket.send_to(&resposta, origem).await {
                        log::debug!("sonda: resposta a {origem} falhou: {erro}");
                    }
                }
                Via::Relay => self.send_through_relay(&resposta).await,
            }
        } else if carga == self.reply && !matches!(self.phase, Phase::Grace(_)) {
            if let Some((remoto, enviado)) = self.answered(via) {
                self.record(remoto, enviado);
            }
        }
    }

    /// O alvo sondado que respondeu por `via` e o instante da sonda mais recente mandada a ele.
    fn answered(&self, via: Via) -> Option<(Candidate, Instant)> {
        match via {
            Via::Direct(origem) => {
                let origem = canonical(origem);
                let alvo = self
                    .targets
                    .iter()
                    .find(|alvo| alvo.candidate.addr == origem)?;
                Some((alvo.candidate, alvo.last_sent?))
            }
            Via::Relay => self.relay.target.zip(self.relay.last_sent),
        }
    }

    /// Guarda a resposta se ela é a primeira ou de classe melhor; a primeira abre a espera por
    /// classe melhor.
    fn record(&mut self, remoto: Candidate, enviado: Instant) {
        let Some(nosso) = self.local.iter().find(|c| c.kind == remoto.kind) else {
            return;
        };
        let agora = Instant::now();
        let melhora = self
            .best
            .is_none_or(|melhor| rank(remoto.kind) < rank(melhor.remote.kind));
        if melhora {
            self.best = Some(Selected {
                local: *nosso,
                remote: remoto,
                rtt: agora.saturating_duration_since(enviado),
            });
        }
        if let Phase::Searching(_) = self.phase {
            self.phase = Phase::Waiting(agora + BETTER_CLASS_WAIT);
        }
    }
}

/// A posição da classe na ordem de preferência: menor é melhor.
fn rank(kind: CandidateKind) -> u8 {
    match kind {
        CandidateKind::Direct6 => 0,
        CandidateKind::Direct4 => 1,
        CandidateKind::Relay => 2,
    }
}
