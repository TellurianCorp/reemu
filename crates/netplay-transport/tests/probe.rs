//! Candidatos e sonda: o parse dos candidatos do outro jogador, os candidatos locais, o
//! levantamento contra os servidores STUN e TURN falsos de `common` e a sonda entre dois sockets
//! no loopback, com o caminho direto vivo e com ele morto.

pub mod common;

use std::net::{Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::fake_stun::{
    answer_bindings_with_the_origin, answer_with_the_origin, with_fake_server,
};
use common::fake_turn::{
    spawn_socket_owner, with_fake_turn, GRANTED_LIFETIME, HONEST, PASSWORD, USERNAME,
};
use core_ipc::RelayCredentials;
use netplay_transport::candidates::{
    gather, local_addresses, parse_candidates, Candidate, CandidateKind, Gathered, Relay,
    MAX_CANDIDATES,
};
use netplay_transport::probe::{
    probe, Selected, BETTER_CLASS_WAIT, PROBE_BYTES, PROBE_GRACE, PROBE_WINDOW,
};
use netplay_transport::turn::TurnClient;
use tokio::net::UdpSocket;

/// O nonce da sessão nos testes; na partida é o SHA-256 do `session_id` truncado.
const NONCE: [u8; PROBE_BYTES] = *b"nonce-da-sessao!";
const BUDGET: Duration = Duration::from_secs(2);
const DEADLINE: Duration = Duration::from_secs(2);

fn candidate(kind: CandidateKind, addr: &str) -> Candidate {
    Candidate {
        kind,
        addr: addr.parse().unwrap(),
    }
}

fn credentials(urls: Vec<String>) -> RelayCredentials {
    RelayCredentials {
        urls,
        username: USERNAME.to_owned(),
        credential: PASSWORD.to_owned(),
    }
}

/// Um endereço do loopback onde ninguém escuta: o socket que o reservou já foi fechado.
fn dead_port() -> SocketAddr {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
}

/// Um lado da sonda: socket no loopback, o candidato direto dele e o relay alocado no servidor
/// TURN falso pelo levantamento só de relay.
struct Side {
    socket: Arc<UdpSocket>,
    direct: Candidate,
    relayed: Candidate,
    relay: Relay,
}

async fn side(servidor: SocketAddr) -> Side {
    let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let direct = Candidate {
        kind: CandidateKind::Direct4,
        addr: socket.local_addr().unwrap(),
    };
    let urls = vec![format!("turn:{servidor}?transport=udp")];
    let Gathered { candidates, relay } = gather(
        Arc::clone(&socket),
        &[],
        Some(&credentials(urls)),
        true,
        BUDGET,
    )
    .await;
    let relay = relay.expect("o servidor TURN falso não alocou");
    let relayed = Candidate {
        kind: CandidateKind::Relay,
        addr: relay.relayed,
    };
    assert_eq!(candidates, vec![relayed]);
    Side {
        socket,
        direct,
        relayed,
        relay,
    }
}

#[tokio::test]
async fn peer_candidates_are_capped_and_filtered() {
    let mut raw: Vec<String> = [
        "d4:192.0.2.1:5000",
        "",
        "lixo",
        "d4:",
        "d4:192.0.2.1",
        "192.0.2.1:5000",
        "d5:192.0.2.1:5000",
        "D4:192.0.2.1:5000",
        "d4:224.0.0.1:5000",
        "d6:[ff02::1]:5000",
        "d4:[::ffff:224.0.0.1]:5000",
        "d4:255.255.255.255:5000",
        "d4:0.0.0.0:5000",
        "d6:[::]:5000",
        "relay:[::ffff:0.0.0.0]:5000",
        "d4:192.0.2.2:0",
        "d4:[2001:db8::1]:5000",
        "d6:192.0.2.3:5000",
        "d6:[::ffff:192.0.2.4]:5000",
        // Loopback fica: o teste de dois filhos no mesmo PC (Tarefa 12) se encontra por ele.
        "d4:127.0.0.1:5001",
        "relay:[::ffff:198.51.100.7]:3478",
        "d6:[2001:db8::2]:5002",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    // 10.000 candidatos válidos no meio de lixo e de multicast: sobram só os primeiros.
    for i in 0..10_000u32 {
        raw.push(format!("d4:203.0.113.{}:{}", i % 250 + 1, 10_000 + i));
        raw.push(format!("lixo-{i}"));
        raw.push("d4:239.1.2.3:4000".to_owned());
    }

    let lidos = parse_candidates(&raw);
    assert_eq!(lidos.len(), MAX_CANDIDATES);
    let mut esperados = vec![
        candidate(CandidateKind::Direct4, "192.0.2.1:5000"),
        candidate(CandidateKind::Direct4, "127.0.0.1:5001"),
        candidate(CandidateKind::Relay, "198.51.100.7:3478"),
        candidate(CandidateKind::Direct6, "[2001:db8::2]:5002"),
    ];
    for i in 0..(MAX_CANDIDATES - esperados.len()) {
        let addr = format!("203.0.113.{}:{}", i % 250 + 1, 10_000 + i);
        esperados.push(candidate(CandidateKind::Direct4, &addr));
    }
    assert_eq!(lidos, esperados);

    // A sonda nunca manda para multicast, broadcast, endereço não especificado nem porta 0, nem
    // quando os candidatos vêm montados à mão, sem passar pelo parse: sem alvo nenhum, ela desiste
    // na hora em vez de esperar a janela.
    let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let local = [Candidate {
        kind: CandidateKind::Direct4,
        addr: socket.local_addr().unwrap(),
    }];
    let hostis = [
        candidate(CandidateKind::Direct4, "224.0.0.1:5000"),
        candidate(CandidateKind::Direct4, "255.255.255.255:5000"),
        candidate(CandidateKind::Direct4, "0.0.0.0:5000"),
        candidate(CandidateKind::Direct4, "192.0.2.9:0"),
    ];
    let inicio = Instant::now();
    assert_eq!(probe(socket, NONCE, &local, &hostis, None).await, None);
    assert!(inicio.elapsed() < Duration::from_secs(1));
}

#[test]
fn candidate_strings_round_trip() {
    let casos = [
        (
            candidate(CandidateKind::Direct6, "[2001:db8::1]:4000"),
            "d6:[2001:db8::1]:4000",
        ),
        (
            candidate(CandidateKind::Direct4, "192.0.2.1:5000"),
            "d4:192.0.2.1:5000",
        ),
        (
            candidate(CandidateKind::Relay, "198.51.100.2:3478"),
            "relay:198.51.100.2:3478",
        ),
        (
            candidate(CandidateKind::Relay, "[2001:db8::2]:3478"),
            "relay:[2001:db8::2]:3478",
        ),
    ];
    for (candidato, texto) in casos {
        assert_eq!(candidato.to_string(), texto);
        assert_eq!(Candidate::parse(texto), Some(candidato));
        assert_eq!(texto.parse::<Candidate>(), Ok(candidato));
        assert_eq!(Candidate::parse(&candidato.to_string()), Some(candidato));
    }

    // Um IPv4 escrito como IPv6 vira o IPv4 que é; o prefixo tem de bater com a família do
    // endereço canônico.
    assert_eq!(
        Candidate::parse("d4:[::ffff:192.0.2.9]:7"),
        Some(candidate(CandidateKind::Direct4, "192.0.2.9:7"))
    );
    assert_eq!(
        Candidate::parse("relay:[::ffff:192.0.2.9]:7"),
        Some(candidate(CandidateKind::Relay, "192.0.2.9:7"))
    );
    for invalido in [
        "d6:[::ffff:192.0.2.9]:7",
        "d6:192.0.2.9:7",
        "d4:[2001:db8::1]:7",
        "relay:192.0.2.9",
        "turn:192.0.2.9:7",
        "relay",
    ] {
        assert_eq!(Candidate::parse(invalido), None, "{invalido}");
        assert!(invalido.parse::<Candidate>().is_err(), "{invalido}");
    }
}

#[test]
fn local_addresses_never_include_loopback_or_unspecified() {
    let locais = local_addresses(4242);
    // Uma máquina sem IPv6, ou sem rota nenhuma, devolve menos: só se afirma sobre o que veio.
    let classes: Vec<CandidateKind> = locais.iter().map(|c| c.kind).collect();
    assert!(
        matches!(
            classes[..],
            [] | [CandidateKind::Direct6]
                | [CandidateKind::Direct4]
                | [CandidateKind::Direct6, CandidateKind::Direct4]
        ),
        "{locais:?}"
    );
    for candidato in &locais {
        let ip = candidato.addr.ip();
        assert_eq!(candidato.addr.port(), 4242);
        assert!(!ip.is_loopback(), "{candidato}");
        assert!(!ip.is_unspecified(), "{candidato}");
        assert!(!ip.is_multicast(), "{candidato}");
        assert_eq!(ip, ip.to_canonical(), "{candidato}");
        match candidato.kind {
            CandidateKind::Direct6 => assert!(ip.is_ipv6(), "{candidato}"),
            CandidateKind::Direct4 => assert!(ip.is_ipv4(), "{candidato}"),
            CandidateKind::Relay => panic!("candidato local de relay: {candidato}"),
        }
    }
    // Porta 0 nunca vira candidato.
    assert_eq!(local_addresses(0), Vec::new());
}

#[tokio::test]
async fn probe_picks_the_best_class_that_answers() {
    // Direto vivo: os dois lados escolhem o IPv4 direto, mesmo com o relay também respondendo.
    let (escolhas, _) = with_fake_turn(HONEST, |servidor| async move {
        let mut a = side(servidor).await;
        let mut b = side(servidor).await;
        let local_a = [a.direct, a.relayed];
        let local_b = [b.direct, b.relayed];
        let (por_a, por_b) = tokio::join!(
            probe(
                Arc::clone(&a.socket),
                NONCE,
                &local_a,
                &local_b,
                Some(&mut a.relay)
            ),
            probe(
                Arc::clone(&b.socket),
                NONCE,
                &local_b,
                &local_a,
                Some(&mut b.relay)
            ),
        );
        (por_a, por_b, a.direct, b.direct)
    })
    .await;
    let (por_a, por_b, direto_a, direto_b) = escolhas;
    let por_a = por_a.expect("A não escolheu caminho");
    let por_b = por_b.expect("B não escolheu caminho");
    assert_eq!((por_a.local, por_a.remote), (direto_a, direto_b));
    assert_eq!((por_b.local, por_b.remote), (direto_b, direto_a));
    assert!(por_a.rtt < Duration::from_millis(500), "{por_a:?}");
    assert!(por_b.rtt < Duration::from_millis(500), "{por_b:?}");

    // Direto morto (o candidato direto de cada lado aponta para uma porta sem ninguém): os dois
    // escolhem o relay, com a sonda indo e voltando dentro de ChannelData.
    let (escolhas, relatorio) = with_fake_turn(HONEST, |servidor| async move {
        let mut a = side(servidor).await;
        let mut b = side(servidor).await;
        let local_a = [a.direct, a.relayed];
        let local_b = [b.direct, b.relayed];
        let remoto_a = [
            Candidate {
                kind: CandidateKind::Direct4,
                addr: dead_port(),
            },
            b.relayed,
        ];
        let remoto_b = [
            Candidate {
                kind: CandidateKind::Direct4,
                addr: dead_port(),
            },
            a.relayed,
        ];
        let (por_a, por_b) = tokio::join!(
            probe(
                Arc::clone(&a.socket),
                NONCE,
                &local_a,
                &remoto_a,
                Some(&mut a.relay)
            ),
            probe(
                Arc::clone(&b.socket),
                NONCE,
                &local_b,
                &remoto_b,
                Some(&mut b.relay)
            ),
        );
        (por_a, por_b, a.relayed, b.relayed)
    })
    .await;
    let (por_a, por_b, relay_a, relay_b) = escolhas;
    let por_a: Selected = por_a.expect("A não escolheu caminho");
    let por_b: Selected = por_b.expect("B não escolheu caminho");
    assert_eq!((por_a.local, por_a.remote), (relay_a, relay_b));
    assert_eq!((por_b.local, por_b.remote), (relay_b, relay_a));
    assert!(por_a.rtt < Duration::from_millis(500), "{por_a:?}");
    assert!(por_b.rtt < Duration::from_millis(500), "{por_b:?}");
    // Cada lado ligou o canal ao relay do outro, e as sondas passaram pelos sockets de relay.
    assert_eq!(relatorio.channels.len(), 2, "{relatorio:?}");
    assert!(relatorio.channels.contains(&(0x4000, relay_a.addr)));
    assert!(relatorio.channels.contains(&(0x4000, relay_b.addr)));
    assert!(relatorio.relayed_out >= 2, "{relatorio:?}");
    assert!(relatorio.relayed_in >= 2, "{relatorio:?}");
}

/// O que o outro lado feito à mão viu enquanto a sonda de A rodava.
struct ManualRun {
    escolhido: Option<Selected>,
    decorrido: Duration,
    respondida_na_carencia: bool,
    direto_b: Candidate,
    relay_b: Candidate,
}

/// A sonda de A contra um B feito à mão no mesmo servidor TURN falso: B responde na hora as sondas
/// que chegam pelo relay e com `atraso` as que chegam direto, e manda a A uma sonda direta própria
/// em `sonda_de_b`, contado do início.
async fn against_a_manual_peer(
    servidor: SocketAddr,
    atraso: Duration,
    sonda_de_b: Duration,
) -> ManualRun {
    let mut a = side(servidor).await;
    let socket_b = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let (caixa, mut outros, _) = spawn_socket_owner(Arc::clone(&socket_b), servidor);
    let (mut cliente_b, alocacao_b) = TurnClient::allocate_with_inbox(
        Arc::clone(&socket_b),
        caixa,
        servidor,
        USERNAME,
        PASSWORD,
        DEADLINE,
    )
    .await
    .unwrap();
    cliente_b.channel_bind(a.relayed.addr).await.unwrap();
    let direto_b = Candidate {
        kind: CandidateKind::Direct4,
        addr: socket_b.local_addr().unwrap(),
    };
    let relay_b = Candidate {
        kind: CandidateKind::Relay,
        addr: alocacao_b.relayed,
    };
    let local_a = [a.direct, a.relayed];
    let remoto_a = [direto_b, relay_b];
    let direto_a = a.direct.addr;
    let mut resposta = NONCE;
    resposta[0] ^= 0xff;

    let inicio = Instant::now();
    let enviar = Arc::clone(&socket_b);
    tokio::spawn(async move {
        tokio::time::sleep_until((inicio + sonda_de_b).into()).await;
        enviar.send_to(&NONCE, direto_a).await.unwrap();
    });
    let mut respondida_na_carencia = false;
    let responder = async {
        let mut quadro = Vec::new();
        while let Some((origem, dados)) = outros.recv().await {
            if origem == servidor {
                let (_, carga) = TurnClient::unframe_channel_data(&dados).unwrap();
                if carga == NONCE {
                    cliente_b.frame_channel_data(&resposta, &mut quadro);
                    socket_b.send_to(&quadro, servidor).await.unwrap();
                }
            } else if origem == direto_a && dados == NONCE {
                let enviar = Arc::clone(&socket_b);
                tokio::spawn(async move {
                    tokio::time::sleep(atraso).await;
                    let _ = enviar.send_to(&resposta, origem).await;
                });
            } else if origem == direto_a && dados == resposta {
                respondida_na_carencia = true;
            }
        }
    };
    let escolhido = tokio::select! {
        escolhido = probe(
            Arc::clone(&a.socket),
            NONCE,
            &local_a,
            &remoto_a,
            Some(&mut a.relay),
        ) => escolhido,
        () = responder => panic!("o dono do socket de B parou"),
    };
    let decorrido = inicio.elapsed();
    // A resposta de A à sonda de B, se veio, já está na fila do dono do socket.
    while let Ok(Some((origem, dados))) =
        tokio::time::timeout(Duration::from_millis(50), outros.recv()).await
    {
        respondida_na_carencia |= origem == direto_a && dados == resposta;
    }
    ManualRun {
        escolhido,
        decorrido,
        respondida_na_carencia,
        direto_b,
        relay_b,
    }
}

#[tokio::test]
async fn probe_waits_for_a_better_class_and_answers_through_the_grace() {
    // O relay responde em milissegundos e o direto 100 ms depois: dentro dos 300 ms de espera, o
    // direto ganha, e A ainda responde a sonda que B manda 250 ms depois da escolha.
    let (corrida, _) = with_fake_turn(HONEST, |servidor| {
        against_a_manual_peer(
            servidor,
            Duration::from_millis(100),
            Duration::from_millis(350),
        )
    })
    .await;
    let escolhido = corrida.escolhido.expect("A não escolheu caminho");
    assert_eq!(escolhido.remote, corrida.direto_b);
    assert!(
        corrida.respondida_na_carencia,
        "A parou de responder antes do fim da carência"
    );
    assert!(
        corrida.decorrido >= Duration::from_millis(100) + PROBE_GRACE,
        "{:?}",
        corrida.decorrido
    );
    assert!(
        corrida.decorrido < Duration::from_millis(1500),
        "{:?}",
        corrida.decorrido
    );

    // O direto responde 700 ms depois: a espera de 300 ms fecha com o relay, e a resposta direta
    // que chega na carência não muda a escolha.
    let (corrida, _) = with_fake_turn(HONEST, |servidor| {
        against_a_manual_peer(
            servidor,
            Duration::from_millis(700),
            Duration::from_millis(550),
        )
    })
    .await;
    let escolhido = corrida.escolhido.expect("A não escolheu caminho");
    assert_eq!(escolhido.remote, corrida.relay_b);
    assert!(
        corrida.respondida_na_carencia,
        "A parou de responder antes do fim da carência"
    );
    assert!(
        corrida.decorrido >= BETTER_CLASS_WAIT + PROBE_GRACE,
        "{:?}",
        corrida.decorrido
    );
    assert!(
        corrida.decorrido < Duration::from_millis(1500),
        "{:?}",
        corrida.decorrido
    );
}

#[tokio::test]
async fn probe_gives_up_after_the_window() {
    let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    // Um socket aberto que nunca responde: nem resposta, nem ICMP de porta fechada.
    let mudo = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let local = [Candidate {
        kind: CandidateKind::Direct4,
        addr: socket.local_addr().unwrap(),
    }];
    let remoto = [Candidate {
        kind: CandidateKind::Direct4,
        addr: mudo.local_addr().unwrap(),
    }];
    let inicio = Instant::now();
    let escolhido = probe(socket, NONCE, &local, &remoto, None).await;
    let decorrido = inicio.elapsed();
    assert_eq!(escolhido, None);
    assert!(decorrido >= PROBE_WINDOW, "{decorrido:?}");
    assert!(decorrido < Duration::from_secs(4), "{decorrido:?}");

    // As sondas que chegaram são os 16 bytes do nonce, uma rodada a cada 200 ms.
    let mut sondas = 0;
    let mut buf = [0u8; 64];
    while let Ok(Ok((n, _))) =
        tokio::time::timeout(Duration::from_millis(100), mudo.recv_from(&mut buf)).await
    {
        assert_eq!(&buf[..n], &NONCE[..]);
        sondas += 1;
    }
    assert!((10..=16).contains(&sondas), "{sondas} sondas");
}

#[tokio::test]
async fn gather_without_relay_credentials_has_no_relay_candidate() {
    let (levantado, decorrido, proprio) = with_fake_server(
        |servidor| answer_bindings_with_the_origin(servidor, 2),
        |stun| async move {
            let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
            let proprio = socket.local_addr().unwrap();
            // O mesmo servidor duas vezes: as duas respostas chegam da mesma origem e o leitor
            // clona cada uma para as duas caixas; sem o clone, um dos Binding esperaria o
            // orçamento inteiro. Um nome sem porta não resolve e é pulado.
            let servidores = [stun.to_string(), stun.to_string(), "sem-porta".to_owned()];
            let inicio = Instant::now();
            let levantado = gather(socket, &servidores, None, false, BUDGET).await;
            (levantado, inicio.elapsed(), proprio)
        },
    )
    .await;
    assert!(levantado.relay.is_none());
    let candidatos = levantado.candidates;
    assert!(
        candidatos.iter().all(|c| c.kind != CandidateKind::Relay),
        "{candidatos:?}"
    );
    // O socket é IPv4: nenhum candidato IPv6, e todos na porta do socket.
    assert!(
        candidatos.iter().all(|c| c.kind == CandidateKind::Direct4),
        "{candidatos:?}"
    );
    assert!(
        candidatos.iter().all(|c| c.addr.port() == proprio.port()),
        "{candidatos:?}"
    );
    // O refletido (o servidor falso vê o socket no loopback) aparece uma vez só.
    let refletido = Candidate {
        kind: CandidateKind::Direct4,
        addr: proprio,
    };
    assert_eq!(
        candidatos.iter().filter(|c| **c == refletido).count(),
        1,
        "{candidatos:?}"
    );
    assert!(decorrido < Duration::from_secs(1), "{decorrido:?}");
}

#[tokio::test]
async fn gather_relay_only_publishes_only_the_relay() {
    let (resultado, relatorio) = with_fake_turn(HONEST, |servidor| async move {
        let socket = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
        let proprio = socket.local_addr().unwrap();
        // Um STUN que não pode ser consultado e um TURN mudo antes do falso: TLS e TCP são
        // pulados, o mudo gasta a fatia dele do orçamento e o falso aloca.
        let stun = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mudo = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let urls = vec![
            "turns:127.0.0.1:5349?transport=tcp".to_owned(),
            format!("turn:{servidor}?transport=tcp"),
            format!("turn:{}?transport=udp", mudo.local_addr().unwrap()),
            format!("turn:{servidor}?transport=udp"),
        ];
        let servidores = [stun.local_addr().unwrap().to_string()];
        let levantado = gather(
            Arc::clone(&socket),
            &servidores,
            Some(&credentials(urls)),
            true,
            BUDGET,
        )
        .await;

        // O leitor do levantamento já saiu: o datagrama de um terceiro chega ao teste.
        let terceiro = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        terceiro.send_to(b"depois", proprio).await.unwrap();
        let mut buf = [0u8; 64];
        let (n, origem) = tokio::time::timeout(DEADLINE, socket.recv_from(&mut buf))
            .await
            .expect("o datagrama do terceiro não chegou ao socket")
            .unwrap();
        let depois = (origem, buf[..n].to_vec());
        let quieto =
            tokio::time::timeout(Duration::from_millis(200), stun.recv_from(&mut buf)).await;
        (
            levantado,
            servidor,
            depois,
            terceiro.local_addr().unwrap(),
            quieto.is_err(),
        )
    })
    .await;
    let (levantado, servidor, depois, terceiro, stun_quieto) = resultado;
    let relay = levantado.relay.expect("o servidor TURN falso não alocou");
    assert_eq!(
        levantado.candidates,
        vec![Candidate {
            kind: CandidateKind::Relay,
            addr: relay.relayed
        }]
    );
    assert!(relay.relayed.ip().is_loopback());
    assert_ne!(relay.relayed, servidor);
    assert_eq!(relay.server, servidor);
    assert_eq!(
        relay.lifetime,
        Duration::from_secs(u64::from(GRANTED_LIFETIME))
    );
    assert_eq!(relatorio.challenges, 1);
    assert_eq!(relatorio.allocations, 1);
    assert!(stun_quieto, "o STUN foi consultado com relay_only");
    assert_eq!(depois, (terceiro, b"depois".to_vec()));
}

/// Socket dual-stack `[::]:0` com `IPV6_V6ONLY` desligado, como o da partida; `None` numa máquina
/// sem IPv6.
fn dual_stack_socket() -> Option<Arc<UdpSocket>> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP)).ok()?;
    socket.set_only_v6(false).ok()?;
    socket
        .bind(&SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0)).into())
        .ok()?;
    socket.set_nonblocking(true).ok()?;
    UdpSocket::from_std(socket.into()).ok().map(Arc::new)
}

