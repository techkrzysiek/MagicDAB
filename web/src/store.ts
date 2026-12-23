import type { ApkProgressState } from './components/ApkProgress'
import { useCallback } from 'react'
import { create } from 'zustand'
import type { AnnLogEntry, AudioFormat, AudioStats, ChangeEvent, DxHidden, DxResult, Dls, Ensemble, EnsembleEntry, Hello, LogLine, LogoVariant, RadioState, ServiceText, Signal, Slide, SpiDoc, SpiIssue, TiiState, HeardTx,
  FollowState, DataProgress, FmState, LinkingState, LinkInfo, Listener, ApiToken, MonitorData, Stats, StatsPoint, DxRecState, JmlObject, TrafficEvent } from './types'
import { androidApp, toHost } from './desktop'

export interface GallerySlide {
  id: number
  /** category and slide id of a categorised slideshow (CatSLS) */
  category: number | null
  slide: number | null
  categoryTitle: string | null
  clickThroughUrl: string | null
  contentName: string
  mime: string
  size: number
  /** how long it was received (absent: not measured) */
  seconds?: number | null
  received: number
}

export type View = 'service' | 'stations' | 'linking' | 'info' | 'epg' | 'spi' | 'catsls' | 'tii' | 'scanner' | 'signal' | 'settings' | 'log' | 'about' | 'stats' | 'monitor'

/** A programme of the guide; `net`: from RadioDNS (the internet), not received over the air. */
export type Programme = { start: number; duration: number; name: string; description: string | null; genres: string[]; net?: boolean }

/** A chat message as FM-DX-Webserver sends it (nickname HTML escaped). */
export interface ChatMessage {
  id: number
  nickname: string
  message: string
  /** "YYYY-MM-DD HH:MM", the server's time */
  time: string
  admin?: boolean
  /** address of the sender: for admins only */
  ip?: string
  history?: boolean
}

export interface ChatState {
  messages: ChatMessage[]
  /** own address and admin rights, as the chat server sees them */
  me: { ip: string; admin: boolean } | null
  connected: boolean
  unread: number
}
export type Theme = 'auto' | 'light' | 'dark'

/** The GPS of the settings (crates/server/src/gps.rs Status::json). */
export interface GpsStatus {
  state: string
  message: string
  fix: { lat: number; lon: number; accuracy: number | null; age: number } | null
}
export type Lang = 'pl' | 'en' | 'de' | 'nl' | 'fr' | 'cs' | 'sk' | 'it' | 'es' | 'hr' | 'nb' | 'da' | 'sv' | 'bg' | 'ga'

export interface SlideProgress {
  bytes: number
  size: number
  name: string
  /** Date.now() of the last update */
  at: number
  /** received completely (the bar fades out) */
  done?: boolean
}

export interface ServiceData {
  dls?: Dls
  slide?: Slide
  /** slide being received */
  slideProgress?: SlideProgress
  /** RadioVIS (slideshow over IP) picture and text */
  visSlide?: Slide
  visText?: string
  format?: AudioFormat
  stats?: AudioStats
}

export interface Notice {
  id: number
  level: string
  message: string
}

export interface SpectrumData {
  frequency: number
  offset: number
  spectrum: Float32Array
  nullSpectrum: Float32Array
  /** false while not synchronised (no null symbol) */
  hasNull?: boolean
  /** DQPSK points (re, im interleaved); empty without synchronisation */
  constellation?: Float32Array
  /** power delay profile in dB, taps from -taps/2 around the start of the FFT window */
  impulse?: Float32Array
  /** window advance and guard interval (samples), noise power of one tap (dB) */
  advance?: number
  guard?: number
  noise?: number
  received: number
}

export function load<T>(key: string, def: T): T {
  try {
    const v = localStorage.getItem('magicdab.' + key)
    return v === null ? def : (JSON.parse(v) as T)
  } catch {
    return def
  }
}

export function save(key: string, v: unknown) {
  try {
    localStorage.setItem('magicdab.' + key, JSON.stringify(v))
  } catch {
    /* storage may be unavailable */
  }
}

/** Login tokens outlive the browser (the server forgets one unused for 30
 * days, a logout ends it): no password again after a restart. Passwords are
 * never kept beyond the tab. */
const KEPT = new Set(['magicdab.session', 'magicdab.tunesession'])

/** Session storage, which the browser may block (site data off): nothing is kept then. */
export function sessionGet(key: string): string | null {
  if (KEPT.has(key)) {
    try {
      const v = localStorage.getItem(key)
      if (v !== null) return v
    } catch {
      /* storage may be unavailable */
    }
  }
  try {
    return sessionStorage.getItem(key)
  } catch {
    return null
  }
}

