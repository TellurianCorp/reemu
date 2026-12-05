//! As portas locais de RTP, que vivem mais que qualquer sessão WebRTC.
//!
//! O codificador escreve RTP em duas portas UDP de 127.0.0.1 e não sabe nada da sessão. Quando
//! a sessão cai e outra a substitui (reconexão), a nova é anexada ao mesmo `RtpIntake` com
//! `attach` e o codificador nunca percebe: as portas continuam as mesmas. As threads leitoras
//! repassam cada datagrama como veio, menos os de mais de `MAX_RTP_PACKET` bytes, que descartam
//! e contam; separar mídia de lixo é trabalho da sessão.

use std::io::ErrorKind;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{Builder, JoinHandle};
use std::time::Duration;

use crate::net::bind_rtp_pair;
use crate::rtp::MAX_RTP_PACKET;
use crate::{PublishError, Track};

/// Mensagem entregue à fila da sessão.
///
/// Só os testes derivam `Debug`: a mensagem leva bytes crus da rede, e o STUN carrega o
/// `ice-ufrag`.
#[derive(PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub(crate) enum Msg {
    /// Datagrama de rede vindo do servidor de mídia.
    Net(SocketAddr, Vec<u8>),
    /// Datagrama de RTP vindo do codificador local.
    Rtp(Track, Vec<u8>),
    /// Pedido de parada da sessão.
    Stop,
}

/// Capacidade da fila de cada sessão.
pub(crate) const QUEUE: usize = 2048;

/// Tamanho do buffer de leitura: um byte além do maior pacote aceito, para que uma leitura que
/// o enche (um pacote grande demais, talvez cortado) seja reconhecida e descartada.
const READ_BUF: usize = MAX_RTP_PACKET + 1;
/// O erro do Windows para um datagrama maior que o buffer de leitura (WSAEMSGSIZE, "Message too
/// long"; <https://learn.microsoft.com/windows/win32/winsock/windows-sockets-error-codes-2>).
/// A biblioteca padrão não o traduz para um `ErrorKind` estável, então ele é reconhecido pelo
/// código. Em outro sistema nenhum erro tem esse número.
const WSAEMSGSIZE: i32 = 10040;
/// Prazo de leitura: limita quanto `drop` espera a thread notar a bandeira de parada.
const READ_TIMEOUT: Duration = Duration::from_millis(100);

type Sink = Arc<Mutex<Option<SyncSender<Msg>>>>;

/// As duas portas de RTP locais (vídeo e áudio) e as threads que as leem.
///
/// Um remetente só por porta em cada sessão: a sessão trava cada trilha na origem (o SSRC) do
/// primeiro pacote que envia, e descarta e conta em `dropped` os de outra origem. Depois de
/// reiniciar o codificador, abra uma sessão nova neste mesmo `RtpIntake`. Pacotes de mais de
/// 1500 bytes nunca são repassados: são descartados e contados.
pub struct RtpIntake {
    video_port: u16,
    audio_port: u16,
    sink: Sink,
    stop: Arc<AtomicBool>,
    discarded: Arc<AtomicU64>,
    readers: Vec<JoinHandle<()>>,
    // As vizinhas (porta + 1) ficam ligadas e ninguém as lê: o RTCP do codificador cai nelas.
    _neighbours: [UdpSocket; 2],
}

impl RtpIntake {
    /// Reserva os dois pares de portas e começa a ler as de RTP.
    pub fn bind() -> Result<RtpIntake, PublishError> {
        let (video, video_rtcp) = bind_rtp_pair()?;
        let (audio, audio_rtcp) = bind_rtp_pair()?;
        let video_port = local_port(&video)?;
        let audio_port = local_port(&audio)?;
        for socket in [&video, &audio] {
            socket
                .set_read_timeout(Some(READ_TIMEOUT))
                .map_err(|e| PublishError::Socket(e.kind()))?;
        }

        let sink: Sink = Arc::new(Mutex::new(None));
        let stop = Arc::new(AtomicBool::new(false));
        let discarded = Arc::new(AtomicU64::new(0));
        let mut intake = RtpIntake {
            video_port,
            audio_port,
            sink: sink.clone(),
            stop: stop.clone(),
            discarded: discarded.clone(),
            readers: Vec::new(),
            _neighbours: [video_rtcp, audio_rtcp],
        };
        for (socket, track, name) in [
            (video, Track::Video, "live-publish-rtp-video"),
            (audio, Track::Audio, "live-publish-rtp-audio"),
        ] {
            let (sink, stop, discarded) = (sink.clone(), stop.clone(), discarded.clone());
            let handle = Builder::new()
                .name(name.to_string())
                .spawn(move || read_loop(socket, track, sink, stop, discarded))
                // Se falhar aqui, o `drop` de `intake` para e junta a leitora já criada.
                .map_err(|e| PublishError::Socket(e.kind()))?;
            intake.readers.push(handle);
        }
        Ok(intake)
    }

