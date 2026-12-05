//! Transporte de internet do netplay entre duas casas.
//!
//! Este crate reúne o que leva o laço de rollback para fora do loopback: o STUN que descobre o
//! endereço público do socket do jogador, o TURN que dá um relay quando o caminho direto não
//! existe, o certificado por partida e o QUIC pinado na impressão digital dele e, nas tarefas
//! seguintes, o link.

pub mod candidates;
pub mod cert;
pub mod probe;
pub mod quic;
pub mod stun;
pub mod turn;
