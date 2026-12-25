// WebSocket connection to the MagicDAB server.
import { useStore, save, sessionGet, sessionSet } from './store'
import type { JmlObject, LogoVariant, MonitorData, Stats, StatsPoint, TrafficEvent } from './types'
import { desktopToken, saveInApp } from './desktop'
import { dlsKey } from './util'
import { restartChat } from './chat'
import { player } from './audio/player'
import { audioCodec, onSpeaker, speakerSettings } from './audio/speaker'
import { told } from './audio/shared'
import { recordEncoded, recordingActive } from './audio/recorder'

let socket: WebSocket | null = null
/** A station named by the page's address (?sid=<SId in hex>[&channel=<CH>]): a program that shows
 *  this page in a frame, a monitor for example, opens it on that station. Taken once, when connected. */
let linked: { sid: number; channel?: string } | null = (() => {
  const q = new URLSearchParams(location.search)
  const sid = parseInt(q.get('sid') ?? '', 16)
  return Number.isFinite(sid) && sid > 0 ? { sid, channel: q.get('channel')?.toUpperCase() || undefined } : null
})()
let retry = 0
let retryTimer = 0
const textDecoder = new TextDecoder()

export function send(msg: Record<string, unknown>) {
  if (socket && socket.readyState === WebSocket.OPEN) socket.send(JSON.stringify(msg))
}

function wsUrl() {
  const proto = location.protocol === 'https:' ? 'wss:' : 'ws:'
  const base = location.pathname.replace(/[^/]*$/, '')
  return `${proto}//${location.host}${base}ws`
}

/**
 * Reload when the server has a newer UI build than the one running (after a
 * deploy, or when a browser served an outdated index.html from its cache).
 */
async function checkUiVersion() {
  const mine = document.querySelector<HTMLScriptElement>('script[type="module"][src]')?.getAttribute('src')
  if (!mine) return
  try {
    const html = await (await fetch(location.pathname.replace(/[^/]*$/, '') + 'index.html', { cache: 'no-store' })).text()
    const current = html.match(/<script[^>]+type="module"[^>]+src="([^"]+)"/)?.[1]
    if (!current || current === mine) return
    const key = 'magicdab-reloaded-for'
    let done: string | null = null
    try {
      done = sessionStorage.getItem(key)
      sessionStorage.setItem(key, current)
    } catch {
      /* storage unavailable */
    }
    if (done === current) return
    // reloading stops the audio (browsers need a tap to start it again)
    if (useStore.getState().audioEnabled) useStore.getState().set({ uiUpdate: true })
    else location.reload()
  } catch {
    /* offline or proxy without index.html: keep running */
  }
}

// a new interface can come without a restart of the server, so without a new
// connection: look every 5 minutes, and when the page is shown again
setInterval(checkUiVersion, 5 * 60_000)
document.addEventListener('visibilitychange', () => {
  if (document.visibilityState === 'visible') checkUiVersion()
})

/**
 * A page out of sight (screen off, app in the background, another tab) draws
 * nothing: the frequent measurements are taken in only now and then (the
 * phone's battery), the sound and the station's texts as they come.
 */
const HIDDEN_EVERY_MS = 5000
const hiddenSeen = new Map<string, number>()
function skipWhileHidden(m: any): boolean {
  if (!document.hidden) return false
  if (m.type !== 'signal' && m.type !== 'stats' && m.type !== 'tiiPairs' && m.type !== 'serverStats') return false
  const key = m.type === 'stats' ? `stats ${m.sid}` : m.type
  const now = Date.now()
  if (now - (hiddenSeen.get(key) ?? 0) < HIDDEN_EVERY_MS) return true
  hiddenSeen.set(key, now)
  return false
}

