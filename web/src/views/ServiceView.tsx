import { useMemo, useState } from 'react'
import { ArrowLeftRight, ChevronLeft, ChevronRight, Globe, ImageOff, Link2, ListTree, Loader2, Lock, Megaphone, Music2, Network, Tags } from 'lucide-react'
import { useStore, useChannelAllowed, followedLabel } from '../store'
import type { SlideProgress } from '../store'
import { useT } from '../i18n'
import { Logo, Flag, FavStar, ListenerCount, CacheTag, SignalBars, Tip, useDismiss, scrollIntoList, safeUrl } from '../components/common'
import { TuneLockButton } from '../components/TuneDialog'
import { selectService, tune, stepChannel, tuningLocked } from '../actions'
import { startRecording, stopRecording } from '../audio/recorder'
import { player } from '../audio/player'
import { pageCodec } from '../audio/speaker'
import { useEffect, useRef } from 'react'
import { ageShort, ANNOUNCEMENT_TYPES, announcementsFor, announcementSource, audioCoding, channelOrder, componentLabel, dateTime, dlsKey, ensembleEntry, ensembleLabel, findService, fmMhz, fullSid, hex, mhz, playingService, secondaries, slideInfo, whenShort } from '../util'
import type { Announcement } from '../util'
import { announcementBack, goBack, listenToAnnouncement } from '../announcements'
import type { Service, Linking, LinkInfo, EnsembleEntry } from '../types'
import { StationBrowser } from './StationsView'
import { NowDetails } from '../components/NowDetails'
import { JournalineCard } from '../components/Journaline'
import { useSlideLogoUrl } from '../components/logo'

const EMPTY: string[] = []

/** True on phone sized screens (same breakpoint as the CSS). */
function useIsMobile() {
  const q = '(max-width: 760px)'
  const [m, setM] = useState(() => window.matchMedia(q).matches)
  useEffect(() => {
    const mq = window.matchMedia(q)
    const f = () => setM(mq.matches)
    mq.addEventListener('change', f)
    return () => mq.removeEventListener('change', f)
  }, [])
  return m
}

function codecLabel(codec?: string | null, sbr?: boolean, ps?: boolean) {
  if (codec === 'DAB') return 'MP2'
  if (codec === 'DAB+' || codec?.startsWith('HE') || codec === 'AAC-LC') {
    if (ps) return 'HE-AAC v2'
    if (sbr) return 'HE-AAC'
    return codec === 'DAB+' ? 'AAC' : codec === 'AAC-LC' ? 'AAC-LC' : codec
  }
  return codec ?? ''
}

function fmtFreq(kind: string, f: { khz: number; channel: string | null }) {
  if (kind === 'FM') return `${fmMhz(f.khz)} MHz`
  if (kind === 'DAB') return f.channel ? `${f.channel} (${mhz(f.khz)})` : `${mhz(f.khz)} MHz`
  return `${f.khz} kHz`
}

/** Whether the linking of a station is shown unfolded (this browser remembers it). */
function linkingOpen(): boolean {
  try {
    return localStorage.getItem('magicdab.linkingOpen') === '1'
  } catch {
    return false
  }
}

/** Other multiplexes of a station (FIG 0/24): the ones on the station list
 *  here by their label first, then the rest by channel; one to a cell. */
export function OeEnsembleList({ items }: { items: { eid: string; channels: (string | null)[]; title?: string }[] }) {
  const list = useStore((s) => s.serviceList)
  const rows = items
    .map((e) => {
      const known = ensembleEntry(list, e.eid, e.channels)
      // (a multiplex FIG 0/21 gives no frequency of: the channel it was received on here)
      const channels = e.channels.filter((c): c is string => !!c)
      return { ...e, channels: channels.length || !known ? channels : [known.channel], label: known?.label.trim() ?? null }
    })
    .sort((a, b) => Number(!a.label) - Number(!b.label) || channelOrder(a.channels[0]) - channelOrder(b.channels[0]))
  return (
    <div className="oe-grid">
      {rows.map((e) => (
        <span key={e.eid} className="oe-item" title={e.title ?? `EId ${e.eid}`}>
          <span className="oe-ch">{e.channels.join(', ')}</span>
          {e.label ? <span className="oe-name">{e.label}</span> : null}
          <span className="hint">{e.label ? e.eid : `EId ${e.eid}`}</span>
        </span>
      ))}
    </div>
  )
}