    /// Porta UDP de 127.0.0.1 onde o codificador escreve o vídeo.
    pub fn video_port(&self) -> u16 {
        self.video_port
    }

    /// Porta UDP de 127.0.0.1 onde o codificador escreve o áudio.
    pub fn audio_port(&self) -> u16 {
        self.audio_port
    }

    /// A partir daqui a mídia vai para `sink`, e só para ele.
    pub(crate) fn attach(&self, sink: SyncSender<Msg>) {
        *lock(&self.sink) = Some(sink);
    }

    /// Pacotes que este `RtpIntake` descartou desde o `bind`: os que a fila do destino recusou
    /// por estar cheia e os grandes demais (mais de `MAX_RTP_PACKET` bytes), que nunca são
    /// repassados.
    ///
    /// Um datagrama maior que o buffer de leitura chega como leitura cortada no Linux, e é
    /// contado como qualquer outro grande demais; no Windows chega como erro de leitura, e é
    /// contado por melhor esforço, pelo código desse erro (`WSAEMSGSIZE`).
    pub(crate) fn discarded(&self) -> Arc<AtomicU64> {
        self.discarded.clone()
    }
}

impl Drop for RtpIntake {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for handle in self.readers.drain(..) {
            let _ = handle.join();
        }
    }
}

fn local_port(socket: &UdpSocket) -> Result<u16, PublishError> {
    socket
        .local_addr()
        .map(|a| a.port())
        .map_err(|e| PublishError::Socket(e.kind()))
}