#[tokio::test]
async fn dual_stack_socket_reaches_ipv4_servers_and_peers() {
    let Some(socket) = dual_stack_socket() else {
        eprintln!("sem IPv6 nesta máquina: o socket dual-stack não é testado");
        return;
    };
    let porta = socket.local_addr().unwrap().port();
    let proprio = Candidate {
        kind: CandidateKind::Direct4,
        addr: SocketAddr::from(([127, 0, 0, 1], porta)),
    };

    // O pedido ao STUN IPv4 sai pelo endereço mapeado; a resposta chega de `::ffff:127.0.0.1` e
    // o leitor a entrega pela origem canônica. O refletido sai como o IPv4 que é.
    let levantado = with_fake_server(answer_with_the_origin, |stun| {
        let socket = Arc::clone(&socket);
        async move { gather(socket, &[stun.to_string()], None, false, BUDGET).await }
    })
    .await;
    assert!(
        levantado.candidates.contains(&proprio),
        "{:?}",
        levantado.candidates
    );

    // A sonda entre o socket dual-stack e um socket IPv4: cada lado reconhece o outro pela origem
    // canônica e responde pelo endereço que o socket dele alcança.
    let outro = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let do_outro = Candidate {
        kind: CandidateKind::Direct4,
        addr: outro.local_addr().unwrap(),
    };
    let (aqui, la) = ([proprio], [do_outro]);
    let (daqui, de_la) = tokio::join!(
        probe(Arc::clone(&socket), NONCE, &aqui, &la, None),
        probe(Arc::clone(&outro), NONCE, &la, &aqui, None),
    );
    let daqui = daqui.expect("o socket dual-stack não escolheu caminho");
    let de_la = de_la.expect("o socket IPv4 não escolheu caminho");
    assert_eq!((daqui.local, daqui.remote), (proprio, do_outro));
    assert_eq!((de_la.local, de_la.remote), (do_outro, proprio));
}
