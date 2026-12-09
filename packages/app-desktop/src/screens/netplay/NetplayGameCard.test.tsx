// @vitest-environment happy-dom
import { FluentProvider, webDarkTheme } from '@fluentui/react-components'
import { act, type ReactNode } from 'react'
import { createRoot } from 'react-dom/client'
import { describe, expect, it } from 'vitest'
import '../../i18n'
import { NetplayGameCard } from './NetplayGameCard'

;(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true

async function mount(ui: ReactNode) {
  const host = document.createElement('div')
  document.body.appendChild(host)
  const root = createRoot(host)
  await act(async () => {
    root.render(<FluentProvider theme={webDarkTheme}>{ui}</FluentProvider>)
  })
  return {
    host,
    rerender: async (next: ReactNode) => {
      await act(async () => {
        root.render(<FluentProvider theme={webDarkTheme}>{next}</FluentProvider>)
      })
    },
    unmount: async () => {
      await act(async () => root.unmount())
      host.remove()
    },
  }
}

describe('NetplayGameCard', () => {
  it('shows the verified line and the mismatch note', async () => {
    const { host, unmount } = await mount(
      <NetplayGameCard
        coreId="snes9x"
        coreVersion="1.62"
        verified={{
          coreId: 'snes9x',
          libraryVersion: '1.63',
          testedOn: '2026-12-01',
          notes: '',
        }}
        gameIdKnown
      />,
    )
    expect(host.textContent).toContain('Verificado na 1.63')
    expect(host.textContent).toContain('diferente da verificada')
    await unmount()
  })

  it('shows the no-game-id note only when gameIdKnown is false', async () => {
    const verified = {
      coreId: 'snes9x',
      libraryVersion: '1.63',
      testedOn: '2026-12-01',
      notes: '',
    }
    const { host, rerender, unmount } = await mount(
      <NetplayGameCard
        coreId="snes9x"
        coreVersion="1.63"
        verified={verified}
        gameIdKnown={null}
      />,
    )
    expect(host.textContent).not.toContain('não vira cartão no feed')

    await rerender(
      <NetplayGameCard
        coreId="snes9x"
        coreVersion="1.63"
        verified={verified}
        gameIdKnown
      />,
    )
    expect(host.textContent).not.toContain('não vira cartão no feed')

    await rerender(
      <NetplayGameCard
        coreId="snes9x"
        coreVersion="1.63"
        verified={verified}
        gameIdKnown={false}
      />,
    )
    expect(host.textContent).toContain('não vira cartão no feed')
    await unmount()
  })
})
