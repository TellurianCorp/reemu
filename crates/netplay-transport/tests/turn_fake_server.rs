//! Cliente TURN contra o vetor de autenticação de longo prazo da RFC 5769 (seção 2.4) e contra um
//! servidor TURN falso que roda numa task, no loopback.
//!
//! O servidor falso confere o que um servidor de verdade confere (FINGERPRINT, USERNAME, REALM,
//! NONCE e o MESSAGE-INTEGRITY com a cópia dele da senha) e devolve ao teste um relatório do que
//! viu. Um assert que falhe dentro dele chega ao teste com a mensagem dele.
//!
//! Nos testes de caixa de entrada, uma task faz o papel do dono do socket da partida: é a única
//! leitora do socket do cliente e separa o STUN do servidor TURN do resto do tráfego.

use std::future::Future;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use netplay_transport::stun::{
    decode_xor_address, encode_error_code, encode_xor_address, long_term_key, Class, Message,
    MessageBuilder, TransactionId, ATTR_ERROR_CODE, ATTR_MESSAGE_INTEGRITY, ATTR_NONCE, ATTR_REALM,
    ATTR_USERNAME, ATTR_XOR_MAPPED_ADDRESS, BINDING,
};
use netplay_transport::turn::{
    TurnClient, TurnError, ALLOCATE, ATTR_CHANNEL_NUMBER, ATTR_LIFETIME, ATTR_REQUESTED_TRANSPORT,
    ATTR_XOR_PEER_ADDRESS, ATTR_XOR_RELAYED_ADDRESS, CHANNEL_BIND, CREATE_PERMISSION, REFRESH,
};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinError;

const USERNAME: &str = "jogador-de-teste";
const PASSWORD: &str = "senha-do-teste";
const REALM: &str = "reemu.test";
const DEADLINE: Duration = Duration::from_secs(2);
const GRANTED_LIFETIME: u32 = 600;

/// RFC 5769 seção 2.4: os 18 bytes UTF-8 do usuário, como o vetor os mostra.
const RFC_USERNAME: [u8; 18] = [
    0xe3, 0x83, 0x9e, 0xe3, 0x83, 0x88, 0xe3, 0x83, 0xaa, 0xe3, 0x83, 0x83, 0xe3, 0x82, 0xaf, 0xe3,
    0x82, 0xb9,
];
const RFC_TXID: TransactionId = [
    0x78, 0xad, 0x34, 0x33, 0xc6, 0xad, 0x72, 0xc0, 0x29, 0xda, 0x41, 0x2e,
];

/// RFC 5769 seção 2.4: Binding Request com USERNAME, NONCE, REALM e MESSAGE-INTEGRITY.
const RFC_LONG_TERM_REQUEST: [u8; 116] = [
    0x00, 0x01, 0x00, 0x60, 0x21, 0x12, 0xa4, 0x42, 0x78, 0xad, 0x34, 0x33, 0xc6, 0xad, 0x72, 0xc0,
    0x29, 0xda, 0x41, 0x2e, 0x00, 0x06, 0x00, 0x12, 0xe3, 0x83, 0x9e, 0xe3, 0x83, 0x88, 0xe3, 0x83,
    0xaa, 0xe3, 0x83, 0x83, 0xe3, 0x82, 0xaf, 0xe3, 0x82, 0xb9, 0x00, 0x00, 0x00, 0x15, 0x00, 0x1c,
    0x66, 0x2f, 0x2f, 0x34, 0x39, 0x39, 0x6b, 0x39, 0x35, 0x34, 0x64, 0x36, 0x4f, 0x4c, 0x33, 0x34,
    0x6f, 0x4c, 0x39, 0x46, 0x53, 0x54, 0x76, 0x79, 0x36, 0x34, 0x73, 0x41, 0x00, 0x14, 0x00, 0x0b,
    0x65, 0x78, 0x61, 0x6d, 0x70, 0x6c, 0x65, 0x2e, 0x6f, 0x72, 0x67, 0x00, 0x00, 0x08, 0x00, 0x14,
    0xf6, 0x70, 0x24, 0x65, 0x6d, 0xd6, 0x4a, 0x3e, 0x02, 0xb8, 0xe0, 0x71, 0x2e, 0x85, 0xc9, 0xa2,
    0x8c, 0xa8, 0x96, 0x66,
];

