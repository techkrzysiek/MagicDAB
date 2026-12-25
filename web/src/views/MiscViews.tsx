import { memo, useLayoutEffect, useRef, useState, type CSSProperties, type ReactNode } from 'react'
import { ArrowDown, Download } from 'lucide-react'
import { useStore } from '../store'
import { useT } from '../i18n'
import { ViewHeader, Markdown, safeUrl } from '../components/common'
import type { LogLine } from '../types'
import { downloadFile } from '../ws'
import { androidApp, desktop } from '../desktop'

// Parts of a log message worth a colour of their own. Addresses and client
// numbers get a colour of their own each (the same one every time), so one
// listener can be followed down the log.
const TOKEN = new RegExp(
  [
    String.raw`(?<url>https?://[^\s"'<>)]+)`,
    String.raw`(?<ip4>\b(?:25[0-5]|2[0-4]\d|1?\d?\d)(?:\.(?:25[0-5]|2[0-4]\d|1?\d?\d)){3}(?::\d{1,5})?\b)`,
    String.raw`(?<ip6>(?<![\w:.])\[?(?:[0-9a-fA-F]{0,4}:){2,7}[0-9a-fA-F]{0,4}\]?(?::\d{1,5})?(?![\w:]))`,
    String.raw`(?<client>\bclient \d+\b)`,
    String.raw`(?<quote>"[^"\n]{0,300}")`,
    String.raw`(?<freq>\b\d+(?:[.,]\d+)?\s?[kM]Hz\b)`,
    String.raw`(?<chan>\b(?:(?:[5-9]|1[0-3])[A-F]|N(?:1\d|[1-9]))\b)`,
    String.raw`(?<num>[-+−]?\b\d+(?:[.,]\d+)?(?:\s?(?:%|(?:dBFS|dBf|dBm|dB|ms|ppm|kbit/s|kbps|Hz|min|s|h)\b)|\b))`,
    String.raw`(?<bad>\b(?:errors?|failed|fails|refused|lost|banned|kicked|disconnected|interrupted|timeout|timed out|overrun|stalls?|spamming)\b)`,
    String.raw`(?<good>\b(?:connected|synchronised|aligned|restored)\b)`,
  ].join('|'),
  'gi',
)

function hue(text: string): number {
  let h = 2166136261
  for (let i = 0; i < text.length; i++) h = Math.imul(h ^ text.charCodeAt(i), 16777619)
  return (h >>> 0) % 360
}

function colourise(message: string): ReactNode[] {
  const out: ReactNode[] = []
  let last = 0
  for (const m of message.matchAll(TOKEN)) {
    const g = m.groups ?? {}
    const kind = Object.keys(g).find((k) => g[k] !== undefined)
    const text = m[0]
    // (a colon pair alone, like "12:30:05" or "a::b", is not an IPv6 address)
    if (kind === 'ip6' && !(text.includes('::') || text.split(':').length > 5)) continue
    if (kind === 'ip6' && (text.match(/[0-9a-fA-F]/g) ?? []).length < 3) continue
    // (channels are written in capitals: "8d" is a hexadecimal number)
    if (kind === 'chan' && text !== text.toUpperCase()) continue
    if (m.index > last) out.push(message.slice(last, m.index))
    const at = out.length
    if (kind === 'ip4' || kind === 'ip6' || kind === 'client') {
      const id = kind === 'client' ? text : text.replace(/^\[|\]?(:\d+)?$/g, '')
      out.push(
        <span key={at} className={'lg-' + (kind === 'client' ? 'client' : 'ip')} style={{ '--h': hue(id) } as CSSProperties}>
          {text}
        </span>,
      )
    } else {
      out.push(
        <span key={at} className={'lg-' + kind}>
          {text}
        </span>,
      )
    }
    last = m.index + text.length
  }
  if (last < message.length) out.push(message.slice(last))
  return out
}

// (lines keep their identity in the store: an id each, so a new line does not
// redraw the thousand before it)
const ids = new WeakMap<LogLine, number>()
let nextId = 0
const idOf = (l: LogLine) => {
  let id = ids.get(l)
  if (id === undefined) ids.set(l, (id = nextId++))
  return id
}

