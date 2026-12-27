import { useEffect, useRef, useState } from 'react'
import {
  Headphones, Layers, CalendarClock, GalleryVerticalEnd, MapPinned, ScanSearch, AudioWaveform, SlidersHorizontal,
  Ellipsis, Volume2, VolumeX, ScrollText, Info as InfoIcon, LogIn, LogOut, Play, Square, Users, Radio, FileCode2, X, RadioReceiver, Link2,
  MessagesSquare, LockKeyhole, Activity, Keyboard, Gauge, History, Power, Antenna, AudioLines, Lock, LockOpen, Network,
  Shuffle, Globe,
} from 'lucide-react'
import { useStore, followedLabel, type View } from './store'
import { androidApp, desktop, desktopToken, installApk } from './desktop'
import { useT, weekday } from './i18n'
import { setVolume, toggleMute, toggleAudio, logout, stopScan, tuningLocked, setAntenna, saveSettings } from './actions'
import { setSubscriptions, send, reconnectAfterKick } from './ws'
import { SignalBars, Logo, useDismiss, Markdown, MagicDabLogo } from './components/common'
import { signalLevel, dlsKey, playingService, pageUrl } from './util'
import { useAnnouncementReturn } from './announcements'
import { ScanStatus, useMayStopScan } from './components/ScanStatus'
import { JournalineDialog } from './components/Journaline'
import ServiceView from './views/ServiceView'
import InfoView from './views/InfoView'
import TiiView from './views/TiiView'
import DataView from './views/DataView'
import SignalView from './views/SignalView'
import ScannerView from './views/ScannerView'
import SettingsView from './views/SettingsView'
import { LogView, AboutView } from './views/MiscViews'
import StatsView from './views/StatsView'
import MonitorView from './views/MonitorView'
import { LogoDialog } from './components/logo'
import { LoginDialog } from './components/LoginDialog'
import { RecordingLink } from './components/RecordingLink'
import { ApkProgress, useApkBusy } from './components/ApkProgress'
import { AppClose, APP_CLOSE_EVENT } from './components/AppClose'
import { PlaybackBar } from './components/PlaybackBar'
import { FileInputBar } from './components/FileInputBar'
import GuideView from './views/GuideView'
import SlidesView from './views/SlidesView'
import { DesktopClose } from './components/DesktopClose'
import StationsView from './views/StationsView'
import LinkingView from './views/LinkingView'
import { ChatPopup } from './components/ChatPopup'
import { TuneDialog } from './components/TuneDialog'
import { ListenersDialog } from './components/Listeners'
import { Shortcuts } from './components/Shortcuts'
import { SetupWizard } from './components/SetupWizard'
import { PrivateGate } from './components/PrivateGate'
import { StillHere } from './components/StillHere'
import Tooltips from './components/Tooltips'
import type { Signal } from './types'

function useThemeEffect() {
  const theme = useStore((s) => s.theme)
  useEffect(() => {
    const mq = window.matchMedia('(prefers-color-scheme: dark)')
    const apply = () => {
      const dark = theme === 'dark' || (theme === 'auto' && mq.matches)
      document.documentElement.dataset.theme = dark ? 'dark' : 'light'
    }
    apply()
    mq.addEventListener('change', apply)
    return () => mq.removeEventListener('change', apply)
  }, [theme])
}

