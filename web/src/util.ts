import type { AudioFormat, Component, Ensemble, EnsembleEntry, Service } from './types'
import { saveInApp } from './desktop'

/** An address of this server ("/background/…") relative to the page, which
 *  may be under a path of a reverse proxy (docs/embedding.md). */
export function pageUrl(u: string): string
export function pageUrl(u: string | undefined): string | undefined
export function pageUrl(u: string | undefined) {
  return u && u.startsWith('/') && !u.startsWith('//') ? location.pathname.replace(/[^/]*$/, '') + u.slice(1) : u
}

/** The label of a multiplex known from the station list by its EId (hex), the
 *  one on one of the channels given when the EId is on several (other countries). */
export function ensembleLabel(list: EnsembleEntry[], eid: string, channels: (string | null | undefined)[] = []): string | null {
  return ensembleEntry(list, eid, channels)?.label.trim() ?? null
}

/** The multiplex of the station list with this EId (see ensembleLabel). */
export function ensembleEntry(list: EnsembleEntry[], eid: string, channels: (string | null | undefined)[] = []): EnsembleEntry | null {
  const n = parseInt(eid, 16)
  const found = list.filter((e) => e.eid === n && e.label?.trim())
  return found.find((e) => channels.includes(e.channel)) ?? found[0] ?? null
}

/** The channels for ETI/EDI streams only (consts.rs VIRTUAL): N1 ... N19, no frequency. */
export const VIRTUAL_CHANNELS = Array.from({ length: 19 }, (_, i) => `N${i + 1}`)

export const isVirtual = (ch: string) => VIRTUAL_CHANNELS.includes(ch)

/** Order of a DAB channel in the band (5A ... 13F), then N1 ... N19, unknown last. */
export function channelOrder(ch: string | null | undefined): number {
  const m = /^(\d+)([A-F])$/.exec(ch ?? '')
  if (m) return Number(m[1]) * 10 + m[2].charCodeAt(0) - 65
  const n = VIRTUAL_CHANNELS.indexOf(ch ?? '')
  return n < 0 ? 1000 : 500 + n
}

/** Nothing for a channel without a frequency (N1 ... N19). */
export function mhz(khz: number | null | undefined) {
  return khz ? (khz / 1000).toFixed(3) : ''
}

export const withMhz = (khz: number | null | undefined) => (khz ? `${mhz(khz)} MHz` : '')

/** Power in kW as the database has it: 7.94, not 7.940000057220459 (a 32-bit float). */
export function kw(v: number) {
  return String(Math.round(v * 1000) / 1000)
}

export function fmMhz(khz: number) {
  return (khz / 1000).toFixed(1)
}

/** How the audio of a station is coded: "AAC 24 kHz + SBR → 48 kHz + PS". */
export function audioCoding(f: AudioFormat) {
  const khz = (hz: number) => `${hz / 1000} kHz`
  // (24 kHz and less: the half rates of MPEG-2)
  if (f.codec === 'MP2') return `MPEG-${f.sampleRate < 32000 ? 2 : 1} Audio Layer II ${khz(f.sampleRate)}`
  if (!f.sbr) return `AAC-LC ${khz(f.sampleRate)}`
  return `AAC ${khz(f.sampleRate / 2)} + SBR → ${khz(f.sampleRate)}${f.ps ? ' + PS' : ''}`
}

export function hex(v: number | null | undefined, digits = 4) {
  if (v === null || v === undefined) return ''
  return v.toString(16).toUpperCase().padStart(digits, '0')
}

/** ECC-qualified service id, e.g. E2A5C1. */
export function fullSid(s: Service) {
  if (s.isData && s.sid > 0xffff) return hex(s.sid, 8)
  return (s.ecc ? hex(s.ecc, 2) : '') + hex(s.sid)
}

export function channelForKhz(channels: { name: string; frequency: number | null }[] | undefined, khz: number) {
  return channels?.find((c) => c.frequency === khz)?.name ?? ''
}

/** Initials used for a service without logo. */
/** A station name for comparing: its letters and digits, small. */
function nameKey(s: string) {
  return Array.from(s).filter((c) => /[\p{L}\p{N}]/u.test(c)).join('').toLowerCase()
}

