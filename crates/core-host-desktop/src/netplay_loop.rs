//! O laço da partida de netplay no filho: o que o laço de `main.rs` chama do
//! `NetplayPrepare` ao fim da partida (preparo, conexão, início, as trancas,
//! o período da partida e o fim). Saiu de `main.rs`.

use crate::netplay::{
    empty_manifest, parse_candidates, FrameOutcome, LinkCut, NetplayConfig, NetplayHost,
};
use crate::{
    forward_core_set_options, send_frame, FrameOut, MatchRequest, OpenGame, PinnedSram, Prepared,
};
use ::netplay::EndReason;
use core_ipc::{Channel, NetplayEvent, ToChild, ToParent};
use core_loader_desktop::{DesktopCore, Pacer, RateMatch, RewindController};
use domain::core_loader::LoadedCore;
use netplay_link::LoopbackLink;
use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

/// Resposta das trancas da partida.
const MATCH_LOCK: &str = "indisponível durante a partida online";

fn send_netplay_event(channel: &Channel, event: NetplayEvent) {
    let _ = channel.send(&ToParent::NetplayEvent(event), &[]);
}

pub(super) fn warn_netplay(channel: &Channel, what: &str) {
    let _ = channel.send(&ToParent::Warn(format!("netplay: {what}")), &[]);
}

/// `NetplayPrepare`. Sem jogo aberto, só o `NeedsLoad`, vazio (o fluxo do
/// convidado sem o jogo é do plano 4). Com jogo, monta a config da partida,
/// abre o socket do link de loopback e manda o endereço dele em
/// `NetplayLocal` (o PR 4 troca o loopback pelo transporte de verdade).
pub(super) fn netplay_prepare(
    channel: &Channel,
    core: Option<&DesktopCore>,
    game: Option<&OpenGame>,
    ask: MatchRequest,
) -> Option<Prepared> {
    let (Some(core), Some(game)) = (core, game) else {
        send_netplay_event(
            channel,
            NetplayEvent::NeedsLoad {
                options: Vec::new(),
                manifest: Box::new(empty_manifest()),
                rom_bytes: None,
            },
        );
        return None;
    };
    let cfg = match_config(core, game, ask);
    match LoopbackLink::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))) {
        Ok((socket, addr)) => {
            let _ = channel.send(
                &ToParent::NetplayLocal {
                    fingerprint: String::new(),
                    candidates: vec![addr.to_string()],
                },
                &[],
            );
            Some(Prepared { socket, cfg })
        }
        Err(e) => {
            send_netplay_event(channel, NetplayEvent::Error(format!("netplay: {e}")));
            None
        }
    }
}

/// A config da partida: o pedido do pai, o jogo aberto e o core como está
/// agora (timing, quirks, opções). As opções são lidas de novo no
/// `NetplayPeer` ([`netplay_connect`]).
fn match_config(core: &DesktopCore, game: &OpenGame, ask: MatchRequest) -> NetplayConfig {
    let timing = core.system_av_info().timing;
    // O manifesto leva o hash da ROM, não o do .zip/.7z que a continha.
    let rom_path = core.extracted_rom_path().map_or_else(
        || game.rom_path.clone(),
        |path| path.to_string_lossy().into_owned(),
    );
    // Versão vazia nos dois lados compara igual; diferente, o motor só avisa.
    let library_version = core_loader_desktop::core_version(&game.cores_dir, &game.core_id)
        .unwrap_or_else(|| {
            log::warn!(
                "netplay: sem a versão do core {}; o Hello vai sem ela",
                game.core_id
            );
            String::new()
        });
    NetplayConfig {
        role: ask.role,
        session_id: ask.session_id,
        system: ask.system,
        buttons: ask.buttons,
        core_id: game.core_id.clone(),
        library_version,
        rom_path,
        system_dir: game.system_dir.clone(),
        fps: timing.fps,
        sample_rate: timing.sample_rate,
        quirks: core_loader_desktop::serialization_quirks(),
        options: core_options_now(),
    }
}

/// As opções do core agora, em ordem de chave.
fn core_options_now() -> Vec<(String, String)> {
    let mut options: Vec<(String, String)> = core_loader_desktop::core_option_values()
        .into_iter()
        .collect();
    options.sort();
    options
}