function NavRail() {
  const t = useT()
  const view = useStore((s) => s.view)
  const set = useStore((s) => s.set)
  const admin = useStore((s) => s.admin)
  const hasEpg = useStore((s) => Object.keys(s.epgIndex).length > 0 || (s.useRadioDns && Object.keys(s.epgIndexNet).length > 0))
  // the station playing has shown slides
  const hasSlides = useStore((s) => !!(s.selected && s.services[s.selected.sid]?.slide))
  const fmPresent = useStore((s) => !!s.fm?.connected)
  // (linking is the admin's: without logging in its view is not there)
  const linkingOn = useStore((s) => s.admin && s.linkInfo?.enabled !== false)
  const chatOn = useStore((s) => !!s.hello?.chat)
  const unread = useStore((s) => s.chat.unread)
  const chatOpen = useStore((s) => s.chatOpen)
  // the tuner is locked, a tuning password exists
  const canUnlock = useStore((s) => tuningLocked(s) && !!s.hello?.tunePassword)
  const toggleChat = () => {
    set({ chatOpen: !useStore.getState().chatOpen })
    setMenu(false)
  }
  const [menu, setMenu] = useState(false)
  const moreBtn = useRef<HTMLButtonElement>(null)
  const sheet = useRef<HTMLDivElement>(null)
  useDismiss([moreBtn, sheet], menu, () => setMenu(false))
  const go = (v: View) => {
    set({ view: v })
    setMenu(false)
  }
  // items marked desk are reached through "More" on phones
  const item = (v: View, icon: JSX.Element, label: string, opts: { disabled?: boolean; desk?: boolean; mobile?: boolean } = {}) => (
    <button
      key={v}
      className={'rail-item' + (view === v ? ' active' : '') + (opts.desk ? ' desk-only' : '') + (opts.mobile ? ' mobile-only' : '')}
      disabled={opts.disabled}
      onClick={() => go(v)}
      title={label}
    >
      <span className="pill">{icon}</span>
      <span className="label">{label}</span>
    </button>
  )
  const moreViews: View[] = ['epg', 'spi', 'catsls', 'tii', 'scanner', 'signal', 'linking', 'settings', 'log', 'about', 'stats', 'monitor']
  return (
    <nav className="rail">
      <div className="brand" title="MagicDAB">
        <MagicDabLogo />
        <span>MagicDAB</span>
      </div>
      {item('service', <Headphones />, t('nav_service'))}
      {/* (on a computer the list of all stations is beside the station) */}
      {item('stations', <Radio />, t('nav_stations'), { mobile: true })}
      {fmPresent && linkingOn && item('linking', <Link2 />, t('nav_linking'), { desk: true })}
      {item('info', <Layers />, t('nav_info'))}
      {item('epg', <CalendarClock />, t('nav_epg'), { disabled: !hasEpg, desk: true })}
      {item('spi', <FileCode2 />, t('nav_spi'), { desk: true })}
      {item('catsls', <GalleryVerticalEnd />, t('nav_catsls'), { disabled: !hasSlides, desk: true })}
      {item('tii', <MapPinned />, t('nav_tii'), { desk: true })}
      {item('scanner', <ScanSearch />, t('nav_scanner'), { desk: true })}
      {item('signal', <AudioWaveform />, t('nav_signal'), { desk: true })}
      {chatOn && (
        <button className={'rail-item desk-only' + (chatOpen ? ' active' : '')} onClick={toggleChat} title={t('nav_chat')}>
          <span className="pill">
            <MessagesSquare />
            {unread > 0 && <span className="rail-badge">{unread > 99 ? '99+' : unread}</span>}
          </span>
          <span className="label">{t('nav_chat')}</span>
        </button>
      )}
      <div className="rail-spacer" />
      {item('settings', <SlidersHorizontal />, t('nav_settings'), { desk: true })}
      <button
        ref={moreBtn}
        className={'rail-item' + (moreViews.includes(view) ? ' active-mobile' : '') + (['log', 'about', 'stats', 'monitor'].includes(view) ? ' active' : '')}
        onClick={() => setMenu(!menu)}
        title={t('nav_others')}
      >
        <span className="pill">
          <Ellipsis />
          {/* (phones reach the chat through More) */}
          {chatOn && unread > 0 && <span className="rail-badge mobile-only">{unread > 99 ? '99+' : unread}</span>}
        </span>
        <span className="label">{t('nav_others')}</span>
      </button>
      {menu && (
        <div className="menu more-sheet" ref={sheet}>
          <div className="sheet-head">
            <span>{t('more_title')}</span>
            <button className="icon-btn" onClick={() => setMenu(false)} aria-label={t('close')}>
              <X />
            </button>
          </div>
          <div className="sheet-grid mobile-only">
            <button disabled={!hasEpg} onClick={() => go('epg')}>
              <CalendarClock /> {t('nav_epg')}
            </button>
            <button onClick={() => go('spi')}>
              <FileCode2 /> {t('nav_spi')}
            </button>
            <button disabled={!hasSlides} onClick={() => go('catsls')}>
              <GalleryVerticalEnd /> {t('nav_catsls')}
            </button>
            <button onClick={() => go('tii')}>
              <MapPinned /> {t('nav_tii')}
            </button>
            <button onClick={() => go('scanner')}>
              <ScanSearch /> {t('nav_scanner')}
            </button>
            <button onClick={() => go('signal')}>
              <AudioWaveform /> {t('nav_signal')}
            </button>
            {chatOn && (
              <button onClick={toggleChat}>
                <MessagesSquare /> {t('nav_chat')}
                {unread > 0 && <span className="rail-badge inline">{unread}</span>}
              </button>
            )}
            {fmPresent && linkingOn && (
              <button onClick={() => go('linking')}>
                <Link2 /> {t('nav_linking')}
              </button>
            )}
            <button onClick={() => go('settings')}>
              <SlidersHorizontal /> {t('nav_settings')}
            </button>
          </div>
          {/* (the phone serving others from the road only: a server reached through
              its tunnel is cut off from its admin by one tap here) */}
          {admin && androidApp && <TunnelSwitch onSetup={() => go('settings')} />}
          <button onClick={() => go('monitor')}>
            <AudioLines /> {t('nav_monitor')}
          </button>
          {admin && (
            <button onClick={() => go('stats')}>
              <Gauge /> {t('stats_title')}
            </button>
          )}
          {admin && (
            <button onClick={() => go('log')}>
              <ScrollText /> {t('log')}
            </button>
          )}
          <button
            className="desk-only"
            onClick={() => {
              set({ shortcutsOpen: true })
              setMenu(false)
            }}
          >
            <Keyboard /> {t('kb_title')}
          </button>
          <button onClick={() => go('about')}>
            <InfoIcon /> {t('about')}
          </button>
          {canUnlock && (
            <button
              onClick={() => {
                set({ tuneOpen: true })
                setMenu(false)
              }}
            >
              <LockKeyhole /> {t('tune_title')}
            </button>
          )}
          {/* (the app: no login, but a way out besides the notification: the question of the back button) */}
          {androidApp ? (
            <button
              onClick={() => {
                setMenu(false)
                window.dispatchEvent(new Event(APP_CLOSE_EVENT))
              }}
            >
              <Power /> {t('quit_app')}
            </button>
          ) : admin ? (
            // (the program's own window is the admin by its token: no logout there, see SettingsView)
            !desktop && <button onClick={() => { logout(); setMenu(false) }}>
              <LogOut /> {t('logout')}
            </button>
          ) : (
            <button
              onClick={() => {
                set({ loginOpen: true })
                setMenu(false)
              }}
            >
              <LogIn /> {t('login')}
            </button>
          )}
        </div>
      )}
    </nav>
  )
}