/** How alike two station names are, 0..1: one within the other 1 ("KITE101!" and
 * "Kite 101"), else the share of letter pairs in common ("R.KESTREL" and "Radio
 * Kestrel" 0.67, "KITE101!" and "MÖWE JAZZ" 0). As radiodns.rs similar. */
export function similar(a: string, b: string) {
  const [x, y] = [nameKey(a), nameKey(b)]
  if (!x || !y) return 0
  if (x.includes(y) || y.includes(x)) return 1
  const pairs = (s: string) => {
    const c = Array.from(s)
    return c.slice(1).map((ch, i) => c[i] + ch)
  }
  const [p, q] = [pairs(x), pairs(y)]
  const total = p.length + q.length
  let common = 0
  for (const pair of p) {
    const i = q.indexOf(pair)
    if (i >= 0) {
      q.splice(i, 1)
      common++
    }
  }
  return total ? (2 * common) / total : 0
}

export function sameStation(a: string, b: string) {
  return similar(a, b) >= 0.5
}

const conflictCache = new WeakMap<object, Set<string>>()

/** The SIds (`ecc:sid`) given to two stations in the station list: heard under
 * two names not alike (KITE101! and MÖWE JAZZ, C5A7). As
 * servicelist.rs sid_conflict. */
export function sidConflicts(list: { ecc: number; services: { sid: number; ecc: number | null; label: string }[] }[]): Set<string> {
  const cached = conflictCache.get(list)
  if (cached) return cached
  const names = new Map<string, string[]>()
  for (const e of list) {
    for (const s of e.services) {
      if (!s.label.trim()) continue
      const key = `${s.ecc ?? e.ecc}:${s.sid}`
      const seen = names.get(key) ?? []
      if (seen.every((n) => !sameStation(n, s.label))) seen.push(s.label)
      names.set(key, seen)
    }
  }
  const out = new Set([...names].filter(([, n]) => n.length > 1).map(([k]) => k))
  conflictCache.set(list, out)
  return out
}

/** The logos of one station among those under its SId: all of them, unless the
 * SId is given to two stations (`conflict`); then those its own multiplex sent,
 * else those whose station name is nearest its label (at least half alike),
 * else none. As spi.rs for_station. */
export function forStation<T extends { label?: string; eid?: number }>(list: T[], label: string | undefined, eid: number | undefined, conflict: boolean): T[] {
  if (!conflict) return list
  if (eid !== undefined) {
    const own = list.filter((v) => v.eid === eid)
    if (own.length) return own
  }
  if (!label) return []
  const score = (v: T) => (v.label ? similar(v.label, label) : 0)
  const best = Math.max(0, ...list.map(score))
  return best < 0.5 ? [] : list.filter((v) => score(v) >= best - 1e-9)
}

export function initials(label: string) {
  const words = label.replace(/[^\p{L}\p{N} ]/gu, ' ').split(/\s+/).filter(Boolean)
  if (words.length === 0) return '?'
  if (words.length === 1) return words[0].slice(0, 3).toUpperCase()
  return (words[0][0] + words[1][0] + (words[2]?.[0] ?? '')).toUpperCase()
}

/** Stable pastel colour derived from a service id. */
export function serviceColor(sid: number) {
  const h = (sid * 47) % 360
  return `hsl(${h} 55% 45%)`
}

/** SNR thresholds, shifted by the protection of the audio service. */
const SNR_OFFSETS: Record<string, number> = {
  'UEP 1': 1.0, 'UEP 2': 2.0, 'UEP 3': 3.0, 'UEP 4': 4.0, 'UEP 5': 5.5,
  'EEP 1-A': -0.8, 'EEP 2-A': 0.0, 'EEP 3-A': 1.2, 'EEP 4-A': 4.0,
  'EEP 1-B': 0.4, 'EEP 2-B': 1.9, 'EEP 3-B': 2.7, 'EEP 4-B': 4.6,
}

export function signalLevel(synced: boolean, signal: boolean, snr: number, protection?: string | null): 0 | 1 | 2 | 3 {
  if (!signal && !synced) return 0
  const off = protection ? (SNR_OFFSETS[protection] ?? 0) : 0
  if (!synced) return 1
  if (snr < 7 + off) return 1
  if (snr < 10 + off) return 2
  return 3
}

export function findService(ens: Ensemble, sid: number | undefined | null) {
  if (sid === undefined || sid === null) return undefined
  return ens.services?.find((s) => s.sid === sid)
}