function handleText(m: any) {
  if (skipWhileHidden(m)) return
  const st = useStore.getState()
  switch (m.type) {
    case 'hello':
      // at the gate of a private server (not let in, or not any more): nothing of the receiver is shown
      if (m.private && !m.admin && !m.tuner) toGate()
      st.set({ hello: m, admin: m.admin, tuner: !!m.tuner })
      checkUiVersion()
      break
    case 'enter': {
      // the gate of a private server: the token of the login is kept for reconnects, never the password
      keepSession(m)
      st.set({
        admin: !!m.admin,
        tuner: !!m.tuner,
        chatToken: m.chatToken ?? st.chatToken,
        gate: { pending: null, error: !m.ok && !m.locked, locked: !!m.locked },
      })
      break
    }
    case 'speaker':
      onSpeaker(m)
      break
    case 'stillHere':
      st.set({ stillHere: m.ask === false ? null : { seconds: Number(m.seconds) || 60, at: Date.now() } })
      break
    case 'tuneLogin':
      // (on a private server a trusted listener gets a token for the chat)
      st.set({ tuner: !!m.tuner, ...(m.ok && m.chatToken ? { chatToken: m.chatToken } : {}) })
      keepSession(m)
      if (!m.ok) {
        // a kept login that no longer works
        sessionSet('magicdab.tunesession', null)
        // (too many wrong ones: the server says so in a notice; a kept login that ended: tuning is locked again, no more)
        if (st.tuneOpen) st.set({ tuneError: true })
        else if (!m.locked && !resumed.tune) st.notify('error', 'tune_failed')
      }
      resumed.tune = false
      break
    case 'listenerList':
      st.set({ listenerList: { clients: m.clients ?? [], self: m.self } })
      break
    case 'monitor': {
      // (the history: 10 minutes of short-term loudness per station; the first message brings the minute before)
      const data = m as MonitorData
      const now = Date.now() / 1000
      const hist: Record<string, [number, number | null][]> = { ...st.monitorHistory }
      const sig: Record<string, [number, number | null, number | null, number | null][]> = { ...st.monitorSignal }
      for (const mux of data.multiplexes ?? []) {
        const q = mux.quality
        let h = sig[mux.channel] ?? []
        if (q?.history?.length) {
          const seed = q.history.map(([ago, snr, fic]) => [now - ago, snr, fic, null] as [number, number | null, number | null, number | null])
          h = [...h.filter((p) => p[0] < seed[0][0]), ...seed]
        } else {
          const fic = mux.signal?.fibErrorRate
          h = [...h, [now, mux.signal?.synced && (mux.source === 'tuner' || mux.source === 'file') ? mux.signal?.snr ?? null : null, fic == null ? null : fic * 100, q?.auErrorPercent60 ?? null]]
        }
        sig[mux.channel] = h.filter((p) => p[0] > now - 600)
        for (const s of mux.services ?? []) {
          if (!s.audio) continue
          const key = `${mux.channel}/${s.sid}`
          let h = hist[key] ?? []
          if (s.audio.history?.length) {
            const n = s.audio.history.length
            const seed = s.audio.history.map((v, i) => [now - (n - 1 - i), v] as [number, number | null])
            h = [...h.filter((p) => p[0] < seed[0][0]), ...seed]
          } else {
            h = [...h, [now, s.audio.shortTerm]]
          }
          hist[key] = h.filter((p) => p[0] > now - 600)
        }
      }
      st.set({ monitor: data, monitorHistory: hist, monitorSignal: sig })
      break
    }
    case 'apiTokens':
      st.set({ apiTokens: m.tokens ?? [], apiCreated: m.created ?? null })
      break
    case 'state':
      st.set({ state: m, listeners: m.listeners })
      break
    case 'spiDocs': {
      // drop cached XML of documents that were replaced
      const known = new Map(st.spiDocs.map((d) => [d.id, d.received]))
      const xml = { ...st.spiDocXml }
      for (const d of m.docs) if (known.get(d.id) !== d.received) delete xml[d.id]
      st.set({ spiDocs: m.docs, spiDocXml: xml, spiHealth: m.health ?? {} })
      break
    }
    case 'update':
      st.set({ update: m })
      break
    case 'gallery': {
      // pictures of slides no longer kept
      const keep = new Set<number>(m.slides.map((x: { id: number }) => x.id))
      const urls: Record<number, string> = {}
      for (const [id, url] of Object.entries(st.galleryUrls)) {
        if (keep.has(+id)) urls[+id] = url
        else URL.revokeObjectURL(url)
      }
      st.set({ gallery: { sid: m.sid, slides: m.slides }, galleryUrls: urls })
      break
    }
    case 'tunnelStatus':
      st.set({ tunnelStatus: m.status })
      break
    case 'gpsStatus':
      st.set({ gpsStatus: m.status })
      break
    case 'serverMap':
      st.set({ serverMapStatus: m.status })
      break
    case 'dataProgress':
      st.set({ dataProgress: m.items })
      break
    case 'spiDoc':
      st.set({ spiDocXml: { ...st.spiDocXml, [m.id]: m.xml } })
      break
    case 'signal': {
      const hist = st.snrHistory
      const now = Date.now() / 1000
      const next = m.synced ? [...hist, { t: now, snr: m.snr }].filter((p) => now - p.t < 600) : hist
      st.set({ signal: m, snrHistory: next })
      break
    }
    case 'ensemble':
      if (m.channel !== st.ensemble.channel) st.set({ dlsAll: {}, reconfig: null })
      // slides and texts belong to a multiplex: another one may not carry them
      if (m.channel !== st.ensemble.channel || (m.eid != null && st.ensemble.eid != null && m.eid !== st.ensemble.eid)) {
        for (const d of Object.values(st.services)) {
          for (const old of [d?.slide?.url, d?.visSlide?.url]) if (old) setTimeout(() => URL.revokeObjectURL(old), 1000)
        }
        st.set({ services: {} })
      }
      // Journaline and traffic messages too: the new multiplex's, asked for again
      if (m.channel !== st.ensemble.channel || (m.eid != null && m.eid !== st.ensemble.eid)) {
        st.set({ journaline: {}, tpeg: {} })
        if (subs.journaline || subs.traffic) setTimeout(resubscribe, 3000)
      }
      st.set({ ensemble: m })
      break
    case 'serviceList':
      st.set({ serviceList: m.ensembles })
      break
    case 'time':
      st.set({ time: { utc: m.utc, lto: m.lto ?? 0, at: Date.now() } })
      break
    case 'tii':
      st.set({ tii: m })
      break
    case 'heardTx':
      st.set({ heardTx: { rows: m.rows, offset: m.now - Date.now() / 1000 } })
      break
    case 'follow':
      st.set({ follow: m })
      break
    case 'tiiPairs':
      st.set({ tiiPairs: m.pairs })
      break
    case 'listeners':
      st.set({ listeners: m.count })
      break
    case 'reconfig':
      // (the time as seen here: the clocks of server and page may differ)
      st.set({
        reconfig:
          m.inMs != null ? { flags: m.flags, switchAt: Date.now() + m.inMs, doneAt: null } : { flags: m.flags, switchAt: null, doneAt: Date.now() },
      })
      break
    case 'dxResults':
      st.set({ dxResults: m.results ?? [] })
      break
    case 'dxRows': {
      // (rows that changed since the whole list, and new ones)
      const rows = new Map(st.dxResults.map((r) => [r.id, r]))
      for (const r of m.rows ?? []) rows.set(r.id, r)
      st.set({ dxResults: [...rows.values()] })
      break
    }
    case 'dxHidden':
      st.set({ dxHidden: { transmitters: m.transmitters ?? [], multiplexes: m.multiplexes ?? [] } })
      break
    case 'rawRecord':
      st.set({ rawRecord: m })
      break
    case 'pickedFile':
      st.set({ picked: { path: m.path ?? null, at: Date.now() } })
      break
    case 'dxrec': {
      // (progress messages come without the list: it stays)
      const { type: _t, ...rest } = m
      const keep = st.dxrec && rest.recordings === undefined ? { recordings: st.dxrec.recordings, usedMb: st.dxrec.usedMb } : {}
      st.set({ dxrec: { ...st.dxrec, ...keep, ...rest } })
      break
    }
    case 'logos': {
      const logos: Record<string, LogoVariant[]> = m.logos ?? {}
      // pictures of logos no longer listed, or received anew (a station's new
      // logo keeps the place of the old one), are released
      const version = (l: Record<string, LogoVariant[]>) =>
        new Map(Object.values(l).flatMap((vs) => vs.map((v) => [v.id, `${v.received}:${v.size}`] as const)))
      const listed = version(logos)
      const before = version(st.logos)
      const logoUrls = { ...st.logoUrls }
      for (const [id, url] of Object.entries(logoUrls)) {
        if (!listed.has(id) || listed.get(id) !== before.get(id)) {
          URL.revokeObjectURL(url)
          delete logoUrls[id]
          requested.delete(id)
        }
      }
      st.set({ logos: m.logos ?? {}, texts: m.texts ?? {}, logoUrls })
      break
    }
    case 'select': {
      const cur = st.selected
      // the server's choice for new clients: after a reconnect (e.g. a server
      // restart) the own one stays, unless the multiplex does not have it
      const known = !st.ensemble.valid || st.ensemble.services?.some((x) => x.sid === cur?.sid)
      if (m.reason === 'initial' && cur && known) break
      if (!cur || cur.sid !== m.sid || cur.scids !== m.scids) {
        dropSlide(m.sid)
        if (cur?.sid === m.sid) dropComponent(m.sid)
        st.set({ selected: { sid: m.sid, scids: m.scids } })
        save('selected', { sid: m.sid, scids: m.scids })
        // (auto: the server's choice, no action of the listener)
        send({ type: 'select', sid: m.sid, scids: m.scids, auto: true })
      }
      break
    }
    case 'dls':
      st.setService(m.sid, { dls: { text: m.text, tags: m.tags, itemToggle: m.itemToggle, itemRunning: m.itemRunning } })
      st.set({ dlsAll: { ...st.dlsAll, [dlsKey(m.sid, m.scids)]: m.text } })
      break
    case 'epgIndex':
      st.set({ epgIndex: m.services ?? {}, epgIndexNet: m.radiodns ?? {} })
      break
    case 'epg':
      st.set({ epg: { ...st.epg, [m.sid]: m.programmes ?? [] }, epgNet: { ...st.epgNet, [m.sid]: m.radiodns ?? [] } })
      break
    case 'changeLog':
      st.set({ changeLog: m.events ?? [] })
      break
    case 'annLog':
      st.set({ annLog: m.entries ?? [] })
      break
    case 'stationListeners':
      st.set({ stationListeners: Object.fromEntries((m.counts ?? []) as [number, number][]), stationListenersOwn: m.own ?? null, stationListenersOn: !!m.on })
      break
    case 'change':
      st.set({ changeLog: [m.event, ...st.changeLog].slice(0, 500) })
      break
    case 'changeReport': {
      // (the report of a new multiplex onto its event)
      const e = m.event
      st.set({ changeLog: st.changeLog.map((x) => (x.time === e.time && x.channel === e.channel && x.eid === e.eid ? e : x)) })
      break
    }
    case 'journaline': {
      // (all: what the server knows of that component, replacing the rest)
      const key = `${m.sid}:${m.scids}`
      const objs: Record<number, JmlObject> = m.all ? {} : { ...(st.journaline[key] ?? {}) }
      for (const o of (m.objects ?? []) as JmlObject[]) objs[o.id] = o
      for (const id of (m.removed ?? []) as number[]) delete objs[id]
      st.set({ journaline: { ...st.journaline, [key]: objs } })
      break
    }
    case 'tpeg': {
      const events: Record<string, TrafficEvent> = m.all ? {} : { ...st.tpeg }
      for (const e of (m.events ?? []) as TrafficEvent[]) events[e.key] = e
      for (const k of (m.removed ?? []) as string[]) delete events[k]
      st.set({ tpeg: events })
      break
    }
    case 'dlsAll':
      st.set({ dlsAll: { ...st.dlsAll, [dlsKey(m.sid, m.scids)]: m.text } })
      break
    case 'dlsAllBulk':
      // ("SId", "SId:SCIdS" for a secondary component)
      st.set({ dlsAll: { ...(m.lines ?? {}) } })
      break
    case 'audioFormat':
      st.setService(m.sid, { format: m })
      break
    case 'stats':
      st.setService(m.sid, { stats: m })
      break
    case 'fm':
      st.set({ fm: m })
      break
    case 'fmScan':
      st.set({ fmScan: m.points ?? [] })
      break
    case 'linking':
      st.set({ linking: m })
      break
    case 'linkInfo':
      st.set({ linkInfo: m })
      break
    case 'visText':
      st.setService(m.sid, { visText: m.text })
      break
    case 'slideProgress': {
      const p = m.progress
      const old = st.services[m.sid]?.slideProgress
      st.setService(m.sid, {
        slideProgress: p?.size
          ? { bytes: p.bytes, size: p.size, name: p.contentName, at: Date.now() }
          : old && { ...old, bytes: old.size, done: true },
      })
      break
    }
    case 'ticket':
      // a download asked for by downloadFile: its address works once
      if (typeof m.ticket === 'string' && m.for === 'carousel' && typeof m.name === 'string') {
        void fetchCarousel(m.name, m.ticket)
      } else if (typeof m.ticket === 'string' && m.for === 'log') {
        void fetchLog(m.ticket)
      } else if (typeof m.ticket === 'string' && (m.for === 'raw' || m.for === 'dxrec') && typeof m.name === 'string') {
        const a = document.createElement('a')
        a.href = `${location.pathname.replace(/[^/]*$/, '')}${m.for}/${encodeURIComponent(m.name)}?ticket=${encodeURIComponent(m.ticket)}`
        a.download = m.name
        document.body.appendChild(a)
        a.click()
        a.remove()
      }
      break
    case 'login':
      st.set({ admin: !!m.admin, chatToken: m.chatToken ?? null })
      keepSession(m)
      if (!m.ok) {
        // a kept login that no longer works (ended by a new password, or not used for long)
        sessionSet('magicdab.session', null)
        if (st.loginOpen) st.set({ loginError: true })
        else st.notify(resumed.login ? 'warning' : 'error', resumed.login ? 'login_expired' : 'login_failed')
      }
      resumed.login = false
      break
    case 'settings':
      st.set({ settings: m })
      break
    case 'notice':
      st.notify(m.level, m.message)
      break
    case 'pong': {
      const t = Number(m.t)
      if (!isFinite(t)) break
      if (t === pingOut) pingOut = null
      waitingSince = null
      st.set({ latency: { ms: Math.max(0, Math.round(performance.now() - t)), late: false } })
      break
    }
    case 'serverStats': {
      const { history, ...stats } = m as Stats & { history?: StatsPoint[] }
      let points = history ?? st.statsHistory
      if (!history && stats.system) {
        points = [...points, [Math.round(Date.now() / 1000), stats.system.cpu, stats.process.cpu, stats.net.out] as StatsPoint]
      }
      // (the last hour)
      const since = Date.now() / 1000 - 3600
      st.set({ stats, statsHistory: points.filter((p) => p[0] >= since) })
      break
    }
    case 'logHistory':
      st.set({ logLines: m.lines })
      break
    case 'log':
      st.set({ logLines: [...st.logLines.slice(-999), m.line] })
      break
  }
}

