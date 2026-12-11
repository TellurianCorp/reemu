// @vitest-environment happy-dom
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { act } from 'react'
import { createRoot } from 'react-dom/client'
import { MemoryRouter } from 'react-router-dom'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import type {
  PartyInviteEventDto,
  PartyRequestEventDto,
  PartyUpdatedEventDto,
} from '../lib/tauri'

;(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true

const api = vi.hoisted(() => ({
  onPartyInvite: vi.fn(),
  onPartyRequest: vi.fn(),
  onPartyUpdated: vi.fn(),
}))
vi.mock('../lib/tauri', async (orig) => ({ ...(await orig<typeof import('../lib/tauri')>()), ...api }))

import '../i18n'
import { party, member } from '../screens/parties/partyFixtures'
import { usePartiesStore } from '../stores/usePartiesStore'
import { useRealtimeStore } from '../stores/useRealtimeStore'
import { useToastStore } from '../stores/useToastStore'
import { usePartyEvents } from './usePartyEvents'

function Probe() {
  usePartyEvents()
  return null
}

let onInvite: (e: PartyInviteEventDto) => void
let onRequest: (e: PartyRequestEventDto) => void
let onUpdated: (e: PartyUpdatedEventDto) => void
let qc: QueryClient
let invalidate: { mock: { calls: unknown[][] }; mockClear: () => void }
let host: HTMLDivElement
let unmount: () => Promise<void>

beforeEach(async () => {
  useToastStore.setState({ queue: [] })
  usePartiesStore.setState({ pendingInvite: null, statusById: {} })
  const prefs = useRealtimeStore.getState().prefs
  useRealtimeStore.setState({ streamConnected: false, prefs: { ...prefs, toastsEnabled: true } })
  api.onPartyInvite.mockReset().mockImplementation((cb) => {
    onInvite = cb
    return () => {}
  })
  api.onPartyRequest.mockReset().mockImplementation((cb) => {
    onRequest = cb
    return () => {}
  })
  api.onPartyUpdated.mockReset().mockImplementation((cb) => {
    onUpdated = cb
    return () => {}
  })
  qc = new QueryClient()
  invalidate = vi.spyOn(qc, 'invalidateQueries') as unknown as typeof invalidate
  host = document.createElement('div')
  document.body.appendChild(host)
  const root = createRoot(host)
  await act(async () =>
    root.render(
      <QueryClientProvider client={qc}>
        <MemoryRouter>
          <Probe />
        </MemoryRouter>
      </QueryClientProvider>,
    ),
  )
  unmount = () => act(async () => root.unmount())
})
afterEach(async () => {
  await unmount()
  host.remove()
})

const invalidatedParties = () =>
  invalidate.mock.calls.some(([f]: unknown[]) => JSON.stringify((f as { queryKey: unknown }).queryKey) === '["parties"]')

describe('usePartyEvents', () => {
  it('party-invite fills pendingInvite, invalidates and pushes a toast with an action', async () => {
    const ev: PartyInviteEventDto = {
      partyId: 'p1',
      host: { alvaId: 'alva_h', username: 'Hana', avatarUrl: null },
      game: party().game,
      startsAt: new Date().toISOString(),
      hasContent: true,
      romId: null,
    } as PartyInviteEventDto
    await act(async () => onInvite(ev))
    expect(usePartiesStore.getState().pendingInvite?.partyId).toBe('p1')
    expect(invalidatedParties()).toBe(true)
    const toast = useToastStore.getState().queue[0]
    expect(toast.message).toBe('Hana marcou Super Game com você')
    expect(toast.action?.label).toBeTruthy()
  })

  it('party-request pushes a toast and invalidates', async () => {
    await act(async () =>
      onRequest({
        partyId: 'p1',
        requester: { alvaId: 'alva_r', username: 'Rui', avatarUrl: null },
      } as PartyRequestEventDto),
    )
    expect(useToastStore.getState().queue[0].message).toContain('Rui')
    expect(invalidatedParties()).toBe(true)
  })

  it('party-updated started pushes a toast and applies the status', async () => {
    await act(async () =>
      onUpdated({
        partyId: 'p1',
        status: 'live',
        startsAt: new Date().toISOString(),
        members: [member('alva_h', 'host'), member('alva_you')],
        reason: 'started',
      }),
    )
    expect(useToastStore.getState().queue[0].message).toBe('A partida começou')
    expect(usePartiesStore.getState().statusById.p1).toBe('live')
    expect(invalidatedParties()).toBe(true)
  })

  it('party-updated with an unlisted reason has no toast', async () => {
    await act(async () =>
      onUpdated({
        partyId: 'p1',
        status: 'open',
        startsAt: new Date().toISOString(),
        members: [],
        reason: 'member_joined',
      }),
    )
    expect(useToastStore.getState().queue).toHaveLength(0)
  })

  it('discreet mode silences the toasts but still invalidates', async () => {
    const prefs = useRealtimeStore.getState().prefs
    useRealtimeStore.setState({ prefs: { ...prefs, toastsEnabled: false } })
    await act(async () =>
      onUpdated({
        partyId: 'p1',
        status: 'live',
        startsAt: new Date().toISOString(),
        members: [],
        reason: 'started',
      }),
    )
    expect(useToastStore.getState().queue).toHaveLength(0)
    expect(invalidatedParties()).toBe(true)
  })

  it('streamConnected false to true invalidates the parties', async () => {
    invalidate.mockClear()
    await act(async () => useRealtimeStore.setState({ streamConnected: true }))
    expect(invalidatedParties()).toBe(true)
  })
})
