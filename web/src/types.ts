// Message and model types shared with the MagicDAB server.

export interface ChannelInfo {
  name: string
  /** kHz; null: a channel for ETI/EDI streams only (N1 to N19, there while a stream is on it) */
  frequency: number | null
}

export interface Hello {
  description?: string
  /** inside another program (embed.rs): no tunnel or server map of its own */
  embedded?: boolean
  /** the program can play the sound itself (a page on its computer: speaker.rs) */
  speaker?: boolean
  /** the main receiver's stations also through /audio/<SId> (audio/shared.ts) */
  audioSocket?: boolean
  /** the chat of the listeners is on (/chat) */
  chat?: boolean
  version: string
  clientId: number
  stationName: string
  /** source code of this version (AGPL) */
  sourceUrl?: string
  admin: boolean
  tunerLocked: boolean
  fixedChannel?: string | null
  location: { lat: number; lon: number } | null
  channels: ChannelInfo[]
  /** the transmitter base: the admin's CSV, the codes the MagicDAB list names, its sources (attribution) */
  txdb: { count: number; updated: number | null; remote?: number; magicdab?: boolean; sources?: TxSource[] }
  opusBitrate: number
  /** a tuning password exists (trusted listeners tune while the tuner is locked) */
  tunePassword?: boolean
  /** this client gave it */
  tuner?: boolean
  /** channels listeners may tune to; empty: all (the admin is not limited) */
  allowedChannels?: string[]
  /** listeners tune the mapped channels on receivers of their own (the main one stays) */
  listenerMultiplex?: boolean
  /** picture behind the interface (Settings > Webserver), empty: none */
  backgroundImage?: string
  /** a new installation not set up yet (first-run wizard) */
  setupPending?: boolean
  /** a private server: visitors give the administrator or the tuning password
   * first (until then this hello is all they get) */
  private?: boolean
}

/** A connection as the server lists it for admins. */
export interface Listener {
  id: number
  address: string
  agent: string
  /** public host it came through (the tunnel), empty when local */
  via: string
  connectedSecs: number
  admin: boolean
  tuner: boolean
  service: number | null
  /** "Label (SId)" */
  station: string | null
  /** channel it listens to (its own multiplex or the main receiver's) */
  channel?: string | null
  audio: boolean
  /** network of the address (Team Cymru), when looked up */
  asn: { asns: number[]; prefix: string; country: string } | null
  /** waits at the gate of a private server (gave no password yet) */
  gated?: boolean
}

/** A banned address or network (Settings > Access). */
export interface Ban {
  address: string
  reason: string
  since: number
  until: number | null
  auto: boolean
}

export interface DeviceStatus {
  kind: string
  name: string
  connected: boolean
  frequency: number
  gainDb: number | null
  gainIndex: number | null
  gains: number[]
  rfLevel: number | null
  error: string | null
  position: number | null
  duration: number | null
  /** an IQ recording as the input: stopped where it is */
  paused?: boolean
  stalls?: number
  lastStallMs?: number | null
  streamRate?: number | null
  /** the receiver's own sample rate when it is not 2.048 MS/s (converted to it; SoapySDR, an Airspy) */
  deviceRate?: number
  /** the device works but will hear nothing (magicdab-sdr DeviceStatus::warning) */
  warning?: 'v4_library' | null
  /** maker and model without the serial number (absent: `name` says it) */
  model?: string
  /** the tuner chip, when the device says it (R820T, R828D, ...) */
  tuner?: string
  /** antenna inputs of the open receiver as its driver names them (SoapySDR, more than one), and the one in use */
  antennas?: string[]
  antenna?: string
}

export interface ScanState {
  running: boolean
  silent: boolean
  /** Where it goes back (a background scan: the multiplex tuned before). */
  returnTo?: string | null
  index: number
  total: number
  channel: string | null
  /** in this pass: channels with a multiplex */
  found: number
  /** stations found (one on several channels once) */
  stations?: number
  transmitters?: number
  /** the pass going on, of how many (0: until it is stopped) */
  pass?: number
  passes?: number
  /** What keeps the scan on this channel, and for how long still (seconds when sent). */
  wait?: { reason: 'dxRecording' | 'newMux'; seconds: number } | null
  /** Started by the admin or with the tuning password: only they may stop it. */
  privileged?: boolean
}