/// `NetplayPeer`: liga o socket do `NetplayPrepare` ao primeiro candidato que
/// serve e sobe o anfitrião, que já começa o handshake. Sem candidato que
/// sirva, o socket fica à espera de outro `NetplayPeer`.
///
/// As opções do core são lidas de novo aqui, e não só no `NetplayPrepare`: no
/// modo manual os dois passos ficam minutos separados, e o jogador ou o
/// próprio core (`SET_VARIABLE`) podem trocar uma opção nesse meio tempo, que
/// não é tranca (a partida ainda nem existe). O host manda ao convidado as que
/// o core roda quando o handshake começa, e o convidado volta, no fim, às
/// últimas que escolheu. Daqui em diante o `SetCoreOption` é recusado.
///
/// Só para teste, lê aqui `REEMU_NETPLAY_TEST_DROP_AFTER` ([`LinkCut`]).
pub(super) fn netplay_connect(
    channel: &Channel,
    core: Option<&mut DesktopCore>,
    prepared: &mut Option<Prepared>,
    candidates: &[String],
) -> Option<NetplayHost> {
    let Some(peer) = parse_candidates(candidates).into_iter().next() else {
        send_netplay_event(
            channel,
            NetplayEvent::Error("netplay: nenhum candidato do outro jogador serve".into()),
        );
        return None;
    };
    let (Some(core), Some(Prepared { socket, mut cfg })) = (core, prepared.take()) else {
        send_netplay_event(
            channel,
            NetplayEvent::Error("netplay: NetplayPeer sem NetplayPrepare".into()),
        );
        return None;
    };
    cfg.options = core_options_now();
    let cut = LinkCut::from_env().unwrap_or_else(|why| {
        log::warn!("netplay: {why}");
        warn_netplay(channel, &why);
        None
    });
    let switch = cut.as_ref().map(LinkCut::switch);
    let host = socket
        .connect(peer, None, switch)
        .map_err(|e| format!("netplay: {e}"))
        .and_then(|link| NetplayHost::new(cfg, link, cut, core));
    match host {
        Ok(host) => {
            send_netplay_event(channel, NetplayEvent::Connected);
            Some(host)
        }
        Err(e) => {
            send_netplay_event(channel, NetplayEvent::Error(e));
            None
        }
    }
}

/// `NetplayStart`: abre o portão da partida e tira dela o que vinha de antes,
/// que seria diferente nos dois lados: o rewind (desligado e limpo), os cheats
/// (zerados; o `SetCheats` já está trancado desde o `NetplayPeer`) e o input.
/// O motor escreve só os botões das portas 0 e 1 a cada frame; o analógico e
/// as portas 2 e 3 ficariam com o que estava apertado antes.
pub(super) fn netplay_start(
    host: &mut NetplayHost,
    core: Option<&mut DesktopCore>,
    rewind: &mut RewindController,
    input_delay: Option<u8>,
    local_port: u8,
) {
    host.start(input_delay, local_port);
    rewind.configure(false, 0, 0);
    rewind.clear();
    if let Some(core) = core {
        core.set_cheats(&[]);
    }
    core_loader_desktop::retropad().clear();
    core_loader_desktop::analog().clear();
}

