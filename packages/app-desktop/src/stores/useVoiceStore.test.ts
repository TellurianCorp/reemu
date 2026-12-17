import { beforeEach, describe, expect, it, vi } from 'vitest'

const api = vi.hoisted(() => ({
  voiceCallStart: vi.fn(),
  voiceCallAccept: vi.fn(),
  voiceCallDecline: vi.fn(),
  voiceCallHangup: vi.fn(),
  voiceSetMic: vi.fn(),
  voiceCanCall: vi.fn(),
  voicePrefsSet: vi.fn(),
}))

vi.mock('../lib/tauri', () => api)

import type { VoiceStatusDto } from '../lib/tauri'
import {
  INITIAL_VOICE_STATUS,
  otherPerson,
  selectInCall,
  selectRingingIn,
  useVoiceStore,
} from './useVoiceStore'

const person = (username: string) => ({ alvaId: `alva_${username}`, username, avatarUrl: null })
const call = (callee: ReturnType<typeof person> | null) => ({
  id: 'c1',
  caller: person('ana'),
  callee,
  state: 'active',
  origin: 'manual',
  createdAt: '',
  expiresAt: null,
  answeredAt: null,
  endedAt: null,
  endedReason: null,
})
const st = (patch: Partial<VoiceStatusDto>): VoiceStatusDto => ({ ...INITIAL_VOICE_STATUS, ...patch })

describe('useVoiceStore', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    useVoiceStore.setState({
      status: INITIAL_VOICE_STATUS,
      autoNetplay: false,
      lastOther: null,
      endedDismissed: false,
      dismissedCallId: null,
    })
  })

  it('starts hidden: the disabled phase draws nothing', () => {
    expect(useVoiceStore.getState().status.phase).toBe('disabled')
  })

  it('keeps the status a command returns and gives back null', async () => {
    api.voiceCallStart.mockResolvedValue(st({ phase: 'outgoing' }))
    expect(await useVoiceStore.getState().start('alva_x')).toBeNull()
    expect(api.voiceCallStart).toHaveBeenCalledWith('alva_x')
    expect(useVoiceStore.getState().status.phase).toBe('outgoing')
  })

  it('gives back the short code of a rejection and keeps the status', async () => {
    api.voiceCallAccept.mockRejectedValue('not_ringing')
    expect(await useVoiceStore.getState().accept()).toBe('not_ringing')
    expect(useVoiceStore.getState().status.phase).toBe('disabled')
  })

  it('canCall is false when the command fails', async () => {
    api.voiceCanCall.mockRejectedValue('offline')
    expect(await useVoiceStore.getState().canCall('alva_x')).toBe(false)
  })

  it('saves the automatic voice answer the server confirms', async () => {
    api.voicePrefsSet.mockResolvedValue(true)
    expect(await useVoiceStore.getState().setAutoNetplay(true)).toBeNull()
    expect(useVoiceStore.getState().autoNetplay).toBe(true)
  })

  it('selectors tell ringing from in a call', () => {
    const ringing = { status: st({ phase: 'incoming', call: call(null) }) } as never
    expect(selectRingingIn(ringing)).toBe(true)
    expect(selectInCall(ringing)).toBe(false)
    const active = { status: st({ phase: 'active', call: call(person('me')) }) } as never
    expect(selectInCall(active)).toBe(true)
  })

  it('otherPerson picks the side that is not me', () => {
    const s = st({ phase: 'active', call: call(person('me')) })
    expect(otherPerson(s, 'alva_me')?.username).toBe('ana')
    expect(otherPerson(s, 'alva_ana')?.username).toBe('me')
    expect(otherPerson(st({ phase: 'incoming', call: call(null) }), 'alva_me')?.username).toBe(
      'ana',
    )
  })

  it('otherPerson tells the sides apart by alvaId, not by a name that can change', () => {
    // Eu liguei e troquei de nome no meio da ligação.
    const renamed = { alvaId: 'alva_me', username: 'novo_nome', avatarUrl: null }
    const s = st({ phase: 'active', call: { ...call(person('ana')), caller: renamed } })
    expect(otherPerson(s, 'alva_me')?.username).toBe('ana')
    expect(otherPerson(s, 'alva_ana')?.username).toBe('novo_nome')
  })

  it('drops a snapshot older than the one it holds, whatever its source', async () => {
    const s = useVoiceStore.getState()
    s.setStatus(st({ seq: 5, phase: 'active', call: call(person('me')) }))
    // Um evento atrasado.
    s.setStatus(st({ seq: 4, phase: 'outgoing' }))
    expect(useVoiceStore.getState().status.phase).toBe('active')
    // O retorno de um comando que saiu antes da última mudança.
    api.voiceSetMic.mockResolvedValue(st({ seq: 3, phase: 'idle' }))
    expect(await s.setMic(false)).toBeNull()
    expect(useVoiceStore.getState().status.seq).toBe(5)
    expect(useVoiceStore.getState().status.phase).toBe('active')
    // O mesmo seq é a mesma foto; um seq maior passa.
    s.setStatus(st({ seq: 5, phase: 'active', call: call(person('me')) }))
    s.setStatus(st({ seq: 6, phase: 'ended' }))
    expect(useVoiceStore.getState().status.phase).toBe('ended')
  })

  it('a report keeps the call it was opened for', () => {
    useVoiceStore.getState().openReport('fulano', 'c1')
    expect(useVoiceStore.getState().report).toEqual({
      open: true,
      username: 'fulano',
      callId: 'c1',
    })
  })

  it('without the voice scope the automatic voice is unknown, not off', async () => {
    useVoiceStore.setState({ autoNetplay: true })
    api.voicePrefsSet.mockRejectedValue('needs_consent')
    expect(await useVoiceStore.getState().setAutoNetplay(false)).toBe('needs_consent')
    expect(useVoiceStore.getState().autoNetplay).toBeNull()
  })

  it('keeps endedDismissed across re-reads of the same ended call and resets on a new call', () => {
    const c1 = call(person('me'))
    useVoiceStore.getState().setStatus(st({ phase: 'ended', call: c1, endedReason: 'timeout' }))
    expect(useVoiceStore.getState().endedDismissed).toBe(false)

    useVoiceStore.getState().dismissEnded()
    expect(useVoiceStore.getState().endedDismissed).toBe(true)

    // Releitura do mesmo `call.id` (ex.: probe do SSE) não reabre o aviso.
    useVoiceStore.getState().setStatus(st({ phase: 'ended', call: c1, endedReason: 'timeout' }))
    expect(useVoiceStore.getState().endedDismissed).toBe(true)

    // Nova ligação zera a dispensa e permite exibir o fim dela.
    const c2 = { ...c1, id: 'c2' }
    useVoiceStore.getState().setStatus(st({ phase: 'outgoing', call: c2 }))
    expect(useVoiceStore.getState().endedDismissed).toBe(false)
    useVoiceStore.getState().setStatus(st({ phase: 'ended', call: c2, endedReason: 'hangup' }))
    expect(useVoiceStore.getState().endedDismissed).toBe(false)
  })
})