export interface RadioState {
  channel: string | null
  frequency: number | null
  device: DeviceStatus
  /** why the tuner does not work (radio/outgoing.rs device_problem), null when it does */
  deviceProblem?:
    | 'access'
    | 'busy'
    | 'missing'
    | 'driver'
    | 'unzip'
    | 'library'
    | 'held'
    | 'held_sdrplay_stopped'
    | 'held_sdrplay_disabled'
    | 'sdrplay_stopped'
    | 'sdrplay_disabled'
    | 'other'
    | null
  deviceConfig: any
  gain: any
  scan: ScanState | null
  listeners: number
  tunerLocked: boolean
  fixedChannel?: string | null
  mainService: number | null
  input?: 'rf' | 'eti'
  etiConnected?: boolean | null
  mappedChannels?: string[]
  /** of those, the ones playing a recording (the rest: ETI/EDI streams) */
  recordedChannels?: string[]
  noTuner?: boolean
  /** The computer cannot keep up with the receiver: % of the input lost, the receiver's CPU (% of a processor). */
  overload?: { lost: number; cpu?: number | null } | null
  /** this listener's receiver: 0 the main one, else one of its own multiplex */
  slot?: number
  /** channel of the main receiver */
  mainChannel?: string | null
  /** the DX recording played back on this receiver */
  playback?: string | null
  playbackInfo?: PlaybackInfo | null
}

/** A DX recording played back: what it is (radio/slots.rs). */
export interface PlaybackInfo {
  name: string
  label: string
  channel: string
  ecc: string
  eid: string
  /** start of the recording (unix) */
  time: number
  duration: number | null
  /** TII, spectrum and signal were recorded with it */
  side: boolean
}

/** A DX recording (an ETI file of a multiplex heard for the first time), admins */
export interface DxRecording {
  name: string
  time: number
  channel: string
  frequency?: number
  ecc: string
  eid: string
  label: string
  services: { sid: string; label: string; bitrate: number; codec: string }[]
  snr: number
  snrMean: number
  tii: string[]
  duration: number
  size: number
  frames: number
  reason: string
  /** km to its nearest transmitter heard (reason far) */
  distance?: number
  ended: string
  /** TII, spectrum and signal recorded with it */
  side?: boolean
}

export interface DxRecState {
  active: { channel: string; label: string; eid: string; reason: string; seconds: number; limit: number; bytes: number; synced: boolean } | null
  enabled: boolean
  minutes: number
  maxMb: number
  /** a scan records every multiplex from farther than farKm */
  far?: boolean
  farKm?: number
  uploadMaxMb: number
  recordings?: DxRecording[]
  usedMb?: number
}

export interface Signal {
  /** 'file': a DX recording played back */
  input?: string
  /** a DX recording: the signal is the one recorded with it */
  recorded?: boolean
  /** DTR-100: reception as the dongle reports it (0..4), its channel error rate
   *  and its chip's own SNR (dB; none where the stick's controller passes the audio). */
  bars?: number
  cer?: number | null
  chipSnr?: number | null
  synced: boolean
  signal: boolean
  snr: number
  freqOffset: number
  fibErrorRate: number
  /** FIC bit error ratio before the Viterbi decoder */
  ficBer?: number
  /** the null symbol's SNR (its TII left out) and the MER of the points of the
   *  FIC (dB, means of a second): `snr` is the first, capped by the second
   *  with a second multiplex on the channel */
  snrNull?: number
  mer?: number
  /** a strong signal that cannot be decoded: a second multiplex on the channel */
  interference?: boolean
  /** two multiplexes on the channel, their EIds (hex) */
  cochannel?: string[]
  fibTotal: number
  fibErrors: number
  gain: number | null
  gainIndex: number | null
  rfLevel: number | null
  position: number | null
  duration: number | null
}

export interface UserApp {
  type: number
  name: string
  xpadAppType: number | null
  dscty: number | null
  data: string
}

