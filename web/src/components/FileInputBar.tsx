import { useEffect, useState } from 'react'
import { FileAudio, Pause, Play } from 'lucide-react'
import { useStore } from '../store'
import { useT } from '../i18n'
import { send } from '../ws'
import { player } from '../audio/player'
import { tuningLocked } from '../actions'
import { formatDuration } from '../util'

const SEEK_KEYS = ['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown', 'Home', 'End', 'PageUp', 'PageDown']

/**
 * The main receiver plays an IQ recording (Settings > Input device): which
 * one, where in it (drag to move), stop and go on. Everyone hears it, so
 * whoever may tune moves it; the others see where it is.
 */
export function FileInputBar() {
  const t = useT()
  const dev = useStore((s) => (s.state?.slot ? null : (s.state?.device ?? null)))
  const dx = useStore((s) => s.state?.playbackInfo ?? null)
  const position = useStore((s) => s.signal?.position ?? null)
  // (from the state: signal messages stop while the recording stands)
  const paused = useStore((s) => !!s.state?.device?.paused)
  const locked = useStore((s) => tuningLocked(s))
  // what the slider shows while dragged, and for a moment after a move (the
  // receiver's position comes with its next signal message)
  const [drag, setDrag] = useState<number | null>(null)
  const [moved, setMoved] = useState<{ to: number } | null>(null)
  useEffect(() => {
    // (a recording that stands sends no position: the place moved to stays)
    if (!moved || paused) return
    const i = setTimeout(() => setMoved(null), 1500)
    return () => clearTimeout(i)
  }, [moved, paused])
  if (!dev || dev.kind !== 'rawfile' || dx) return null
  const duration = dev.duration
  const commit = (to: number) => {
    setDrag(null)
    setMoved({ to })
    send({ type: 'fileInput', action: 'seek', seconds: to })
    // (what is buffered is the old place)
    player.flush()
  }
  const at = drag ?? moved?.to ?? position ?? 0
  return (
    <div className="playback-bar">
      <FileAudio size={16} className="pb-icon" />
      <span className="pb-what" title={dev.name}>
        <b>{t('file_input_title')}</b> {dev.name}
      </span>
      <button
        className="btn"
        disabled={locked}
        onClick={() => send({ type: 'fileInput', action: paused ? 'play' : 'pause' })}
        title={paused ? t('file_input_play') : t('file_input_pause')}
        aria-label={paused ? t('file_input_play') : t('file_input_pause')}
      >
        {paused ? <Play size={14} /> : <Pause size={14} />}
      </button>
      {duration ? (
        <>
          <input
            className="pb-seek"
            type="range"
            min={0}
            max={duration}
            step={1}
            disabled={locked}
            value={Math.min(at, duration)}
            aria-label={t('playback_seek')}
            onChange={(e) => setDrag(parseFloat(e.target.value))}
            onPointerUp={(e) => commit(parseFloat((e.target as HTMLInputElement).value))}
            onKeyUp={(e) => {
              if (SEEK_KEYS.includes(e.key)) commit(parseFloat((e.target as HTMLInputElement).value))
            }}
          />
          <span className="pb-time">
            {formatDuration(at)} / {formatDuration(duration)}
          </span>
        </>
      ) : null}
    </div>
  )
}