/** The tuner does not work (another program has it, not plugged in, no driver)
 *  or will hear nothing (an RTL-SDR Blog V4 with an old library): why, not only "no signal". */
function DeviceBanner() {
  const t = useT()
  const p = useStore((s) => s.state?.deviceProblem)
  const w = useStore((s) => s.state?.device?.warning)
  const admin = useStore((s) => s.admin)
  // (a SoapySDR driver took the program down: the admin may try it again,
  // after starting the SDRplay API service where it is down)
  if (p === 'held' || p?.startsWith('held_'))
    return (
      <div className="banner">
        {t(`dev_problem_${p}`)}{' '}
        {admin && (
          <button className="btn" onClick={() => send({ type: 'deviceRetry' })}>
            {t('dev_retry')}
          </button>
        )}
      </div>
    )
  if (p) return <div className="banner">{t(`dev_problem_${p}`)}</div>
  if (w) return <div className="banner">{t(`dev_warning_${w}`)}</div>
  return null
}

/** The computer is too slow for the receiver: gaps in the sound, a signal that looks worse than it is. */
function OverloadBanner() {
  const t = useT()
  const o = useStore((s) => s.state?.overload)
  if (!o) return null
  const lost = o.lost < 10 ? o.lost.toFixed(1) : Math.round(o.lost)
  return <div className="banner">{(o.cpu != null ? t('overload_cpu').replace('{cpu}', String(o.cpu)) : t('overload')).replace('{lost}', String(lost))}</div>
}

/** The DTR-100: bars from its chip's SNR as for the other tuners, else the
 *  0..4 bars it reports itself (its chip's error rate). */
function dongleLevel(s: Signal, protection: string | null | undefined): 0 | 1 | 2 | 3 {
  if (!s.synced) return 0
  if (s.chipSnr != null) return signalLevel(true, true, s.chipSnr, protection)
  return Math.max(1, Math.min(3, s.bars ?? 0)) as 1 | 2 | 3
}

function signalText(signal: Signal | null | undefined, t: (k: string) => string) {
  // (a tuner that does not open: not "no signal", DeviceBanner says why)
  if (useStore.getState().state?.deviceProblem) return t('dev_unavailable')
  // a DX recording: the signal as recorded, when the recording kept it
  if (signal?.input === 'file') return signal.recorded && signal.synced ? `${signal.snr.toFixed(1)} dB` : t('playback_file')
  if (signal?.input === 'eti' && signal.synced) return 'ETI/EDI'
  // (no I/Q: the chip's own SNR; without it its channel error rate, 0 = perfect)
  if (signal?.input === 'dongle' && signal.synced) {
    if (signal.chipSnr != null) return `${signal.chipSnr.toFixed(1)} dB`
    return signal.cer != null ? `CER ${signal.cer}` : 'DTR-100'
  }
  return signal?.synced ? `${signal.snr.toFixed(1)} dB` : signal?.signal ? t('searching') : t('no_signal')
}