export function sessionSet(key: string, v: string | null) {
  let kept = false
  if (KEPT.has(key)) {
    try {
      if (v === null) localStorage.removeItem(key)
      else localStorage.setItem(key, v)
      kept = v !== null
    } catch {
      /* storage may be unavailable: the tab keeps it */
    }
  }
  try {
    // (a kept token: only there, the copy of the tab goes)
    if (v === null || kept) sessionStorage.removeItem(key)
    else sessionStorage.setItem(key, v)
  } catch {
    /* storage may be unavailable */
  }
}

export function isLocal() {
  return ['localhost', '127.0.0.1', '[::1]'].includes(location.hostname)
}

const browserLang = (navigator.language || 'en').toLowerCase()
// (Norwegian browsers say nb, no or nn: all of them get Bokmål)
const defaultLang: Lang =
  (['pl', 'de', 'nl', 'fr', 'cs', 'sk', 'it', 'es', 'hr', 'nb', 'da', 'sv', 'bg', 'ga'] as Lang[]).find((l) => browserLang.startsWith(l)) ??
  (/^n[on]\b/.test(browserLang) ? 'nb' : 'en')

/** Listing on the public server map (admins). */
export interface ServerMapStatus {
  /** off, unavailable, connecting, listed, error, removing ('' before the start) */
  state: string
  /** why it cannot be listed (unavailable) */
  problem: string | null
  map: string
  defaultMap: string
  /** address listed */
  url: string | null
  id: string | null
  page: string | null
  /** false: registered, the map still checks the address */
  visible: boolean | null
  notice: string | null
  /** Unix times */
  lastOk: number | null
  errorKind: string | null
  error: string | null
  errorAt: number | null
  retryAt: number | null
  /** the station list was last sent */
  stationsAt?: number | null
}

