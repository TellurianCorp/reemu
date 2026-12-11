import { useQueryClient } from '@tanstack/react-query'
import { useEffect, useRef } from 'react'
import { useNavigate } from 'react-router-dom'
import i18n from '../i18n'
import { onPartyInvite, onPartyRequest, onPartyUpdated } from '../lib/tauri'
import { sysToast } from '../lib/toast'
import { usePartiesStore } from '../stores/usePartiesStore'
import { useRealtimeStore } from '../stores/useRealtimeStore'
import { useToastStore } from '../stores/useToastStore'
import { realtimeToastsAllowed } from './useAlvanistaRealtime'
import { PARTIES_QUERY_KEY } from './useParties'

export const PARTIES_ROUTE = '/rede?aba=partidas'

const UPDATE_TOASTS = new Set(['started', 'cancelled', 'rescheduled', 'confirmed', 'declined'])

/**
 * Assinante único dos eventos de partida marcada e do estado do stream.
 * Montado uma vez em `RootLayout`, junto de `useNetplayEvents`.
 */
export function usePartyEvents() {
  const qc = useQueryClient()
  const navigate = useNavigate()
  const navigateRef = useRef(navigate)
  useEffect(() => {
    navigateRef.current = navigate
  }, [navigate])

  useEffect(() => {
    let cancelled = false
    const invalidate = () => void qc.invalidateQueries({ queryKey: PARTIES_QUERY_KEY })
    const t = i18n.t as unknown as (k: string, o?: Record<string, unknown>) => string
    const toast = (message: string, withAction = false) => {
      if (!realtimeToastsAllowed(useRealtimeStore.getState().prefs)) return
      const item = sysToast(message, 'Info')
      if (withAction) {
        item.action = {
          label: t('parties.toast.open'),
          onClick: () => navigateRef.current(PARTIES_ROUTE),
        }
      }
      useToastStore.getState().push(item)
    }

    const offInvite = onPartyInvite((ev) => {
      if (cancelled) return
      usePartiesStore.getState().setPendingInvite(ev)
      invalidate()
      toast(
        t('parties.toast.invite', {
          user: ev.host.username,
          game: ev.game.title,
        }),
        true,
      )
    })
    const offRequest = onPartyRequest((ev) => {
      if (cancelled) return
      invalidate()
      toast(t('parties.toast.request', { user: ev.requester.username }), true)
    })
    const offUpdated = onPartyUpdated((ev) => {
      if (cancelled) return
      usePartiesStore.getState().applyUpdate(ev)
      invalidate()
      if (!UPDATE_TOASTS.has(ev.reason)) return
      const guests = ev.members.filter((m) => m.role !== 'host')
      const wanted = ev.reason === 'declined' ? 'declined' : 'confirmed'
      const user = guests.find((m) => m.status === wanted) ?? guests[0]
      toast(t(`parties.toast.${ev.reason}`, { user: user?.username ?? user?.alvaId ?? '' }))
    })

    return () => {
      cancelled = true
      offInvite()
      offRequest()
      offUpdated()
    }
  }, [qc])

  // Reconexão do stream: o que se perdeu no meio tempo vem da lista.
  useEffect(() => {
    let was = useRealtimeStore.getState().streamConnected
    return useRealtimeStore.subscribe((s) => {
      if (s.streamConnected && !was) {
        void qc.invalidateQueries({ queryKey: PARTIES_QUERY_KEY })
      }
      was = s.streamConnected
    })
  }, [qc])
}