/** The bars, or where there is no signal to show: a network mark for an
 *  ETI/EDI stream (decoded already, no radio here), nothing for a DX
 *  recording without the signal of then (the playback mark says what it is). */
function SignalMark({ signal, level }: { signal: Signal | null | undefined; level: number }) {
  if (signal?.input === 'eti') return <Network size={15} className="sig-virtual" aria-hidden="true" />
  if (signal?.input === 'file' && !signal.recorded) return null
  // (the SNR the bars stand for: the DTR-100's chip's, when it gives one)
  const snr = signal?.input === 'dongle' ? signal.chipSnr : signal?.snr
  return <SignalBars level={level} synced={!!signal?.synced} snr={snr} />
}

/** The bars: an ETI/EDI stream is perfect, a DX recording without its
 *  signal too; a recording with it shows the signal of then. */
function barsOf(signal: Signal | null | undefined, protection: string | null | undefined) {
  if (!signal) return 0
  if ((signal.input === 'eti' || (signal.input === 'file' && !signal.recorded)) && signal.synced) return 3
  if (signal.input === 'dongle') return dongleLevel(signal, protection)
  return signalLevel(signal.synced, signal.signal, signal.snr, protection)
}

/** Phone player bar: station, signal and a big play/stop button. */
function MiniPlayer() {
  const t = useT()
  const set = useStore((s) => s.set)
  const svc = useStore((s) => playingService(s.ensemble, s.selected))
  const dls = useStore((s) => (s.selected ? s.services[s.selected.sid]?.dls?.text ?? s.dlsAll[dlsKey(s.selected.sid, s.selected.scids)] : undefined))
  const signal = useStore((s) => s.signal)
  const audioEnabled = useStore((s) => s.audioEnabled)
  const audioPlaying = useStore((s) => s.audioPlaying)
  const lvl = barsOf(signal, svc?.protection)
  const playback = useStore((s) => !!s.state?.playbackInfo)
  const followed = useStore(followedLabel)
  // (the phone has no status bar: who else listens, before tuning elsewhere)
  const listeners = useStore((s) => s.listeners)
  return (
    <div className={'miniplayer' + (playback ? ' playback' : '')}>
      <button className="mp-main" onClick={() => set({ view: 'service' })}>
        {svc ? <Logo label={svc.label} sid={svc.sid} plain={!!svc.scids} small /> : <span className="mp-logo-empty" />}
        <span className="mp-txt">
          <span className="mp-name">{svc ? svc.label : (followed ?? t('no_service'))}</span>
          <span className="mp-sub">
            {playback && <History size={13} className="pb-mark" />}
            <SignalMark signal={signal} level={lvl} />
            {signalText(signal, t)}
            {listeners > 0 && (
              <span className="mp-listeners" title={t('listeners')}>
                <Users size={13} />
                <span className="sr-only">{t('listeners')}: </span>
                {listeners}
              </span>
            )}
            {dls ? <span className="mp-dls">{dls}</span> : null}
          </span>
        </span>
      </button>
      <button className={'mp-play' + (audioEnabled && !audioPlaying ? ' buffering' : '')} onClick={toggleAudio} aria-label={audioEnabled ? t('stop') : t('play')}>
        {audioEnabled ? <Square /> : <Play />}
      </button>
    </div>
  )
}

function Clock() {
  const lang = useStore((s) => s.lang)
  const time = useStore((s) => s.time)
  // (the multiplex tells its offset a moment after its time, a weak one maybe never: UTC until then)
  const lto = useStore((s) => (s.ensemble.valid ? s.ensemble.lto ?? null : null))
  const [, force] = useState(0)
  useEffect(() => {
    const i = setInterval(() => force((x) => x + 1), 1000)
    return () => clearInterval(i)
  }, [])
  if (time.utc === null) return <span />
  // DAB time (UTC, minute resolution) advanced by local elapsed time, shown in ensemble local time
  const utc = time.utc + (Date.now() - time.at) / 1000
  const d = new Date((utc + (lto ?? 0) * 1800) * 1000)
  const pad = (n: number) => n.toString().padStart(2, '0')
  const wd = weekday(lang, d.getUTCDay())
  return (
    <span>
      {wd.charAt(0).toUpperCase() + wd.slice(1)}, {pad(d.getUTCDate())}.{pad(d.getUTCMonth() + 1)}.{d.getUTCFullYear()},{' '}
      {pad(d.getUTCHours())}:{pad(d.getUTCMinutes())}
      {lto === null ? ' UTC' : ''}
    </span>
  )
}