function LinkingInfo({ linking, cacheTime }: { linking: Linking; cacheTime?: number }) {
  const t = useT()
  const { links, frequencies } = linking
  const list = useStore((s) => s.serviceList)
  // (the multiplex tuned is no other one, though some list it)
  const tuned = useStore((s) => s.ensemble.eid)
  const ensembles = linking.ensembles.filter((e) => parseInt(e.eid, 16) !== tuned)
  if (!links.length && !frequencies.length && !ensembles.length) return null
  // (a multiplex received here: its label)
  const label = (e: Linking['ensembles'][number]) => ensembleLabel(list, e.eid, e.frequencies.map((x) => x.channel))
  // folded: one line of what there is (FM PI 3100, 92.6 MHz, EId 3E22)
  const brief = [
    ...links.map((l) => `${l.kind} ${l.id}`),
    ...frequencies.flatMap((f) => f.frequencies.map((x) => fmtFreq(f.kind, x))),
    ...ensembles.map((e) => label(e) ?? `EId ${e.eid}`),
  ]
  const shown = [...new Set(brief)]
  return (
    <details
      className="link-box"
      open={linkingOpen()}
      onToggle={(e) => {
        try {
          localStorage.setItem('magicdab.linkingOpen', (e.target as HTMLDetailsElement).open ? '1' : '0')
        } catch {
          /* not remembered */
        }
      }}
    >
      <summary>
        <ChevronRight size={14} className="link-chevron" aria-hidden />
        <span className="link-title">{t('linking_title')}</span>
        <span className="hint link-brief">
          {shown.slice(0, 4).join(', ')}
          {shown.length > 4 ? ', …' : ''}
        </span>
      </summary>
      {links.length > 0 && (
        <div className="link-sec">
          <h4 title={t('linking_help')}>{t('service_linking_short')}</h4>
          {links.map((l, i) => (
            <div key={i} className="link-row">
              <span className="link-kind">{l.kind}</span>
              <span>
                {l.kind === 'FM' ? 'PI ' : l.kind === 'DAB' ? 'SId ' : ''}
                <b>{l.id}</b>
                {l.label ? ` ${l.label}` : ''}
                {l.ecc ? <span className="hint"> ECC {l.ecc}</span> : null}
              </span>
              <span className={'chip' + (l.hard ? ' hard' : '')} title={l.hard ? t('hard_help') : t('soft_help')}>
                {l.hard ? t('hard_link') : t('soft_link')}
              </span>
              {!l.active && <span className="hint">{t('inactive')}</span>}
              {l.cached && <CacheTag time={cacheTime} />}
            </div>
          ))}
        </div>
      )}
      {frequencies.length > 0 && (
        <div className="link-sec">
          <h4 title={t('fi_help')}>{t('alt_frequencies')}</h4>
          {frequencies.map((f, i) => (
            <div key={i} className="link-row">
              <span className="link-kind">{f.kind}</span>
              <span className="hint">{f.kind === 'FM' ? `PI ${f.ref}` : f.kind === 'DAB' ? `EId ${f.ref}` : f.ref}</span>
              <span>
                {f.frequencies.map((x) => (
                  <span key={x.khz} className="chip">
                    {fmtFreq(f.kind, x)}
                  </span>
                ))}
                {f.cached && <CacheTag time={cacheTime} />}
              </span>
            </div>
          ))}
        </div>
      )}
      {ensembles.length > 0 && (
        <div className="link-sec">
          <h4 title={t('oe_help')}>
            {t('also_on')} {ensembles.some((e) => e.cached) && <CacheTag time={cacheTime} />}
          </h4>
          <OeEnsembleList
            items={ensembles.map((e) => ({
              eid: e.eid,
              channels: e.frequencies.map((x) => x.channel ?? mhz(x.khz)),
              title: `EId ${e.eid}` + (e.frequencies.length ? ', ' + e.frequencies.map((x) => fmtFreq('DAB', x)).join(', ') : ''),
            }))}
          />
        </div>
      )}
    </details>
  )
}

/**
 * Level of the programme: loudness as in broadcasting (EBU R128, LUFS:
 * momentary as the bar, integrated and short-term as numbers) and the highest
 * sample peak as a number of its own (dBFS: another quantity, so not on the
 * loudness bar); a plain peak bar where the browser cannot measure loudness.
 */
function LevelMeter() {
  const t = useT()
  const bar = useRef<HTMLDivElement>(null)
  const silentSince = useRef<number>(Date.now())
  const [silent, setSilent] = useState(false)
  const meter = useStore((s) => s.meter)
  // -40 ... 0 on the bar
  const pos = (db: number) => Math.max(0, Math.min(100, ((db + 40) / 40) * 100))
  useEffect(() => {
    const i = window.setInterval(() => {
      const p = player.peak
      player.peak *= 0.85
      if (!useStore.getState().meter) {
        const db = p > 0 ? 20 * Math.log10(p) : -90
        if (bar.current) bar.current.style.width = `${Math.max(0, Math.min(100, ((db + 60) / 60) * 100))}%`
      }
      if (p > 0.0005) silentSince.current = Date.now()
      setSilent(Date.now() - silentSince.current > 2500)
    }, 120)
    return () => window.clearInterval(i)
  }, [])
  useEffect(() => {
    if (!meter) return
    if (bar.current) bar.current.style.width = `${pos(meter.m)}%`
  }, [meter])
  const fmt = (v: number) => (Number.isFinite(v) ? v.toFixed(1) : '−∞')
  // (over full scale with its sign: +3.1 is no -3.1)
  const signed = (v: number) => (v > 0 ? '+' : '') + fmt(v)
  return (
    <span className="meter-wrap" title={meter ? t('loudness_help') : silent ? t('silence') : ''}>
      <span className="meter">
        <span ref={bar} />
      </span>
      {meter && !silent && (
        <span className="meter-values">
          <span>
            I <b>{fmt(meter.i)}</b>
          </span>
          <span>S {fmt(meter.s)} LUFS</span>
          <span>
            {t('peak')} <b className={meter.max > -1 ? 'over' : ''}>{signed(meter.max)}</b> dBFS
          </span>
        </span>
      )}
      {silent && <span className="silence">{t('silence')}</span>}
    </span>
  )
}

function RecordButtons() {
  const t = useT()
  const rec = useStore((s) => s.recording)
  // (the Opus recording is made of the audio sent to this browser)
  const codec = useStore((s) => pageCodec(s))
  const [, force] = useState(0)
  useEffect(() => {
    if (!rec) return
    const i = window.setInterval(() => force((x) => x + 1), 1000)
    return () => window.clearInterval(i)
  }, [rec])
  if (rec) {
    const secs = Math.floor((Date.now() - rec.started) / 1000)
    return (
      <button className="btn rec on" onClick={stopRecording} title={t('stop_record')}>
        ● {Math.floor(secs / 60)}:{(secs % 60).toString().padStart(2, '0')}, {(rec.bytes / 1048576).toFixed(1)} MB, {rec.format.toUpperCase()}
      </button>
    )
  }
  return (
    <span className="rec-group">
      <button className="btn rec" onClick={() => startRecording('aac')} title={t('record_aac')}>
        ● AAC
      </button>
      {codec === 'opus' && (
        <button className="btn rec" onClick={() => startRecording('opus')} title={t('record_opus')}>
          ● Opus
        </button>
      )}
    </span>
  )
}