/**
 * To the gate of a private server: what the page knows of the receiver goes
 * (the server sends nothing more until a password is given; the gate
 * component stops the sound).
 */
function toGate() {
  const st = useStore.getState()
  for (const d of Object.values(st.services)) {
    for (const old of [d?.slide?.url, d?.visSlide?.url]) if (old) setTimeout(() => URL.revokeObjectURL(old), 1000)
  }
  st.set({
    state: null,
    signal: null,
    ensemble: { valid: false, channel: null, frequency: 0 },
    services: {},
    serviceList: [],
    dlsAll: {},
    tii: null,
    settings: null,
    listenerList: null,
    update: null,
    stats: null,
    chatToken: null,
    chatOpen: false,
    stillHere: null,
  })
}

/** Forget the slideshow state kept from an earlier visit of a service: only
 *  the slideshow of the selected service reaches the client, so it may be
 *  outdated. The server answers the selection with the current one. */
/** Another component of the same service plays: what the last one sent goes. */
export function dropComponent(sid: number) {
  useStore.getState().setService(sid, { dls: undefined, format: undefined, stats: undefined })
}

export function dropSlide(sid: number) {
  const st = useStore.getState()
  const d = st.services[sid]
  st.setService(sid, { slide: undefined, slideProgress: undefined, visSlide: undefined, visText: undefined })
  for (const old of [d?.slide?.url, d?.visSlide?.url]) if (old) setTimeout(() => URL.revokeObjectURL(old), 1000)
}