/** The announcement types of FIG 0/18 and 0/19 as the server names them (asw bits 0..10). */
export const ANNOUNCEMENT_TYPES = [
  'Alarm',
  'Road Traffic flash',
  'Transport flash',
  'Warning/Service',
  'News flash',
  'Area weather flash',
  'Event announcement',
  'Special event',
  'Programme Information',
  'Sport report',
  'Financial report',
]

export type Announcement = NonNullable<Ensemble['announcements']>[number]

/** Announcements on air now that concern `svc`: its cluster (or the alarm
 *  cluster 0xFF of all services) and a type it supports (FIG 0/18). */
export function announcementsFor(ens: Ensemble, svc: Service | undefined): Announcement[] {
  if (!svc) return []
  return (ens.announcements ?? []).filter(
    (a) => (a.cluster === 0xff || svc.clusters.includes(a.cluster)) && a.types.some((t) => t === 'Alarm' || svc.asu.includes(t)),
  )
}

/** The service whose audio is the announcement's sub-channel (its primary component). */
export function announcementSource(ens: Ensemble, a: Announcement): Service | undefined {
  return ens.services?.find((s) => s.components.some((c) => c.primary && c.tmid === 0 && c.subch === a.subch))
}

/** Audio components of a service besides its primary one (SCIdS 1, 2...):
 *  programmes of their own, on their own sub-channel, under its SId. */
export function secondaries(svc: Service): Component[] {
  return svc.components.filter((c) => !c.primary && c.tmid === 0 && !!c.scids)
}

/** Name of a secondary component: its label (FIG 1/4), else the service's with its number. */
export function componentLabel(svc: Service, c: Component) {
  return c.label?.trim() || `${svc.label} ${(c.scids ?? 0) + 1}`
}

/** Key of a component's "now playing" line (dlsAll): the SId, "SId:SCIdS" for a secondary one. */
export function dlsKey(sid: number, scids?: number | null) {
  return scids ? `${sid}:${scids}` : String(sid)
}

const asComponent = new WeakMap<Service, Map<number, Service>>()

/** What plays: the service, or for a secondary component the service as that
 *  component (its label, its sub-channel, `scids`). The same object as long as
 *  the ensemble's is, so a store selector may return it. */
export function playingService(ens: Ensemble, sel: { sid: number; scids: number } | null | undefined): Service | undefined {
  const svc = findService(ens, sel?.sid)
  if (!svc || !sel?.scids) return svc
  const c = secondaries(svc).find((x) => x.scids === sel.scids)
  if (!c) return svc
  let byScids = asComponent.get(svc)
  if (!byScids) asComponent.set(svc, (byScids = new Map()))
  let v = byScids.get(sel.scids)
  if (!v) {
    const sc = ens.subchannels?.find((x) => x.id === c.subch)
    const label = componentLabel(svc, c)
    v = {
      ...svc,
      scids: sel.scids,
      label,
      short: c.short?.trim() || label,
      long: c.long ?? null,
      language: c.language ?? svc.language,
      ca: c.ca,
      codec: c.ctype === 63 ? 'DAB+' : 'DAB',
      ascty: c.ctype,
      bitrate: c.bitrate ?? sc?.bitrate ?? null,
      subchannel: c.subch,
      protection: c.protection ?? sc?.protection ?? null,
      codeRate: sc?.codeRate ?? null,
      startCu: sc?.start ?? null,
      sizeCu: sc?.size ?? null,
    }
    byScids.set(sel.scids, v)
  }
  return v
}

export function formatDuration(sec: number) {
  const m = Math.floor(sec / 60)
  const s = Math.floor(sec % 60)
  return `${m}:${s.toString().padStart(2, '0')}`
}

export function ago(unix: number) {
  const d = Date.now() / 1000 - unix
  if (d < 90) return `${Math.round(d)} s`
  if (d < 5400) return `${Math.round(d / 60)} min`
  if (d < 172800) return `${Math.round(d / 3600)} h`
  return `${Math.round(d / 86400)} d`
}

export function downloadText(name: string, text: string, mime = 'text/csv') {
  if (saveInApp(name, new Blob([text], { type: mime }))) return
  const url = URL.createObjectURL(new Blob([text], { type: mime }))
  const a = document.createElement('a')
  a.href = url
  a.download = name
  a.click()
  setTimeout(() => URL.revokeObjectURL(url), 1000)
}