/** Signal of another ensemble from the last scan: SNR while fresh, otherwise only the age. */
function MuxSignal({ snr, lastSeen }: { snr: number; lastSeen: number }) {
  const t = useT()
  const lang = useStore((s) => s.lang)
  const age = Date.now() / 1000 - lastSeen
  const fresh = age < 6 * 3600
  const lvl = snr >= 10 ? 3 : snr >= 6 ? 2 : snr > 0 ? 1 : 0
  return (
    <span className={'mux-signal' + (fresh ? '' : ' stale')} title={`${t('last_scan')}: ${dateTime(lastSeen)}`}>
      {fresh && snr > 0 && (
        <>
          <SignalBars level={lvl} synced snr={snr} />
          <b>{snr.toFixed(1)} dB</b>
        </>
      )}
      <span className="hint">{ageShort(lastSeen, lang)}</span>
    </span>
  )
}

/**
 * Same service (country code + PI/SId) on other ensembles: small icon with a
 * dropdown list. With the DAB services it is hard linked to (FIG 0/6: the same
 * programme under another SId, e.g. a local multiplex giving it its own), when
 * the ECC agrees or the ensemble is one the service is said to be in (FIG 0/24).
 */
function OtherMuxes({ svc }: { svc: Service }) {
  const t = useT()
  const list = useStore((s) => s.serviceList)
  const current = useStore((s) => s.ensemble)
  const [open, setOpen] = useState(false)
  const box = useRef<HTMLSpanElement>(null)
  useDismiss([box], open, () => setOpen(false))
  const allowed = useChannelAllowed()
  const ecc = svc.ecc
  const isCurrent = (e: { eid: number; channel: string }) => current.valid && e.eid === current.eid && e.channel === current.channel
  const hardLinks = (svc.linking?.links ?? [])
    .filter((l) => l.kind === 'DAB' && l.hard)
    .map((l) => ({ sid: parseInt(l.id, 16), ecc: l.ecc ? parseInt(l.ecc, 16) : null }))
    .filter((l) => l.sid !== svc.sid)
  const listed = new Set((svc.linking?.ensembles ?? []).map((x) => parseInt(x.eid, 16)))
  // (every ensemble once, with the SId to select there: its own first)
  const items: { e: EnsembleEntry; sid: number; sidEcc: number | null; linked: boolean }[] = []
  for (const e of list) {
    if (!allowed(e.channel) && !isCurrent(e)) continue
    if (e.services.some((x) => x.sid === svc.sid && (x.ecc === null || ecc === null || x.ecc === ecc))) {
      items.push({ e, sid: svc.sid, sidEcc: ecc, linked: false })
      continue
    }
    if (isCurrent(e)) continue
    const x = e.services.find((x) =>
      hardLinks.some(
        (l) =>
          (x.sid & 0xffff) === l.sid &&
          (listed.has(e.eid) || (l.ecc !== null ? x.ecc === l.ecc : x.ecc === null || ecc === null || x.ecc === ecc)),
      ),
    )
    if (x) items.push({ e, sid: x.sid, sidEcc: x.ecc, linked: true })
  }
  items.sort((a, b) => Number(isCurrent(b.e)) - Number(isCurrent(a.e)) || b.e.snr - a.e.snr)
  const others = items.filter((i) => !isCurrent(i.e))
  if (!others.length) return null
  return (
    <span className="dropdown" ref={box}>
      <button className="icon-btn other-mux-btn" title={t('other_mux')} onClick={() => setOpen(!open)}>
        <ArrowLeftRight />
        <span className="count">{others.length}</span>
      </button>
      {open && (
        <div className="dropdown-menu mux-menu">
          <div className="dropdown-title">
            {t('other_mux')}
            <span className="mux-title-svc">
              {svc.label} ({(ecc ? hex(ecc, 2) : '') + svc.sidHex})
            </span>
          </div>
          {items.map(({ e, sid, sidEcc, linked }) => {
            const cur = isCurrent(e)
            return (
              <button
                key={e.channel + e.eid}
                className={cur ? 'current' : ''}
                disabled={cur}
                onClick={() => {
                  setOpen(false)
                  selectService(sid, 0, e.channel)
                }}
              >
                <span className="mux-ch" title={`${mhz(e.frequency)} MHz`}>
                  {e.channel}
                </span>
                <span className="mux-label">{e.label}</span>
                {/* (under the name and the signal: the width of the menu; the frequency is the channel's) */}
                <span className="mux-meta hint">
                  <span>
                    EId {hex(e.ecc, 2)}
                    {hex(e.eid)}
                  </span>
                  {/* (another SId: hard linked, FIG 0/6) */}
                  <span className={linked ? 'mux-linked' : undefined} title={linked ? t('hard_help') : undefined}>
                    {linked && <Link2 size={12} aria-hidden />}
                    SId {hex(sidEcc, 2)}
                    {hex(sid)}
                  </span>
                </span>
                <span className="mux-side">
                  {cur ? (
                    <span className="now-tag">● {t('current_mux')}</span>
                  ) : (
                    <MuxSignal snr={e.snr} lastSeen={e.lastSeen} />
                  )}
                </span>
              </button>
            )
          })}
        </div>
      )}
    </span>
  )
}

