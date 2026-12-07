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

/// Versao instalada do core `core_id` (`retro_system_info.library_version`),
/// pela mesma varredura de `cores_dir` que a tela de cores usa. `None` quando o
/// core nao esta instalado ou nao declara versao.
// Consumido pela orquestracao da partida online (tarefa 5); ate la, sem chamador.
#[allow(dead_code)]
pub(crate) fn installed_core_version(app: &tauri::AppHandle, core_id: &str) -> Option<String> {
    use tauri::Manager as _;
    let state = app.state::<crate::commands::AppState>();
    emu_session::discover_cores(&state.cores_dir)
        .into_iter()
        .find(|c| c.core_id == core_id)
        .map(|c| c.library_version)
        .filter(|v| !v.trim().is_empty())
}
