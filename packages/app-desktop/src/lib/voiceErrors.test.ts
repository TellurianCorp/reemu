import { describe, expect, it } from 'vitest'
import { voiceErrorKey } from './voiceErrors'

describe('voiceErrorKey', () => {
  it('maps each code to its text', () => {
    expect(voiceErrorKey('busy')).toBe('voice.busy')
    expect(voiceErrorKey('voice_paused')).toBe('voice.errors.paused')
    expect(voiceErrorKey('no_microphone')).toBe('voice.errors.micDenied')
    expect(voiceErrorKey('audio_failed')).toBe('voice.errors.micDenied')
    expect(voiceErrorKey('account_muted')).toBe('netplay.errors.account_muted')
    expect(voiceErrorKey('connect_failed')).toBe('voice.errors.failed')
    expect(voiceErrorKey('whatever')).toBe('voice.errors.failed')
    expect(voiceErrorKey(undefined)).toBe('voice.errors.failed')
  })

  it('never reveals a block', () => {
    expect(voiceErrorKey('blocked')).toBe('voice.errors.notFriends')
    expect(voiceErrorKey('not_friends')).toBe('voice.errors.notFriends')
  })

  it('reports a call that ended meanwhile only when answering', () => {
    expect(voiceErrorKey('not_ringing', { answering: true })).toBe('voice.callEndedMeanwhile')
    expect(voiceErrorKey('not_ringing')).toBe('voice.errors.failed')
  })
})
