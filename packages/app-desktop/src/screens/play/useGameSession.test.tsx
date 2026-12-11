// @vitest-environment happy-dom
import { act } from 'react'
import { createRoot } from 'react-dom/client'
import { MemoryRouter } from 'react-router-dom'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { LaunchInfo } from './useLaunchInfo'

;(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true

const api = vi.hoisted(() => ({
  loadGame: vi.fn(),
  unloadGame: vi.fn(),
  currentFocus: vi.fn(),
  toggleFocus: vi.fn(),
  partyArmLaunch: vi.fn(),
}))
vi.mock('../../lib/tauri', async (orig) => ({ ...(await orig<typeof import('../../lib/tauri')>()), ...api }))

import '../../i18n'
import { useGameSession } from './useGameSession'

const LOADED = { aspectRatio: 4 / 3, baseWidth: 256, baseHeight: 224 }
const BASE: LaunchInfo = { coreId: 'snes9x_libretro', romPath: 'C:/j/Mario.sfc', title: 'Mario' }

let unmount: (() => Promise<void>) | null = null

beforeEach(() => {
  vi.clearAllMocks()
  api.loadGame.mockResolvedValue(LOADED)
  api.unloadGame.mockResolvedValue(undefined)
  api.currentFocus.mockResolvedValue('GameFocused')
  api.toggleFocus.mockResolvedValue(undefined)
  api.partyArmLaunch.mockResolvedValue(undefined)
})
afterEach(async () => {
  await unmount?.()
  unmount = null
})

async function run(launch: LaunchInfo) {
  function Probe() {
    useGameSession(launch, 'r1')
    return null
  }
  const host = document.createElement('div')
  document.body.appendChild(host)
  const root = createRoot(host)
  await act(async () =>
    root.render(
      <MemoryRouter initialEntries={['/play/r1']}>
        <Probe />
      </MemoryRouter>,
    ),
  )
  await vi.waitFor(() => expect(api.loadGame).toHaveBeenCalled())
  unmount = async () => {
    await act(async () => root.unmount())
    host.remove()
  }
}

describe('useGameSession and a scheduled party', () => {
  it('arms the party before loading the game for a host intent with a party', async () => {
    await run({ ...BASE, netplay: { kind: 'host', partyId: 'p1', inviteAlvaId: 'alva_you' } })
    expect(api.partyArmLaunch).toHaveBeenCalledWith('p1', 'r1', 'alva_you')
    expect(api.partyArmLaunch.mock.invocationCallOrder[0]).toBeLessThan(
      api.loadGame.mock.invocationCallOrder[0],
    )
  })

  it('arms without an invitee when the intent has none', async () => {
    await run({ ...BASE, netplay: { kind: 'host', partyId: 'p1' } })
    expect(api.partyArmLaunch).toHaveBeenCalledWith('p1', 'r1', null)
  })

  it('does not arm a plain host intent nor a game without netplay', async () => {
    await run({ ...BASE, netplay: { kind: 'host' } })
    await unmount?.()
    unmount = null
    await run(BASE)
    expect(api.partyArmLaunch).not.toHaveBeenCalled()
  })

  it('still loads the game when arming fails', async () => {
    api.partyArmLaunch.mockRejectedValue('no_account')
    await run({ ...BASE, netplay: { kind: 'host', partyId: 'p1' } })
    expect(api.loadGame).toHaveBeenCalledTimes(1)
  })
})
