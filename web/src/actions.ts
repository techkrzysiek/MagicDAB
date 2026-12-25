import { useStore, save, sessionSet, fixedChannelOf } from './store'
import { dropComponent, dropSlide, send } from './ws'
import { player } from './audio/player'
import { initMediaSession, mediaStart, mediaStop } from './audio/mediasession'
import { audioCodec, nativeAudio, speakerSettings } from './audio/speaker'
import { told } from './audio/shared'

/** Counts starts and stops: a stop while a start is still loading wins. */
let audioRequest = 0

/** Start audio playback; must be called from a user gesture. */
export async function startAudio() {
  const s = useStore.getState()
  const request = ++audioRequest
  // the media element must start within the user gesture (iOS)
  mediaStart()
  if (nativeAudio()) {
    // the program plays it: nothing to decode or play here
    s.set({ audioEnabled: true, speakerError: null })
    send(speakerSettings())
    send({ type: 'audio', enabled: true, codec: 'native' })
    return
  }
  try {
    await player.start()
  } catch (e) {
    console.error(e)
    mediaStop()
    s.notify('error', 'Audio: ' + String(e))
    return
  }
  if (request !== audioRequest) {
    // stopped meanwhile (e.g. the media notification paused for a call)
    player.suspend()
    return
  }
  // (the codec first: the store's change would tell it once more)
  const codec = audioCodec({ ...useStore.getState(), audioEnabled: true })
  told(codec)
  useStore.getState().set({ audioEnabled: true })
  send({ type: 'audio', enabled: true, codec })
}

export function stopAudio() {
  audioRequest++
  useStore.getState().set({ audioEnabled: false, audioPlaying: false })
  send({ type: 'audio', enabled: false })
  player.suspend()
  mediaStop()
}

/** Previous / next station of the current multiplex (media keys, notification). */
export function stepService(dir: 1 | -1) {
  const s = useStore.getState()
  const list = (s.ensemble.services ?? []).filter((x) => x.isAudio)
  // (FM: no stations of a multiplex to step through)
  if (!list.length || s.selected?.sid === FM_SID) return
  const i = list.findIndex((x) => x.sid === s.selected?.sid)
  const next = list[(i + dir + list.length) % list.length]
  selectService(next.sid, 0)
}

initMediaSession({ play: () => play(), stop: () => stopAudio(), step: stepService })

export function toggleAudio() {
  if (useStore.getState().audioEnabled) stopAudio()
  else play()
}

/** Play; with nothing chosen yet (a new installation after its first scan)
 *  the first station of the multiplex received. */
export function play() {
  const s = useStore.getState()
  const first = (s.ensemble.services ?? []).find((x) => x.isAudio)
  if (!s.selected && s.ensemble.valid && first) selectService(first.sid, 0)
  else startAudio()
}

/** The tuner is locked for this client: no admin login, no tuning password. */
export function tuningLocked(s = useStore.getState()) {
  return !!s.hello?.tunerLocked && !s.admin && !s.tuner
}

/** The channel may be tuned by this client (listeners: Settings > Access). */
export function channelAllowed(channel: string, s = useStore.getState()) {
  const allowed = s.hello?.allowedChannels ?? []
  return s.admin || !allowed.length || allowed.includes(channel.toUpperCase())
}

/** The channel plays on a receiver of this listener's own, the main one stays
 *  (a mapped channel while the server allows it; the admin moves the main one,
 *  unless there is no tuner: then the admin gets a receiver of its own too). */
export function ownMultiplex(channel: string, s = useStore.getState()) {
  const ch = channel.toUpperCase()
  return !!s.hello?.listenerMultiplex && (!s.admin || !!s.state?.noTuner) && (s.state?.mappedChannels ?? []).some((c) => c.toUpperCase() === ch)
}

/** Says why this client may not tune (to `channel`): true when it may not. */
function tuneRefused(s: ReturnType<typeof useStore.getState>, channel?: string) {
  // (the tuner lock is for the main receiver; a background scan going on goes
  // back to the admin's multiplex, a station of it ends the scan)
  const home = !!channel && !!s.state?.scan?.silent && s.state.scan.returnTo === channel
  if (tuningLocked(s) && !(channel && ownMultiplex(channel, s)) && !home) {
    s.notify('warning', 'tuner_locked')
    return true
  }
  if (channel && !channelAllowed(channel, s)) {
    s.notify('warning', 'channel_not_allowed')
    return true
  }
  return false
}

/** Select a service; `channel` is given when the service is on another ensemble. */
export function selectService(sid: number, scids = 0, channel?: string) {
  const s = useStore.getState()
  const cur = s.ensemble.channel
  if (channel && channel !== cur && tuneRefused(s, channel)) return
  if (s.selected?.sid !== sid || (channel && channel !== cur)) dropSlide(sid)
  else if (s.selected.scids !== scids) {
    dropSlide(sid)
    dropComponent(sid)
  }
  s.set({ selected: { sid, scids } })
  save('selected', { sid, scids })
  player.flush()
  send({ type: 'select', sid, scids, channel: channel ?? cur ?? undefined })
  if (!s.audioEnabled) startAudio()
}

/** Service id of the FM tuner's audio. */
export const FM_SID = 0xffffffff

export function fmTune(khz: number) {
  if (tuneRefused(useStore.getState())) return
  send({ type: 'fmTune', khz: Math.round(khz) })
}

export function linkingCommand(p: { mode?: 'auto' | 'dab' | 'fm'; ab?: boolean; search?: boolean; enabled?: boolean }) {
  if (tuneRefused(useStore.getState())) return
  send({ type: 'linking', ...p })
}