/// Como o servidor falso se comporta.
#[derive(Clone, Copy)]
struct Options {
    /// Senha com que o servidor confere o MESSAGE-INTEGRITY.
    password: &'static str,
    /// Quantos pedidos autenticados recebem `438` com um nonce novo antes de o servidor aceitar.
    stale_nonces: u32,
}

const HONEST: Options = Options {
    password: PASSWORD,
    stale_nonces: 0,
};

/// O que o servidor falso viu, entregue ao teste no fim.
#[derive(Debug, Default)]
struct Report {
    /// `Allocate` sem credencial respondidos com o desafio `401`.
    challenges: u32,
    /// Pedidos autenticados recusados com `401` (integridade errada).
    refusals: u32,
    /// Pedidos autenticados respondidos com `438`.
    stale: u32,
    allocations: u32,
    refreshes: u32,
    permissions: Vec<SocketAddr>,
    channels: Vec<(u16, SocketAddr)>,
    echoes: u32,
    /// Nonce de cada pedido autenticado, na ordem de chegada.
    nonces: Vec<String>,
    /// Respostas STUN mandadas (sem contar os ecos de ChannelData).
    stun_answers: u32,
}

/// Estado do servidor falso entre um datagrama e outro.
struct FakeTurn {
    options: Options,
    own_address: SocketAddr,
    nonce: String,
    generation: u32,
    stale_left: u32,
    report: Report,
}

impl FakeTurn {
    fn new(options: Options, own_address: SocketAddr) -> Self {
        Self {
            options,
            own_address,
            nonce: "nonce-1".to_owned(),
            generation: 1,
            stale_left: options.stale_nonces,
            report: Report::default(),
        }
    }

    /// Responde um datagrama: eco para ChannelData, resposta STUN para pedido.
    fn answer(&mut self, dados: &[u8], origem: SocketAddr) -> Vec<u8> {
        if !TurnClient::is_stun(dados) {
            let (canal, _) = TurnClient::unframe_channel_data(dados)
                .expect("datagrama nem STUN nem ChannelData");
            assert!(
                self.report.channels.iter().any(|(c, _)| *c == canal),
                "ChannelData no canal {canal:#x}, que não passou por ChannelBind"
            );
            assert_eq!(
                dados.len() % 4,
                0,
                "ChannelData sem preenchimento até 4 bytes"
            );
            self.report.echoes += 1;
            return dados.to_vec();
        }

        let pedido = Message::parse(dados).expect("pedido STUN malformado");
        assert_eq!(pedido.class, Class::Request);
        assert!(pedido.fingerprint_matches(), "FINGERPRINT errado");
        if attribute(&pedido, ATTR_MESSAGE_INTEGRITY).is_none() {
            assert_eq!(
                pedido.method, ALLOCATE,
                "só o primeiro Allocate vem sem credencial"
            );
            assert_eq!(
                attribute(&pedido, ATTR_REQUESTED_TRANSPORT),
                Some(&[17u8, 0, 0, 0][..])
            );
            self.report.challenges += 1;
            return self.error(&pedido, 401, "Unauthorized");
        }

        assert_eq!(attribute(&pedido, ATTR_USERNAME), Some(USERNAME.as_bytes()));
        assert_eq!(attribute(&pedido, ATTR_REALM), Some(REALM.as_bytes()));
        let nonce = attribute(&pedido, ATTR_NONCE).expect("pedido autenticado sem NONCE");
        self.report
            .nonces
            .push(String::from_utf8(nonce.to_vec()).unwrap());
        if nonce != self.nonce.as_bytes() || self.stale_left > 0 {
            self.stale_left = self.stale_left.saturating_sub(1);
            self.generation += 1;
            self.nonce = format!("nonce-{}", self.generation);
            self.report.stale += 1;
            return self.error(&pedido, 438, "Stale Nonce");
        }
        let chave = long_term_key(
            USERNAME.as_bytes(),
            REALM.as_bytes(),
            self.options.password.as_bytes(),
        );
        if !pedido.integrity_matches(&chave) {
            self.report.refusals += 1;
            return self.error(&pedido, 401, "Unauthorized");
        }

        let txid = pedido.txid;
        let sucesso = MessageBuilder::new(pedido.method, Class::Success, txid);
        let sucesso = match pedido.method {
            ALLOCATE => {
                assert_eq!(
                    attribute(&pedido, ATTR_REQUESTED_TRANSPORT),
                    Some(&[17u8, 0, 0, 0][..])
                );
                assert!(
                    attribute(&pedido, ATTR_LIFETIME).is_some(),
                    "Allocate sem LIFETIME"
                );
                self.report.allocations += 1;
                sucesso
                    .attribute(
                        ATTR_XOR_RELAYED_ADDRESS,
                        &encode_xor_address(self.own_address, txid),
                    )
                    .attribute(ATTR_XOR_MAPPED_ADDRESS, &encode_xor_address(origem, txid))
                    .attribute(ATTR_LIFETIME, &GRANTED_LIFETIME.to_be_bytes())
            }
            REFRESH => {
                assert!(
                    attribute(&pedido, ATTR_LIFETIME).is_some(),
                    "Refresh sem LIFETIME"
                );
                self.report.refreshes += 1;
                sucesso.attribute(ATTR_LIFETIME, &GRANTED_LIFETIME.to_be_bytes())
            }
            CREATE_PERMISSION => {
                let par = peer_of(&pedido);
                self.report.permissions.push(par);
                sucesso
            }
            CHANNEL_BIND => {
                let numero = attribute(&pedido, ATTR_CHANNEL_NUMBER).expect("sem CHANNEL-NUMBER");
                assert_eq!(numero.len(), 4);
                assert_eq!(&numero[2..4], &[0, 0], "bytes reservados do CHANNEL-NUMBER");
                let canal = u16::from_be_bytes([numero[0], numero[1]]);
                self.report.channels.push((canal, peer_of(&pedido)));
                sucesso
            }
            outro => panic!("método inesperado {outro:#x}"),
        };
        sucesso
            .message_integrity(&chave)
            .fingerprint()
            .build()
            .unwrap()
    }

