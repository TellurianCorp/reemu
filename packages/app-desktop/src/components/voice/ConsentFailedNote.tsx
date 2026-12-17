import { Caption1, makeStyles, tokens } from '@fluentui/react-components'
import type { JSX } from 'react'
import { useTranslation } from 'react-i18next'

const useStyles = makeStyles({
  note: { color: tokens.colorPaletteRedForeground1 },
  // Vazia, a região fica fora do fluxo (não ocupa o `gap` de quem a contém),
  // mas continua na página.
  idle: {
    position: 'absolute',
    width: '1px',
    height: '1px',
    overflow: 'hidden',
    clipPath: 'inset(50%)',
    whiteSpace: 'nowrap',
  },
})

/**
 * A linha curta de quando o consentimento da voz falhou (rede, chaveiro,
 * tempo esgotado), no lugar onde a pessoa clicou. Cancelar ou recusar não
 * mostra nada: foi escolha dela. A região de alerta existe desde o começo e
 * só o texto muda: um alerta que já nasce com o texto em geral não é
 * anunciado (MDN, ARIA `alert` role).
 */
export function ConsentFailedNote({ show }: { show: boolean }): JSX.Element {
  const { t } = useTranslation()
  const s = useStyles()
  return (
    <Caption1
      role="alert"
      className={show ? s.note : s.idle}
      data-testid={show ? 'voice-consent-failed' : undefined}
    >
      {show ? t('voice.errors.consentFailed') : null}
    </Caption1>
  )
}