function ServicePanel({ svc }: { svc?: Service }) {
  const t = useT()
  const mobile = useIsMobile()
  const cacheTime = useStore((s) => s.ensemble.cacheTime)
  const data = useStore((s) => (svc ? s.services[svc.sid] : undefined))
  const audioEnabled = useStore((s) => s.audioEnabled)
  const audioPlaying = useStore((s) => s.audioPlaying)
  const buffer = useStore((s) => s.audioBuffer)
  const underruns = useStore((s) => s.audioUnderruns)
  const lost = useStore((s) => s.audioLost)
  const codec = useStore((s) => pageCodec(s))
  const speakerError = useStore((s) => s.speakerError)
  const useRadioDns = useStore((s) => s.useRadioDns)
  const [preferVis, setPreferVis] = useState(false)
  const linkInfo = useStore((s) => s.linkInfo)
  const slideLogo = useSlideLogoUrl(svc?.sid, undefined, svc?.label)
  const parentLabel = useStore((s) => (svc?.scids ? findService(s.ensemble, svc.sid)?.label : undefined))
  // The multiplex arrives with errors in its FIC (better protected than any
  // station): a station without audio is too weak, not without it. A weak one
  // often gets no superframe at all, so no audio units either (03.12: the
  // encoder was blamed for a multiplex at 1 dB SNR).
  const weakSignal = useStore((s) => !!s.signal && (s.signal.fibErrorRate > 0.01 || (s.signal.ficBer ?? 0) > 0.05))
  // the sub-channel comes (about 4 s of it), not one audio unit decoded
  const st = data?.stats
  // a second multiplex on the channel: what explains the silence (not the
  // broadcaster's encoder, not a weak signal)
  const cochannel = useStore((s) => s.signal?.cochannel ?? EMPTY)
  const mixed = useStore((s) => !!s.signal?.interference) || cochannel.length > 0
  const noAudio = !!st && st.frames > 160 && st.auOk + st.auErrors === 0 && !weakSignal && !mixed
  // audio units come, but not one survived the error correction (a weak
  // signal, also in a DX recording of one): the silence explained
  const followed = useStore(followedLabel)
  const tooWeak = !!st && st.frames > 160 && st.auOk === 0 && (st.auErrors > 0 || weakSignal) && !mixed
  const linkFm = !!svc && linkInfo?.sid === svc.sid && linkInfo.source === 'fm'
  // (the follower searches: the station it looks for, not "No service")
  if (!svc) {
    return (
      <div className="service-panel">
        <div className="sp-head">
          <div className="name" style={{ color: 'var(--text-secondary)' }}>{followed ?? t('no_service')}</div>
        </div>
        <div className="slide-box">
          <div className="placeholder">
            <ImageOff />
          </div>
        </div>
        <div className="hint" style={{ textAlign: 'center' }}>{t('click_to_play')}</div>
      </div>
    )
  }
  const fmt = data?.format
  const dls = data?.dls
  // RadioVIS (pictures over the internet) when the listener allows RadioDNS data;
  // the broadcast slideshow comes first unless chosen otherwise
  const vis = useRadioDns ? data?.visSlide : undefined
  const showVis = !!vis && (!data?.slide || preferVis)
  const slide = showVis ? vis : data?.slide
  const slideLink = safeUrl(slide?.clickThroughUrl)
  const slideTitle = slide && [slide.contentName, slideInfo(t, slide)].filter(Boolean).join('\n')
  const tags = dls?.tags ?? []
  const tag = (name: string) => tags.find((x) => x.name === name)?.text
  // DL Plus: the common tags by name, every other one under its own (INFO.DATE_TIME,
  // INFO.WEATHER, PHONE.STUDIO...)
  const named: [string, string][] = [
    ['ITEM.TITLE', t('title')],
    ['ITEM.ARTIST', t('artist')],
    ['ITEM.ALBUM', t('album')],
    ['PROGRAMME.NOW', t('now')],
    ['PROGRAMME.NEXT', t('next')],
    ['PROGRAMME.HOST', t('host')],
  ]
  const fields: [string, string | undefined][] = [
    ...named.map(([name, label]): [string, string | undefined] => [label, tag(name)]),
    ...tags
      .filter((x) => x.text && x.name !== 'DUMMY' && x.name !== 'RFU' && !named.some(([name]) => name === x.name))
      .map((x): [string, string] => {
        // (a name of its own where the dictionaries have one, else the DL Plus one)
        const key = `dlp_${x.name.toLowerCase().replace(/\./g, '_')}`
        const label = t(key)
        return [label !== key ? label : x.name, x.text]
      }),
  ]
  const stereo = fmt ? (fmt.stereo ? 'STEREO' : 'MONO') : null
  const coding = fmt?.sampleRate ? audioCoding(fmt) : undefined
  const hasLinking = svc.linking.links.length > 0 || svc.linking.frequencies.length > 0 || svc.linking.ensembles.length > 0
  // (in a box like the DLS, with an icon of its own: the tags of the text)
  const dlPlus = fields.some(([, v]) => v) && (
    <div className="dls" title={t('dl_plus')}>
      <Tags />
      <div className="dlplus">
        {fields.filter(([, v]) => v).map(([k, v], i) => (
          <div key={`${i}${k}`} style={{ display: 'contents' }}>
            <span className="k">{k}:</span>
            <span>{v}</span>
          </div>
        ))}
      </div>
    </div>
  )
  const ptyShown = !!(svc.ptyName && svc.pty)
  return (
    <div className="service-panel">
      <div className="sp-head">
        <Logo label={svc.label} sid={svc.sid} plain={!!svc.scids} onClick={() => useStore.getState().set({ logoDialog: svc.sid })} />
        <div className="name" title={svc.long ?? svc.label}>{svc.long || svc.label}</div>
        <OtherMuxes svc={svc} />
        <ListenerCount sid={svc.sid} />
        {!svc.scids && <FavStar sid={svc.sid} />}
      </div>
      {!!svc.scids && <div className="hint sp-secondary">{t('secondary_in').replace('{s}', parentLabel ?? '')}</div>}
      <AnnouncementBanner svc={svc} />
      <div className="pty-line">
        <Flag code={svc.country} />
        {/* (one item: the flex gap would stand before the comma) */}
        {(ptyShown || svc.language) && (
          <span>
            {ptyShown ? svc.ptyName : null}
            {svc.ptyNowName && <span className="hint">{ptyShown ? ', ' : ''}{t('pty_now').replace('{s}', svc.ptyNowName)}</span>}
            {svc.language && <span className="hint">{ptyShown ? ', ' : ''}{svc.language}</span>}
          </span>
        )}
        {svc.cachedFields?.some((f) => f === 'pty' || f === 'language') && <CacheTag time={cacheTime} />}
      </div>
      {/* what the station sends and how it arrives: on hover over any of the badges (a tap on a phone) */}
      <div className="badges tip-anchor" tabIndex={0}>
        <span className="tip-pop" role="tooltip">
          <NowDetails svc={svc} />
        </span>
        {svc.bitrate ? <span className="badge">{svc.bitrate} kbps</span> : null}
        {stereo && <span className="badge">{stereo}</span>}
        <span className="badge" title={coding}>{codecLabel(fmt?.codec ?? svc.codec, fmt?.sbr, fmt?.ps)}</span>
        {fmt?.sampleRate ? <span className="badge" title={`${t('sample_rate')}: ${coding}`}>{fmt.sampleRate / 1000} kHz</span> : null}
        {svc.protection && <span className="badge">{svc.protection}</span>}
        {svc.ca && <span className="badge warn">CA</span>}
        {linkFm && (
          <span className="badge warn" title={t('link_fm_heard')}>
            FM {((linkInfo?.khz ?? 0) / 1000).toFixed(1)}
          </span>
        )}
      </div>
      {svc && linkInfo?.sid === svc.sid && <LinkRow info={linkInfo} />}
      {/* (their EIds in brackets: one known only, the other one unknown) */}
      {mixed && (
        <div className="banner">
          {t('svc_cochannel').replace('{e}', cochannel.length ? ` (${cochannel.join(', ')}${cochannel.length === 1 ? ', ?' : ''})` : '')}
        </div>
      )}
      {noAudio && <div className="banner">{t('svc_no_audio')}</div>}
      {tooWeak && <div className="banner">{t('svc_too_weak')}</div>}
      <div className="slide-box">
        {slide ? (
          slideLink ? (
            <a href={slideLink} target="_blank" rel="noreferrer">
              <img src={slide.url} alt={slide.contentName} title={slideTitle} />
            </a>
          ) : (
            <img src={slide.url} alt={slide.contentName} title={slideTitle} />
          )
        ) : slideLogo ? (
          // no slideshow (yet): the station's logo, like a car radio
          <>
            <img className="slide-logo" src={slideLogo} alt={svc.label} />
            <span className="vis-badge slide-logo" title={t('slide_logo_hint')}>
              {t('slide_logo')}
            </span>
          </>
        ) : (
          <div className="placeholder">
            <ImageOff />
            <span>{svc.short || svc.label}</span>
          </div>
        )}
        {showVis && (
          <span className="vis-badge" title={t('vis_badge')}>
            RadioVIS
          </span>
        )}
        {/* (the last slide received before, from the server's cache: not live) */}
        {!showVis && slide?.cached && (
          <span className="vis-badge" title={t('slide_cached_hint')}>
            {t('slide_cached')}, {whenShort(slide.received)}
          </span>
        )}
        {vis && data?.slide && (
          <div className="slide-source" title={t('slide_source')}>
            <button className={showVis ? '' : 'on'} onClick={() => setPreferVis(false)}>
              DAB
            </button>
            <button className={showVis ? 'on' : ''} onClick={() => setPreferVis(true)}>
              VIS
            </button>
          </div>
        )}
        <SlideLoading p={data?.slideProgress} />
      </div>
      {dls?.text && (
        <div className="dls">
          <Music2 />
          <span>{dls.text}</span>
        </div>
      )}
      {/* the RadioVIS text under the DLS (unless it says the same) */}
      {useRadioDns && data?.visText && data.visText.trim() !== dls?.text?.trim() && (
        <div className="dls vis" title={t('vis_text')}>
          <Globe />
          <span>{data.visText}</span>
        </div>
      )}
      {!dls?.text && !(useRadioDns && data?.visText) && <div className="dls empty" />}
      {mobile ? (
        // (DL Plus in sight as on a computer: under Details nobody found it)
        <>
          {dlPlus}
          <JournalineCard svc={svc} />
          {hasLinking && (
            <details className="sp-details">
              <summary>{t('details')}</summary>
              <LinkingInfo linking={svc.linking} cacheTime={cacheTime} />
            </details>
          )}
        </>
      ) : (
        <>
          {dlPlus}
          <JournalineCard svc={svc} />
          <LinkingInfo linking={svc.linking} cacheTime={cacheTime} />
        </>
      )}
      <div className="play-row">
        {audioEnabled ? (
          audioPlaying ? (
            <span className="play-info">
              {/* (one line that does not break; on a phone the meter goes below it) */}
              {/* (what plays and how well, then the loudness: two lines that wrap, never wider than the panel) */}
              <span className="play-stats">
                <span>▶ {codec === 'native' ? t('audio_native_short') : codec === 'pcm' ? 'PCM' : 'Opus'}</span>
                <span>
                  {t('buffer')} <b>{buffer.toFixed(2)} s</b>
                </span>
                {underruns > 0 && (
                  <span title={t('underruns_help')}>
                    {t('underruns')} <b>{underruns}</b>
                  </span>
                )}
                {lost > 0 && (
                  <span title={t('audio_lost_help')}>
                    {t('audio_lost')} <b>{lost}</b>
                  </span>
                )}
              </span>
              <LevelMeter />
            </span>
          ) : speakerError && codec === 'native' ? (
            <span className="hint" title={speakerError}>
              {t('audio_native_error')}
            </span>
          ) : (
            <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
              <Loader2 size={14} className="spin" /> {t('buffer')}…
            </span>
          )
        ) : (
          <span>{t('click_to_play')}</span>
        )}
        <span style={{ flex: 1 }} />
        {audioEnabled && <RecordButtons />}
      </div>
      {audioEnabled && <LinkProblem />}
    </div>
  )
}