    /// Resposta de erro com REALM e o NONCE corrente, como o desafio de longo prazo pede.
    fn error(&self, pedido: &Message<'_>, code: u16, reason: &str) -> Vec<u8> {
        MessageBuilder::new(pedido.method, Class::Error, pedido.txid)
            .attribute(ATTR_ERROR_CODE, &encode_error_code(code, reason))
            .attribute(ATTR_REALM, REALM.as_bytes())
            .attribute(ATTR_NONCE, self.nonce.as_bytes())
            .fingerprint()
            .build()
            .unwrap()
    }
}

fn attribute<'a>(mensagem: &Message<'a>, tipo: u16) -> Option<&'a [u8]> {
    mensagem.attribute(tipo).expect("atributo truncado")
}

fn peer_of(pedido: &Message<'_>) -> SocketAddr {
    let valor = attribute(pedido, ATTR_XOR_PEER_ADDRESS).expect("sem XOR-PEER-ADDRESS");
    decode_xor_address(valor, pedido.txid).expect("XOR-PEER-ADDRESS malformado")
}

/// Laço do servidor falso: atende até o teste mandar parar.
async fn serve(socket: UdpSocket, options: Options, mut parar: oneshot::Receiver<()>) -> Report {
    let mut estado = FakeTurn::new(options, socket.local_addr().unwrap());
    let mut buf = [0u8; 1500];
    loop {
        let (n, origem) = tokio::select! {
            _ = &mut parar => return estado.report,
            recebido = socket.recv_from(&mut buf) => recebido.expect("recv do servidor falso"),
        };
        let resposta = estado.answer(&buf[..n], origem);
        estado.report.stun_answers += u32::from(TurnClient::is_stun(&resposta));
        socket.send_to(&resposta, origem).await.unwrap();
    }
}

/// Repassa ao teste a falha da task do servidor falso, com a mensagem original do panic.
fn propagate(erro: JoinError) -> ! {
    if erro.is_panic() {
        std::panic::resume_unwind(erro.into_panic());
    }
    panic!("tarefa do servidor falso: {erro}");
}

