import { useCallback, useEffect, useRef, useState } from 'react'

const STORAGE_KEY = 'oai_queue_chime'

function createAudioContext(): AudioContext | null {
  const Ctor = window.AudioContext ?? (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext
  return Ctor ? new Ctor() : null
}

function playChime(audio: AudioContext) {
  const now = audio.currentTime
  for (const [index, frequency] of [1318.5, 1760].entries()) {
    const oscillator = audio.createOscillator()
    const gain = audio.createGain()
    const start = now + index * 0.16
    oscillator.type = 'sine'
    oscillator.frequency.value = frequency
    gain.gain.setValueAtTime(0.0001, start)
    gain.gain.exponentialRampToValueAtTime(0.25, start + 0.02)
    gain.gain.exponentialRampToValueAtTime(0.0001, start + 0.24)
    oscillator.connect(gain).connect(audio.destination)
    oscillator.start(start)
    oscillator.stop(start + 0.24)
  }
}

/**
 * Plays a chime when `runningCount` drops from ≥1 to 0 (the queue just finished).
 * Returns the persisted on/off toggle (default on).
 */
export function useQueueDoneChime(runningCount: number) {
  const [enabled, setEnabledState] = useState(() => localStorage.getItem(STORAGE_KEY) !== 'off')
  const previousCount = useRef(runningCount)
  const audioRef = useRef<AudioContext | null>(null)

  // Unlock from a page gesture so the chime can play after the tab is hidden.
  useEffect(() => {
    const unlock = () => {
      try {
        audioRef.current ??= createAudioContext()
        const audio = audioRef.current
        if (audio && audio.state !== 'running') void audio.resume().catch(() => {})
      } catch {
        // Audio is best-effort.
      }
    }
    window.addEventListener('pointerdown', unlock, { once: true })
    window.addEventListener('click', unlock, { once: true })
    return () => {
      window.removeEventListener('pointerdown', unlock)
      window.removeEventListener('click', unlock)
      const audio = audioRef.current
      audioRef.current = null
      if (audio) void audio.close().catch(() => {})
    }
  }, [])

  useEffect(() => {
    const finished = previousCount.current > 0 && runningCount === 0
    previousCount.current = runningCount
    if (!finished || !enabled) return

    try {
      audioRef.current ??= createAudioContext()
      const audio = audioRef.current
      if (!audio) return
      if (audio.state !== 'running') void audio.resume().catch(() => {})
      playChime(audio)
    } catch {
      // Audio is best-effort.
    }
  }, [enabled, runningCount])

  const setEnabled = useCallback((on: boolean) => {
    setEnabledState(on)
    localStorage.setItem(STORAGE_KEY, on ? 'on' : 'off')
  }, [])

  return [enabled, setEnabled] as const
}
