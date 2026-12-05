//! Kit dos testes da sessão: um receptor `str0m` no mesmo processo e um relógio simulado.
//!
//! O relógio real só é lido uma vez, para dar a origem do tempo simulado; dali em diante o tempo
//! anda em passos de `STEP` e nenhum teste dorme. Os datagramas de um lado chegam ao outro no
//! mesmo passo, como `Receive::new(Protocol::Udp, origem, destino, bytes)`.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::{Duration, Instant};

use str0m::change::SdpOffer;
use str0m::media::{KeyframeRequestKind, MediaKind, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, Input, Output, Rtc, RtcConfig};

use crate::session::{Session, Step};
use crate::{PublisherEvent, Track};

/// Um passo do relógio simulado.
pub(crate) const STEP: Duration = Duration::from_millis(5);

/// O endereço de rede da sessão nos testes (o candidato da oferta).
pub(crate) const LOCAL: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 5000));

/// O endereço do `Peer`.
const PEER: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 5002));

/// Um pacote RTP como o codificador escreveria: versão 2, sem CSRC, sem extensão.
pub(crate) fn rtp_packet(
    pt: u8,
    marker: bool,
    sequence: u16,
    timestamp: u32,
    payload: &[u8],
) -> Vec<u8> {
    let mut packet = vec![0x80, (u8::from(marker) << 7) | (pt & 0x7f)];
    packet.extend_from_slice(&sequence.to_be_bytes());
    packet.extend_from_slice(&timestamp.to_be_bytes());
    packet.extend_from_slice(&0x5eed_cafe_u32.to_be_bytes());
    packet.extend_from_slice(payload);
    packet
}

/// A resposta guardada com os `mid` da oferta nova, na ordem, e fim de linha `\r\n`.
pub(crate) fn remap_mids(answer: &str, offer: &str) -> String {
    let mids = |sdp: &str| -> Vec<String> {
        sdp.lines()
            .filter_map(|l| l.trim_end().strip_prefix("a=mid:"))
            .map(str::to_owned)
            .collect()
    };
    let wanted = mids(offer);
    assert_eq!(mids(answer).len(), wanted.len(), "número de mídias");
    let mut next = wanted.iter();
    let mut out = String::new();
    for line in answer.lines().map(str::trim_end) {
        if line.starts_with("a=group:BUNDLE") {
            out.push_str("a=group:BUNDLE ");
            out.push_str(&wanted.join(" "));
        } else if line.starts_with("a=mid:") {
            out.push_str("a=mid:");
            out.push_str(next.next().unwrap());
        } else {
            out.push_str(line);
        }
        out.push_str("\r\n");
    }
    out
}

/// Um pacote RTP que o `Peer` recebeu.
pub(crate) struct Received {
    pub pt: u8,
    pub sequence: u16,
    /// A sequência estendida pelo receptor.
    pub seq_no: u64,
    pub timestamp: u32,
    pub marker: bool,
    pub payload: Vec<u8>,
}

/// O outro lado: um segundo `Rtc` em modo RTP que responde à oferta e guarda o que recebe.
pub(crate) struct Peer {
    rtc: Rtc,
    video_mid: Option<Mid>,
    outbox: Vec<(SocketAddr, Vec<u8>)>,
    /// Cada `Event::RtpPacket` recebido, na ordem.
    pub(crate) received: Vec<Received>,
    /// O `Peer` viu `Event::Closed`.
    pub(crate) closed: bool,
}

impl Peer {
    fn config() -> RtcConfig {
        Rtc::builder()
            .set_rtp_mode(true)
            .clear_codecs()
            .enable_h264(true)
            .enable_opus(true, false)
    }

    fn build(config: RtcConfig, now: Instant) -> Peer {
        crate::ensure_crypto();
        let mut rtc = config.build(now);
        let candidate = Candidate::host(PEER, "udp").unwrap();
        assert!(rtc.add_local_candidate(candidate).is_some());
        let mut peer = Peer {
            rtc,
            video_mid: None,
            outbox: Vec::new(),
            received: Vec::new(),
            closed: false,
        };
        peer.drain();
        peer
    }

    /// Um receptor com a paciência padrão do ICE do `str0m`.
    pub(crate) fn new(now: Instant) -> Peer {
        Peer::build(Peer::config(), now)
    }

    /// Um receptor que continua mandando pedidos STUN depois de uma queda longa.
    pub(crate) fn patient(now: Instant) -> Peer {
        let mut config = Peer::config();
        config.set_max_stun_retransmits(60);
        Peer::build(config, now)
    }

    pub(crate) fn addr(&self) -> SocketAddr {
        PEER
    }

    /// Responde à oferta.
    pub(crate) fn answer(&mut self, offer: &str) -> String {
        let offer = SdpOffer::from_sdp_string(offer).unwrap();
        let answer = self.rtc.sdp_api().accept_offer(offer).unwrap();
        self.drain();
        answer.to_sdp_string()
    }

    /// Pede um quadro-chave do vídeo; `false` se ainda não há fluxo de vídeo recebido.
    pub(crate) fn request_keyframe(&mut self) -> bool {
        let Some(mid) = self.video_mid else {
            return false;
        };
        let mut api = self.rtc.direct_api();
        let Some(rx) = api.stream_rx_by_mid(mid, None) else {
            return false;
        };
        rx.request_keyframe(KeyframeRequestKind::Pli);
        self.drain();
        true
    }