/// Sobe o servidor falso, roda o cenário do cliente e devolve a saída dele junto com o relatório.
/// Se o servidor falhar no meio, a falha dele interrompe o cenário e chega ao teste.
async fn with_fake_turn<T, C>(
    options: Options,
    cenario: impl FnOnce(SocketAddr) -> C,
) -> (T, Report)
where
    C: Future<Output = T>,
{
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let endereco = socket.local_addr().unwrap();
    let (parar, sinal) = oneshot::channel();
    let mut tarefa = tokio::spawn(serve(socket, options, sinal));
    let saida = tokio::select! {
        saida = cenario(endereco) => saida,
        fim = &mut tarefa => match fim {
            Ok(_) => panic!("o servidor falso parou sem ser mandado"),
            Err(erro) => propagate(erro),
        },
    };
    let _ = parar.send(());
    let relatorio = match tarefa.await {
        Ok(relatorio) => relatorio,
        Err(erro) => propagate(erro),
    };
    (saida, relatorio)
}

async fn client_socket() -> Arc<UdpSocket> {
    Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap())
}

/// Datagramas que o dono do socket não entrega à caixa de entrada, com a origem de cada um.
type Others = mpsc::UnboundedReceiver<(SocketAddr, Vec<u8>)>;

/// Faz o papel do dono do socket da partida: é o único leitor de `socket`, manda para a caixa de
/// entrada o STUN que vem de `servidor` e todo o resto para `Others`. O contador diz quantos
/// datagramas foram para a caixa: se for igual ao número de respostas que o servidor mandou,
/// nenhuma resposta foi lida do socket por outra pessoa.
fn spawn_socket_owner(
    socket: Arc<UdpSocket>,
    servidor: SocketAddr,
) -> (mpsc::Receiver<Vec<u8>>, Others, Arc<AtomicU32>) {
    let (caixa, entrada) = mpsc::channel(16);
    let (outros, saida) = mpsc::unbounded_channel();
    let encaminhados = Arc::new(AtomicU32::new(0));
    let contador = Arc::clone(&encaminhados);
    tokio::spawn(async move {
        let mut buf = [0u8; 1500];
        loop {
            let (n, origem) = socket
                .recv_from(&mut buf)
                .await
                .expect("recv do dono do socket");
            let dados = buf[..n].to_vec();
            let entregue = if origem == servidor && TurnClient::is_stun(&dados) {
                contador.fetch_add(1, Ordering::SeqCst);
                caixa.send(dados).await.is_ok()
            } else {
                outros.send((origem, dados)).is_ok()
            };
            if !entregue {
                return;
            }
        }
    });
    (entrada, saida, encaminhados)
}

/// Um datagrama de 16 bytes que não é STUN nem ChannelData, marcado com `i`.
fn stray(i: u8) -> Vec<u8> {
    let mut dados = vec![0xA5; 16];
    dados[0] = 0xC0;
    dados[15] = i;
    dados
}

async fn next_other(outros: &mut Others) -> (SocketAddr, Vec<u8>) {
    tokio::time::timeout(DEADLINE, outros.recv())
        .await
        .expect("datagrama de fora não chegou a outros")
        .expect("dono do socket parou")
}

#[test]
fn rfc5769_long_term_message_integrity_matches_the_vector() {
    let chave = long_term_key(&RFC_USERNAME, b"example.org", b"TheMatrIX");
    let mensagem = MessageBuilder::new(BINDING, Class::Request, RFC_TXID)
        .attribute(ATTR_USERNAME, &RFC_USERNAME)
        .attribute(ATTR_NONCE, b"f//499k954d6OL34oL9FSTvy64sA")
        .attribute(ATTR_REALM, b"example.org")
        .message_integrity(&chave)
        .build()
        .unwrap();
    assert_eq!(mensagem, RFC_LONG_TERM_REQUEST);

    // E o verificador do servidor aceita os bytes da RFC com a mesma chave, e só com ela.
    let lido = Message::parse(&RFC_LONG_TERM_REQUEST).unwrap();
    assert!(lido.integrity_matches(&chave));
    let outra = long_term_key(&RFC_USERNAME, b"example.org", b"TheMatrix");
    assert!(!lido.integrity_matches(&outra));
}

#[tokio::test]
async fn allocate_answers_the_challenge_and_gets_a_relayed_address() {
    let (resultado, relatorio) = with_fake_turn(HONEST, |servidor| async move {
        let (mut cliente, alocacao) = TurnClient::allocate(
            client_socket().await,
            servidor,
            USERNAME,
            PASSWORD,
            DEADLINE,
        )
        .await?;
        let renovado = cliente.refresh().await?;
        Ok::<_, TurnError>((servidor, alocacao, renovado))
    })
    .await;
    let (servidor, alocacao, renovado) = resultado.unwrap();
    assert_eq!(alocacao.relayed, servidor);
    assert_eq!(alocacao.lifetime, Duration::from_secs(600));
    assert_eq!(renovado, Duration::from_secs(600));
    assert_eq!(relatorio.challenges, 1);
    assert_eq!(relatorio.allocations, 1);
    assert_eq!(relatorio.refreshes, 1);
    assert_eq!(relatorio.stale, 0);
    assert_eq!(relatorio.refusals, 0);
}

