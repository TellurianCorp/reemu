import { Body1, Button, Caption1, makeStyles, Subtitle2, tokens } from '@fluentui/react-components'
import { useCallback, useEffect, useRef, useState, type JSX, type ReactNode } from 'react'
import { useTranslation } from 'react-i18next'
import { useAlvanistaConnect } from '../hooks/useAlvanistaConnect'
import {
  alvanistaOpenSite,
  liveEnd,
  liveOpenPage,
  liveStart,
  liveState,
  onLiveStateChanged,
  type LiveState,
} from '../lib/tauri'

const useStyles = makeStyles({
  card: {
    display: 'flex',
    flexDirection: 'column',
    gap: tokens.spacingVerticalS,
    padding: tokens.spacingHorizontalM,
    borderRadius: tokens.borderRadiusMedium,
    backgroundColor: tokens.colorNeutralBackground2,
    border: `1px solid ${tokens.colorNeutralStroke2}`,
  },
  cardLive: {
    border: `1px solid ${tokens.colorPaletteRedBorder2}`,
    backgroundColor: tokens.colorPaletteRedBackground1,
  },
  row: {
    display: 'flex',
    alignItems: 'center',
    flexWrap: 'wrap',
    gap: tokens.spacingHorizontalS,
  },
  muted: { color: tokens.colorNeutralForeground3 },
  dot: { color: tokens.colorPaletteRedForeground1 },
})

/** Relógio "mm:ss" de uma contagem em segundos, nunca negativo. */
export function formatClock(totalSeconds: number): string {
  const total = Math.max(0, Math.floor(Number.isFinite(totalSeconds) ? totalSeconds : 0))
  const mm = Math.floor(total / 60)
  const ss = total % 60
  return `${String(mm).padStart(2, '0')}:${String(ss).padStart(2, '0')}`
}

function parseTime(value: string | null): number | null {
  if (!value) return null
  const ms = Date.parse(value)
  return Number.isNaN(ms) ? null : ms
}

/**
 * O cartão da transmissão ao vivo no Meu Log. Só segue o `LiveState` que o
 * Rust publica: nada começa sozinho e nenhum endereço de transmissão passa
 * por aqui. `onFocusAutoCheckin` leva o foco ao controle do check-in
 * automático do painel; sem ele, o bloqueio mostra só o texto.
 */