export function downloadBlob(name: string, blob: Blob) {
  if (saveInApp(name, blob)) return
  const url = URL.createObjectURL(blob)
  const a = document.createElement('a')
  a.href = url
  a.download = name
  document.body.appendChild(a)
  a.click()
  a.remove()
  setTimeout(() => URL.revokeObjectURL(url), 5000)
}

/** Short age of a unix timestamp, e.g. "5 min", "3 h", "2 d". */
export function ageShort(ts: number, lang: string) {
  const s = Math.max(0, Date.now() / 1000 - ts)
  if (s < 90) return ({ pl: 'teraz', de: 'jetzt', nl: 'nu', fr: "à l'instant", cs: 'teď', sk: 'teraz', it: 'ora', es: 'ahora', hr: 'sada', nb: 'nå', da: 'nu', sv: 'nu', bg: 'сега' } as Record<string, string>)[lang] ?? 'now'
  if (s < 3600) return `${Math.round(s / 60)} min`
  if (s < 86400 * 2) return `${Math.round(s / 3600)} h`
  return `${Math.round(s / 86400)} d`
}

let utc: boolean | null = null

/** Times in UTC instead of this computer's (Settings, kept by this browser). */
export function utcTimes(): boolean {
  if (utc === null) {
    try {
      utc = localStorage.getItem('magicdab.utcTimes') === 'true'
    } catch {
      utc = false
    }
  }
  return utc
}

export function setUtcTimes(v: boolean) {
  utc = v
  try {
    localStorage.setItem('magicdab.utcTimes', JSON.stringify(v))
  } catch {
    /* not kept */
  }
}

const pad2 = (n: number) => n.toString().padStart(2, '0')

/** The fields of a unix timestamp, in UTC or this computer's time. */
function parts(ts: number) {
  const d = new Date(ts * 1000)
  return utcTimes()
    ? { y: d.getUTCFullYear(), mo: d.getUTCMonth() + 1, d: d.getUTCDate(), h: d.getUTCHours(), mi: d.getUTCMinutes(), s: d.getUTCSeconds() }
    : { y: d.getFullYear(), mo: d.getMonth() + 1, d: d.getDate(), h: d.getHours(), mi: d.getMinutes(), s: d.getSeconds() }
}

/** " UTC" after a time shown in UTC. */
export function utcMark(): string {
  return utcTimes() ? ' UTC' : ''
}

/** Clock time of a unix timestamp (14:05:09; `mark`: " UTC" after it in UTC). */
export function clockTime(ts: number, mark = true): string {
  const p = parts(ts)
  return `${pad2(p.h)}:${pad2(p.mi)}:${pad2(p.s)}${mark ? utcMark() : ''}`
}

/** Day, month and clock time of a unix timestamp (06.12 14:05:09). */
export function dayClockTime(ts: number): string {
  const p = parts(ts)
  return `${pad2(p.d)}.${pad2(p.mo)} ${pad2(p.h)}:${pad2(p.mi)}:${pad2(p.s)}`
}

/** Date and time of a unix timestamp (06.12.2026 14:05:09). */
export function dateTime(ts: number): string {
  const p = parts(ts)
  return `${pad2(p.d)}.${pad2(p.mo)}.${p.y} ${pad2(p.h)}:${pad2(p.mi)}:${pad2(p.s)}${utcMark()}`
}

export function fmtSize(n: number) {
  return n >= 1024 * 1024 ? `${(n / 1048576).toFixed(1)} MB` : n >= 1024 ? `${(n / 1024).toFixed(1)} kB` : `${n} B`
}

/** Size of a slide and how long it was received ("24.3 kB, received in 14.2 s"). */
export function slideInfo(t: (key: string) => string, s: { size: number; seconds?: number | null }) {
  return [fmtSize(s.size), s.seconds ? t('slide_took').replace('{s}', s.seconds.toFixed(1)) : ''].filter(Boolean).join(', ')
}

/** Time of a unix timestamp, with the date when it is not today. */
export function whenShort(ts: number) {
  const p = parts(ts)
  const now = parts(Date.now() / 1000)
  const time = `${pad2(p.h)}:${pad2(p.mi)}${utcMark()}`
  if (p.y === now.y && p.mo === now.mo && p.d === now.d) return time
  return `${pad2(p.d)}.${pad2(p.mo)} ${time}`
}
