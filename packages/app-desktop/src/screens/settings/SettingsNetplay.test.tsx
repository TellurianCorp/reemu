// @vitest-environment happy-dom
import { FluentProvider, webDarkTheme } from '@fluentui/react-components'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act } from 'react'
import { createRoot } from 'react-dom/client'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import '../../i18n'
import type { AlvanistaStatus, NetplaySettings } from '../../lib/tauri'
import { useToastStore } from '../../stores/useToastStore'
import { INITIAL_VOICE_STATUS, useVoiceStore } from '../../stores/useVoiceStore'
import { SettingsNetplay } from './SettingsNetplay'

;(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true

const mocks = vi.hoisted(() => ({
  alvanistaCachedStatus: vi.fn<() => Promise<AlvanistaStatus>>(),
  alvanistaConnect:
    vi.fn<
      (
        lang: string,
        saves?: boolean,
        scopes?: string[],
      ) => Promise<AlvanistaStatus>
    >(),
  getNetplaySettings: vi.fn<() => Promise<NetplaySettings>>(),
  setNetplaySettings: vi.fn<(s: NetplaySettings) => Promise<NetplaySettings>>(),
  voicePrefsGet: vi.fn<() => Promise<boolean>>(),
  voicePrefsSet: vi.fn<(on: boolean) => Promise<boolean>>(),
  voiceState: vi.fn(),
}))

vi.mock('../../lib/tauri', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../lib/tauri')>()
  return {
    ...actual,
    alvanistaCachedStatus: mocks.alvanistaCachedStatus,
    alvanistaConnect: mocks.alvanistaConnect,
    getNetplaySettings: mocks.getNetplaySettings,
    setNetplaySettings: mocks.setNetplaySettings,
    voicePrefsGet: mocks.voicePrefsGet,
    voicePrefsSet: mocks.voicePrefsSet,
    voiceState: mocks.voiceState,
  }
})