/**
 * The channel: chosen from the list or stepped, its frequency, the lock of the
 * tuner. Beside the stations on a computer, above the multiplex on a phone.
 */
export function ChannelRow({ className }: { className?: string }) {
  const t = useT()
  const state = useStore((s) => s.state)
  const hello = useStore((s) => s.hello)
  const fixed = state ? state.fixedChannel : hello?.fixedChannel
  const allowed = useChannelAllowed()
  // the tuner is locked, own multiplexes are allowed: only the mapped channels
  const mappedOnly = useStore((s) => tuningLocked(s) && !!s.hello?.listenerMultiplex)
  const mapped = state?.mappedChannels ?? EMPTY
  return (
    <div className={'chan-row' + (className ? ' ' + className : '')}>
      <select value={state?.channel ?? ''} onChange={(e) => tune(e.target.value)} disabled={!!fixed} title={fixed ? t('channel_fixed') : undefined} aria-label={t('channel')}>
        {(hello?.channels ?? [])
          .filter((c) => !state?.noTuner || mapped.includes(c.name))
          .filter((c) => allowed(c.name) || c.name === state?.channel)
          .map((c) => (
            <option key={c.name} value={c.name} disabled={mappedOnly && !mapped.includes(c.name) && c.name !== state?.channel}>
              {c.name}
              {mapped.includes(c.name) ? ', ETI/EDI' : ''}
            </option>
          ))}
      </select>
      {fixed ? (
        <span className="chip fixed-chip" title={t('channel_fixed')}>
          <Lock size={13} /> {t('fixed_source')}
        </span>
      ) : (
        <button className="icon-btn" onClick={() => stepChannel(-1)} title={t('prev_channel')} aria-label={t('prev_channel')}>
          <ChevronLeft />
        </button>
      )}
      <span className="freq">{state ? `${mhz(state.frequency)} MHz` : ''}</span>
      {!fixed && (
        <button className="icon-btn" onClick={() => stepChannel(1)} title={t('next_channel')} aria-label={t('next_channel')}>
          <ChevronRight />
        </button>
      )}
      {!fixed && <TuneLockButton />}
    </div>
  )
}