function handleBinary(buf: ArrayBuffer) {
  const b = new Uint8Array(buf)
  const kind = b[0]
  if (kind === 1) {
    player.packet(b)
    return
  }
  const hlen = new DataView(buf).getUint32(1, true)
  const header = JSON.parse(textDecoder.decode(b.subarray(5, 5 + hlen)))
  const payload = b.subarray(5 + hlen)
  const st = useStore.getState()
  if (kind === 2 && header.kind === 'gallery') {
    const url = URL.createObjectURL(new Blob([payload], { type: pictureType(header.mime) }))
    st.set({ galleryUrls: { ...st.galleryUrls, [header.id]: url } })
    return
  }
  if (kind === 2) {
    const blob = new Blob([payload], { type: pictureType(header.mime) })
    const url = URL.createObjectURL(blob)
    const vis = header.source === 'RadioVIS'
    const old = vis ? st.services[header.sid]?.visSlide?.url : st.services[header.sid]?.slide?.url
    const slide = {
      url,
      contentName: header.contentName,
      mime: header.mime,
      size: header.size,
      seconds: header.seconds,
      categoryTitle: header.categoryTitle ?? null,
      clickThroughUrl: header.clickThroughUrl ?? null,
      received: header.received,
      cached: !!header.cached,
    }
    st.setService(header.sid, vis ? { visSlide: slide } : { slide })
    if (old) setTimeout(() => URL.revokeObjectURL(old), 1000)
  } else if (kind === 5) {
    recordEncoded(header.sid, !!header.aac, payload)
  } else if (kind === 4) {
    const url = URL.createObjectURL(new Blob([payload], { type: pictureType(header.mime) }))
    // (the same logo again after a reconnect)
    const old = st.logoUrls[header.id]
    st.set({ logoUrls: { ...st.logoUrls, [header.id]: url } })
    if (old) setTimeout(() => URL.revokeObjectURL(old), 1000)
  } else if (kind === 3) {
    const n = header.bins as number
    const f = new Float32Array(payload.buffer.slice(payload.byteOffset, payload.byteOffset + payload.byteLength))
    // then the constellation (re, im) and the impulse response (newer servers)
    const pts = 2 * ((header.points as number | undefined) ?? 0)
    const taps = (header.taps as number | undefined) ?? 0
    st.set({
      spectrum: {
        frequency: header.frequency,
        offset: header.offset,
        spectrum: f.subarray(0, n),
        nullSpectrum: f.subarray(n, 2 * n),
        hasNull: header.null !== false,
        constellation: f.subarray(2 * n, 2 * n + pts),
        impulse: f.subarray(2 * n + pts, 2 * n + pts + taps),
        advance: header.advance,
        guard: header.guard,
        noise: header.noise,
        received: Date.now(),
      },
    })
  }
}