describe('SettingsNetplay', () => {
  let host: HTMLDivElement
  let unmount: (() => Promise<void>) | null = null

  beforeEach(() => {
    vi.clearAllMocks()
    host = document.createElement('div')
    document.body.appendChild(host)
    useToastStore.setState({ queue: [] } as never)
    useVoiceStore.setState({ status: INITIAL_VOICE_STATUS, autoNetplay: false })
  })

  afterEach(async () => {
    if (unmount) {
      await unmount()
      unmount = null
    }
    host.remove()
  })

  async function mountScreen() {
    const qc = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    })
    const root = createRoot(host)
    await act(async () => {
      root.render(
        <FluentProvider theme={webDarkTheme}>
          <QueryClientProvider client={qc}>
            <SettingsNetplay />
          </QueryClientProvider>
        </FluentProvider>,
      )
    })
    await act(async () => {
      await new Promise((r) => setTimeout(r, 25))
    })
    unmount = async () => {
      await act(async () => root.unmount())
    }
  }

  it('loads the settings, shows the authorize button when scope is missing, and saves changes', async () => {
    mocks.alvanistaCachedStatus.mockResolvedValue({
      connected: true,
      ended: false,
      offline: false,
      username: 'toymak3r',
      avatar_url: null,
      hero_url: null,
      bio: null,
      profile_url: null,
      card: null,
      fetched_at: 1,
      connected_at: 1,
      device_label: 'ReEmu',
      save_sync: true,
      scopes: ['profile:read'],
    })
    mocks.alvanistaConnect.mockResolvedValue({
      connected: true,
      ended: false,
      offline: false,
      username: 'toymak3r',
      avatar_url: null,
      hero_url: null,
      bio: null,
      profile_url: null,
      card: null,
      fetched_at: 2,
      connected_at: 1,
      device_label: 'ReEmu',
      save_sync: true,
      scopes: ['profile:read', 'netplay', 'friends:read'],
    })
    mocks.getNetplaySettings.mockResolvedValue({
      inputDelay: 0,
      relayOnly: false,
      showHud: true,
    })
    mocks.setNetplaySettings.mockImplementation(async (next) => next)

    await mountScreen()

    expect(host.textContent).toContain('Jogo online')
    const switches = host.querySelectorAll<HTMLInputElement>(
      'input[type="checkbox"]',
    )
    expect(switches.length).toBe(2)
    expect(switches[0].checked).toBe(false)
    expect(switches[1].checked).toBe(true)

    await act(async () => {
      switches[0].click()
      await new Promise((r) => setTimeout(r, 15))
    })

    expect(mocks.setNetplaySettings).toHaveBeenCalledWith({
      inputDelay: 0,
      relayOnly: true,
      showHud: true,
    })

    await act(async () => {
      switches[1].click()
      await new Promise((r) => setTimeout(r, 15))
    })

    expect(mocks.setNetplaySettings).toHaveBeenCalledWith({
      inputDelay: 0,
      relayOnly: true,
      showHud: false,
    })

    const authBtn = Array.from(
      host.querySelectorAll<HTMLButtonElement>('button'),
    ).find((b) => b.textContent?.trim() === 'Autorizar jogar online')
    expect(authBtn).toBeTruthy()

    await act(async () => {
      authBtn!.click()
      await new Promise((r) => setTimeout(r, 15))
    })

    expect(mocks.alvanistaConnect).toHaveBeenCalledWith('pt-BR', false, [
      'netplay',
      'friends:read',
    ])
  })

  const status = (scopes: string[]): AlvanistaStatus => ({
    connected: true,
    ended: false,
    offline: false,
    username: 'toymak3r',
    avatar_url: null,
    hero_url: null,
    bio: null,
    profile_url: null,
    card: null,
    fetched_at: 1,
    connected_at: 1,
    device_label: 'ReEmu',
    save_sync: true,
    scopes,
  })
  const switches = () => host.querySelectorAll<HTMLInputElement>('input[type="checkbox"]')
  const toasts = () => useToastStore.getState().queue?.length ?? 0
  const voiceOn = () =>
    useVoiceStore.setState({ status: { ...INITIAL_VOICE_STATUS, phase: 'idle' } })

  it('without the voice scope the auto-voice option is unknown, with a way to turn voice on', async () => {
    const before = ['profile:read', 'netplay', 'friends:read']
    mocks.alvanistaCachedStatus.mockResolvedValue(status(before))
    mocks.alvanistaConnect.mockResolvedValue(status([...before, 'voice']))
    mocks.getNetplaySettings.mockResolvedValue({ inputDelay: 0, relayOnly: false, showHud: true })
    mocks.voicePrefsGet.mockRejectedValueOnce('needs_consent').mockResolvedValue(true)
    mocks.voiceState.mockResolvedValue({ ...INITIAL_VOICE_STATUS, phase: 'idle' })
    voiceOn()

    await mountScreen()

    const unknown = host.querySelector('[data-testid="auto-voice-unknown"]')
    expect(unknown?.textContent).toContain('Conectar a voz sozinha com o parceiro')
    expect(unknown?.textContent).toContain('Ative a voz para ver e mudar esta opção.')
    expect(switches().length).toBe(2)
    expect(toasts()).toBe(0)

    await act(async () => {
      ;(host.querySelector('[data-testid="auto-voice-enable"]') as HTMLElement).click()
      await new Promise((r) => setTimeout(r, 25))
    })

    expect(mocks.alvanistaConnect).toHaveBeenCalledWith('pt-BR', false, ['voice'])
    // Depois do consentimento a preferência é lida de novo.
    expect(mocks.voicePrefsGet).toHaveBeenCalledTimes(2)
    expect(host.querySelector('[data-testid="auto-voice-unknown"]')).toBeNull()
    expect(switches().length).toBe(3)
    expect(switches()[2].checked).toBe(true)
  })

  it('a consent that fails on the unknown option shows one short line there', async () => {
    mocks.alvanistaCachedStatus.mockResolvedValue(status(['profile:read', 'netplay']))
    mocks.alvanistaConnect.mockRejectedValue('offline')
    mocks.getNetplaySettings.mockResolvedValue({ inputDelay: 0, relayOnly: false, showHud: true })
    mocks.voicePrefsGet.mockRejectedValue('needs_consent')
    voiceOn()

    await mountScreen()
    await act(async () => {
      ;(host.querySelector('[data-testid="auto-voice-enable"]') as HTMLElement).click()
      await new Promise((r) => setTimeout(r, 25))
    })

    const unknown = host.querySelector('[data-testid="auto-voice-unknown"]')
    expect(unknown?.querySelector('[data-testid="voice-consent-failed"]')?.textContent).toBe(
      'Não deu para ativar a voz. Tente de novo.',
    )
    expect(toasts()).toBe(0)
  })

  it('turning auto voice off after the scope is gone shows it as unknown, never as failed', async () => {
    mocks.alvanistaCachedStatus.mockResolvedValue(status(['profile:read', 'netplay', 'voice']))
    mocks.getNetplaySettings.mockResolvedValue({ inputDelay: 0, relayOnly: false, showHud: true })
    mocks.voicePrefsGet.mockResolvedValue(true)
    mocks.voicePrefsSet.mockRejectedValue('needs_consent')
    voiceOn()

    await mountScreen()
    expect(switches()[2].checked).toBe(true)
    await act(async () => {
      switches()[2].click()
      await new Promise((r) => setTimeout(r, 25))
    })

    expect(mocks.voicePrefsSet).toHaveBeenCalledWith(false)
    expect(toasts()).toBe(0)
    expect(host.querySelector('[data-testid="auto-voice-unknown"]')).not.toBeNull()
  })
})
