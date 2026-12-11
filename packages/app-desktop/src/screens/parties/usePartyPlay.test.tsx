// @vitest-environment happy-dom
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act, useEffect } from 'react'
import { createRoot } from 'react-dom/client'
import { MemoryRouter, useLocation } from 'react-router-dom'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { PartyDto } from '../../lib/tauri'

;(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true

const api = vi.hoisted(() => ({
  listRoms: vi.fn(),
  listInstalledCores: vi.fn(),
  listSystemCores: vi.fn(),
}))
vi.mock('../../lib/tauri', async (orig) => ({ ...(await orig<typeof import('../../lib/tauri')>()), ...api }))

import '../../i18n'
import { useRealtimeStore } from '../../stores/useRealtimeStore'
import { useToastStore } from '../../stores/useToastStore'
import { member, party, romEntry } from './partyFixtures'
import { usePartyPlay } from './usePartyPlay'

const SNES_CORE = {
  coreId: 'snes9x_libretro',
  name: 'Snes9x',
  version: '',
  extensions: ['sfc'],
  renderBackend: null,
  systems: ['snes'],
}

let host: HTMLDivElement
let unmount: (() => Promise<void>) | null = null
let play: ((p: PartyDto) => void) | null = null
let lastPath = ''

function Harness({ openWhichRom }: { openWhichRom: (p: PartyDto) => void }) {
  const run = usePartyPlay(openWhichRom)
  const loc = useLocation()
  useEffect(() => {
    play = run
  }, [run])
  useEffect(() => {
    lastPath = loc.pathname
  }, [loc])
  return null
}

async function mount(openWhichRom: (p: PartyDto) => void) {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const root = createRoot(host)
  await act(async () =>
    root.render(
      <QueryClientProvider client={qc}>
        <MemoryRouter initialEntries={['/']}>
          <Harness openWhichRom={openWhichRom} />
        </MemoryRouter>
      </QueryClientProvider>,
    ),
  )
  unmount = async () => {
    await act(async () => root.unmount())
  }
}

beforeEach(() => {
  vi.clearAllMocks()
  play = null
  lastPath = ''
  api.listRoms.mockResolvedValue([romEntry('r1')])
  api.listInstalledCores.mockResolvedValue([SNES_CORE])
  api.listSystemCores.mockResolvedValue({})
  useRealtimeStore.setState({ selfId: 'alva_me' })
  useToastStore.setState({ queue: [] })
  host = document.createElement('div')
  document.body.appendChild(host)
})
afterEach(async () => {
  await unmount?.()
  unmount = null
  host.remove()
})

describe('usePartyPlay', () => {
  it('without_the_party_rom_hands_the_party_to_the_fallback', async () => {
    const openWhichRom = vi.fn()
    await mount(openWhichRom)
    const p = party({ romId: null })
    await act(async () => play!(p))
    await vi.waitFor(() => expect(openWhichRom).toHaveBeenCalledWith(p))
    expect(lastPath).toBe('/')
  })

  it('with_the_rom_opens_the_game_with_the_party_intent', async () => {
    const openWhichRom = vi.fn()
    await mount(openWhichRom)
    await act(async () => play!(party({ romId: 'r1', members: [member('alva_me', 'host'), member('alva_you')] })))
    await vi.waitFor(() => expect(lastPath).toBe('/play/r1'))
    expect(api.listRoms).toHaveBeenCalled()
    expect(openWhichRom).not.toHaveBeenCalled()
  })

  it('a_failure_becomes_a_party_error_toast', async () => {
    api.listRoms.mockRejectedValue(new Error('boom'))
    const openWhichRom = vi.fn()
    await mount(openWhichRom)
    await act(async () => play!(party({ romId: 'r1' })))
    await vi.waitFor(() =>
      expect(useToastStore.getState().queue.some((x) => x.variant === 'Error')).toBe(true),
    )
    expect(openWhichRom).not.toHaveBeenCalled()
  })
})
