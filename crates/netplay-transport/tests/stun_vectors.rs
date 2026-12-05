//! Testes do STUN contra os vetores da RFC 5769 (seções 2.2 e 2.3) e contra um servidor falso local.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use netplay_transport::stun::{
    binding_request, parse_mapped_address, reflexive_address, StunError, TransactionId,
    MAGIC_COOKIE,
};
use tokio::net::UdpSocket;

const TXID: TransactionId = [
    0xb7, 0xe7, 0xa7, 0x01, 0xbc, 0x34, 0xd6, 0x86, 0xfa, 0x87, 0xdf, 0xae,
];

/// RFC 5769 seção 2.2: resposta IPv4, 192.0.2.1:32853.
const IPV4_RESPONSE: [u8; 80] = [
    0x01, 0x01, 0x00, 0x3c, 0x21, 0x12, 0xa4, 0x42, 0xb7, 0xe7, 0xa7, 0x01, 0xbc, 0x34, 0xd6, 0x86,
    0xfa, 0x87, 0xdf, 0xae, 0x80, 0x22, 0x00, 0x0b, 0x74, 0x65, 0x73, 0x74, 0x20, 0x76, 0x65, 0x63,
    0x74, 0x6f, 0x72, 0x20, 0x00, 0x20, 0x00, 0x08, 0x00, 0x01, 0xa1, 0x47, 0xe1, 0x12, 0xa6, 0x43,
    0x00, 0x08, 0x00, 0x14, 0x2b, 0x91, 0xf5, 0x99, 0xfd, 0x9e, 0x90, 0xc3, 0x8c, 0x74, 0x89, 0xf9,
    0x2a, 0xf9, 0xba, 0x53, 0xf0, 0x6b, 0xe7, 0xd7, 0x80, 0x28, 0x00, 0x04, 0xc0, 0x7d, 0x4c, 0x96,
];

/// RFC 5769 seção 2.3: resposta IPv6, [2001:db8:1234:5678:11:2233:4455:6677]:32853.
const IPV6_RESPONSE: [u8; 92] = [
    0x01, 0x01, 0x00, 0x48, 0x21, 0x12, 0xa4, 0x42, 0xb7, 0xe7, 0xa7, 0x01, 0xbc, 0x34, 0xd6, 0x86,
    0xfa, 0x87, 0xdf, 0xae, 0x80, 0x22, 0x00, 0x0b, 0x74, 0x65, 0x73, 0x74, 0x20, 0x76, 0x65, 0x63,
    0x74, 0x6f, 0x72, 0x20, 0x00, 0x20, 0x00, 0x14, 0x00, 0x02, 0xa1, 0x47, 0x01, 0x13, 0xa9, 0xfa,
    0xa5, 0xd3, 0xf1, 0x79, 0xbc, 0x25, 0xf4, 0xb5, 0xbe, 0xd2, 0xb9, 0xd9, 0x00, 0x08, 0x00, 0x14,
    0xa3, 0x82, 0x95, 0x4e, 0x4b, 0xe6, 0x7b, 0xf1, 0x17, 0x84, 0xc9, 0x7c, 0x82, 0x92, 0xc2, 0x75,
    0xbf, 0xe3, 0xed, 0x41, 0x80, 0x28, 0x00, 0x04, 0xc8, 0xfb, 0x0b, 0x4c,
];

#[test]
fn rfc5769_ipv4_response_parses_to_the_documented_address() {
    let addr = parse_mapped_address(&IPV4_RESPONSE, TXID).unwrap();
    assert_eq!(addr, "192.0.2.1:32853".parse::<SocketAddr>().unwrap());
}

#[test]
fn rfc5769_ipv6_response_parses_to_the_documented_address() {
    let addr = parse_mapped_address(&IPV6_RESPONSE, TXID).unwrap();
    let esperado: SocketAddr = "[2001:db8:1234:5678:11:2233:4455:6677]:32853"
        .parse()
        .unwrap();
    assert_eq!(addr, esperado);
}

#[test]
fn binding_request_has_the_documented_shape() {
    let pedido = binding_request(TXID);
    assert_eq!(pedido.len(), 20);
    assert_eq!(&pedido[0..2], &[0x00, 0x01]);
    assert_eq!(&pedido[2..4], &[0x00, 0x00]);
    assert_eq!(&pedido[4..8], &MAGIC_COOKIE.to_be_bytes());
    assert_eq!(&pedido[8..20], &TXID);
}

#[test]
fn response_with_another_transaction_is_refused() {
    let mut outro = TXID;
    outro[0] ^= 0xff;
    assert_eq!(
        parse_mapped_address(&IPV4_RESPONSE, outro),
        Err(StunError::WrongTransaction)
    );
}

#[test]
fn short_or_cookieless_bytes_are_malformed() {
    assert_eq!(parse_mapped_address(&[], TXID), Err(StunError::Malformed));
    assert_eq!(
        parse_mapped_address(&IPV4_RESPONSE[..19], TXID),
        Err(StunError::Malformed)
    );
    let mut sem_cookie = IPV4_RESPONSE;
    sem_cookie[4] = 0x00;
    assert_eq!(
        parse_mapped_address(&sem_cookie, TXID),
        Err(StunError::Malformed)
    );
}

#[tokio::test]
async fn reflexive_address_reads_the_mapped_address_from_a_local_fake_server() {
    let servidor = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let endereco_servidor = servidor.local_addr().unwrap();
    let tarefa = tokio::spawn(async move {
        let mut buf = [0u8; 64];
        let (n, origem) = servidor.recv_from(&mut buf).await.unwrap();
        assert_eq!(n, 20);
        assert_eq!(&buf[0..2], &[0x00, 0x01]);
        assert_eq!(&buf[4..8], &MAGIC_COOKIE.to_be_bytes());
        let mut resposta = IPV4_RESPONSE;
        resposta[8..20].copy_from_slice(&buf[8..20]);
        servidor.send_to(&resposta, origem).await.unwrap();
    });

    let cliente = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = reflexive_address(&cliente, endereco_servidor, Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(addr, "192.0.2.1:32853".parse::<SocketAddr>().unwrap());
    tarefa.await.unwrap();
}

#[tokio::test]
async fn reflexive_address_times_out_without_an_answer() {
    let mudo = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let cliente = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let inicio = Instant::now();
    let resultado = reflexive_address(
        &cliente,
        mudo.local_addr().unwrap(),
        Duration::from_millis(300),
    )
    .await;
    assert_eq!(resultado, Err(StunError::Timeout));
    assert!(inicio.elapsed() < Duration::from_secs(2));
}
