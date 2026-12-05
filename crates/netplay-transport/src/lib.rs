//! Transporte de internet do netplay entre duas casas.
//!
//! Este crate reúne o que leva o laço de rollback para fora do loopback: o STUN que descobre o
//! endereço público do socket do jogador, o TURN que dá um relay quando o caminho direto não
//! existe e, nas tarefas seguintes, o certificado por partida, o QUIC e o link.

pub mod stun;
pub mod turn;