const LogRow = memo(function LogRow({ line }: { line: LogLine }) {
  return (
    <div className={'lg-line ' + line.level}>
      <span className="lg-time">{line.time}</span> <span className={'lg-level ' + line.level}>{line.level.padEnd(5)}</span>{' '}
      <span className="lg-target">[{line.target}]</span> {colourise(line.message)}
    </div>
  )
})

/** The lines the page has as a text file (a server without a log file of its
 *  own, e.g. Docker: what it sent since the page opened, as shown). */
function saveLines(lines: LogLine[]) {
  const text = lines.map((l) => `${l.time} ${l.level.padEnd(5)} [${l.target}] ${l.message}`).join('\n') + '\n'
  const d = new Date()
  const p = (n: number) => String(n).padStart(2, '0')
  const a = document.createElement('a')
  a.href = URL.createObjectURL(new Blob([text], { type: 'text/plain;charset=utf-8' }))
  a.download = `magicdab-${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}_${p(d.getHours())}${p(d.getMinutes())}.log`
  a.click()
  setTimeout(() => URL.revokeObjectURL(a.href), 10_000)
}

export function LogView() {
  const t = useT()
  const lines = useStore((s) => s.logLines)
  const logFile = androidApp || desktop
  const box = useRef<HTMLDivElement>(null)
  // Scrolled up: the lines stay as they were until the end is reached again
  // (new lines do not pull the view down nor shift what is being read).
  const [held, setHeld] = useState<LogLine[] | null>(null)
  const shown = held ?? lines
  useLayoutEffect(() => {
    const el = box.current
    if (el && !held) el.scrollTop = el.scrollHeight
  }, [lines, held])
  const onScroll = () => {
    const el = box.current
    if (!el) return
    const atEnd = el.scrollHeight - el.scrollTop - el.clientHeight < 24
    if (atEnd && held) setHeld(null)
    else if (!atEnd && !held) setHeld(lines)
  }
  let fresh = 0
  if (held) {
    const i = held.length ? lines.lastIndexOf(held[held.length - 1]) : -1
    fresh = i < 0 ? lines.length : lines.length - 1 - i
  }
  return (
    <>
      <ViewHeader />
      <div className="view-body log-view" ref={box} onScroll={onScroll}>
        {/* (where the program writes its log into a file: the phone, Windows; to send on after a drive) */}
        {/* (elsewhere the lines the page has) */}
        <button className="btn log-save" onClick={() => (logFile ? downloadFile('log', 'magicdab.log') : saveLines(lines))}>
          <Download size={14} /> {t('log_save')}
        </button>
        {shown.map((l) => (
          <LogRow key={idOf(l)} line={l} />
        ))}
        {held && fresh > 0 && (
          <button className="log-jump" title={t('log_jump_end')} aria-label={t('log_jump_end')} onClick={() => setHeld(null)}>
            <ArrowDown /> {fresh}
          </button>
        )}
      </div>
    </>
  )
}

export function AboutView() {
  const t = useT()
  const hello = useStore((s) => s.hello)
  return (
    <>
      <ViewHeader />
      <div className="view-body">
        {(hello?.stationName && hello.stationName !== 'MagicDAB') || hello?.description ? (
          <div className="server-desc">
            <div className="section-title">{hello?.stationName}</div>
            {hello?.description && (
              <p>
                <Markdown text={hello.description} />
              </p>
            )}
          </div>
        ) : null}
        <div className="section-title">MagicDAB</div>
        <p>
          {t('version')}: {hello?.version}, © 2026 techkrzysiek
        </p>
        <p>
          Web based DAB/DAB+ receiver written from scratch (OFDM demodulator, FIC/MSC, DAB+, PAD/MOT, TII). MagicDAB is
          free software under the{' '}
          <a href="https://www.gnu.org/licenses/agpl-3.0.html" target="_blank" rel="noreferrer">
            GNU Affero General Public License v3
          </a>{' '}
          or later.
        </p>
        {hello?.sourceUrl && (
          <p>
            {t('source_code')}:{' '}
            <a href={safeUrl(hello.sourceUrl)} target="_blank" rel="noreferrer">
              {hello.sourceUrl}
            </a>
          </p>
        )}
        <p className="hint">
          Uses: faad2 (AAC), minimp3 (MP2), libopus, librtlsdr, librdsparser (RDS), React, Leaflet, lucide icons,
          flag-icons (licenses: THIRD-PARTY.md). Map data © OpenStreetMap contributors.
        </p>
      </div>
    </>
  )
}