export interface Component {
  scids: number | null
  tmid: number
  type: string
  ctype: number
  subch: number | null
  scid: number | null
  primary: boolean
  ca: boolean
  label: string | null
  short: string | null
  long: string | null
  language: string | null
  packetAddress: number | null
  bitrate: number | null
  protection: string | null
  userApps: UserApp[]
}

export interface FreqRef {
  khz: number
  channel: string | null
}

export interface Linking {
  /** FIG 0/6 service linking */
  links: { kind: string; id: string; label: string | null; ecc: string | null; lsn: string; hard: boolean; active: boolean; international: boolean; oe: boolean; cached?: boolean }[]
  /** FIG 0/21 frequency information */
  frequencies: { kind: string; ref: string; frequencies: FreqRef[]; cached?: boolean }[]
  /** FIG 0/24 other ensembles */
  ensembles: { eid: string; via: string; frequencies: FreqRef[]; cached?: boolean }[]
}

export interface Service {
  sid: number
  sidHex: string
  ecc: number | null
  country: string | null
  countryName: string | null
  label: string
  short: string
  long: string | null
  pty: number | null
  ptyName: string | null
  ptyDynamic: boolean
  /** The dynamic programme type of the item on air, when it differs (FIG 0/17). */
  ptyNow?: number | null
  ptyNowName?: string | null
  language: string | null
  isAudio: boolean
  isData: boolean
  ca: boolean
  codec: string | null
  ascty: number | null
  bitrate: number | null
  subchannel: number | null
  protection: string | null
  codeRate: string | null
  startCu: number | null
  sizeCu: number | null
  components: Component[]
  asu: string[]
  clusters: number[]
  linking: Linking
  /** fields taken from the FIG cache (pty, language, asu, long) */
  cachedFields?: string[]
  /** Set on the service as one of its secondary components (util.ts: playingService). */
  scids?: number
}

export interface Subchannel {
  id: number
  start: number
  size: number
  bitrate: number
  protection: string
  codeRate: string
  fec: number
  audio: boolean
  content: string | null
  services: string[]
}

export interface FrequencyInfo {
  id: string
  rm: number
  type: string
  oe: boolean
  regionId: number
  continuity: boolean
  frequencies: { khz: number; channel: string | null; adjacent: boolean | null; mode: number | null }[]
  label: string | null
  cached?: boolean
}

export interface Linkage {
  lsn: string
  active: boolean
  hard: boolean
  international: boolean
  oe: boolean
  keySid: string | null
  keyLabel: string | null
  ids: { kind: string; id: string; ecc: string | null }[]
  cached?: boolean
}

export interface Ensemble {
  valid: boolean
  channel: string | null
  frequency: number | null
  eid?: number
  eidHex?: string
  ecc?: number | null
  eccHex?: string | null
  ueid?: string | null
  country?: string | null
  countryName?: string | null
  label?: string
  short?: string
  long?: string | null
  lto?: number | null
  interTableId?: number | null
  alarm?: boolean
  services?: Service[]
  subchannels?: Subchannel[]
  usedCu?: number
  freeCu?: number
  audioCu?: number
  dataCu?: number
  frequencyInfo?: FrequencyInfo[]
  linkage?: Linkage[]
  oeServices?: { sid: string; label: string | null; ensembles: { eid: string; frequencies: number[]; channels: string[] }[]; cached?: boolean }[]
  /** unix time of the FIG cache when cached items are included */
  cacheTime?: number
  longCached?: boolean
  announcements?: { cluster: number; types: string[]; subch: number; newFlag: boolean; region: number | null }[]
}

export interface ServiceEntry {
  sid: number
  scids: number
  label: string
  short: string
  pty: number | null
  codec: string
  bitrate: number
  ecc: number | null
  /** its audio as decoded ("HE-AAC v2", "AAC-LC", "MP2"); unknown before */
  format?: { codec: string; sampleRate: number; stereo: boolean } | null
}