function ServiceList() {
  const t = useT()
  const ensemble = useStore((s) => s.ensemble)
  const state = useStore((s) => s.state)
  const selected = useStore((s) => s.selected)
  const favorites = useStore((s) => s.favorites)
  const serviceList = useStore((s) => s.serviceList)
  const listMode = useStore((s) => s.listMode)
  const dlsAll = useStore((s) => s.dlsAll)
  const set = useStore((s) => s.set)
  const allowed = useChannelAllowed()
  const services = (ensemble.services ?? []).filter((s) => s.isAudio)
  const rows = services.length + services.reduce((n, s) => n + secondaries(s).length, 0)
  // sub-channels with an announcement on air now (FIG 0/19)
  const annSubchs = new Set((ensemble.announcements ?? []).map((a) => a.subch))
  const listRef = useRef<HTMLUListElement>(null)

  const favRows = useMemo(() => {
    const rows: { sid: number; label: string; channel: string; ecc: number | null }[] = []
    for (const sid of favorites) {
      const cur = services.find((s) => s.sid === sid)
      if (cur) {
        rows.push({ sid, label: cur.label, channel: ensemble.channel ?? '', ecc: cur.ecc })
        continue
      }
      // (on a channel this listener may tune to)
      const e = serviceList.filter((x) => allowed(x.channel) && x.services.some((s) => s.sid === sid)).sort((a, b) => b.lastSeen - a.lastSeen)[0]
      const s = e?.services.find((s) => s.sid === sid)
      if (e && s) rows.push({ sid, label: s.label, channel: e.channel, ecc: s.ecc ?? e.ecc })
    }
    return rows.sort((a, b) => a.label.localeCompare(b.label))
  }, [favorites, services, serviceList, ensemble.channel, allowed])

  // the station playing stays in sight when it changes elsewhere (player buttons, keys)
  const shown = listMode === 'ensemble' ? rows : favRows.length
  useEffect(() => {
    const li = listRef.current?.querySelector<HTMLElement>('.svc-item.selected')
    if (li) scrollIntoList(li)
  }, [selected?.sid, selected?.scids, listMode, shown])

  return (
    <div>
      <div className="sl-head">
        {ensemble.valid ? (
          <span className="sl-logo">
            <Logo label={ensemble.label ?? ''} sid={ensemble.eid ?? 0} ecc={ensemble.ecc} ensemble small />
            {/* (a multiplex from an ETI/EDI stream, not from the antenna: a network mark on its logo) */}
            {!!state?.channel && (state?.mappedChannels ?? EMPTY).includes(state.channel) && !(state?.recordedChannels ?? EMPTY).includes(state.channel) && (
              <Tip className="mux-net" text={t('mux_src_net_help')}>
                <Network size={11} aria-hidden="true" />
              </Tip>
            )}
          </span>
        ) : (
          <span className="logo-space" />
        )}
        <div className="ens-name">{ensemble.valid ? ensemble.label : state?.channel ? '…' : ''}</div>
      </div>
      <ChannelRow />
      {!!state?.slot && (
        <div className="own-mux hint">
          {t('own_mux_note')
            .replace('{c}', state.channel ?? '')
            .replace('{m}', state.mainChannel ?? '')}
        </div>
      )}
      <div className="tabs">
        <button className={'tab' + (listMode === 'ensemble' ? ' active' : '')} onClick={() => set({ listMode: 'ensemble' })}>
          {t('all_services')} ({rows})
        </button>
        <button className={'tab' + (listMode === 'favorites' ? ' active' : '')} onClick={() => set({ listMode: 'favorites' })}>
          {t('favorites')} ({favRows.length})
        </button>
      </div>
      <ul className="svc-list" ref={listRef}>
        {listMode === 'ensemble' &&
          services.flatMap((s) => [
            <li
              key={s.sid}
              className={'svc-item' + (selected?.sid === s.sid && !selected.scids ? ' selected' : '')}
              onClick={() => selectService(s.sid, 0)}
            >
              <Logo label={s.label} sid={s.sid} small />
              <div className="txt">
                <div className="lbl">{s.label || s.sidHex}</div>
                <div className="sid" title={dlsAll[s.sid] ?? ''}>
                  {fullSid(s)}
                  {annSubchs.has(s.components.find((c) => c.primary)?.subch ?? -1) ? (
                    <span className="dls-line ann-mark">
                      <Megaphone size={12} /> {t('ann_now')}
                    </span>
                  ) : dlsAll[s.sid] ? (
                    <span className="dls-line">{dlsAll[s.sid]}</span>
                  ) : null}
                </div>
              </div>
              <ListenerCount sid={s.sid} />
              <FavStar sid={s.sid} />
            </li>,
            // its secondary components, right under it
            ...secondaries(s).map((c) => {
              const label = componentLabel(s, c)
              const line = dlsAll[dlsKey(s.sid, c.scids)]
              return (
                <li
                  key={`${s.sid}:${c.scids}`}
                  className={'svc-item secondary' + (selected?.sid === s.sid && selected.scids === c.scids ? ' selected' : '')}
                  onClick={() => selectService(s.sid, c.scids ?? 0)}
                >
                  <Logo label={label} sid={s.sid} plain small />
                  <div className="txt">
                    <div className="lbl">{label}</div>
                    <div className="sid" title={line ?? ''}>
                      {t('secondary_in').replace('{s}', s.label)}
                      {line ? <span className="dls-line">{line}</span> : null}
                    </div>
                  </div>
                </li>
              )
            }),
          ])}
        {listMode === 'favorites' &&
          favRows.map((r) => (
            <li
              key={r.sid}
              className={'svc-item' + (selected?.sid === r.sid ? ' selected' : '')}
              onClick={() => selectService(r.sid, 0, r.channel)}
            >
              <Logo label={r.label} sid={r.sid} ecc={r.ecc} small />
              <div className="txt">
                <div className="lbl">{r.label}</div>
                <div className="sid">
                  SID: {r.ecc ? hex(r.ecc, 2) : ''}
                  {hex(r.sid)}, {r.channel}
                </div>
              </div>
              {r.channel === ensemble.channel && <ListenerCount sid={r.sid} />}
              <FavStar sid={r.sid} />
            </li>
          ))}
      </ul>
    </div>
  )
}