export interface Store {
  connection: 'connecting' | 'open' | 'closed'
  hello: Hello | null
  state: RadioState | null
  signal: Signal | null
  ensemble: Ensemble
  serviceList: EnsembleEntry[]
  time: { utc: number | null; lto: number; at: number }
  tii: TiiState | null
  /** the transmitters this receiver heard, and the server's clock less this one's (s) */
  heardTx: { rows: HeardTx[]; offset: number } | null
  follow: FollowState | null
  tiiPairs: number[]
  admin: boolean
  /** token of the admin login for the chat */
  chatToken: string | null
  chat: ChatState
  chatNick: string
  /** the chat window is open */
  chatOpen: boolean
  settings: any
  logLines: LogLine[]
  selected: { sid: number; scids: number } | null
  services: Record<number, ServiceData>
  spectrum: SpectrumData | null
  /** FM tuner, null without one */
  fm: FmState | null
  fmScan: [number, number][]
  linking: LinkingState | null
  /** DAB/FM linking of the main service */
  linkInfo: LinkInfo | null
  /** updates of the program (admins) */
  /** an update of the Android app in progress (Updater.kt, android.ts) */
  apk: ApkProgressState | null
  update: {
    current: string
    platform: string | null
    container: boolean
    url: string
    customUrl: string
    defaultUrl: string
    auto: boolean
    available: { version: string; url: string; sha256: string; notes: string | null } | null
    error: string | null
    busy: boolean
  } | null
  snrHistory: { t: number; snr: number }[]
  notices: Notice[]
  listeners: number
  logos: Record<string, LogoVariant[]>
  texts: Record<string, ServiceText>
  logoUrls: Record<string, string>
  /** loudness of the programme heard: momentary / short-term / integrated
   * LUFS, peak and its maximum since the station was selected (dBFS) */
  meter: { m: number; s: number; i: number; peak: number; max: number } | null
  /** slides of a service seen during the session (Slides view) */
  gallery: { sid: number; slides: GallerySlide[] } | null
  galleryUrls: Record<number, string>
  logoDialog: number | null
  dxResults: DxResult[]
  dxHidden: DxHidden
  useRadioDns: boolean
  /** "Now playing" line of every service (util.ts: dlsKey). */
  dlsAll: Record<string, string>
  /** Journaline objects by "SId:SCIdS" and object ID (while watched). */
  journaline: Record<string, Record<number, JmlObject>>
  /** The Journaline shown in the dialog (components/Journaline.tsx). */
  journalineOpen: { sid: number; scids: number; label: string } | null
  /** TPEG traffic messages by key (while the traffic view is open). */
  tpeg: Record<string, TrafficEvent>
  changeLog: ChangeEvent[]
  /** Announcements the main receiver saw (annLog) */
  annLog: AnnLogEntry[]
  /** How many listen to each station of this receiver, SId -> count (stationListeners) */
  stationListeners: Record<number, number>
  /** The station the server counts this page for, in the same counts */
  stationListenersOwn: number | null
  /** The server shows the counts (Settings > Access) */
  stationListenersOn: boolean
  epgIndex: Record<string, number>
  /** The services with a programme guide from RadioDNS (the internet), kept apart */
  epgIndexNet: Record<string, number>
  epg: Record<number, Programme[]>
  epgNet: Record<number, Programme[]>
  recording: { format: 'aac' | 'opus'; started: number; bytes: number; label: string } | null
  rawRecord: { active: boolean; file?: string; position?: number; length?: number; files?: { name: string; size: number; time: number; path?: string }[] } | null
  /** a recording chosen in the system's window (Windows, the program's computer); `at` tells answers apart */
  picked: { path: string | null; at: number } | null
  /** DX recordings of multiplexes heard for the first time (admins) */
  dxrec: DxRecState | null
  // audio
  audioEnabled: boolean
  audioPlaying: boolean
  audioBuffer: number
  volume: number
  muted: boolean
  codec: 'opus' | 'pcm'
  /** the program plays the sound where it can (audio/speaker.ts) */
  nativeAudio: boolean
  /** why the program's output plays nothing */
  speakerError: string | null
  // ui
  view: View
  theme: Theme
  lang: Lang
  favorites: number[]
  listMode: 'ensemble' | 'favorites'
  spiDocs: SpiDoc[]
  /** SPI diagnostics by multiplex (UEId "E21234") */
  spiHealth: Record<string, SpiIssue[]>
  dataProgress: DataProgress[]
  uiUpdate: boolean
  loginOpen: boolean
  /** blocked: the path of frpc that Windows or an antivirus does not let run */
  tunnelStatus: { state: string; message: string; url: string | null; blocked?: string } | null
  /** The GPS of the settings (Settings > Station), pushed when it changes. */
  gpsStatus: GpsStatus | null
  serverMapStatus: ServerMapStatus | null
  loginError: boolean
  audioUnderruns: number
  /** Audio frames the server dropped for this browser (player.ts). */
  audioLost: number
  /** the sound came late or with frames missing while the receiver had the
   *  signal (audio/player.ts): the connection to the server, the last minute */
  linkProblem: { stalls: number; longest: number; lost: number } | null
  /** the player's buffer now: the one chosen plus what dropouts added */
  audioTarget: number
  spiDocXml: Record<string, string | null>
  /** may tune while the tuner is locked (gave the tuning password) */
  tuner: boolean
  /** the dialog of the tuning password */
  tuneOpen: boolean
  tuneError: boolean
  /** the connected listeners (admins: the dialog of the status bar) */
  listenersOpen: boolean
  listenerList: { clients: Listener[]; self: number } | null
  /** Settings > API: the tokens, and the secret of the one made just now (shown once) */
  apiTokens: ApiToken[] | null
  apiCreated: { id: string; secret: string } | null
  /** the Monitoring view: the latest data, and the short-term loudness of each station ("channel/SId") over the last minutes */
  monitor: MonitorData | null
  monitorHistory: Record<string, [number, number | null][]>
  /** the reception of each multiplex (channel): [time, SNR, FIC errors %, audio errors %] */
  monitorSignal: Record<string, [number, number | null, number | null, number | null][]>
  /** the server closed the connection on purpose: no reconnecting by itself
   * (idle: no answer to "are you still listening?") */
  closedBy: 'kicked' | 'refused' | 'idle' | null
  /** the gate of a private server: the password being tried (kept for
   * reconnects once accepted), whether the last one was wrong, logins locked */
  gate: { pending: string | null; error: boolean; locked: boolean }
  /** "are you still listening?" asked by the server: seconds to answer, when */
  stillHere: { seconds: number; at: number } | null
  /** statistics of the server (admins) and their last hour */
  stats: Stats | null
  statsHistory: StatsPoint[]
  /** round trip of a ping over the connection (ms); late: no answer for a while */
  latency: { ms: number; late: boolean } | null
  /** a reconfiguration of the multiplex announced in its FIC: the switch expected
   *  (switchAt) or done (doneAt), local ms; flags 1 sub-channels, 2 services, 3 both */
  reconfig: { flags: number; switchAt: number | null; doneAt: number | null } | null
  /** the list of keyboard shortcuts is shown */
  shortcutsOpen: boolean
  /** the first-run wizard is shown */
  setupOpen: boolean
  /** the server's background picture is shown in this browser */
  showBackground: boolean
  set: (p: Partial<Store>) => void
  setService: (sid: number, d: Partial<ServiceData>) => void
  toggleFavorite: (sid: number) => void
  notify: (level: string, message: string) => void
}

let noticeId = 0

/** The station the follower looks for while it searches (muxfollow.rs): its
 *  label from the station list, shown instead of "No service" meanwhile. */
export function followedLabel(s: Store): string | undefined {
  const f = s.follow
  if (!f?.searching || !f.chosen) return undefined
  for (const e of s.serviceList) {
    const x = e.services.find((v) => v.sid === f.chosen!.sid)
    if (x) return x.label
  }
  return undefined
}