/** A secondary audio component (SCIdS 1, 2...) as the service list keeps it. */
export interface SecondaryEntry {
  sid: number
  scids: number
  /** its label (FIG 1/4); empty when it has none */
  label: string
  short: string
  codec: string
  bitrate: number
  subch: number | null
}

export interface EnsembleEntry {
  channel: string
  frequency: number | null
  eid: number
  ecc: number
  label: string
  short: string
  services: ServiceEntry[]
  secondary?: SecondaryEntry[]
  lastSeen: number
  snr: number
  tii: string[]
}

export interface DlPlusTag {
  contentType: number
  name: string
  text: string
}

export interface Dls {
  text: string
  tags: DlPlusTag[]
  itemToggle: boolean
  itemRunning: boolean
}

export interface AudioFormat {
  codec: string
  sampleRate: number
  channels: number
  sbr: boolean
  ps: boolean
  stereo: boolean
  bitrate: number
}

export interface AudioStats {
  frames: number
  frameErrors: number
  auOk: number
  auErrors: number
  rsCorrectedBytes: number
  rsCorrectedBits: number
  rsUncorrectable: number
  rsCodewords: number
  superframes: number
  audioBytes: number
  padBytes: number
  decodeErrors: number
}

/** FM tuner (FM-DX-Tuner) with RDS decoded by the server (librdsparser). */
export interface FmRds {
  pi: number | null
  ps: string
  rt: string
  pty: number | null
  ptyName: string
  tp: boolean | null
  ta: boolean | null
  music: boolean | null
  ecc: number | null
  country: string
  countryIso: string
  af: number[]
  ptyn: string
  lps: string
}

export interface FmState {
  connected: boolean
  port: string
  khz: number
  antenna: number
  antennas: number
  signal: { stereo: boolean; level: number; cci: number; aci: number }
  piErrors: number | null
  rds: FmRds
}

/** Short linking state of the main service (all listeners). */
export interface LinkInfo {
  sid: number | null
  enabled?: boolean
  mode?: 'auto' | 'dab' | 'fm'
  phase?: string
  khz?: number | null
  antenna?: number | null
  antennas?: number
  progress?: { done?: number; total?: number; left?: number } | null
  targets?: string[]
  aligned?: boolean
  source?: 'dab' | 'fm' | null
  delay?: number | null
  reason?: string
}

/** Debug state of the DAB/FM linking of the service heard. */
export interface LinkingState {
  enabled: boolean
  mode: 'auto' | 'dab' | 'fm'
  reason: string
  service: { sid: string; label: string; ecc: string | null } | null
  targets: { pi: string; source: string }[]
  phase: { name: string; khz?: number; antenna?: number; for?: number; done?: number; total?: number; left?: number }
  candidates: {
    khz: number
    sources: string[]
    best: boolean
    check: {
      result: string
      ago: number
      measures: { antenna: number; level: number; cci: number; aci: number; pi: string | null; score: number | null }[]
    } | null
  }[]
  stations: { khz: number; pi: string | null; level: number; ago: number; match: boolean }[]
  fm: { connected: boolean; khz: number; antenna: number; antennas: number; level: number; cci: number; aci: number; pi: string | null; piErrors: number | null; ps: string }
  dab: { synced: boolean; snr: number; auErrorRate: number; good: boolean; bad: boolean }
  linker: {
    source: 'dab' | 'fm' | null
    fade: number
    aligned: boolean
    dabAligned: boolean
    pacedByFm: boolean
    dabBufferMs: number
    fmDelayMs: number
    /** Median of the last measurements; negative: FM comes later than DAB. */
    fmAheadMs?: number | null
    /** DAB waits this much longer for a late FM. */
    dabExtraMs?: number
    driftPpm: number
    gainDb: number
    polarity: number
    /** Polarity of the FM side signal (L-R); differing from `polarity`: channels swapped. */
    sidePolarity?: number
    stalls: number
    ab: boolean
    /** In A/B listening FM is on the right now (else DAB alone, FM not aligned yet). */
    abFm?: boolean
    /** FM plays without DAB to align it to (DAB has no audio). */
    fmOnly?: boolean
  } | null
  measurement: {
    delayMs: number
    confidence: number
    gainDb: number
    polarity: number
    correlation: number
    /** Above about 1 kHz (tells the polarity), below 250 Hz, side signal above 1 kHz. */
    correlationHigh?: number
    correlationLow?: number
    correlationSide?: number
    curve: number[]
    overview: number[]
    accepted: boolean
  } | null
  history: [number, number, number, boolean][]
  events: [number, string][]
}