export function fmAntenna(n: number) {
  if (tuneRefused(useStore.getState())) return
  send({ type: 'fmAntenna', antenna: n })
}

/** Another antenna input of the receiver (SoapySDR, DeviceStatus.antennas): like tuning. */
export function setAntenna(name: string) {
  if (tuneRefused(useStore.getState())) return
  send({ type: 'antenna', name })
}

export function fmScan() {
  send({ type: 'fmScan' })
}

export function tune(channel: string) {
  if (tuneRefused(useStore.getState(), channel)) return
  send({ type: 'tune', channel })
}

export function stepChannel(dir: 1 | -1) {
  const s = useStore.getState()
  if (fixedChannelOf(s)) {
    s.notify('warning', 'channel_fixed')
    return
  }
  const all = (s.hello?.channels ?? []).filter((c) => channelAllowed(c.name, s))
  // without a tuner, or with the tuner locked and own multiplexes: the mapped channels
  const mappedOnly = s.state?.noTuner || (tuningLocked(s) && !!s.hello?.listenerMultiplex)
  const chans = mappedOnly ? all.filter((c) => (s.state?.mappedChannels ?? []).includes(c.name)) : all
  const i = chans.findIndex((c) => c.name === s.state?.channel)
  const n = chans[(i + dir + chans.length) % chans.length]
  if (n) tune(n.name)
}

export function setVolume(v: number) {
  useStore.getState().set({ volume: v, muted: false })
  save('volume', v)
  applyVolume()
}

function applyVolume() {
  player.applyVolume()
  if (nativeAudio() && useStore.getState().audioEnabled) send(speakerSettings())
}

/** The buffer chosen (seconds). */
export function setBuffer(v: number) {
  save('buffer', v)
  player.setTarget(v)
  if (nativeAudio() && useStore.getState().audioEnabled) send(speakerSettings())
}

/** The program plays the sound, or the page does (Settings). */
export function setNativeAudio(on: boolean) {
  const s = useStore.getState()
  const playing = s.audioEnabled
  if (playing) stopAudio()
  s.set({ nativeAudio: on })
  save('nativeAudio', on)
  // (a click: the page may start its sound)
  if (playing) void startAudio()
}

/** Louder or quieter by `delta` (keyboard); unmutes like the slider. */
export function stepVolume(delta: number) {
  const v = useStore.getState().volume
  setVolume(Math.round(Math.min(1, Math.max(0, v + delta)) * 100) / 100)
}

export function toggleMute() {
  const s = useStore.getState()
  s.set({ muted: !s.muted })
  applyVolume()
}

export function setCodec(codec: 'opus' | 'pcm') {
  const s = useStore.getState()
  s.set({ codec })
  save('codec', codec)
  if (s.audioEnabled && !nativeAudio()) {
    const c = audioCodec()
    told(c)
    send({ type: 'audio', enabled: true, codec: c })
  }
}

/** The admin login: the password goes to the server once, its answer brings the token kept for reconnects (ws.ts). */
export function login(password: string) {
  send({ type: 'login', password })
}

export function logout() {
  sessionSet('magicdab.session', null)
  sessionSet('magicdab.pw', null)
  send({ type: 'logout' })
}

/** The gate of a private server: the administrator or the tuning password
 *  (the server tells which it was; ws.ts keeps the token of the login for reconnects). */
export function enter(password: string) {
  useStore.getState().set({ gate: { pending: password, error: false, locked: false } })
  send({ type: 'enter', password })
}

/** The answer to "are you still listening?". */
export function stillHere() {
  useStore.getState().set({ stillHere: null })
  send({ type: 'stillHere' })
}

/** Unlock tuning with the tuning password (the token of the login is kept for reconnects, as the admin's). */
export function tuneLogin(password: string) {
  send({ type: 'tuneLogin', password })
}

export function tuneLogout() {
  sessionSet('magicdab.tunesession', null)
  sessionSet('magicdab.tunepw', null)
  send({ type: 'tuneLogout' })
}

/** Admin: close the connections of an address, or ban it (`hours` 0: until lifted). */
export function kickAddress(address: string) {
  send({ type: 'kick', address })
}

export function banAddress(address: string, reason: string, hours = 0) {
  send({ type: 'ban', address, reason, hours })
}

export function unbanAddress(address: string) {
  send({ type: 'unban', address })
}

/** `plan`: chosen on the scanner's page (the admin or the tuning password);
 *  without one the scan goes once through the band. passes 0: on and on. */
export function startScan(plan?: { mode: string; order: string; passes: number; channels?: string[] }) {
  if (tuneRefused(useStore.getState())) return
  send({ type: 'scan', action: 'start', ...plan })
}

export function stopScan() {
  send({ type: 'scan', action: 'stop' })
}

export function saveSettings(settings: Record<string, unknown>) {
  send({ type: 'settings', settings })
}

/** Import a transmitter list; a big one goes in parts, the server takes small messages only. */
/** The admin's transmitter CSV deleted (the MagicDAB list stays). */
export function clearTxDb() {
  send({ type: 'txdbClear' })
}

export function importTxDb(csv: string) {
  const size = 256 * 1024
  if (csv.length <= size) return send({ type: 'txdb', csv })
  for (let start = 0, part = 0; start < csv.length; part++) {
    let end = Math.min(csv.length, start + size)
    // a character outside the BMP must not be split between two parts
    const c = csv.charCodeAt(end - 1)
    if (end < csv.length && c >= 0xd800 && c <= 0xdbff) end--
    send({ type: 'txdbPart', part, last: end >= csv.length, csv: csv.slice(start, end) })
    start = end
  }
}