#[tokio::test]
async fn wrong_password_is_refused_with_401() {
    let (resultado, relatorio) = with_fake_turn(HONEST, |servidor| async move {
        TurnClient::allocate(
            client_socket().await,
            servidor,
            USERNAME,
            "senha-errada",
            DEADLINE,
        )
        .await
        .map(|(_, alocacao)| alocacao)
    })
    .await;
    match resultado {
        Err(TurnError::Server { code, .. }) => assert_eq!(code, 401),
        outro => panic!("esperava 401, veio {outro:?}"),
    }
    assert_eq!(relatorio.challenges, 1);
    assert_eq!(
        relatorio.refusals, 1,
        "uma tentativa autenticada, sem insistir"
    );
    assert_eq!(relatorio.allocations, 0);
}

#[tokio::test]
async fn channel_bind_then_channel_data_round_trips() {
    let permitido: SocketAddr = "[2001:db8::7]:40000".parse().unwrap();
    let par: SocketAddr = "192.0.2.10:40000".parse().unwrap();
    let (resultado, relatorio) = with_fake_turn(HONEST, |servidor| async move {
        let socket = client_socket().await;
        let (mut cliente, _) =
            TurnClient::allocate(Arc::clone(&socket), servidor, USERNAME, PASSWORD, DEADLINE)
                .await?;
        cliente.create_permission(permitido).await?;
        let canal = cliente.channel_bind(par).await?;
        let mut quadro = Vec::new();
        cliente.frame_channel_data(b"sonda", &mut quadro);
        socket.send_to(&quadro, servidor).await.unwrap();
        let mut buf = [0u8; 1500];
        let (n, origem) = tokio::time::timeout(DEADLINE, socket.recv_from(&mut buf))
            .await
            .expect("eco do ChannelData não chegou")
            .unwrap();
        assert_eq!(origem, servidor);
        Ok::<_, TurnError>((canal, quadro, buf[..n].to_vec()))
    })
    .await;
    let (canal, quadro, eco) = resultado.unwrap();
    assert_eq!(canal, 0x4000);
    assert_eq!(
        quadro.len(),
        12,
        "4 de cabeçalho, 5 de carga, 3 de preenchimento"
    );
    assert_eq!(&quadro[..4], &[0x40, 0x00, 0x00, 0x05]);
    assert!(!TurnClient::is_stun(&eco));
    assert_eq!(
        TurnClient::unframe_channel_data(&eco),
        Some((0x4000, &b"sonda"[..]))
    );
    assert_eq!(TurnClient::unframe_channel_data(&quadro[..6]), None);
    assert_eq!(TurnClient::unframe_channel_data(&[0x80, 0, 0, 0]), None);
    assert!(TurnClient::is_stun(&RFC_LONG_TERM_REQUEST));
    assert_eq!(relatorio.permissions, vec![permitido]);
    assert_eq!(relatorio.channels, vec![(0x4000, par)]);
    assert_eq!(relatorio.echoes, 1);
}

#[tokio::test]
async fn stale_nonce_is_retried_once() {
    let uma_vez = Options {
        password: PASSWORD,
        stale_nonces: 1,
    };
    let (resultado, relatorio) = with_fake_turn(uma_vez, |servidor| async move {
        TurnClient::allocate(
            client_socket().await,
            servidor,
            USERNAME,
            PASSWORD,
            DEADLINE,
        )
        .await
        .map(|(_, alocacao)| alocacao)
    })
    .await;
    let alocacao = resultado.unwrap();
    assert_eq!(alocacao.lifetime, Duration::from_secs(600));
    assert_eq!(relatorio.stale, 1);
    assert_eq!(relatorio.allocations, 1);
    assert_eq!(relatorio.nonces, vec!["nonce-1", "nonce-2"]);

    // Vencido duas vezes seguidas: o cliente repete uma vez só e desiste com o 438.
    let duas_vezes = Options {
        password: PASSWORD,
        stale_nonces: 2,
    };
    let (resultado, relatorio) = with_fake_turn(duas_vezes, |servidor| async move {
        TurnClient::allocate(
            client_socket().await,
            servidor,
            USERNAME,
            PASSWORD,
            DEADLINE,
        )
        .await
        .map(|(_, alocacao)| alocacao)
    })
    .await;
    match resultado {
        Err(TurnError::Server { code, .. }) => assert_eq!(code, 438),
        outro => panic!("esperava 438, veio {outro:?}"),
    }
    assert_eq!(relatorio.stale, 2);
    assert_eq!(relatorio.allocations, 0);
    assert_eq!(relatorio.nonces, vec!["nonce-1", "nonce-2"]);
}