export interface Slide {
  url: string
  contentName: string
  mime: string
  size: number
  /** how long it was received (absent: from the internet, or not measured) */
  seconds?: number | null
  categoryTitle: string | null
  clickThroughUrl: string | null
  received: number
  /** Sent from the server's cache: received before (`received`), not live. */
  cached?: boolean
}

export interface Transmitter {
  country: string
  channel: string
  label: string
  eid: number
  main: number
  sub: number
  location: string
  lat: number
  lon: number
  altitude: number
  height: number
  polarization: string
  frequency: number
  powerKw: number
  /** a source of the MagicDAB list (attribution); none: the admin's CSV */
  src?: string
  /** the site's page at its source (RadioPolska) */
  url?: string
}

/** A transmitter this receiver heard: a TII code of the station list, kept 30 days
 * (TII view, History; server radio/outgoing.rs heard_tx_json). */
export interface HeardTx {
  channel: string
  frequency: number
  eid: string
  label: string
  code: string
  /** Unix time it was last heard */
  heard: number
  tx: Transmitter | null
  distance: number | null
  azimuth: number | null
}

/** A source of the MagicDAB list's data, as its attribution is shown. */
export interface TxSource {
  id: string
  name: string
  licence: string
  licenceUrl: string
  url: string
  attribution: string
}

export interface TiiCode {
  main: number
  sub: number
  code: string
  level: number
  margin: number
  /** Own SNR from its TII carriers (null in older DX recordings). */
  snr?: number | null
  tx: Transmitter | null
  distance: number | null
  azimuth: number | null
}

/** Following the station to another multiplex on the road (muxfollow.rs). */
export interface FollowSwitch {
  from: string
  to: string
  sid: number
  why: string
  basis: string
  gapS: number | null
  planned: boolean
}

export interface FollowState {
  on: boolean
  searching: boolean
  chosen: { channel: string; sid: number } | null
  switches: FollowSwitch[]
}

export interface TiiState {
  codes: TiiCode[]
  /** the multiplex's transmitters of the lists (code null: a site the CSV has without a TII code) */
  known: { code: string | null; location: string; lat: number; lon: number; power: number; frequency: number; src?: string | null; url?: string | null }[]
  eid: string
  frequency: number | null
}

export interface LogLine {
  time: string
  level: string
  target: string
  message: string
}

export interface LogoVariant {
  id: string
  sid: number
  ecc: number
  width: number
  height: number
  mime: string
  source: string
  size: number
  received: number
  url: string
  /** A multiplex's own logo (listed under "ens:" and its EId), not a station's. */
  ensemble?: boolean
  /** The station it is of (RadioDNS: fetched for; SPI: its label on the multiplex that sent it) and that
   * multiplex: used only where one SId is given to two stations (util.ts forStation). */
  label?: string
  eid?: number
}

export interface ServiceText {
  shortName: string | null
  mediumName: string | null
  longName: string | null
  description: string | null
  links: string[]
}

/** Transmitters (EId + TII) and multiplexes left out of the DX results of this receiver. */
export interface DxHidden {
  transmitters: { ueid: string; main: number; sub: number; label: string; location: string | null }[]
  multiplexes: { ueid: string; label: string }[]
}

/** A transmitter as the scans heard it (server dxlog.rs): its last reception,
 *  the first one, how many and the best SNR. Without a code (main null): a
 *  multiplex heard without one. */
export interface DxResult {
  id: number
  time: number
  first: number
  count: number
  best: number
  channel: string
  frequency: number
  ueid: string
  eid: number
  label: string
  services: number
  snr: number
  main: number | null
  sub: number | null
  level: number | null
  location: string | null
  lat: number | null
  lon: number | null
  /** the transmitter's site above sea level and its antenna above the ground, m */
  altitude?: number | null
  height?: number | null
  power: number | null
  distance: number | null
  azimuth: number | null
  country: string | null
}