/// Mensagens do pai que mudam com a partida ativa (do `NetplayPeer` ao fim).
/// O `Input` vira o input local do motor, sem `apply_input` (o
/// `set_local_input` deixa só os botões verificados do core, R1). O `SetPaused`
/// (pausa do jogador) e o `NetplayPause` (comando de netplay) são a mesma
/// pausa: a do motor, que vale nos dois lados, guardada num `paused` só, que
/// também segue a pausa e a retomada do outro jogador ([`run_netplay_frame`]).
/// Antes do início o motor não pausa, e o [`run_netplay_frame`] a aplica na
/// entrada; o laço a honra depois do fim. O `GetSaveRam` do convidado devolve
/// a SRAM própria (D214), e a guardada de uma partida anterior, se houver
/// ([`PinnedSram`]). As trancas recusam o que mudaria o jogo de um lado só (o
/// `InitAchievements` também: o RA se arma antes ou depois da partida; e o
/// `SetSaveRam`, que nenhum pai manda hoje e não tem resposta), e o
/// `DisplayPeriod` é ignorado (D216). `true` se a mensagem acabou aqui.
pub(super) fn handle_during_match(
    host: &mut NetplayHost,
    core: Option<&DesktopCore>,
    channel: &Channel,
    pinned_sram: &PinnedSram,
    paused: &mut bool,
    msg: &ToChild,
) -> bool {
    let reply = match msg {
        ToChild::Input { ports } => {
            host.set_local_input(ports[0].joypad_mask);
            return true;
        }
        ToChild::SetPaused(on) => {
            host.set_paused(*on);
            *paused = *on;
            ToParent::PausedAck {
                applied: true,
                frames_remaining: 0,
            }
        }
        ToChild::NetplayPause(on) => {
            host.set_paused(*on);
            *paused = *on;
            return true;
        }
        ToChild::GetSaveRam => {
            ToParent::SaveRamResult(pinned_sram.reply(|| core.and_then(|c| host.disk_save_ram(c))))
        }
        ToChild::SaveState => ToParent::SaveStateResult(None),
        ToChild::RestoreState(_) => ToParent::RestoreStateResult(false),
        ToChild::SetCoreOption { .. } => {
            let _ = channel.send(&ToParent::Warn(MATCH_LOCK.into()), &[]);
            ToParent::SetCoreOptionResult(false)
        }
        ToChild::SetCheats(_)
        | ToChild::ConfigureRewind { .. }
        | ToChild::SetRewinding(_)
        | ToChild::ClearRewind
        | ToChild::SetSaveRam(_)
        | ToChild::InitAchievements(_) => ToParent::Warn(MATCH_LOCK.into()),
        ToChild::DisplayPeriod { .. } => return true,
        _ => return false,
    };
    let _ = channel.send(&reply, &[]);
    true
}

/// Um período com a partida ativa, no lugar de [`run_one_frame`]: o motor
/// decide o que o core roda ([`NetplayHost::frame`]); o frame ao vivo vai ao
/// pai como no jogo normal e o `Pacer` anda no período do core, esticado pela
/// deriva (D216). Sem frame ao vivo (handshake, pausa, stall), só espera o
/// período. No fim, o laço volta ao jogo normal.
pub(super) fn run_netplay_frame(
    netplay: &mut Option<NetplayHost>,
    core: &mut DesktopCore,
    out: &mut FrameOut<'_>,
    pacer: &mut Pacer,
    rate: &mut RateMatch,
    paused: &mut bool,
    pinned_sram: &mut PinnedSram,
) {
    let Some(host) = netplay.as_mut() else { return };
    if let Some(t) = core.take_av_update() {
        // O mesmo nos dois lados: o core muda o timing no mesmo frame.
        let fps = t.fps.max(1.0);
        pacer.set_budget(Duration::from_secs_f64(1.0 / fps));
        rate.set_core_budget(pacer.budget());
        *out.sample_rate = (t.sample_rate.round() as u32).max(1);
        log::info!(
            "timing atualizado na partida: fps={fps:.3} sample_rate={} Hz",
            out.sample_rate
        );
    }
    core_loader_desktop::stage::set(core_loader_desktop::stage::Stage::RunFrame);
    let channel = out.channel;
    let mut entered = false;
    let outcome = host.frame(core, &mut |event| {
        match event {
            NetplayEvent::Running { .. } => entered = true,
            // A pausa do motor é uma só para os dois jogadores: quando o outro
            // pausa ou retoma, o `paused` guardado segue, o pai faz o mesmo
            // com a sessão e o áudio ao receber o `PeerPaused`, e o laço sai
            // da partida no estado que o pai viu por último.
            NetplayEvent::PeerPaused(on) => *paused = on,
            _ => {}
        }
        send_netplay_event(channel, event);
    });
    // O motor ignora a pausa antes da partida; a que o pai pediu entre o
    // `Connected` e o início vale aqui, na entrada.
    if entered && *paused {
        host.set_paused(true);
    }
    match outcome {
        FrameOutcome::Live {
            frame,
            audio,
            slowdown,
        } => {
            forward_core_set_options(channel);
            core_loader_desktop::stage::set(core_loader_desktop::stage::Stage::Send);
            if let (Some(frame), Some(ring)) = (frame, out.ring) {
                if let Some(buf) = send_frame(channel, ring, out.frame_slot, frame) {
                    core.recycle_frame_buffer(buf);
                }
            }
            if !audio.is_empty() {
                let _ = channel.send(
                    &ToParent::AudioBatch {
                        samples: audio,
                        sample_rate: *out.sample_rate,
                    },
                    &[],
                );
            }
            pacer.set_period(netplay_period(rate.core_budget(), slowdown));
        }
        FrameOutcome::Stalled => {}
        FrameOutcome::Ended(reason) => {
            return match_ended(netplay, core, channel, pacer, rate, reason, pinned_sram);
        }
    }
    core_loader_desktop::stage::set(core_loader_desktop::stage::Stage::Pace);
    pacer.pace();
}