export const useStore = create<Store>((set, get) => ({
  connection: 'connecting',
  hello: null,
  state: null,
  signal: null,
  ensemble: { valid: false, channel: null, frequency: 0 },
  serviceList: [],
  time: { utc: null, lto: 0, at: 0 },
  tii: null,
  heardTx: null,
  follow: null,
  tiiPairs: [],
  admin: false,
  chatToken: null,
  chat: { messages: [], me: null, connected: false, unread: 0 },
  chatNick: load('chatNick', `User ${Math.random().toString(36).slice(2, 7).toUpperCase()}`),
  chatOpen: false,
  settings: null,
  logLines: [],
  // the last station survives reloads (e.g. after a UI update)
  selected: load<{ sid: number; scids: number } | null>('selected', null),
  services: {},
  spectrum: null,
  fm: null,
  fmScan: [],
  linking: null,
  linkInfo: null,
  apk: null,
  update: null,
  snrHistory: [],
  notices: [],
  listeners: 0,
  logos: {},
  texts: {},
  logoUrls: {},
  gallery: null,
  galleryUrls: {},
  meter: null,
  logoDialog: null,
  dxResults: [],
  dxHidden: { transmitters: [], multiplexes: [] },
  useRadioDns: load('useRadioDns', true),
  recording: null,
  rawRecord: null,
  picked: null,
  dxrec: null,
  dlsAll: {},
  journaline: {},
  journalineOpen: null,
  tpeg: {},
  changeLog: [],
  annLog: [],
  stationListeners: {},
  stationListenersOwn: null,
  stationListenersOn: false,
  epgIndex: {},
  epgIndexNet: {},
  epg: {},
  epgNet: {},
  audioEnabled: false,
  audioPlaying: false,
  audioBuffer: 0,
  volume: load('volume', 1),
  muted: false,
  // (the Android app: PCM next to the server spares the phone encoding and decoding Opus)
  codec: isLocal() ? load('codec', androidApp ? 'pcm' : 'opus') : 'opus',
  nativeAudio: load('nativeAudio', true),
  speakerError: null,
  view: 'service',
  theme: load('theme', 'dark'),
  lang: load('lang', defaultLang),
  favorites: load('favorites', [] as number[]),
  listMode: load('listMode', 'ensemble'),
  spiDocs: [],
  spiHealth: {},
  dataProgress: [],
  uiUpdate: false,
  loginOpen: false,
  tunnelStatus: null,
  gpsStatus: null,
  serverMapStatus: null,
  loginError: false,
  audioUnderruns: 0,
  audioLost: 0,
  linkProblem: null,
  audioTarget: 0,
  spiDocXml: {},
  tuner: false,
  tuneOpen: false,
  tuneError: false,
  listenersOpen: false,
  listenerList: null,
  apiTokens: null,
  apiCreated: null,
  monitor: null,
  monitorHistory: {},
  monitorSignal: {},
  closedBy: null,
  gate: { pending: null, error: false, locked: false },
  stillHere: null,
  stats: null,
  statsHistory: [],
  latency: null,
  reconfig: null,
  shortcutsOpen: false,
  setupOpen: false,
  showBackground: load('showBackground', true),
  set: (p) => set(p),
  setService: (sid, d) => set((s) => ({ services: { ...s.services, [sid]: { ...s.services[sid], ...d } } })),
  toggleFavorite: (sid) => {
    const f = get().favorites
    const next = f.includes(sid) ? f.filter((x) => x !== sid) : [...f, sid]
    save('favorites', next)
    set({ favorites: next })
    // (the Android app lists them for the car: Android Auto)
    toHost({ type: 'favorites', sids: next })
  },
  notify: (level, message) => {
    const id = ++noticeId
    set((s) => ({ notices: [...s.notices, { id, level, message }] }))
    setTimeout(() => set((s) => ({ notices: s.notices.filter((n) => n.id !== id) })), 5000)
  },
}))

const ALL_CHANNELS: string[] = []

/** The channels this client may tune to: a test, true for every one for the
 *  admin or without a limit (Settings > Access). */
/** The channel the receiver is kept on (settings, or an input of one
 *  multiplex): the state's, which follows changes, else the greeting's. */
export function fixedChannelOf(s: Store): string | null {
  return s.state ? (s.state.fixedChannel ?? null) : (s.hello?.fixedChannel ?? null)
}

export function useChannelAllowed() {
  const allowed = useStore((s) => (s.admin ? ALL_CHANNELS : s.hello?.allowedChannels ?? ALL_CHANNELS))
  return useCallback((channel: string | null | undefined) => !allowed.length || (!!channel && allowed.includes(channel)), [allowed])
}