/** Round trip of a ping to the server (see ws.ts), coloured when slow. */
function Latency() {
  const t = useT()
  const l = useStore((s) => s.latency)
  if (!l) return null
  const level = l.late || l.ms > 400 ? 'bad' : l.ms > 150 ? 'mid' : ''
  const value = l.ms >= 1000 ? `${(l.ms / 1000).toFixed(1)} s` : `${l.ms} ms`
  return (
    <span className={'latency ' + level} title={t(l.late ? 'latency_late' : 'latency_help')}>
      <Activity size={15} /> <span className="sr-only">{t('latency_sr')} </span>
      {l.late ? '> ' : ''}
      {value}
    </span>
  )
}

/**
 * The background picture of the server (Settings > Webserver), once it has
 * loaded: drawn darkened, the surfaces over it become translucent.
 */
function Background() {
  const url = pageUrl(useStore((s) => s.hello?.backgroundImage))
  const show = useStore((s) => s.showBackground)
  const [loaded, setLoaded] = useState<string | null>(null)
  useEffect(() => {
    if (!url || !show) return
    const img = new Image()
    img.onload = () => setLoaded(url)
    img.onerror = () => setLoaded(null)
    img.src = url
    return () => {
      img.onload = img.onerror = null
    }
  }, [url, show])
  const on = !!url && show && loaded === url
  useEffect(() => {
    if (on) document.documentElement.dataset.bg = ''
    else delete document.documentElement.dataset.bg
  }, [on])
  if (!on) return null
  return <div className="app-bg" aria-hidden style={{ backgroundImage: `url(${JSON.stringify(url)})` }} />
}

/** A new installation not set up yet: the admin logs in to do it. */
function SetupBanner() {
  const t = useT()
  const pending = useStore((s) => !!s.hello?.setupPending)
  const admin = useStore((s) => s.admin)
  const set = useStore((s) => s.set)
  // (the window of the Windows application logs in by itself)
  if (!pending || admin || desktop) return null
  return (
    <div className="banner update">
      {t('setup_banner')}{' '}
      <button className="btn primary" onClick={() => set({ loginOpen: true })}>
        {t('login')}
      </button>
    </div>
  )
}

/**
 * For a screen reader: the multiplex that came after tuning (its name,
 * channel and number of stations), or that none came. A sighted listener sees
 * the list fill; a blind one heard nothing and could not tell a list still
 * loading from a channel without signal (or tuned by someone else).
 */
function TuneAnnouncer() {
  const t = useT()
  const key = useStore((s) => (s.ensemble.valid ? `${s.ensemble.channel}/${s.ensemble.eid}` : ''))
  const channel = useStore((s) => s.state?.channel)
  const [msg, setMsg] = useState('')
  const said = useRef('')
  useEffect(() => {
    if (!key || said.current === key) return
    // (once its list had a moment to fill)
    const id = setTimeout(() => {
      const e = useStore.getState().ensemble
      said.current = key
      const n = (e.services ?? []).filter((s) => s.isAudio).length
      setMsg(t('sr_mux').replace('{m}', e.label ?? '').replace('{c}', e.channel ?? '').replace('{n}', String(n)))
    }, 3000)
    return () => clearTimeout(id)
  }, [key, t])
  useEffect(() => {
    if (!channel) return
    const id = setTimeout(() => {
      const e = useStore.getState().ensemble
      if (!(e.valid && e.channel === channel)) setMsg(`${t('no_signal')}, ${channel}`)
    }, 10000)
    return () => clearTimeout(id)
  }, [channel, t])
  return (
    <div className="sr-only" aria-live="polite">
      {msg}
    </div>
  )
}

/** The antenna input in use, for a receiver with more than one (SoapySDR);
 *  whoever may tune switches it here. */
function AntennaChip() {
  const t = useT()
  const antennas = useStore((s) => s.state?.device?.antennas)
  const antenna = useStore((s) => s.state?.device?.antenna)
  const locked = useStore((s) => tuningLocked(s))
  if (!antennas || antennas.length < 2) return null
  return (
    <label className="antenna-chip" title={t('set_soapy_antenna')}>
      <Antenna size={15} aria-hidden />
      {locked ? (
        <span>{antenna}</span>
      ) : (
        <select value={antenna ?? ''} aria-label={t('set_soapy_antenna')} onChange={(e) => setAntenna(e.target.value)}>
          {antennas.map((a) => (
            <option key={a} value={a}>
              {a}
            </option>
          ))}
        </select>
      )}
    </label>
  )
}

/** The tuner lock of Settings > Access at hand: the admin switches it here,
 *  a listener it holds back sees it. */