/// Encerra a partida ativa, se houver, pelo `leave` (`NetplayStop`, `Load`,
/// `Shutdown`): o `Bye` sai e a SRAM do convidado volta ao core antes de o
/// anfitrião cair, e o pai recebe o `Ended`.
pub(super) fn close_match(
    netplay: &mut Option<NetplayHost>,
    core: Option<&mut DesktopCore>,
    channel: &Channel,
    pacer: &mut Pacer,
    rate: &RateMatch,
    pinned_sram: &mut PinnedSram,
) {
    let (Some(host), Some(core)) = (netplay.as_mut(), core) else {
        return;
    };
    let reason = host.close(core, &mut |event| send_netplay_event(channel, event));
    match_ended(netplay, core, channel, pacer, rate, reason, pinned_sram);
}

/// Fim da partida, por qualquer caminho: o pai recebe o `Ended` e só depois o
/// anfitrião cai (o link fecha, com o `Bye` já na fila), deixando com o laço a
/// SRAM própria do convidado que o core recusou de volta ([`PinnedSram`]). O
/// laço volta ao jogo normal: o `Input` volta ao `apply_input`, o `Pacer` ao
/// período do core (o `RateMatch` volta no próximo `DisplayPeriod`) e o
/// relógio de parede do core recomeça, como na volta da pausa.
fn match_ended(
    netplay: &mut Option<NetplayHost>,
    core: &mut DesktopCore,
    channel: &Channel,
    pacer: &mut Pacer,
    rate: &RateMatch,
    reason: EndReason,
    pinned_sram: &mut PinnedSram,
) {
    log::info!("netplay: partida encerrada ({reason:?})");
    send_netplay_event(channel, NetplayEvent::Ended { reason });
    let unrestored = netplay
        .take()
        .and_then(|mut host| host.take_unrestored_sram());
    if unrestored.is_some() {
        log::warn!(
            "netplay: o .srm deste lado fica com a SRAM própria guardada até o próximo Load"
        );
    }
    pinned_sram.pin(unrestored);
    core.reset_frame_time();
    pacer.set_period(rate.core_budget());
}

/// Maior fração que o controle de deriva do motor pede (`netplay::drift`).
const MAX_SLOWDOWN: f32 = 0.02;

/// Período do `Pacer` durante a partida (D216): o do core (`budget`, 1/fps,
/// nunca o do monitor), esticado pela fração de deriva do motor. A deriva só
/// desacelera: fora de 0 a [`MAX_SLOWDOWN`] trava na ponta mais perto, e NaN vale 0.
fn netplay_period(budget: Duration, slowdown: f32) -> Duration {
    let slowdown = if slowdown.is_nan() {
        0.0
    } else {
        slowdown.clamp(0.0, MAX_SLOWDOWN)
    };
    budget + budget.mul_f64(f64::from(slowdown))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn netplay_period_applies_the_slowdown_within_bounds() {
        let budget = Duration::from_micros(16_667);
        let near = |got: Duration, want: Duration| got.abs_diff(want) <= Duration::from_micros(1);
        assert_eq!(netplay_period(budget, 0.0), budget);
        assert!(near(netplay_period(budget, 0.02), budget.mul_f64(1.02)));
        assert!(near(netplay_period(budget, 0.01), budget.mul_f64(1.01)));
        // Acima do teto do motor, trava em ×1,02.
        assert!(near(netplay_period(budget, 0.5), budget.mul_f64(1.02)));
        // A deriva só desacelera: negativo e NaN ficam no período do core.
        assert_eq!(netplay_period(budget, -0.3), budget);
        assert_eq!(netplay_period(budget, f32::NAN), budget);
    }
}