#[tokio::test]
async fn allocate_through_an_inbox_drops_nothing_else() {
    let (resultado, relatorio) = with_fake_turn(HONEST, |servidor| async move {
        let socket = client_socket().await;
        let destino = socket.local_addr().unwrap();
        let (caixa, mut outros, encaminhados) = spawn_socket_owner(Arc::clone(&socket), servidor);
        let terceiro = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let alocar = TurnClient::allocate_with_inbox(
            Arc::clone(&socket),
            caixa,
            servidor,
            USERNAME,
            PASSWORD,
            DEADLINE,
        );
        let intruso = async {
            terceiro.send_to(&stray(0), destino).await.unwrap();
        };
        let (alocado, ()) = tokio::join!(alocar, intruso);
        let (_, alocacao) = alocado?;
        let recebido = next_other(&mut outros).await;
        let origem_terceiro = terceiro.local_addr().unwrap();
        let encaminhados = encaminhados.load(Ordering::SeqCst);
        Ok::<_, TurnError>((servidor, alocacao, recebido, origem_terceiro, encaminhados))
    })
    .await;
    let (servidor, alocacao, recebido, origem_terceiro, encaminhados) = resultado.unwrap();
    assert_eq!(alocacao.relayed, servidor);
    assert_eq!(alocacao.lifetime, Duration::from_secs(600));
    assert_eq!(recebido, (origem_terceiro, stray(0)));
    assert_eq!(relatorio.challenges, 1);
    assert_eq!(relatorio.allocations, 1);
    // O desafio e o sucesso passaram pelo dono do socket: o cliente não leu nada do socket.
    assert_eq!(relatorio.stun_answers, 2);
    assert_eq!(encaminhados, relatorio.stun_answers);
}

#[tokio::test]
async fn refresh_through_an_inbox_while_other_traffic_flows() {
    let (resultado, relatorio) = with_fake_turn(HONEST, |servidor| async move {
        let socket = client_socket().await;
        let destino = socket.local_addr().unwrap();
        let (caixa, mut outros, encaminhados) = spawn_socket_owner(Arc::clone(&socket), servidor);
        let (mut cliente, _) = TurnClient::allocate_with_inbox(
            Arc::clone(&socket),
            caixa,
            servidor,
            USERNAME,
            PASSWORD,
            DEADLINE,
        )
        .await?;
        let terceiro = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let trafego = async {
            for i in 0..20 {
                terceiro.send_to(&stray(i), destino).await.unwrap();
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        let (renovado, ()) = tokio::join!(cliente.refresh(), trafego);
        let mut recebidos = Vec::new();
        for _ in 0..20 {
            recebidos.push(next_other(&mut outros).await);
        }
        let origem_terceiro = terceiro.local_addr().unwrap();
        let encaminhados = encaminhados.load(Ordering::SeqCst);
        Ok::<_, TurnError>((renovado?, recebidos, origem_terceiro, encaminhados))
    })
    .await;
    let (renovado, recebidos, origem_terceiro, encaminhados) = resultado.unwrap();
    assert_eq!(renovado, Duration::from_secs(600));
    let esperados: Vec<_> = (0..20).map(|i| (origem_terceiro, stray(i))).collect();
    assert_eq!(recebidos, esperados);
    assert_eq!(relatorio.allocations, 1);
    assert_eq!(relatorio.refreshes, 1);
    // Desafio, alocação e Refresh passaram pelo dono do socket: o cliente não leu o socket.
    assert_eq!(relatorio.stun_answers, 3);
    assert_eq!(encaminhados, relatorio.stun_answers);
}
