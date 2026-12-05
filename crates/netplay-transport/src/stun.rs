//! STUN (RFC 5389/8489), só o método Binding: monta o pedido e lê o endereço mapeado da resposta.
//!
//! Serve para o jogador descobrir o endereço público (reflexivo) do próprio socket UDP.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

use tokio::net::UdpSocket;
use tokio::time::{timeout, Instant};

/// Cookie mágico fixo do STUN (RFC 5389 seção 6).
pub const MAGIC_COOKIE: u32 = 0x2112_A442;

/// Identificador de transação de 96 bits que casa pedido e resposta.
pub type TransactionId = [u8; 12];

const HEADER_LEN: usize = 20;
const BINDING_REQUEST: u16 = 0x0001;
const ATTR_MAPPED_ADDRESS: u16 = 0x0001;
const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;
const FAMILY_IPV4: u8 = 0x01;
const FAMILY_IPV6: u8 = 0x02;
/// RTO inicial da RFC 5389: intervalo entre reenvios do pedido.
const RETRANSMIT: Duration = Duration::from_millis(500);

/// Falhas do STUN.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum StunError {
    #[error("resposta curta ou sem cookie")]
    Malformed,
    #[error("transaction id não bate")]
    WrongTransaction,
    #[error("sem endereço mapeado")]
    NoMappedAddress,
    #[error("tempo esgotado")]
    Timeout,
    #[error("io: {0}")]
    Io(String),
}

/// Monta um Binding Request sem atributos: cabeçalho de 20 bytes.
pub fn binding_request(txid: TransactionId) -> [u8; 20] {
    let mut pedido = [0u8; HEADER_LEN];
    pedido[0..2].copy_from_slice(&BINDING_REQUEST.to_be_bytes());
    // Tamanho da mensagem (bytes 2..4) fica em zero: não há atributos.
    pedido[4..8].copy_from_slice(&MAGIC_COOKIE.to_be_bytes());
    pedido[8..20].copy_from_slice(&txid);
    pedido
}

/// Lê o endereço mapeado de uma resposta: `XOR-MAPPED-ADDRESS`, ou `MAPPED-ADDRESS` como reserva.
///
/// Os atributos são percorridos com preenchimento de 4 bytes e os desconhecidos são ignorados.
pub fn parse_mapped_address(response: &[u8], txid: TransactionId) -> Result<SocketAddr, StunError> {
    if response.len() < HEADER_LEN || response[4..8] != MAGIC_COOKIE.to_be_bytes() {
        return Err(StunError::Malformed);
    }
    if response[8..HEADER_LEN] != txid {
        return Err(StunError::WrongTransaction);
    }
    let declarado = usize::from(u16::from_be_bytes([response[2], response[3]]));
    let fim = HEADER_LEN.saturating_add(declarado);
    if fim > response.len() {
        return Err(StunError::Malformed);
    }
    let corpo = &response[HEADER_LEN..fim];

    let mut xor = None;
    let mut simples = None;
    let mut pos = 0usize;
    while pos + 4 <= corpo.len() {
        let tipo = u16::from_be_bytes([corpo[pos], corpo[pos + 1]]);
        let tamanho = usize::from(u16::from_be_bytes([corpo[pos + 2], corpo[pos + 3]]));
        let inicio = pos + 4;
        let fim_valor = inicio + tamanho;
        if fim_valor > corpo.len() {
            return Err(StunError::Malformed);
        }
        let valor = &corpo[inicio..fim_valor];
        match tipo {
            ATTR_XOR_MAPPED_ADDRESS => xor = xor.or(decode_address(valor, Some(txid))),
            ATTR_MAPPED_ADDRESS => simples = simples.or(decode_address(valor, None)),
            _ => {}
        }
        // Cada atributo é preenchido até múltiplo de 4 bytes.
        pos = fim_valor + (4 - tamanho % 4) % 4;
    }
    xor.or(simples).ok_or(StunError::NoMappedAddress)
}

/// Decodifica família, porta e endereço; com `txid` desfaz o XOR do cookie (e do txid em IPv6).
fn decode_address(valor: &[u8], txid: Option<TransactionId>) -> Option<SocketAddr> {
    if valor.len() < 4 {
        return None;
    }
    let cookie = MAGIC_COOKIE.to_be_bytes();
    let mut porta = u16::from_be_bytes([valor[2], valor[3]]);
    if txid.is_some() {
        porta ^= u16::from_be_bytes([cookie[0], cookie[1]]);
    }
    let ip = match valor[1] {
        FAMILY_IPV4 if valor.len() >= 8 => {
            let mut octetos = [valor[4], valor[5], valor[6], valor[7]];
            if txid.is_some() {
                for (o, c) in octetos.iter_mut().zip(cookie) {
                    *o ^= c;
                }
            }
            IpAddr::V4(Ipv4Addr::from(octetos))
        }
        FAMILY_IPV6 if valor.len() >= 20 => {
            let mut octetos = [0u8; 16];
            octetos.copy_from_slice(&valor[4..20]);
            if let Some(txid) = txid {
                let mascara = cookie.iter().chain(txid.iter());
                for (o, m) in octetos.iter_mut().zip(mascara) {
                    *o ^= m;
                }
            }
            IpAddr::V6(Ipv6Addr::from(octetos))
        }
        _ => return None,
    };
    Some(SocketAddr::new(ip, porta))
}

/// Pergunta a `server` qual é o endereço público de `socket`.
///
/// Reenvia o pedido a cada 500 ms até o `timeout`; respostas de outra origem, malformadas ou de
/// outra transação são ignoradas e a espera continua.
pub async fn reflexive_address(
    socket: &UdpSocket,
    server: SocketAddr,
    timeout_total: Duration,
) -> Result<SocketAddr, StunError> {
    let txid = new_transaction_id();
    let pedido = binding_request(txid);
    let limite = Instant::now() + timeout_total;
    let mut buf = [0u8; 1500];

    loop {
        socket
            .send_to(&pedido, server)
            .await
            .map_err(|e| StunError::Io(e.to_string()))?;
        let rodada = (Instant::now() + RETRANSMIT).min(limite);
        loop {
            let restante = rodada.saturating_duration_since(Instant::now());
            match timeout(restante, socket.recv_from(&mut buf)).await {
                Err(_) => break,
                Ok(Err(e)) => return Err(StunError::Io(e.to_string())),
                Ok(Ok((n, origem))) => {
                    if origem != server {
                        continue;
                    }
                    match parse_mapped_address(&buf[..n], txid) {
                        Ok(endereco) => return Ok(endereco),
                        Err(StunError::NoMappedAddress) => return Err(StunError::NoMappedAddress),
                        Err(_) => continue,
                    }
                }
            }
        }
        if Instant::now() >= limite {
            return Err(StunError::Timeout);
        }
    }
}

/// Transaction id imprevisível, tirado do estado aleatório por processo da biblioteca padrão.
fn new_transaction_id() -> TransactionId {
    use std::hash::{BuildHasher, Hasher, RandomState};

    let mut txid = [0u8; 12];
    for pedaco in txid.chunks_mut(8) {
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u8(0);
        let bytes = hasher.finish().to_be_bytes();
        pedaco.copy_from_slice(&bytes[..pedaco.len()]);
    }
    txid
}