/** Widths of the first and the last column of the station view, as shares of
 * its width (none: the layout's own), kept in the browser. */
type Columns = { c1?: number; c3?: number }

function loadColumns(): Columns {
  try {
    return JSON.parse(localStorage.getItem('magicdab.serviceColumns') ?? '{}')
  } catch {
    return {}
  }
}

export default function ServiceView() {
  const t = useT()
  const ensemble = useStore((s) => s.ensemble)
  const selected = useStore((s) => s.selected)
  const [showTree, setShowTree] = useState(false)
  const svc = playingService(ensemble, selected)
  // the columns can be moved apart (a small screen: a narrower slide, the
  // texts below it in view); where they meet now, measured
  const view = useRef<HTMLDivElement>(null)
  const first = useRef<HTMLDivElement>(null)
  const list = useRef<HTMLDivElement>(null)
  const tree = useRef<HTMLDivElement>(null)
  const [cols, setCols] = useState<Columns>(loadColumns)
  const [edges, setEdges] = useState<{ a: number; b: number | null }>({ a: 0, b: null })
  useEffect(() => {
    localStorage.setItem('magicdab.serviceColumns', JSON.stringify(cols))
  }, [cols])
  useEffect(() => {
    const v = view.current
    if (!v) return
    const measure = () => {
      const left = v.getBoundingClientRect().left
      const a = first.current ? first.current.getBoundingClientRect().right - left : 0
      // (the third column only where all three are there)
      const three = !!list.current?.offsetParent && !!tree.current?.offsetParent
      const b = three && tree.current ? tree.current.getBoundingClientRect().left - left : null
      setEdges({ a, b })
    }
    measure()
    const ro = new ResizeObserver(measure)
    ro.observe(v)
    if (first.current) ro.observe(first.current)
    if (tree.current) ro.observe(tree.current)
    return () => ro.disconnect()
  }, [showTree])
  const drag = (which: 'c1' | 'c3') => (e: React.PointerEvent) => {
    const v = view.current
    if (!v) return
    e.preventDefault()
    const box = v.getBoundingClientRect()
    const three = edges.b !== null
    const move = (ev: PointerEvent) => {
      const x = ev.clientX - box.left
      setCols((c) => {
        if (which === 'c1') {
          // (the middle column keeps 260 px, the last its width or 240 px)
          const rest = 260 + (three ? (c.c3 ? c.c3 * box.width : 240) : 0)
          return { ...c, c1: Math.max(220, Math.min(box.width - rest, x)) / box.width }
        }
        return { ...c, c3: Math.max(200, Math.min(box.width - edges.a - 260, box.width - x)) / box.width }
      })
    }
    const up = () => {
      window.removeEventListener('pointermove', move)
      window.removeEventListener('pointerup', up)
      document.body.style.userSelect = ''
    }
    document.body.style.userSelect = 'none'
    window.addEventListener('pointermove', move)
    window.addEventListener('pointerup', up)
  }
  const reset = (which: 'c1' | 'c3') => () => setCols((c) => ({ ...c, [which]: undefined }))
  const style = {
    '--svc-c1': cols.c1 ? `${(cols.c1 * 100).toFixed(2)}%` : undefined,
    '--svc-c3': cols.c3 ? `${(cols.c3 * 100).toFixed(2)}%` : undefined,
  } as React.CSSProperties
  return (
    <div className={'service-view' + (showTree ? ' show-tree' : '')} ref={view} style={style}>
      <div className="svc-split" style={{ left: edges.a - 3 }} onPointerDown={drag('c1')} onDoubleClick={reset('c1')} title={t('svc_split_hint')} />
      {edges.b !== null && (
        <div className="svc-split" style={{ left: edges.b - 3 }} onPointerDown={drag('c3')} onDoubleClick={reset('c3')} title={t('svc_split_hint')} />
      )}
      <div className="pane" ref={first}>
        <ServicePanel svc={svc} />
      </div>
      <div className="pane list-pane" ref={list} style={{ position: 'relative' }}>
        <button className="icon-btn tree-toggle" style={{ position: 'absolute', right: 8, top: 12 }} onClick={() => setShowTree(true)} title={t('stations_show')} aria-label={t('stations_show')}>
          <ListTree />
        </button>
        <ServiceList />
      </div>
      <div className="pane tree-pane" ref={tree} style={{ position: 'relative' }}>
        {showTree && (
          <button className="icon-btn" style={{ position: 'absolute', right: 8, top: 8 }} onClick={() => setShowTree(false)} title={t('stations_hide')} aria-label={t('stations_hide')}>
            <ChevronLeft />
          </button>
        )}
        <StationBrowser panel />
      </div>
    </div>
  )
}

