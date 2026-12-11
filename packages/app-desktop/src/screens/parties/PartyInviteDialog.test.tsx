// @vitest-environment happy-dom
import { FluentProvider, webDarkTheme } from '@fluentui/react-components'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act } from 'react'
import { createRoot } from 'react-dom/client'
import { MemoryRouter } from 'react-router-dom'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type { PartyInviteEventDto } from '../../lib/tauri'

;(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true

const api = vi.hoisted(() => ({
  partyAcceptInvite: vi.fn(),
  partyDeclineInvite: vi.fn(),
}))
vi.mock('../../lib/tauri', async (orig) => ({ ...(await orig<typeof import('../../lib/tauri')>()), ...api }))

import i18n from '../../i18n'
import { platformLabel } from '../../lib/platform'
import { INITIAL_NETPLAY_STATUS, useNetplayStore } from '../../stores/useNetplayStore'
import { usePartiesStore } from '../../stores/usePartiesStore'
import { useToastStore } from '../../stores/useToastStore'
import { PartyInviteDialog } from './PartyInviteDialog'

function invite(over: Partial<PartyInviteEventDto> = {}): PartyInviteEventDto {
  return {
    partyId: 'p9',
    host: { alvaId: 'alva_ana', username: 'ana', avatarUrl: null },
    game: {
      gameId: 'g1',
      title: 'Super Metroid',
      coverUrl: null,
      system: 'snes',
      platformId: 3,
      romMd5: '0123456789abcdef0123456789abcdef',
      raGameId: null,
    },
    startsAt: new Date(Date.now() + 2 * 3_600_000).toISOString(),
    hasContent: true,
    romId: 'r1',
    ...over,
  }
}

let host: HTMLDivElement
let unmount: (() => Promise<void>) | null = null
let qc: QueryClient

beforeEach(() => {
  vi.clearAllMocks()
  vi.spyOn(Element.prototype, 'animate').mockImplementation(
    () =>
      ({
        cancel: () => {},
        finish: () => {},
        play: () => {},
        pause: () => {},
        addEventListener: () => {},
        removeEventListener: () => {},
        finished: Promise.resolve(),
        onfinish: null,
        oncancel: null,
      }) as unknown as Animation,
  )
  api.partyAcceptInvite.mockResolvedValue(undefined)
  api.partyDeclineInvite.mockResolvedValue(undefined)
  useToastStore.setState({ queue: [] })
  usePartiesStore.setState({ pendingInvite: null, statusById: {} })
  useNetplayStore.setState({ status: INITIAL_NETPLAY_STATUS, invite: null })
  host = document.createElement('div')
  document.body.appendChild(host)
})
afterEach(async () => {
  await unmount?.()
  unmount = null
  host.remove()
  vi.restoreAllMocks()
})

async function mount() {
  qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  const root = createRoot(host)
  await act(async () =>
    root.render(
      <FluentProvider theme={webDarkTheme}>
        <QueryClientProvider client={qc}>
          <MemoryRouter initialEntries={['/play/r7']}>
            <PartyInviteDialog />
          </MemoryRouter>
        </QueryClientProvider>
      </FluentProvider>,
    ),
  )
  unmount = async () => {
    await act(async () => root.unmount())
  }
}

const text = () => document.body.textContent ?? ''
const button = (label: string) =>
  [...document.body.querySelectorAll<HTMLButtonElement>('button')].find((b) => b.textContent === label)

describe('PartyInviteDialog', () => {
  it('shows nothing without a pending invite', async () => {
    await mount()
    expect(text()).not.toContain(i18n.t('parties.inviteDialog.accept'))
  })

  it('appears while a game runs online (independent of the netplay store)', async () => {
    useNetplayStore.setState({ status: { ...INITIAL_NETPLAY_STATUS, phase: 'running' } })
    usePartiesStore.setState({ pendingInvite: invite() })
    await mount()
    await vi.waitFor(() =>
      expect(text()).toContain(i18n.t('parties.inviteDialog.title', { user: 'ana' })),
    )
    expect(text()).toContain('Super Metroid')
    expect(text()).toContain(i18n.t('parties.inviteDialog.haveRom'))
  })

  it('without the content asks for the ROM of the game and system', async () => {
    usePartiesStore.setState({ pendingInvite: invite({ hasContent: false, romId: null }) })
    await mount()
    await vi.waitFor(() =>
      expect(text()).toContain(
        i18n.t('parties.inviteDialog.needRom', { game: 'Super Metroid', system: platformLabel('snes') }),
      ),
    )
    expect(text()).not.toContain(i18n.t('parties.inviteDialog.haveRom'))
  })

  it('accept calls partyAcceptInvite, clears the invite and toasts', async () => {
    usePartiesStore.setState({ pendingInvite: invite() })
    await mount()
    const invalidate = vi.spyOn(qc, 'invalidateQueries')
    await vi.waitFor(() => expect(button(i18n.t('parties.inviteDialog.accept'))).toBeTruthy())
    await act(async () => button(i18n.t('parties.inviteDialog.accept'))!.click())
    expect(api.partyAcceptInvite).toHaveBeenCalledWith('p9')
    await vi.waitFor(() => expect(usePartiesStore.getState().pendingInvite).toBeNull())
    expect(useToastStore.getState().queue.map((q) => q.message)).toContain(
      i18n.t('parties.toast.accepted'),
    )
    expect(invalidate).toHaveBeenCalledWith({ queryKey: ['parties'] })
  })

  it('decline calls partyDeclineInvite and clears the invite', async () => {
    usePartiesStore.setState({ pendingInvite: invite() })
    await mount()
    await vi.waitFor(() => expect(button(i18n.t('parties.inviteDialog.decline'))).toBeTruthy())
    await act(async () => button(i18n.t('parties.inviteDialog.decline'))!.click())
    expect(api.partyDeclineInvite).toHaveBeenCalledWith('p9')
    await vi.waitFor(() => expect(usePartiesStore.getState().pendingInvite).toBeNull())
  })

  it('later closes without answering', async () => {
    usePartiesStore.setState({ pendingInvite: invite() })
    await mount()
    await vi.waitFor(() => expect(button(i18n.t('parties.inviteDialog.later'))).toBeTruthy())
    await act(async () => button(i18n.t('parties.inviteDialog.later'))!.click())
    expect(usePartiesStore.getState().pendingInvite).toBeNull()
    expect(api.partyAcceptInvite).not.toHaveBeenCalled()
    expect(api.partyDeclineInvite).not.toHaveBeenCalled()
  })

  it('an accept error keeps the invite and shows the error', async () => {
    api.partyAcceptInvite.mockRejectedValue('party_full')
    usePartiesStore.setState({ pendingInvite: invite() })
    await mount()
    await vi.waitFor(() => expect(button(i18n.t('parties.inviteDialog.accept'))).toBeTruthy())
    await act(async () => button(i18n.t('parties.inviteDialog.accept'))!.click())
    await vi.waitFor(() =>
      expect(useToastStore.getState().queue.map((q) => q.title)).toContain(
        i18n.t('errors.rules.partyFull.title'),
      ),
    )
    expect(usePartiesStore.getState().pendingInvite).not.toBeNull()
  })
})
