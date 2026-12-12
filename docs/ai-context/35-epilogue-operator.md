# Integração com o Epilogue Operator (GB Operator e SN Operator)

Integração nativa do ReEmu com o **Epilogue Operator SDK (Wire Protocol v1)** para jogar diretamente de cartuchos físicos de Game Boy, Game Boy Color, Game Boy Advance e Super Nintendo, gerenciar saves com garantia de recuperação, ler/sincronizar relógio interno (RTC), controlar o LED e alimentar periféricos em tempo real no core libretro (vibração, sensores e Pocket Camera).

## Fontes oficiais consultadas

- Epilogue Operator SDK — Get started: <https://www.epilogue.co/developers>
- Core concepts (sessões, assinatura, retry e checklist de testes): <https://www.epilogue.co/developers/core-concepts>
- Wire protocol v1 (USB VID `0x16D0`, PIDs `0x123D` / `0x123E`, pacotes 64/512 B, CRC-32/MPEG-2 e CRC-32 zlib, timeouts, status): <https://www.epilogue.co/developers/wire-protocol>
- Operações: `load-game`, `load-save`, `write-save`, `rtc` e `peripherals`: <https://www.epilogue.co/developers/operations/load-game>
- Referência C (`operator-sdk-c` v0.3.0, protocolo 1): <https://github.com/epilogue-co/operator-sdk-c>
- Interfaces libretro (`RETRO_ENVIRONMENT_GET_RUMBLE_INTERFACE = 23`, `RETRO_ENVIRONMENT_GET_SENSOR_INTERFACE = 25 | EXPERIMENTAL`, `RETRO_ENVIRONMENT_GET_CAMERA_INTERFACE = 26 | EXPERIMENTAL`, `RETRO_MEMORY_RTC = 1`): `libretro-common/include/libretro.h` (<https://github.com/libretro/libretro-common>)

## Arquitetura

1. **Crate Rust pura `crates/epilogue-operator`**
   - Implementa todas as 19 operações do espaço `0xA0..=0xBE` do Wire Protocol v1 sobre porta serial USB CDC ACM (`serialport`, `default-features = false` para zero dependência de `libudev-dev` no Linux).
   - Abstrai `Transport` e traz `mock::MockTransport` com 17 testes unitários e de protocolo (identificação, leitura em blocos de 64 KiB com `same_cartridge` por bloco + CRC-32, remoção no meio do dump, corrupção de CRC, bloqueio em cartucho counterfeit/flashcart, retry único só em comandos read-only, save < 512 B, RTC-4513, LED, câmera, sensor e rumble).
   - Extrai metadados do cabeçalho da ROM (`header.rs`) em 512 bytes (GB/GBC, GBA e SNES LoROM/HiROM/ExHiROM) antes do dump completo.

2. **Periféricos libretro e RTC (`core-loader-desktop`, `core-ipc`, `core-host-desktop`, `emu-session`)**
   - `core-loader-desktop`: `RETRO_MEMORY_RTC` (`rtc_data` / `restore_rtc_data`) e ponte opt-in de periféricos físicos (`set_operator_peripherals_enabled`) expondo `GET_RUMBLE_INTERFACE`, `GET_SENSOR_INTERFACE` e `GET_CAMERA_INTERFACE` (`RETRO_CAMERA_BUFFER_RAW_FRAMEBUFFER` em XRGB8888, sem ler `frame_planar` em cores antigos).
   - `emu-session`: `EmuSession::load_cartridge` aceita `CartridgeLoadOptions` (`initial_save_ram`, `initial_rtc_data`, `enable_operator_peripherals`, `srm_override_path`), garantindo flush contínuo do progresso em `<dados>/operator/working/<fingerprint>.srm`.

3. **Shell desktop (`apps/desktop/src-tauri/src/operator/`)**
   - Comandos Tauri: `operator_status`, `operator_cancel`, `operator_play_cartridge`, `operator_write_active_save`, `operator_backup_cartridge`, `operator_restore_save_file`, `operator_read_rtc`, `operator_sync_rtc`, `operator_set_led`, `operator_get_prefs`, `operator_set_prefs`, `operator_list_backups`.
   - Gravação de save segue os 9 passos seguros de `operations/write-save`: backup verificado prévio salvo em `<dados>/operator/backups/`, confirmação explícita antes de `session_begin`, releitura + comparação byte a byte do backup dentro da sessão, `write_save` (timeout 120 s), releitura pós-escrita verificada byte a byte e recusa em cartuchos marcados como `counterfeit` ou `flashcart`.
   - Thread `epilogue-peripherals` mantém uma sessão aberta no GB Operator com keepalive a cada 10 s (< 30 s idle timeout), repassando rumble, sensores (~30 Hz) e Pocket Camera ao core.

4. **Interface Modo Console (`packages/app-desktop`)**
   - `HomeOperatorCard` na tela Início (aparece apenas quando um Operator está conectado).
   - Tela dedicada `/operator` (`OperatorHub.tsx`, `useConsoleHubStyles`, `docs/design/console-hub-ux.md`) com leitura/jogo direto do cartucho, backup ROM+Save com importação opcional para a Biblioteca, restauração de `.sav`/`.srm`, relógio RTC, controle de LED e lista de cópias de recuperação.
   - Aba `Cartucho` no `PauseMenu` (`OperatorPausePanel.tsx`) para gravar o save atual de volta no cartucho com confirmação em 2 passos.
   - Página `Configurações › Epilogue Operator` (`/settings/operator`).
   - Traduções completas em `pt-BR`, `en` e `es`.

## Não verificado (depende de hardware físico)

- Execução ao vivo contra um GB Operator (firmware ≥ 10.1.0) e um SN Operator (firmware ≥ 1.1.0) conectados por USB no Windows e no Linux (a máquina de desenvolvimento não tinha um Operator conectado no momento da implementação; toda a pilha do protocolo foi validada via `MockTransport` e contra o código de referência oficial `operator-sdk-c`).
- Calibração fina de centro/escala dos sensores GBA Tilt (`0x02`), GBA Gyro (`0x03`) e GBA Solar (`0x04`) em cartuchos reais (WarioWare Twisted, Yoshi Topsy-Turvy, Boktai), e taxa de quadros da Pocket Camera ao vivo.