function LockChip() {
  const t = useT()
  const admin = useStore((s) => s.admin)
  const locked = useStore((s) => !!s.hello?.tunerLocked)
  const held = useStore((s) => tuningLocked(s))
  if (!admin) {
    return held ? (
      <span className="lock-chip" title={t('tuner_locked')}>
        <Lock size={15} aria-label={t('tuner_locked')} />
      </span>
    ) : null
  }
  return (
    <button
      className={'icon-btn lock-chip' + (locked ? ' on' : '')}
      aria-pressed={locked}
      title={t('tuner_lock')}
      aria-label={t('tuner_lock')}
      onClick={() => saveSettings({ tunerLocked: !locked })}
    >
      {locked ? <Lock size={15} /> : <LockOpen size={15} />}
    </button>
  )
}

/** A reconfiguration of the multiplex announced in its FIC: the seconds to
 *  the switch, then for a minute the time it was done. */
function ReconfigChip() {
  const t = useT()
  const r = useStore((s) => s.reconfig)
  const [, force] = useState(0)
  useEffect(() => {
    if (!r) return
    const i = setInterval(() => force((x) => x + 1), 500)
    return () => clearInterval(i)
  }, [r])
  if (!r) return null
  const now = Date.now()
  const title = `${t('reconf_help')} ${t('reconf_' + r.flags)}`
  if (r.doneAt === null) {
    // (a switch not reported done: gone a while after its time)
    if (r.switchAt === null || now > r.switchAt + 10000) return null
    const s = Math.max(0, Math.ceil((r.switchAt - now) / 1000))
    return (
      <span className="reconf-chip soon" title={title}>
        <Shuffle size={14} /> {t('reconf_in').replace('{n}', String(s))}
      </span>
    )
  }
  if (now > r.doneAt + 180000) return null
  const at = new Date(r.doneAt).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' })
  return (
    <span className="reconf-chip" title={title}>
      <Shuffle size={14} /> {t('reconf_done').replace('{time}', at)}
    </span>
  )
}

function StatusBar() {
  const t = useT()
  const signal = useStore((s) => s.signal)
  const volume = useStore((s) => s.volume)
  const muted = useStore((s) => s.muted)
  const audioEnabled = useStore((s) => s.audioEnabled)
  const listeners = useStore((s) => s.listeners)
  const admin = useStore((s) => s.admin)
  const protection = useStore((s) => playingService(s.ensemble, s.selected)?.protection)
  const ensLabel = useStore((s) => (s.ensemble.valid ? `${s.ensemble.label}, ${s.ensemble.channel}` : s.state?.channel ?? ''))
  const lvl = barsOf(signal, protection)
  const playback = useStore((s) => !!s.state?.playbackInfo)
  return (
    <footer className={'statusbar' + (playback ? ' playback' : '')}>
      {/* (two sides of the same width: the clock stays in the middle whatever the signal text) */}
      <div className="sb-side">
        {playback && <History size={15} className="pb-mark" aria-label={t('playback_title')} />}
        <SignalMark signal={signal} level={lvl} />
        <span
          title={
            signal?.input === 'dongle'
              ? `${t('snr')}, DTR-100`
              : playback
                ? t('playback_signal_help')
                : signal?.input === 'eti'
                  ? t('mux_src_net_help')
                  : t('snr')
          }
        >
          <span className="sr-only">{t('signal_sr')} </span>
          {signalText(signal, t)}
        </span>
        <span className="ens-chip">{ensLabel}</span>
        <ReconfigChip />
        <AntennaChip />
        <LockChip />
      </div>
      <div className="center">
        <Clock />
      </div>
      <div className="sb-side sb-right">
        <Latency />
        {admin ? (
          // the admin opens the list (kick, ban)
          <button className="icon-btn listeners-btn" title={t('listeners')} onClick={() => useStore.getState().set({ listenersOpen: true })}>
            <Users size={15} /> <span className="sr-only">{t('listeners')}: </span>
            {listeners}
          </button>
        ) : (
          <span className="muted" title={t('listeners')} style={{ display: 'inline-flex', alignItems: 'center', gap: 4 }}>
            <Users size={15} /> <span className="sr-only">{t('listeners')}: </span>
            {listeners}
          </span>
        )}
        <button className="icon-btn" onClick={toggleAudio} title={audioEnabled ? t('stop') : t('play')}>
          {audioEnabled ? <Square /> : <Play />}
        </button>
        <button className="icon-btn" onClick={toggleMute} title={t('mute')}>
          {muted ? <VolumeX /> : <Volume2 />}
        </button>
        <input
          className="volume"
          type="range"
          min={0}
          max={1}
          step={0.01}
          value={muted ? 0 : volume}
          onChange={(e) => setVolume(parseFloat(e.target.value))}
          title={t('volume')}
          aria-label={t('volume')}
        />
      </div>
    </footer>
  )
}