/// Trava o destino atual; um `Mutex` envenenado é recuperado, não propagado.
fn lock(sink: &Sink) -> std::sync::MutexGuard<'_, Option<SyncSender<Msg>>> {
    sink.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn read_loop(
    socket: UdpSocket,
    track: Track,
    sink: Sink,
    stop: Arc<AtomicBool>,
    discarded: Arc<AtomicU64>,
) {
    let mut buf = [0u8; READ_BUF];
    while !stop.load(Ordering::Relaxed) {
        let len = match socket.recv_from(&mut buf) {
            // Uma leitura que enche o buffer passou do limite (e pode ter sido cortada).
            Ok((len, _)) if len > MAX_RTP_PACKET => {
                discarded.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            Ok((len, _)) => len,
            // Tempo esgotado (WouldBlock no Unix, TimedOut no Windows) é o caso ocioso normal.
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => continue,
            // O datagrama maior que o buffer, no Windows.
            Err(e) if e.raw_os_error() == Some(WSAEMSGSIZE) => {
                discarded.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            // Qualquer outro erro (o aviso de porta inalcançável no Windows, por exemplo) é
            // ignorado: só a bandeira encerra a leitora.
            Err(_) => {
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
        };
        let guard = lock(&sink);
        if let Some(tx) = guard.as_ref() {
            if let Err(TrySendError::Full(_)) = tx.try_send(Msg::Rtp(track, buf[..len].to_vec())) {
                discarded.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, UdpSocket};
    use std::sync::atomic::Ordering;
    use std::sync::mpsc::{sync_channel, Receiver};
    use std::time::{Duration, Instant};

    use super::{Msg, RtpIntake, QUEUE};
    use crate::rtp::MAX_RTP_PACKET;
    use crate::Track;

    const CEILING: Duration = Duration::from_secs(2);

    fn sender() -> UdpSocket {
        UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap()
    }

    fn send(to: u16, bytes: &[u8]) {
        sender().send_to(bytes, (Ipv4Addr::LOCALHOST, to)).unwrap();
    }

    #[test]
    fn intake_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<RtpIntake>();
    }

    #[test]
    fn intake_has_two_separate_pairs() {
        let intake = RtpIntake::bind().unwrap();
        let (v, a) = (intake.video_port(), intake.audio_port());
        assert_ne!(v, a);
        assert_ne!(v.abs_diff(a), 1);
    }

    #[test]
    fn intake_forwards_to_the_attached_sink() {
        let intake = RtpIntake::bind().unwrap();
        let (tx, rx) = sync_channel(QUEUE);
        intake.attach(tx);
        send(intake.video_port(), b"video-bytes");
        assert_eq!(
            rx.recv_timeout(CEILING).unwrap(),
            Msg::Rtp(Track::Video, b"video-bytes".to_vec())
        );
        send(intake.audio_port(), b"audio-bytes");
        assert_eq!(
            rx.recv_timeout(CEILING).unwrap(),
            Msg::Rtp(Track::Audio, b"audio-bytes".to_vec())
        );
    }

    #[test]
    fn intake_without_a_sink_drops_quietly() {
        let intake = RtpIntake::bind().unwrap();
        send(intake.video_port(), b"early");
        // Pausa legítima: não há como saber que a leitora consumiu o datagrama sem destino.
        // A leitora está bloqueada em recv, então 300 ms (3 ciclos do prazo) sobram.
        std::thread::sleep(Duration::from_millis(300));
        let (tx, rx) = sync_channel(QUEUE);
        intake.attach(tx);
        send(intake.video_port(), b"late");
        assert_eq!(
            rx.recv_timeout(CEILING).unwrap(),
            Msg::Rtp(Track::Video, b"late".to_vec())
        );
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
    }

    #[test]
    fn intake_switches_sinks() {
        let intake = RtpIntake::bind().unwrap();
        let (tx_a, rx_a) = sync_channel(QUEUE);
        intake.attach(tx_a);
        send(intake.video_port(), b"a1");
        assert_eq!(
            rx_a.recv_timeout(CEILING).unwrap(),
            Msg::Rtp(Track::Video, b"a1".to_vec())
        );
        let (tx_b, rx_b) = sync_channel(QUEUE);
        intake.attach(tx_b);
        send(intake.video_port(), b"b1");
        send(intake.audio_port(), b"b2");
        assert_eq!(
            rx_b.recv_timeout(CEILING).unwrap(),
            Msg::Rtp(Track::Video, b"b1".to_vec())
        );
        assert_eq!(
            rx_b.recv_timeout(CEILING).unwrap(),
            Msg::Rtp(Track::Audio, b"b2".to_vec())
        );
        assert!(rx_a.recv_timeout(Duration::from_millis(200)).is_err());
    }

    #[test]
    fn full_queue_is_counted() {
        let intake = RtpIntake::bind().unwrap();
        let drops = intake.discarded();
        let (tx, _rx) = sync_channel(1);
        intake.attach(tx);
        let from = sender();
        for _ in 0..50 {
            from.send_to(b"x", (Ipv4Addr::LOCALHOST, intake.video_port()))
                .unwrap();
        }
        let start = Instant::now();
        while drops.load(Ordering::Relaxed) == 0 && start.elapsed() < CEILING {
            std::thread::sleep(Duration::from_millis(10));
        }
        let counted = drops.load(Ordering::Relaxed);
        assert!(counted > 0);
        assert!(counted < 50);
    }

    /// O próximo datagrama da fila: trilha, tamanho e o byte de que ele é feito (cada datagrama
    /// destes testes repete um byte só).
    fn next_datagram(rx: &Receiver<Msg>) -> (Track, usize, u8) {
        match rx.recv_timeout(CEILING).unwrap() {
            Msg::Rtp(track, bytes) => {
                assert!(bytes.iter().all(|b| *b == bytes[0]), "datagrama misturado");
                (track, bytes.len(), bytes[0])
            }
            other => panic!("esperava RTP, veio {other:?}"),
        }
    }

    #[test]
    fn a_datagram_over_the_limit_is_counted_not_forwarded() {
        let intake = RtpIntake::bind().unwrap();
        let discarded = intake.discarded();
        let (tx, rx) = sync_channel(QUEUE);
        intake.attach(tx);
        let from = sender();
        let video = (Ipv4Addr::LOCALHOST, intake.video_port());

        from.send_to(&[1; MAX_RTP_PACKET + 1], video).unwrap();
        from.send_to(&[2; MAX_RTP_PACKET], video).unwrap();

        // O do limite exato chega inteiro, e é o primeiro a chegar.
        assert_eq!(next_datagram(&rx), (Track::Video, MAX_RTP_PACKET, 2));
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
        // A leitora conta o descarte antes de ler o datagrama seguinte.
        assert_eq!(discarded.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_datagram_larger_than_the_buffer_is_not_forwarded() {
        let intake = RtpIntake::bind().unwrap();
        let discarded = intake.discarded();
        let (tx, rx) = sync_channel(QUEUE);
        intake.attach(tx);
        let from = sender();
        let audio = (Ipv4Addr::LOCALHOST, intake.audio_port());

        // Maior que o buffer de leitura: erro de leitura no Windows, leitura cortada no Linux.
        from.send_to(&[3; 2000], audio).unwrap();
        from.send_to(&[4; MAX_RTP_PACKET], audio).unwrap();

        assert_eq!(next_datagram(&rx), (Track::Audio, MAX_RTP_PACKET, 4));
        assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
        // No Windows a contagem depende do código de erro do sistema (ver
        // `RtpIntake::discarded`).
        assert_eq!(discarded.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn dropping_the_intake_frees_the_ports() {
        let intake = RtpIntake::bind().unwrap();
        let port = intake.video_port();
        drop(intake);
        let start = Instant::now();
        loop {
            match UdpSocket::bind((Ipv4Addr::LOCALHOST, port)) {
                Ok(_) => break,
                Err(e) => assert!(start.elapsed() < Duration::from_secs(1), "{e}"),
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