/** The name of an announcement for the page ("Traffic announcement"). */
function announcementName(t: (k: never) => string, a: Announcement) {
  const i = ANNOUNCEMENT_TYPES.indexOf(a.types.find((x) => x !== 'Alarm') ?? a.types[0])
  return i >= 0 ? t(`ann_${i}` as never) : a.types.join(', ')
}

/** An announcement on air (FIG 0/19) that concerns the station playing: what it
 *  is and where; a tap to listen, and back to the station when it ends. */
function AnnouncementBanner({ svc }: { svc: Service }) {
  const t = useT()
  const ensemble = useStore((s) => s.ensemble)
  useStore((s) => s.selected)
  const back = announcementBack()
  // (listening to one: the station left is the one it concerns)
  const concerns = back ? findService(ensemble, back.sid) ?? svc : svc
  const anns = announcementsFor(ensemble, concerns)
  if (!anns.length) return null
  const a = anns[0]
  const source = announcementSource(ensemble, a)
  const here = source?.sid === svc.sid && !svc.scids
  return (
    <div className={'ann-banner' + (a.types.includes('Alarm') ? ' alarm' : '')} role="status">
      <span className="ann-dot" />
      <Megaphone size={18} />
      <div className="ann-txt">
        <b>{announcementName(t as never, a)}</b>
        <span>{here ? t('ann_here') : t('ann_in').replace('{s}', source?.label ?? `${t('subchannel')} ${a.subch}`)}</span>
      </div>
      {back && here ? (
        <button className="btn" onClick={goBack}>
          {t('ann_back').replace('{s}', back.label)}
        </button>
      ) : !here && source ? (
        <button className="btn primary" onClick={() => listenToAnnouncement(source.sid, a.cluster, { sid: svc.sid, scids: svc.scids ?? 0, label: svc.label })}>
          {t('ann_listen')}
        </button>
      ) : null}
    </div>
  )
}

/** Thin bar at the bottom of the slideshow while a new slide is received. */
function SlideLoading({ p }: { p?: SlideProgress }) {
  const t = useT()
  const [, tick] = useState(0)
  // segments of slow X-PAD may take long: the bar goes away only when stale
  useEffect(() => {
    if (!p || p.done) return
    const id = setInterval(() => tick((n) => n + 1), 5000)
    return () => clearInterval(id)
  }, [p])
  const live = !!p && !p.done && Date.now() - p.at < 90_000
  const pct = p ? Math.min(100, (p.bytes / p.size) * 100) : 0
  const kb = (n: number) => (n / 1024).toFixed(n < 10240 ? 1 : 0)
  return (
    <div
      className={`slide-loading${live ? ' on' : ''}`}
      title={live ? `${t('slide_receiving')} ${p.name}: ${kb(p.bytes)} / ${kb(p.size)} kB` : undefined}
    >
      <div style={{ width: `${pct}%` }} />
    </div>
  )
}

/** State of the DAB/FM linking of the service; opens the linking view. */
function LinkRow({ info }: { info: LinkInfo }) {
  const t = useT()
  if (!info.targets?.length) return null
  const pis = 'PI ' + info.targets.join('/')
  const mhz = (k?: number | null) => (k ? (k / 1000).toFixed(1) + ' MHz' : '')
  let text: string
  if (!info.enabled) {
    text = t('li_off')
  } else {
    switch (info.phase) {
      case 'locked': {
        const ant = (info.antennas ?? 1) > 1 && info.antenna != null ? `, ${t('li_antenna')} ${info.antenna + 1}` : ''
        const al = info.aligned ? `${t('li_aligned')}${info.delay != null ? `, FM +${info.delay.toFixed(1)} s` : ''}` : t('li_aligning')
        text = `FM ${mhz(info.khz)}${ant}, ${al}, ${t('li_heard')} ${(info.source ?? 'dab').toUpperCase()}`
        break
      }
      case 'scanning':
        text = `${pis}: ${t('li_scanning')}…`
        break
      case 'probing':
        text = `${pis}: ${t('li_probing')} (${info.progress?.left ?? 0})`
        break
      case 'evaluating':
        text = `${pis}: ${t('li_evaluating')} ${info.progress?.done ?? 0}/${info.progress?.total ?? 0}`
        break
      case 'failed':
        text = `${pis}: ${t('li_failed')}`
        break
      default:
        text = info.reason ? `${pis}: ${info.reason}` : `${pis}: ${t('li_searching')}…`
    }
    if (info.mode && info.mode !== 'auto') text += `, ${t('li_mode')} ${info.mode.toUpperCase()}`
  }
  return (
    <button
      className={'link-state' + (info.source === 'fm' ? ' fm' : '') + (info.phase === 'locked' && info.aligned ? ' ok' : '')}
      onClick={() => useStore.getState().set({ view: 'linking' })}
      title={t('link_title')}
    >
      <Link2 size={15} />
      <span>{text}</span>
    </button>
  )
}

/** Sound late or lost on the way while the receiver has the signal
 *  (audio/player.ts): the connection to the server, not the reception. */
function LinkProblem() {
  const t = useT()
  const p = useStore((s) => s.linkProblem)
  if (!p) return null
  // (one short late frame is what the buffer is for)
  if (p.stalls >= 2 || p.longest > 2000) {
    return (
      <div className="hint link-problem">
        {t('link_stalls_hint')
          .replace('{n}', String(p.stalls))
          .replace('{s}', (p.longest / 1000).toFixed(1))}
      </div>
    )
  }
  if (p.lost > 0) return <div className="hint link-problem">{t('link_lost_hint').replace('{n}', String(p.lost))}</div>
  return null
}