export function LiveBroadcastCard({
  onFocusAutoCheckin,
}: {
  onFocusAutoCheckin?: () => void
} = {}): JSX.Element | null {
  const s = useStyles()
  const { t, i18n } = useTranslation()
  const { connect, connecting } = useAlvanistaConnect({ scopes: ['live', 'gamelog'] })
  const [state, setState] = useState<LiveState | null>(null)
  const [now, setNow] = useState(() => Date.now())
  const [busy, setBusy] = useState(false)
  const busyRef = useRef(false)

  useEffect(() => {
    let alive = true
    // Um evento que chega antes da primeira resposta é mais novo que ela.
    let gotEvent = false
    let unlisten: (() => void) | null = null
    void (async () => {
      try {
        const un = await onLiveStateChanged((next) => {
          if (!alive) return
          gotEvent = true
          setNow(Date.now())
          setState(next)
        })
        if (alive) unlisten = un
        else un()
      } catch {
        // Sem o evento o cartão ainda mostra a leitura da montagem.
      }
      if (!alive) return
      try {
        const first = await liveState(true)
        if (alive && !gotEvent) {
          setNow(Date.now())
          setState(first)
        }
      } catch {
        // Sem o serviço (por exemplo, sem banco local) o cartão não aparece.
      }
    })()
    return () => {
      alive = false
      unlisten?.()
    }
  }, [])

  const phase = state?.phase
  useEffect(() => {
    if (phase !== 'live') return
    const id = setInterval(() => setNow(Date.now()), 1000)
    return () => clearInterval(id)
  }, [phase])

  // Um comando por vez: o segundo toque antes de o primeiro voltar não faz nada.
  const run = useCallback((fn: () => Promise<unknown>) => {
    if (busyRef.current) return
    busyRef.current = true
    setBusy(true)
    let pending: Promise<unknown>
    try {
      pending = fn()
    } catch (err) {
      pending = Promise.reject(err)
    }
    void pending
      .catch(() => {
        // Continua mostrando o estado que tem; o evento traz o seguinte.
      })
      .finally(() => {
        busyRef.current = false
        setBusy(false)
      })
  }, [])

  if (!state || state.phase === 'unavailable') return null

  const lang = i18n.language
  const minutes = (sec: number) => t('live.minutes', { count: Math.max(1, Math.floor(sec / 60)) })

  let line: string | null = null
  const buttons: ReactNode[] = []
  let hint: string | null = null

  const startButton = (key: string, label: string) => (
    <Button key={key} appearance="primary" size="small" disabled={busy} onClick={() => run(liveStart)}>
      {label}
    </Button>
  )
  const stopButton = (
    <Button key="stop" appearance="secondary" size="small" disabled={busy} onClick={() => run(liveEnd)}>
      {t('live.stop')}
    </Button>
  )

  switch (state.phase) {
    case 'blocked': {
      const block = state.block
      if (block === 'dailyLimit') {
        const at = parseTime(state.resetsAt)
        line =
          at === null
            ? t('live.block.dailyLimitNoTime')
            : t('live.block.dailyLimit', {
                time: new Intl.DateTimeFormat(lang, {
                  hour: '2-digit',
                  minute: '2-digit',
                }).format(new Date(at)),
              })
      } else if (block === 'budget') {
        const at = parseTime(state.resetsAt)
        line =
          at === null
            ? t('live.block.budgetNoDate')
            : t('live.block.budget', {
                date: new Intl.DateTimeFormat(lang, {
                  day: '2-digit',
                  month: '2-digit',
                }).format(new Date(at)),
              })
      } else if (block) {
        line = t(`live.block.${block}`)
      }
      if (block === 'needsAuth') {
        buttons.push(
          <Button
            key="authorize"
            appearance="primary"
            size="small"
            disabled={connecting}
            onClick={connect}
          >
            {t('live.authorize')}
          </Button>,
        )
      } else if (block === 'tier') {
        buttons.push(
          <Button
            key="plans"
            appearance="primary"
            size="small"
            onClick={() => void alvanistaOpenSite('plans').catch(() => {})}
          >
            {t('live.seePlans')}
          </Button>,
        )
      } else if (block === 'noSession' || block === 'capacity' || block === 'unreachable') {
        buttons.push(startButton('retry', t('live.retry')))
      } else if (block === 'noFfmpeg') {
        hint = t('gamelog.ffmpegMissingHint')
      } else if (block === 'autoCheckinOff' && onFocusAutoCheckin) {
        buttons.push(
          <Button key="fix" appearance="primary" size="small" onClick={onFocusAutoCheckin}>
            {t('live.fixAutoCheckin')}
          </Button>,
        )
      }
      break
    }
    case 'ready': {
      if (state.unlimited || state.maxSeconds === null) {
        line = t('live.readyUnlimited')
      } else {
        line = t('live.readyLimited', {
          perLive: minutes(state.maxSeconds),
          left: minutes(state.dailySecondsLeft ?? state.maxSeconds),
        })
      }
      buttons.push(startButton('start', t('live.start')))
      break
    }
    case 'starting':
      line = t('live.starting')
      buttons.push(stopButton)
      break
    case 'awaitingVideo':
      line = t('live.awaitingVideo')
      buttons.push(stopButton)
      break
    case 'reconnecting':
      line = t('live.reconnecting')
      buttons.push(stopButton)
      break
    case 'live':
      buttons.push(stopButton)
      if (state.canOpenPage) {
        buttons.push(
          <Button
            key="page"
            appearance="subtle"
            size="small"
            disabled={busy}
            onClick={() => run(liveOpenPage)}
          >
            {t('live.openPage')}
          </Button>,
        )
      }
      break
    case 'ended':
      line = t(`live.end.${state.end ?? 'other'}`)
      buttons.push(startButton('retry', t('live.retry')))
      break
  }

  let onAir: ReactNode = null
  if (state.phase === 'live') {
    const endsAt = parseTime(state.endsAt)
    const startedAt = parseTime(state.startedAt)
    let clockText: string | null = null
    if (endsAt !== null) {
      clockText = t('live.remaining', { clock: formatClock(Math.ceil((endsAt - now) / 1000)) })
    } else if (startedAt !== null) {
      clockText = t('live.elapsed', { clock: formatClock(Math.floor((now - startedAt) / 1000)) })
    }
    onAir = (
      <div className={s.row}>
        <Body1>
          <span aria-hidden className={s.dot}>
            ●{' '}
          </span>
          {t('live.onAir')}
        </Body1>
        {clockText && <Body1>{clockText}</Body1>}
        <Caption1 className={s.muted}>{t('live.viewers', { count: state.viewers })}</Caption1>
      </div>
    )
  }

  return (
    <div
      className={state.phase === 'live' ? `${s.card} ${s.cardLive}` : s.card}
      data-testid="live-broadcast-card"
    >
      <Subtitle2>{t('live.title')}</Subtitle2>
      {onAir}
      {line && <Body1>{line}</Body1>}
      {hint && <Caption1 className={s.muted}>{hint}</Caption1>}
      {buttons.length > 0 && <div className={s.row}>{buttons}</div>}
    </div>
  )
}
