//! Partida em rede (rollback netplay) do lado do processo pai: recebe os
//! quadros `netplay_*` do Alvanista e orquestra o emulador filho. Esqueleto;
//! as próximas tarefas preenchem o estado e o tratamento dos quadros.

use crate::realtime::PartnerSseFrame;

/// Estado da partida em rede, registrado no `AppHandle`.
#[derive(Default)]
pub struct NetplayState {}

impl NetplayState {
    /// Recebe um quadro `netplay_*` do fluxo SSE. Só registra o tipo; nunca o
    /// corpo do quadro.
    pub(crate) async fn on_frame(&self, _app: &tauri::AppHandle, frame: &PartnerSseFrame) {
        log::debug!("netplay: quadro {}", frame.event_type);
    }
}