function Notices() {
  const t = useT()
  const notices = useStore((s) => s.notices)
  return (
    <div className="notices">
      {notices.map((n) => (
        <div key={n.id} className={'notice ' + n.level}>
          {n.message.startsWith('txdb_imported:')
            ? `${t('transmitters')}: ${n.message.split(':')[1]}`
            : n.message.startsWith('follow:')
              ? t('follow_switched').replace('{ch}', n.message.split(':')[1]).replace('{ens}', n.message.split(':').slice(2).join(':'))
              : n.message.startsWith('telegram_test_failed:')
                ? `${t('telegram_test_failed')}: ${n.message.slice('telegram_test_failed:'.length)}`
                : t(n.message)}
        </div>
      ))}
    </div>
  )
}

/**
 * The tunnel on and off in one tap (More), with its state: the phone that
 * serves others from the road. Not set up yet (no subdomain): to Settings.
 */
function TunnelSwitch({ onSetup }: { onSetup: () => void }) {
  const t = useT()
  const tunnel = useStore((s) => s.settings?.settings?.tunnel)
  // (tunnelStatus comes only when the state changes: a page opened after the
  // tunnel came up has the state from the settings, else "starting" forever)
  const status = useStore((s) => s.tunnelStatus ?? s.settings?.tunnel)
  if (!tunnel) return null
  const ready = !!tunnel.subdomain && !!tunnel.host
  const on = !!tunnel.enabled
  const state = on ? (status?.state ?? 'starting') : 'off'
  const url = ready ? `https://${tunnel.subdomain}.${tunnel.host}` : ''
  return (
    <button
      className={'tunnel-switch ' + state}
      onClick={() => (ready ? saveSettings({ tunnel: { ...tunnel, enabled: !on } }) : onSetup())}
      title={url || t('tunnel_setup')}
    >
      <Globe /> {t('tunnel_quick')}
      <span className={'tunnel-state ' + state}>{ready ? t('tunnel_state_' + state) : t('tunnel_setup')}</span>
    </button>
  )
}

/** The station's multiplex faded: the follower looks for it on others (muxfollow.rs). */
function FollowBanner() {
  const t = useT()
  const searching = useStore((s) => s.follow?.on && s.follow.searching)
  if (!searching) return null
  return <div className="scan-banner follow-banner">{t('follow_searching')}</div>
}

function ScanBanner() {
  const t = useT()
  const scan = useStore((s) => s.state?.scan)
  // (the scanner's page shows it by itself)
  const own = useStore((s) => s.view === 'scanner')
  const mayStop = useMayStopScan(scan)
  if (!scan || own) return null
  return (
    <div className="scan-banner">
      <ScanStatus scan={scan} />
      <div className="progress">
        <div style={{ width: `${((scan.index + 1) / scan.total) * 100}%` }} />
      </div>
      {mayStop && (
        <button className="btn" onClick={stopScan}>
          {t('stop_scan')}
        </button>
      )}
    </div>
  )
}

/**
 * Name and description of the receiver (Settings > Webserver) above every view,
 * like the tuner name and description of FM-DX Webserver; a long description
 * opens with a click.
 */
function StationHeader() {
  const name = useStore((s) => s.hello?.stationName)
  const description = useStore((s) => s.hello?.description)
  const [open, setOpen] = useState(false)
  const named = !!name && name !== 'MagicDAB'
  if (!named && !description) return null
  return (
    <div
      className={'station-head' + (open ? ' open' : '') + (description ? ' has-desc' : '')}
      onClick={(e) => {
        if (description && !(e.target as HTMLElement).closest('a')) setOpen(!open)
      }}
    >
      <RadioReceiver size={16} className="station-icon" />
      {named && <b className="station-name">{name}</b>}
      {description && (
        <span className="station-desc">
          <Markdown text={open ? description : description.split(/\n+/).join('  ')} />
        </span>
      )}
    </div>
  )
}

/** A newer version of the program, for admins (one click to install). */
function UpdateBanner() {
  const t = useT()
  const admin = useStore((s) => s.admin)
  const u = useStore((s) => s.update)
  const apk = useStore((s) => s.apk)
  // (the Android app downloading or installing it: how far, instead of the buttons)
  const apkBusy = useApkBusy()
  const [later, setLater] = useState<string | null>(() => {
    try {
      return sessionStorage.getItem('magicdab-update-later')
    } catch {
      return null
    }
  })
  const v = u?.available?.version
  if (!admin || !u || !v || later === v) return null
  if (apkBusy) {
    return (
      <div className="banner update">
        <ApkProgress />
      </div>
    )
  }
  return (
    <div className="banner update">
      {apk?.state === 'failed' ? <ApkProgress /> : u.busy ? t('upd_busy') : t('upd_banner').replace('{v}', v)}{' '}
      <button className="btn primary" disabled={u.busy} onClick={() => installApk(u.available!) || send({ type: 'updateInstall' })}>
        {t('upd_install')}
      </button>{' '}
      <button
        className="btn"
        disabled={u.busy}
        onClick={() => {
          setLater(v)
          try {
            sessionStorage.setItem('magicdab-update-later', v)
          } catch {
            /* storage unavailable */
          }
        }}
      >
        {t('upd_later')}
      </button>
    </div>
  )
}

