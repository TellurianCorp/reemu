import { create } from 'zustand'
import { isUpcomingWithin } from '../screens/parties/partyTime'
import type { PartyDto, PartyInviteEventDto, PartyListDto, PartyUpdatedEventDto } from '../lib/tauri'

/** Um status nunca volta para um de rank menor (`closed` não vira `live`). */
export const PARTY_STATUS_RANK: Record<string, number> = {
  open: 0,
  live: 1,
  closed: 2,
  cancelled: 2,
}

const rankOf = (status: string) => PARTY_STATUS_RANK[status] ?? 0

export interface PartiesStore {
  pendingInvite: PartyInviteEventDto | null
  setPendingInvite: (i: PartyInviteEventDto | null) => void
  statusById: Record<string, string>
  applyUpdate: (ev: PartyUpdatedEventDto) => void
}

export const usePartiesStore = create<PartiesStore>((set) => ({
  pendingInvite: null,
  setPendingInvite: (pendingInvite) => set({ pendingInvite }),
  statusById: {},
  applyUpdate: (ev) =>
    set((s) => {
      const known = s.statusById[ev.partyId]
      if (known !== undefined && rankOf(ev.status) < rankOf(known)) return s
      return { statusById: { ...s.statusById, [ev.partyId]: ev.status } }
    }),
}))

/**
 * O status que a tela mostra: o da lista recarregada ou o do último evento,
 * o que tiver o maior rank. Um refetch atrasado não ressuscita uma partida.
 */
export function effectiveStatus(p: PartyDto, statusById: Record<string, string>): string {
  const seen = statusById[p.id]
  if (seen === undefined) return p.status
  return rankOf(seen) >= rankOf(p.status) ? seen : p.status
}

/** A próxima partida de quem vê: `live` primeiro, depois a de menor horário. */
export function selectNextParty(list: PartyListDto | null, nowMs: number): PartyDto | null {
  if (!list) return null
  const candidates = [...list.hosting, ...list.member].filter((p) => isUpcomingWithin(p, nowMs, 24))
  if (candidates.length === 0) return null
  candidates.sort((a, b) => {
    if ((a.status === 'live') !== (b.status === 'live')) return a.status === 'live' ? -1 : 1
    return Date.parse(a.startsAt) - Date.parse(b.startsAt)
  })
  return candidates[0]
}