/**
 * The token of a login (the admin's, the one with the tuning password) for
 * the next connections of this tab: the server gives it for the right
 * password, and the page keeps it instead of the password.
 */
/** The login sent after this connect was a kept one (its failure is no wrong password). */
const resumed = { login: false, tune: false }

function keepSession(m: any) {
  if (!m.ok) return
  if (typeof m.session === 'string') sessionSet('magicdab.session', m.session)
  if (typeof m.tuneSession === 'string') sessionSet('magicdab.tunesession', m.tuneSession)
  // (a password kept by the interface of an earlier version)
  if (m.admin) sessionSet('magicdab.pw', null)
  if (m.tuner) sessionSet('magicdab.tunepw', null)
}

/** An admin's download of a recording (raw IQ, DX): the server gives a ticket for it, the answer starts it. */
export function downloadFile(what: 'raw' | 'dxrec' | 'log', name: string) {
  send({ type: 'ticket', for: what, name })
}

/** A complete pass of a carousel: its packets as they came (bin) or its objects (zip). */
export function downloadCarousel(sid: string, scid: number, format: 'bin' | 'zip') {
  send({ type: 'ticket', for: 'carousel', sid, scid, format })
}

/** The program's log (Log > Save): in the Android app into the phone's Downloads, else a download. */
async function fetchLog(ticket: string) {
  try {
    const r = await fetch(`${location.pathname.replace(/[^/]*$/, '')}logfile/magicdab.log?ticket=${encodeURIComponent(ticket)}`)
    if (!r.ok) {
      useStore.getState().notify('warning', 'log_save_none')
      return
    }
    const name = (r.headers.get('content-disposition') ?? '').match(/filename="([^"]+)"/)?.[1] ?? 'magicdab.log'
    const blob = await r.blob()
    if (saveInApp(name, blob)) return
    const url = URL.createObjectURL(blob)
    const a = document.createElement('a')
    a.href = url
    a.download = name
    document.body.appendChild(a)
    a.click()
    a.remove()
    setTimeout(() => URL.revokeObjectURL(url), 60_000)
  } catch {
    useStore.getState().notify('warning', 'log_save_none')
  }
}