export interface Change {
  kind: string
  service: string | null
  sid: string | null
  from: string | null
  to: string | null
}

export interface ChangeEvent {
  time: number
  channel: string
  eid: string
  ensemble: string
  changes: Change[]
  report?: ChangeReport
  /** the DX recording a new station or another line-up started */
  recording?: string
}

// the first minute of a new multiplex (radio/newmux.rs)
export interface ChangeReport {
  seconds: number
  ended?: string
  snrMean: number
  snrMax: number
  fibErrors: number
  country?: string
  transmitters: ChangeReportTx[]
  recording?: string
}

export interface ChangeReportTx {
  code: string
  level: number
  /** Own SNR from its TII carriers (missing in older reports). */
  snr?: number
  location: string | null
  country: string | null
  distance: number | null
  azimuth: number | null
  powerKw: number | null
}

/** What the SPI diagnostics found in a carousel (server: spi.rs, dab mot.rs). */
export interface SpiIssue {
  /** 2 may hang receivers, 1 against the standard, 0 unusual */
  level: 0 | 1 | 2
  code: string
  subject: string
  a?: number
  b?: number
  text?: string
}

export interface SpiDoc {
  id: string
  source: string
  kind: string
  url: string
  scope: string
  received: number
  size: number
  items: number
}

export interface DataProgress {
  sid: string
  scid: number
  ua: number
  label: string | null
  objects: number
  objectsDone: number
  bytes: number
  bytesDone: number
  segments?: number
  segmentsTotal?: number
  /** The objects of its MOT directory (while the SPI view is open). */
  list?: CarouselObject[]
  /** The last complete pass of the carousel the server has, to download. */
  pass?: CarouselPassInfo | null
}

/** A complete pass of a carousel (server: carousel.rs). */
export interface CarouselPassInfo {
  bytes: number
  packets: number
  objects: number
  seconds: number
  /** When it was complete (Unix time). */
  at: number
}

/** One object a carousel sends now (server: dab mot.rs CarouselObject). */
export interface CarouselObject {
  name: string
  contentType: number
  contentSubtype: number
  size: number
  received: number
  done: boolean
}

/** Statistics of the server (admins, the Statistics view); CPU in % of one
 *  processor unless said otherwise, rates in bytes/s. */
export interface StatsReceiver {
  slot: number
  channel: string
  input: 'stream' | 'recording' | 'rtlsdr' | 'rtltcp' | 'dongle' | 'none'
  cpu?: number
  ofdm?: number
  fic?: number
  background?: number
  data?: number
  tii?: number
  /** the DX recording: the sub-channels nothing else decodes */
  recording?: number
  services?: { sid: number; label: string; channel: number; audio: number; opus: number; listeners: number }[]
}

export interface Stats {
  uptime: number
  version: string
  machine: { cpuModel: string; cores: number; os: string }
  /** the whole computer: % of all processors */
  system: { cpu: number | null; ramTotal: number | null; ramUsed: number | null; uptime?: number | null }
  process: { cpu: number | null; ram: number | null; threads: number }
  listeners: { connected: number; listening: number; admins?: number; pcm?: number }
  net: { out: number; sent: number; tunnel?: number; local?: number; inputs?: { name: string; rate: number }[] }
  receivers?: StatsReceiver[]
  threads?: { name: string; count: number; cpu: number }[]
}

/** [unix time, CPU of the computer %, CPU of MagicDAB (% of one processor), bytes/s out] */
export type StatsPoint = [number, number | null, number | null, number]

/** A Journaline object (server: crates/dab/src/journaline.rs). */
export interface JmlObject {
  id: number
  kind: 'menu' | 'plainText' | 'titleOnly' | 'list'
  revision: number
  staticFlag: boolean
  title: string
  items: ({ type: 'link'; target: number; text: string } | { type: 'text'; text: string } | { type: 'row'; cells: string[] })[]
  hotLinks?: { kind: string; target?: number | null; address: string; label: string }[]
  expires?: number
  timeoutMinutes?: number
}

