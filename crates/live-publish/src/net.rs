//! Auxiliares de soquete UDP: o IP local de saída e o par de portas de RTP.
//!
//! `UdpSocket::connect` em UDP não envia nenhum pacote, só fixa o destino e deixa o sistema
//! escolher a interface de saída (<https://doc.rust-lang.org/std/net/struct.UdpSocket.html#method.connect>).
//! É assim que `local_ip_for` descobre o IP local sem tocar na rede.
//!
//! O codificador (FFmpeg) manda o RTCP para a porta de RTP mais 1 quando `rtcpport` não é dado
//! (<https://ffmpeg.org/ffmpeg-protocols.html#rtp>). Por isso `bind_rtp_pair` segura também a
//! porta vizinha: nada mais na máquina a ocupa e o RTCP não gera erros de "porta inalcançável".

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};

use crate::PublishError;

/// Tentativas de achar uma porta cuja vizinha (porta + 1) também esteja livre. No Windows as
/// portas efêmeras saem em sequência, então threads concorrentes tomam a vizinha umas das outras.
const PAIR_ATTEMPTS: usize = 64;

/// IP da interface por onde se chega a `server_ip`. Não envia nenhum pacote.
pub(crate) fn local_ip_for(server_ip: IpAddr) -> Result<IpAddr, PublishError> {
    let any: IpAddr = match server_ip {
        IpAddr::V4(_) => Ipv4Addr::UNSPECIFIED.into(),
        IpAddr::V6(_) => Ipv6Addr::UNSPECIFIED.into(),
    };
    let socket = UdpSocket::bind(SocketAddr::new(any, 0)).map_err(|_| PublishError::NoRoute)?;
    socket
        .connect((server_ip, 9))
        .map_err(|_| PublishError::NoRoute)?;
    let local = socket.local_addr().map_err(|_| PublishError::NoRoute)?;
    Ok(local.ip())
}

/// Uma porta de RTP em 127.0.0.1 e a vizinha (porta + 1), as duas seguras.
pub(crate) fn bind_rtp_pair() -> Result<(UdpSocket, UdpSocket), PublishError> {
    for _ in 0..PAIR_ATTEMPTS {
        let rtp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
            .map_err(|e| PublishError::Socket(e.kind()))?;
        let port = rtp
            .local_addr()
            .map_err(|e| PublishError::Socket(e.kind()))?
            .port();
        let Some(next) = port.checked_add(1) else {
            continue;
        };
        if let Ok(rtcp) = UdpSocket::bind((Ipv4Addr::LOCALHOST, next)) {
            return Ok((rtp, rtcp));
        }
    }
    Err(PublishError::LocalPorts)
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;
    use std::net::{IpAddr, Ipv4Addr, UdpSocket};

    use super::{bind_rtp_pair, local_ip_for};

    #[test]
    fn local_ip_for_loopback_is_loopback() {
        let ip = local_ip_for(IpAddr::V4(Ipv4Addr::LOCALHOST)).unwrap();
        assert_eq!(ip, IpAddr::V4(Ipv4Addr::LOCALHOST));
    }

    #[test]
    fn rtp_pair_holds_the_next_port() {
        let (rtp, rtcp) = bind_rtp_pair().unwrap();
        let rtp_addr = rtp.local_addr().unwrap();
        let rtcp_addr = rtcp.local_addr().unwrap();
        assert_eq!(rtp_addr.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert_eq!(rtcp_addr.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert_eq!(rtcp_addr.port(), rtp_addr.port() + 1);

        let again = UdpSocket::bind((Ipv4Addr::LOCALHOST, rtp_addr.port() + 1));
        assert_eq!(again.unwrap_err().kind(), ErrorKind::AddrInUse);

        let other = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        assert!(other.send_to(b"rtcp", rtcp_addr).is_ok());
    }
}