/** The download of a carousel pass (fetched: a refusal for too many is told, not saved as a file). */
async function fetchCarousel(name: string, ticket: string) {
  const notify = useStore.getState().notify
  try {
    const r = await fetch(`${location.pathname.replace(/[^/]*$/, '')}carousel/${encodeURIComponent(name)}?ticket=${encodeURIComponent(ticket)}`)
    if (r.status === 429) {
      notify('warning', 'carousel_too_many')
      return
    }
    if (!r.ok) {
      notify('error', 'carousel_failed')
      return
    }
    const url = URL.createObjectURL(await r.blob())
    const a = document.createElement('a')
    a.href = url
    a.download = `carousel-${name}`
    document.body.appendChild(a)
    a.click()
    a.remove()
    setTimeout(() => URL.revokeObjectURL(url), 60_000)
  } catch {
    notify('error', 'carousel_failed')
  }
}

/** Pictures from the server are shown as pictures only (never as a document that could run scripts). */
const PICTURES = ['image/png', 'image/jpeg', 'image/gif', 'image/webp', 'image/bmp']
const pictureType = (mime: unknown) => (typeof mime === 'string' && PICTURES.includes(mime) ? mime : 'application/octet-stream')

const requested = new Set<string>()
/** Request a logo image once per session. */
export function requestLogo(id: string) {
  if (requested.has(id)) return
  requested.add(id)
  send({ type: 'getLogo', id })
}