export default function App() {
  useThemeEffect()
  // (back to the station after an announcement listened to)
  useAnnouncementReturn()
  const t = useT()
  const view = useStore((s) => s.view)
  const chatOpen = useStore((s) => s.chatOpen)
  const connection = useStore((s) => s.connection)
  const closedBy = useStore((s) => s.closedBy)
  const uiUpdate = useStore((s) => s.uiUpdate)
  const station = useStore((s) => s.hello?.stationName)
  const svcLabel = useStore((s) => playingService(s.ensemble, s.selected)?.label?.trim())
  const muxLabel = useStore((s) => (s.ensemble.valid ? s.ensemble.label?.trim() : undefined))
  // a private server and this browser gave no password (the program's own
  // window logs in with its token)
  const gated = useStore((s) => !!s.hello?.private && !s.admin && !s.tuner && !desktopToken)

  // "station (multiplex), server" in the browser's tab
  useEffect(() => {
    const server = station || 'MagicDAB'
    const playing = svcLabel ? (muxLabel ? `${svcLabel} (${muxLabel})` : svcLabel) : muxLabel
    document.title = playing ? `${playing}, ${server}` : server
  }, [svcLabel, muxLabel, station])

  useEffect(() => {
    setSubscriptions({
      spectrum: view === 'signal',
      tiiPairs: view === 'tii',
      log: view === 'log',
      linking: view === 'linking',
      serverStats: view === 'stats',
      monitor: view === 'monitor',
    })
  }, [view])

  // linking is the admin's: logged out (or never in) its view goes away
  const admin = useStore((s) => s.admin)
  useEffect(() => {
    if (view === 'linking' && !admin) useStore.getState().set({ view: 'service' })
  }, [view, admin])

  if (gated) {
    return (
      <div className="app">
        <PrivateGate />
        <Notices />
        <Tooltips />
      </div>
    )
  }

  return (
    <div className="app">
      <Background />
      <NavRail />
      <main className="main">
        <StationHeader />
        {connection === 'closed' && !closedBy && <div className="banner">{t('connection_lost')}</div>}
        {closedBy && (
          <div className="banner">
            {t(closedBy === 'kicked' ? 'kicked' : closedBy === 'idle' ? 'idle_closed' : 'refused')}{' '}
            {closedBy !== 'refused' && (
              <button className="btn" onClick={reconnectAfterKick}>
                {t('reconnect')}
              </button>
            )}
          </div>
        )}
        <SetupBanner />
        {uiUpdate && (
          <div className="banner update">
            {t('ui_update')}{' '}
            <button className="btn" onClick={() => location.reload()}>
              {t('reload')}
            </button>
          </div>
        )}
        <UpdateBanner />
        <ScanBanner />
        <FollowBanner />
        <PlaybackBar />
        <FileInputBar />
        <DeviceBanner />
        <OverloadBanner />
        {view === 'service' && <ServiceView />}
        {view === 'stations' && <StationsView />}
        {view === 'linking' && admin && <LinkingView />}
        {view === 'spi' && <DataView />}
        {view === 'info' && <InfoView />}
        {view === 'tii' && <TiiView />}
        {view === 'signal' && <SignalView />}
        {view === 'scanner' && <ScannerView />}
        {view === 'settings' && <SettingsView />}
        {view === 'log' && <LogView />}
        {view === 'stats' && <StatsView />}
        {view === 'monitor' && <MonitorView />}
        {view === 'about' && <AboutView />}
        {view === 'epg' && <GuideView />}
        {view === 'catsls' && <SlidesView />}
      </main>
      <StatusBar />
      <TuneAnnouncer />
      <MiniPlayer />
      <Notices />
      <LogoDialog />
      <JournalineDialog />
      {chatOpen && <ChatPopup />}
      <DesktopClose />
      <AppClose />
      <LoginDialog />
      <RecordingLink />
      <TuneDialog />
      <ListenersDialog />
      <Shortcuts />
      <SetupWizard />
      <StillHere />
      <Tooltips />
    </div>
  )
}