    /// Encerra pelo lado do servidor, como um servidor de mídia que fecha a sessão.
    pub(crate) fn close(&mut self) {
        self.rtc.close().unwrap();
        self.drain();
    }

    fn tick(&mut self, now: Instant) {
        self.rtc.handle_input(Input::Timeout(now)).unwrap();
        self.drain();
    }

    fn receive(&mut self, now: Instant, from: SocketAddr, to: SocketAddr, data: &[u8]) {
        let datagram = Receive::new(Protocol::Udp, from, to, data).unwrap();
        self.rtc
            .handle_input(Input::Receive(now, datagram))
            .unwrap();
        self.drain();
    }

    fn drain(&mut self) {
        loop {
            match self.rtc.poll_output().unwrap() {
                Output::Timeout(_) => break,
                Output::Transmit(t) => self.outbox.push((t.source, t.contents.to_vec())),
                Output::Event(Event::RtpPacket(p)) => self.received.push(Received {
                    pt: *p.header.payload_type,
                    sequence: p.header.sequence_number,
                    seq_no: *p.seq_no,
                    timestamp: p.header.timestamp,
                    marker: p.header.marker,
                    payload: p.payload.to_vec(),
                }),
                Output::Event(Event::MediaAdded(m)) if m.kind == MediaKind::Video => {
                    self.video_mid = Some(m.mid);
                }
                Output::Event(Event::Closed) => self.closed = true,
                Output::Event(_) => {}
            }
        }
    }
}

/// A sessão e o `Peer` ligados por uma rede simulada.
pub(crate) struct Link {
    pub(crate) session: Session,
    pub(crate) peer: Peer,
    /// A hora simulada do último passo.
    pub(crate) now: Instant,
    /// Quantos passos já correram.
    pub(crate) steps: usize,
    /// Cada evento da sessão, com o passo em que saiu.
    pub(crate) events: Vec<(usize, PublisherEvent)>,
    /// Com `false`, os datagramas dos dois sentidos se perdem.
    pub(crate) up: bool,
}

impl Link {
    /// Oferta, resposta do `Peer` e `accept_answer`; nenhum passo ainda.
    pub(crate) fn new(stats_interval: Duration) -> Link {
        Link::with(Peer::new, stats_interval)
    }

    /// Como `new`, com um `Peer` paciente.
    pub(crate) fn with_patient_peer(stats_interval: Duration) -> Link {
        Link::with(Peer::patient, stats_interval)
    }

    fn with(peer: fn(Instant) -> Peer, stats_interval: Duration) -> Link {
        crate::ensure_crypto();
        let now = Instant::now();
        let mut peer = peer(now);
        let (mut session, offer) = Session::offer(LOCAL, stats_interval, now).unwrap();
        let answer = peer.answer(&offer);
        session.accept_answer(&answer).unwrap();
        Link {
            session,
            peer,
            now,
            steps: 0,
            events: Vec::new(),
            up: true,
        }
    }

    /// Avança `STEP`, esgota a sessão e o `Peer` e leva os datagramas de um ao outro.
    pub(crate) fn step(&mut self) {
        self.steps += 1;
        self.now += STEP;
        let mut ours = Vec::new();
        loop {
            match self.session.poll(self.now) {
                Step::Transmit { to, data } => ours.push((to, data)),
                Step::Event(e) => self.events.push((self.steps, e)),
                Step::Idle { .. } => break,
            }
        }
        self.peer.tick(self.now);
        if !self.up {
            self.peer.outbox.clear();
            return;
        }
        for (to, data) in ours {
            assert_eq!(to, PEER);
            self.peer.receive(self.now, LOCAL, to, &data);
        }
        for (from, data) in std::mem::take(&mut self.peer.outbox) {
            self.session.handle_net(self.now, from, &data);
        }
    }

    pub(crate) fn run(&mut self, steps: usize) {
        for _ in 0..steps {
            self.step();
        }
    }

    /// Passos até o primeiro `Connected`, com teto de 400 (2 s simulados).
    pub(crate) fn connect(&mut self) {
        while self.count(&PublisherEvent::Connected) == 0 && self.steps < 400 {
            self.step();
        }
        assert_eq!(
            self.count(&PublisherEvent::Connected),
            1,
            "a sessão não conectou"
        );
    }

    /// Entrega um pacote do codificador à sessão, na hora do último passo.
    pub(crate) fn push(&mut self, track: Track, packet: &[u8]) {
        self.session.push_rtp(self.now, track, packet);
    }

    /// Quantas vezes a sessão emitiu `event`.
    pub(crate) fn count(&self, event: &PublisherEvent) -> usize {
        self.events.iter().filter(|(_, e)| e == event).count()
    }

    /// Quantos `Failed` a sessão emitiu, por qualquer motivo.
    pub(crate) fn failures(&self) -> usize {
        self.events
            .iter()
            .filter(|(_, e)| matches!(e, PublisherEvent::Failed(_)))
            .count()
    }
}