export function connect() {
  const st = useStore.getState()
  st.set({ connection: 'connecting' })
  const ws = new WebSocket(wsUrl())
  ws.binaryType = 'arraybuffer'
  socket = ws
  ws.onopen = () => {
    retry = 0
    requested.clear()
    useStore.getState().set({ connection: 'open' })
    const s = useStore.getState()
    // restore session state after a reconnect: the logins by their tokens
    // (a password only where the interface of an earlier version kept one: once, a token replaces it)
    const session = sessionGet('magicdab.session')
    const pw = sessionGet('magicdab.pw')
    // the program's own window logs in with its token
    if (desktopToken) send({ type: 'login', desktop: desktopToken, auto: true })
    else if (session) send({ type: 'login', session, auto: true })
    else if (pw) send({ type: 'login', password: pw, auto: true })
    resumed.login = !desktopToken && !!session
    resumed.tune = !!sessionGet('magicdab.tunesession')
    const tuneSession = sessionGet('magicdab.tunesession')
    const tunePw = sessionGet('magicdab.tunepw')
    if (tuneSession) send({ type: 'tuneLogin', session: tuneSession, auto: true })
    else if (tunePw) send({ type: 'tuneLogin', password: tunePw, auto: true })
    // a listener on a multiplex of its own goes back to it (if the server still lets it;
    // an admin has one too where there is no tuner to move, e.g. an EDI/ETI server)
    // (auto: restored, not an action of the listener)
    const own = s.state?.slot ? s.state.channel : null
    if (linked) {
      // (the station of the address, once: it wins over the own last one)
      const l = linked
      linked = null
      s.set({ selected: { sid: l.sid, scids: 0 } })
      save('selected', { sid: l.sid, scids: 0 })
      send({ type: 'select', sid: l.sid, scids: 0, ...(l.channel ? { channel: l.channel } : {}) })
    } else if (s.selected) send({ type: 'select', sid: s.selected.sid, scids: s.selected.scids, auto: true, ...(own ? { channel: own, rejoin: true } : {}) })
    else if (own) send({ type: 'tune', channel: own, rejoin: true, auto: true })
    if (s.audioEnabled) {
      if (audioCodec() === 'native') send(speakerSettings())
      const codec = audioCodec()
      told(codec)
      send({ type: 'audio', enabled: true, codec, auto: true })
    }
    // the server keeps the recording flag per connection
    if (recordingActive()?.format === 'aac') send({ type: 'record', enabled: true, auto: true })
    resubscribe()
    // why the previous connection ended, for the server log
    if (lastClose) {
      send({
        type: 'diag',
        event: 'reconnected',
        code: lastClose.code,
        reason: lastClose.reason,
        clean: lastClose.clean,
        downMs: Date.now() - lastClose.at,
        online: navigator.onLine,
        visible: document.visibilityState === 'visible',
      })
      lastClose = null
    }
    // (after the burst of the messages above)
    pingOut = waitingSince = null
    setTimeout(pingTick, 1000)
  }
  ws.onmessage = (ev) => {
    if (typeof ev.data === 'string') {
      try {
        handleText(JSON.parse(ev.data))
      } catch (e) {
        console.error('bad message', e)
      }
    } else {
      handleBinary(ev.data as ArrayBuffer)
    }
  }
  ws.onclose = (ev) => {
    lastClose ??= { code: ev.code, reason: ev.reason, clean: ev.wasClean, at: Date.now() }
    useStore.getState().set({ connection: 'closed', latency: null })
    socket = null
    // kicked by an admin, no answer to "still listening?", or refused (banned): no reconnecting by itself
    if (ev.code === 4001 || ev.code === 4002 || ev.code === 4003) {
      useStore.getState().set({ closedBy: ev.code === 4001 ? 'kicked' : ev.code === 4002 ? 'idle' : 'refused', stillHere: null })
      return
    }
    retry = Math.min(retry + 1, 10)
    retryTimer = window.setTimeout(connect, 500 * retry)
  }
}