/** A name with its code from the TPEG tables. */
export interface TpegCode {
  code: number
  name: string
}

/** A TPEG traffic message (server: crates/dab/src/tpeg.rs). */
export interface TrafficEvent {
  key: string
  sid: string
  id: number
  version: number
  application: string
  expires: number | null
  generated: number | null
  priority?: number | null
  effect?: TpegCode | null
  causes: {
    code: number
    name: string
    subCode: number | null
    subName: string | null
    warning?: TpegCode
    unverified?: boolean
    lengthAffected?: number
    laneRestriction?: TpegCode
    lanes?: number
    text?: string[]
    offset?: number
    linkedMessage?: number
  }[]
  warning?: TpegCode | null
  advice?: { code: number | null; name: string | null; subCode: number | null; subName: string | null; text?: string[] }[]
  tendency?: TpegCode | null
  averageSpeed?: number | null
  expectedSpeed?: number | null
  speedLimit?: number | null
  restrictions?: { vehicle: TpegCode | null; conditions: { code: number; name: string; value: number | null }[] }[]
  diversionRoutes?: number
  speedLimits?: { value: number; wet?: number; length?: number; mph: boolean }[]
  location?: {
    method: string
    kind?: string
    points: [number, number][]
    point?: [number, number] | null
    shape?: [number, number][]
    tmc?: {
      location: number
      country: number
      table: number
      positive: boolean
      bothDirections: boolean
      extent: number
      distance?: number
      length?: number
    } | null
    radius?: number
    sideOfRoad?: number
    orientation?: number
    text?: string[]
  } | null
  start?: number | null
  stop?: number | null
  delay?: number | null
  lengthAffected?: number | null
  text?: string | null
}

/** An announcement the main receiver saw switched on (FIG 0/19, the server's annlog.rs). */
export interface AnnLogEntry {
  start: number
  /** null: on air now */
  end: number | null
  channel: string
  eid: number
  ensemble: string
  cluster: number
  types: string[]
  subch: number
  service: string | null
  /** ended by the receiver (another channel, a scan, no signal): at least this long */
  cut?: boolean
}

/** A token of the REST API (crates/server/src/api.rs), without its secret. */
export interface ApiToken {
  id: string
  name: string
  scope: 'read' | 'tune' | 'admin'
  created: number
  lastUsed: number | null
  lastAddress: string | null
}

/** Loudness of a station whose sound is decoded (crates/server/src/monitor.rs): LUFS, dBFS, seconds. */
export interface MonitorAudio {
  momentary: number | null
  shortTerm: number | null
  mean60: number | null
  max60: number | null
  peak60: number | null
  silentSeconds: number
  seconds: number
  /** the first message: the short-term loudness of every second of the last minute */
  history?: (number | null)[]
}

export interface MonitorErrors {
  seconds: number
  auErrorPercent: number | null
  auErrors: number
  frameErrors: number
  rsUncorrectable: number
}

export interface MonitorService {
  sid: string
  label: string | null
  bitrate: number | null
  codec: string | null
  isAudio: boolean
  dls: string | null
  audio: MonitorAudio | null
  errors: MonitorErrors | null
}

export interface MonitorMux {
  channel: string
  receiver: 'main' | 'side'
  source: string
  connected: boolean
  ensemble: { eid: string; label: string | null } | null
  signal: { synced?: boolean; snr?: number; fibErrorRate?: number }
  /** the reception of the last minute */
  quality: {
    seconds: number
    snrMin60: number | null
    snrMean60: number | null
    ficErrorPercent60: number | null
    unsyncedSeconds60: number
    auErrorPercent60?: number | null
    /** the first message: [seconds ago, SNR, FIC errors %] of every second */
    history?: [number, number | null, number][]
  } | null
  services: MonitorService[]
}

/** The Monitoring view and /api/v1/monitor. */
export interface MonitorData {
  time: number
  monitorAll: boolean
  scanning: boolean
  multiplexes: MonitorMux[]
}