/** Connect again after a kick or an unanswered "still listening?" (the button of the banner). */
export function reconnectAfterKick() {
  useStore.getState().set({ closedBy: null })
  lastClose = null
  retry = 0
  connect()
  restartChat()
}

/** Back on the page (phone unlocked) or the network back: connect now instead of
 *  waiting for a timer, which browsers slow down to once a minute in the background. */
function reconnectNow() {
  if (socket || useStore.getState().connection !== 'closed' || useStore.getState().closedBy) return
  clearTimeout(retryTimer)
  retry = 0
  connect()
}
document.addEventListener('visibilitychange', () => {
  if (document.visibilityState === 'visible') reconnectNow()
})
window.addEventListener('online', reconnectNow)

let lastClose: { code: number; reason: string; clean: boolean; at: number } | null = null

/**
 * Latency for the status bar: a ping over this connection every few seconds.
 * The server answers it in its radio thread, so a busy server counts too.
 */
const PING_EVERY = 5000
/** performance.now() (whole ms: echoed exactly) of the unanswered ping, and of
 *  the first one since the last answer */
let pingOut: number | null = null
let waitingSince: number | null = null
function pingTick() {
  if (!socket || socket.readyState !== WebSocket.OPEN) return
  const now = Math.round(performance.now())
  if (pingOut !== null) {
    // still unanswered: shown as late, for as long as no answer came
    const waited = now - (waitingSince ?? pingOut)
    if (waited > PING_EVERY) useStore.getState().set({ latency: { ms: waited, late: true } })
    // (after a while a new one: the server may have dropped the answer)
    if (now - pingOut < 15000) return
  }
  pingOut = now
  waitingSince ??= now
  send({ type: 'ping', t: now })
}
setInterval(pingTick, PING_EVERY)

/** Errors of the interface go to the server log (with the stack). */
export function reportUiError(message: string, stack?: string) {
  send({ type: 'diag', event: 'uiError', message: String(message).slice(0, 500), stack: (stack ?? '').slice(0, 4000), view: useStore.getState().view })
}
window.addEventListener('error', (e) => reportUiError(e.message, e.error?.stack))
window.addEventListener('unhandledrejection', (e) => reportUiError(String(e.reason?.message ?? e.reason), e.reason?.stack))

// audio dropouts of the player, reported to the server log every 15 s
let reportedUnderruns = 0
setInterval(() => {
  const s = useStore.getState()
  const n = s.audioUnderruns ?? 0
  if (n < reportedUnderruns) reportedUnderruns = 0
  if (n > reportedUnderruns && s.audioEnabled) {
    send({
      type: 'diag',
      event: 'underruns',
      count: n - reportedUnderruns,
      buffer: Math.round((s.audioBuffer ?? 0) * 1000),
      target: Math.round((s.audioTarget ?? 0) * 1000),
      visible: document.visibilityState === 'visible',
    })
  }
  reportedUnderruns = n
}, 15000)

// current subscriptions derived from the visible view
// (the program's sound output: its buffer and loudness while the page is seen)
let subs = { spectrum: false, tiiPairs: false, log: false, linking: false, serverStats: false, speaker: !document.hidden, journaline: false, traffic: false, monitor: false, spiCarousel: false, scanner: false }
document.addEventListener('visibilitychange', () => {
  if (subs.speaker === document.hidden) setSubscriptions({ speaker: !document.hidden })
})
export function setSubscriptions(p: Partial<typeof subs>) {
  subs = { ...subs, ...p }
  resubscribe()
}
function resubscribe() {
  send({ type: 'subscribe', ...subs })
}
