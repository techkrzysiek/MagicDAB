import { useEffect, useRef, useState, type ReactNode } from 'react'
import { Languages, Trash2 } from 'lucide-react'
import { androidApp, closePrefs, desktop, desktopServerMode, installApk, toHost } from '../desktop'
import { ApkProgress, useApkBusy } from '../components/ApkProgress'
import { useStore, save, isLocal } from '../store'
import type { ServerMapStatus, Lang } from '../store'
import { useT, LANGUAGES } from '../i18n'
import { ViewHeader, safeUrl } from '../components/common'
import { clearTxDb, importTxDb, login, logout, saveSettings, setBuffer as applyBuffer, setCodec, setNativeAudio } from '../actions'
import { send } from '../ws'
import { defaultBuffer } from '../audio/player'
import { Card, Choice, Row, SaveBar, Toggle, fieldOk, rule, useDraft, useField } from '../components/SettingsKit'
import { LocationMap, parseLocation } from '../components/SetupWizard'
import AccessSettings from './AccessSettings'
import ApiSettings from './ApiSettings'
import GpsSettings from './GpsSettings'
import { dateTime, isVirtual, pageUrl, setUtcTimes, utcTimes, VIRTUAL_CHANNELS } from '../util'

/** Stable fallback for store selectors (a new [] each time loops with zustand 5). */
const EMPTY: never[] = []

type Tab = 'general' | 'station' | 'receiver' | 'fm' | 'tii' | 'internet' | 'access' | 'api' | 'tunnel'

/** Tabs of the server settings (admins), in this order. */
const SERVER_TABS: Tab[] = ['station', 'receiver', 'fm', 'tii', 'internet', 'access', 'api', 'tunnel']
/** Not in the Android app: its server is for the phone only (Settings::phone_only). */
const PUBLIC_TABS: Tab[] = ['api', 'fm']

/** Where each field of the draft is (a mark on the tab with changes). */
const TAB_OF: Record<string, Tab> = {
  stationName: 'station', description: 'station', location: 'station', gps: 'station', deadZone: 'station', backgroundImage: 'station', serverMap: 'station', sourceUrl: 'station', openBrowser: 'station',
  device: 'receiver', ppm: 'receiver', lockChannel: 'receiver', lockService: 'receiver', followMap: 'receiver', channelMaps: 'receiver', etiDelayMs: 'receiver', listenerMultiplex: 'receiver', listenerMultiplexLimit: 'receiver', idleScan: 'receiver', maxServices: 'receiver', streams: 'receiver', backgroundPad: 'receiver', sensitiveDemod: 'receiver', usbReset: 'receiver', monitorAll: 'receiver', apiPublicRead: 'api', spi: 'receiver', opusBitrate: 'receiver',
  fmEnabled: 'fm', fmPort: 'fm', fmAudio: 'fm', fmAntennas: 'fm', linkingEnabled: 'fm', linkingMatchLevel: 'fm',
  tiiMode: 'tii', tiiLog: 'tii',
  internet: 'internet', radioVis: 'internet', radiodnsPlayingOnly: 'internet', discordWebhooks: 'internet', telegramChats: 'internet', chatEnabled: 'internet', noIndex: 'internet', updateUrl: 'internet', updateAuto: 'internet',
  publicServer: 'access', tunerLocked: 'access', tunePassword: 'access', allowedChannels: 'access', blockTor: 'access', blockedAsns: 'access', autoBanHours: 'access', trustLocalProxies: 'access', showStationListeners: 'access', adminPassword: 'access', idleCheck: 'access',
  tunnel: 'tunnel',
}

// a stream (host:port), on a channel of the band also a recording on the server (file:///path)
type ChannelMap = { channel: string; url: string }
const validMap = ({ channel, url }: ChannelMap) =>
  /^(edi\+tcp|eti\+tcp|edi|eti|tcp):\/\/[^/]+:\d+\/?$/i.test(url.trim()) || (!isVirtual(channel) && /^file:\/*[^\s/][^\s]*$/i.test(url.trim()))
const locText = (l?: { lat: number; lon: number } | null) => (l ? `${l.lat}, ${l.lon}` : '')
const webAddress = /^https?:\/\/[^\s"'\\<>`]+$/i
// a picture uploaded to the server (background.rs)
const uploadedPicture = /^\/background\/[0-9a-f]{32}\.(jpg|png|webp)$/

rule('stationName', { ok: (v: string) => !!v.trim(), encode: (v: string) => v.trim() })
rule('location', { ok: (v: string) => !v.trim() || !!parseLocation(v), encode: (v: string) => parseLocation(v) })
rule('backgroundImage', { ok: (v: string) => !v.trim() || webAddress.test(v.trim()) || uploadedPicture.test(v.trim()), encode: (v: string) => v.trim() })
rule('sourceUrl', { ok: (v: string) => !v.trim() || webAddress.test(v.trim()), encode: (v: string) => v.trim() })
rule('channelMaps', {
  ok: (v: ChannelMap[]) => v.every(validMap),
  encode: (v: ChannelMap[]) => v.map((m) => ({ channel: m.channel, url: m.url.trim() })),
})
/** A Discord webhook as the interface has it: a saved one by its place in the server's list (`id`), its address unknown here. */
type Webhook = { id?: number; url: string; lang: string }
const discordWebhook = /^https:\/\/([a-z]+\.)?discord(app)?\.com\/api\/webhooks\/\S+$/i
const MAX_WEBHOOKS = 4
// (a saved one without an address stays; a new one left empty is not sent)
rule('discordWebhooks', {
  ok: (v: Webhook[]) => v.every((w) => !w.url.trim() || discordWebhook.test(w.url.trim())),
  encode: (v: Webhook[]) => v.filter((w) => w.id !== undefined || w.url.trim()).map((w) => ({ id: w.id ?? null, url: w.url.trim(), lang: w.lang })),
})
/** A Telegram chat likewise: the token of its bot is unknown here. */
type BotChat = { id?: number; token: string; chat: string; lang: string }
const MAX_CHATS = 4
// (as the server checks them: telegram.rs)
const newAndEmpty = (c: BotChat) => c.id === undefined && !c.token.trim() && !c.chat.trim()
const tokenOk = (c: BotChat) => newAndEmpty(c) || (c.id !== undefined && !c.token.trim()) || /^\d{5,16}:[\w-]{30,64}$/.test(c.token.trim())
const chatOk = (c: BotChat) => newAndEmpty(c) || /^(-?[1-9]\d{0,15}|@[a-z]\w{3,31})$/i.test(c.chat.trim())
rule('telegramChats', {
  ok: (v: BotChat[]) => v.every((c) => tokenOk(c) && chatOk(c)),
  encode: (v: BotChat[]) => v.filter((c) => !newAndEmpty(c)).map((c) => ({ id: c.id ?? null, token: c.token.trim(), chat: c.chat.trim(), lang: c.lang })),
})
rule('updateUrl', { ok: (v: string) => !v.trim() || /^https:\/\/\S+$/i.test(v.trim()), encode: (v: string) => v.trim() })
rule('tunnel', { ok: (f: any) => !f.enabled || (!!f.host?.trim() && !!f.subdomain?.trim() && f.port > 0 && f.port < 65536) })
rule('serverMap', { ok: (f: any) => (!f.publicUrl.trim() || webAddress.test(f.publicUrl.trim())) && (!f.url.trim() || /^https:\/\/\S+$/i.test(f.url.trim())) })

// ------------------------------------------------------------------ this browser

function General() {
  const t = useT()
  const lang = useStore((s) => s.lang)
  const theme = useStore((s) => s.theme)
  const codec = useStore((s) => s.codec)
  const canNative = useStore((s) => !!s.hello?.speaker)
  const native = useStore((s) => s.nativeAudio)
  const speakerError = useStore((s) => s.speakerError)
  const set = useStore((s) => s.set)
  const admin = useStore((s) => s.admin)
  const hasBackground = useStore((s) => !!s.hello?.backgroundImage)
  const showBackground = useStore((s) => s.showBackground)
  const useRadioDns = useStore((s) => s.useRadioDns)
  const [utc, setUtc] = useState(utcTimes)
  const [buffer, setBuffer] = useState<number>(() => {
    try {
      return JSON.parse(localStorage.getItem('magicdab.buffer') ?? String(defaultBuffer()))
    } catch {
      return defaultBuffer()
    }
  })
  return (
    <>
      {!androidApp && <p className="set-intro hint">{t('set_local_note')}</p>}
      <Card title={t('set_card_ui')}>
        <Row
          label={
            <span className="label-icon">
              <Languages size={16} aria-hidden="true" />
              {t('language')}
            </span>
          }
        >
          <select
            value={lang}
            onChange={(e) => {
              set({ lang: e.target.value as Lang })
              save('lang', e.target.value)
            }}
          >
            {LANGUAGES.map(([l, name]) => (
              <option key={l} value={l}>
                {name}
              </option>
            ))}
          </select>
        </Row>
        <Row label={t('theme')}>
          <Choice
            value={theme}
            options={[
              ['auto', t('theme_auto')],
              ['light', t('theme_light')],
              ['dark', t('theme_dark')],
            ]}
            onChange={(v) => {
              set({ theme: v })
              save('theme', v)
            }}
          />
        </Row>
        <Row label={t('times_utc')} hint={t('times_utc_hint')}>
          <Toggle
            checked={utc}
            onChange={(v) => {
              setUtc(v)
              setUtcTimes(v)
            }}
          />
        </Row>
        {hasBackground && (
          <Row label={t('bg_show')} hint={t('bg_show_hint')}>
            <Toggle
              checked={showBackground}
              onChange={(v) => {
                set({ showBackground: v })
                save('showBackground', v)
              }}
            />
          </Row>
        )}
        {!androidApp && (
          <Row label={t('kb_title')} hint={t('kb_hint_settings')}>
            <button className="btn" onClick={() => set({ shortcutsOpen: true })}>
              {t('kb_show')}
            </button>
          </Row>
        )}
      </Card>
      <Card title={t('set_card_audio')}>
        {canNative && (
          <Row label={t('audio_native')} hint={speakerError ? `${t('audio_native_error')}: ${speakerError}` : t('audio_native_hint')}>
            <Toggle checked={native} onChange={setNativeAudio} />
          </Row>
        )}
        {/* (the app plays PCM from its own server) */}
        {isLocal() && !androidApp && !(canNative && native) && (
          <Row label={t('audio_codec')}>
            <select value={codec} onChange={(e) => setCodec(e.target.value as 'opus' | 'pcm')}>
              <option value="opus">{t('codec_opus')}</option>
              <option value="pcm">{t('codec_pcm')}</option>
            </select>
          </Row>
        )}
        <Row label={t('buffer')} hint={t('set_buffer_hint')}>
          <div className="set-inline">
            <input
              type="range"
              min={0.1}
              max={2}
              step={0.05}
              value={buffer}
              onChange={(e) => {
                const v = parseFloat(e.target.value)
                setBuffer(v)
                applyBuffer(v)
              }}
            />
            <span className="set-value">{buffer.toFixed(2)} s</span>
          </div>
        </Row>
        <Row label={t('use_radiodns')} hint={t('radiodns_hint')}>
          <Toggle
            checked={useRadioDns}
            onChange={(v) => {
              set({ useRadioDns: v })
              save('useRadioDns', v)
            }}
          />
        </Row>
      </Card>
      {desktop && <DesktopPrefs />}
      {androidApp && <AppPrefs />}
      {!admin && <AdminLogin />}
    </>
  )
}

/** The Android app: what the back button does when nothing is open on the page (AppClose). */
function AppPrefs() {
  const t = useT()
  const [action, setAction] = useState(() => (closePrefs.action === 'server' ? 'ask' : closePrefs.action))
  return (
    <Card title={t('set_card_android')}>
      <Row label={t('app_back_action')}>
        <select
          value={action}
          onChange={(e) => {
            const v = e.target.value as 'ask' | 'hide' | 'quit'
            closePrefs.action = v
            setAction(v)
          }}
        >
          <option value="ask">{t('close_ask')}</option>
          <option value="hide">{t('app_close_hide')}</option>
          <option value="quit">{t('app_close_quit')}</option>
        </select>
      </Row>
    </Card>
  )
}

/** The program's window on this computer (stored by the window, applied at once). */
function DesktopPrefs() {
  const t = useT()
  const openBrowser = useStore((s) => s.settings?.settings?.openBrowser ?? true)
  const [action, setAction] = useState(closePrefs.action)
  const [serverMode, setServerMode] = useState(desktopServerMode)
  return (
    <Card title={t('set_card_app')}>
      <Row label={t('close_action')}>
        <select
          value={action}
          onChange={(e) => {
            const v = e.target.value as 'ask' | 'hide' | 'quit' | 'server'
            closePrefs.action = v
            setAction(v)
          }}
        >
          <option value="ask">{t('close_ask')}</option>
          <option value="hide">{t('close_hide')}</option>
          <option value="server">{t('close_server')}</option>
          <option value="quit">{t('close_quit')}</option>
        </select>
      </Row>
      <Row label={t('server_mode')} hint={t('server_mode_hint')}>
        <Toggle
          checked={serverMode}
          onChange={(v) => {
            setServerMode(v)
            toHost({ type: 'serverMode', value: v })
          }}
        />
      </Row>
      <Row label={t('start_hidden')}>
        <Toggle checked={!openBrowser} onChange={(v) => saveSettings({ openBrowser: !v })} />
      </Row>
    </Card>
  )
}

function AdminLogin() {
  const t = useT()
  const [pw, setPw] = useState('')
  return (
    <Card title={t('set_card_admin')}>
      <Row label={t('password')} hint={t('set_login_hint')}>
        <div className="set-inline">
          <input type="password" autoComplete="current-password" value={pw} onChange={(e) => setPw(e.target.value)} onKeyDown={(e) => e.key === 'Enter' && login(pw)} />
          <button className="btn primary" onClick={() => login(pw)}>
            {t('login')}
          </button>
        </div>
      </Row>
    </Card>
  )
}

// ------------------------------------------------------------------ station

function Station() {
  const t = useT()
  const s = useStore((st) => st.settings?.settings)
  const embedded = useStore((st) => !!st.hello?.embedded)
  const windows = useStore((st) => st.update?.platform === 'windows-x64')
  // (null: not Windows, or not checked yet)
  const firewall = useStore((st) => st.settings?.firewall as boolean | null | undefined)
  const [name, setName] = useField('stationName', s?.stationName ?? '')
  const [desc, setDesc] = useField('description', s?.description ?? '')
  const [loc, setLoc] = useField('location', locText(s?.location))
  const [bg, setBg] = useField('backgroundImage', s?.backgroundImage ?? '')
  const [src, setSrc] = useField('sourceUrl', s?.sourceUrl ?? '')
  const [openBrowser, setOpenBrowser] = useField('openBrowser', s?.openBrowser ?? true)
  const [map, setMap] = useState(false)
  if (!s) return null
  const where = parseLocation(loc)
  return (
    <>
      <Card title={t('set_card_station')}>
        <Row label={t('station_name')} hint={t('set_station_name_hint')}>
          <input type="text" className={fieldOk('stationName', name) ? '' : 'invalid'} value={name} maxLength={80} onChange={(e) => setName(e.target.value)} />
        </Row>
        {/* (the app too: its page through the tunnel) */}
        <Row label={t('server_description')} hint={t('server_description_help')} wide>
          <textarea rows={4} value={desc} onChange={(e) => setDesc(e.target.value)} />
        </Row>
        <Row label={t('rx_location')} hint={t('set_location_hint')}>
          <div className="set-inline">
            <input type="text" className={fieldOk('location', loc) ? '' : 'invalid'} value={loc} placeholder="52.2297, 21.0122" onChange={(e) => setLoc(e.target.value)} />
            <button className="btn" onClick={() => setMap(!map)}>
              {t(map ? 'set_map_hide' : 'set_map_pick')}
            </button>
          </div>
        </Row>
        {map && (
          <div className="set-row wide">
            <LocationMap value={where} onPick={(lat, lon) => setLoc(`${lat.toFixed(5)}, ${lon.toFixed(5)}`)} />
          </div>
        )}
        <Row label={t('bg_image')} hint={t('bg_image_help')} wide>
          <div className="set-inline">
            <input type="text" className={fieldOk('backgroundImage', bg) ? '' : 'invalid'} placeholder="https://…/background.jpg" value={bg} onChange={(e) => setBg(e.target.value)} />
            <BackgroundUpload onDone={setBg} />
            {bg && fieldOk('backgroundImage', bg) && <img className="set-thumb" src={pageUrl(bg.trim())} alt="" referrerPolicy="no-referrer" />}
          </div>
        </Row>
      </Card>
      <GpsSettings />
      {/* (the Android app too: a receiver on the road, through its tunnel) */}
      {!embedded && <ServerMap />}
      {!androidApp && (
      <Card title={t('set_card_setup')}>
        {/* (inside another program: it sets MagicDAB up) */}
        {!embedded && (
          <Row label={t('setup_title')} hint={t('setup_open_help')}>
            <button className="btn" onClick={() => useStore.getState().set({ setupOpen: true })}>
              {t('setup_open')}
            </button>
          </Row>
        )}
        <Row label={t('source_url')} hint={t('set_source_hint')}>
          <input type="text" className={fieldOk('sourceUrl', src) ? '' : 'invalid'} placeholder="https://github.com/…" value={src} onChange={(e) => setSrc(e.target.value)} />
        </Row>
        {windows && !desktop && (
          <Row label={t('no_browser_start')}>
            <Toggle checked={!openBrowser} onChange={(v) => setOpenBrowser(!v)} />
          </Row>
        )}
        {firewall != null && (
          <Row label={t('firewall')} hint={firewall ? t('firewall_ok') : t('firewall_hint')}>
            {firewall ? (
              <span className="set-value">{t('firewall_on')}</span>
            ) : (
              <button className="btn" onClick={() => send({ type: 'firewall' })}>
                {t('firewall_allow')}
              </button>
            )}
          </Row>
        )}
      </Card>
      )}
    </>
  )
}

/**
 * A background picture from this computer: uploaded to the server (which
 * checks it is a JPEG, PNG or WebP of up to 2 MB, with the token of the admin
 * login), its address goes into the field and is saved with the settings.
 */
function BackgroundUpload({ onDone }: { onDone: (url: string) => void }) {
  const t = useT()
  const token = useStore((st) => st.chatToken)
  const notify = useStore((st) => st.notify)
  const [busy, setBusy] = useState(false)
  const upload = async (f: File) => {
    setBusy(true)
    try {
      // (relative to the page: the server may sit behind a path)
      const res = await fetch(location.pathname.replace(/[^/]*$/, '') + 'background/upload', { method: 'POST', headers: { 'x-magicdab-token': token ?? '', 'content-type': f.type || 'application/octet-stream' }, body: f })
      if (res.ok) onDone(((await res.json()) as { url: string }).url)
      else {
        const why = res.status === 413 ? t('bg_upload_big') : res.status === 400 ? t('bg_upload_type') : `HTTP ${res.status}`
        notify('error', t('bg_upload_failed').replace('{e}', why))
      }
    } catch (e) {
      notify('error', t('bg_upload_failed').replace('{e}', String(e)))
    }
    setBusy(false)
  }
  return (
    <label className={'btn' + (busy ? ' disabled' : '')}>
      {busy ? '…' : t('bg_upload')}
      <input
        type="file"
        accept="image/jpeg,image/png,image/webp"
        hidden
        disabled={busy}
        onChange={(e) => {
          const f = e.target.files?.[0]
          if (f) upload(f)
          e.target.value = ''
        }}
      />
    </label>
  )
}

/** Listing on the public map of MagicDAB servers. */
function ServerMap() {
  const t = useT()
  const s = useStore((st) => st.settings?.settings)
  const status: ServerMapStatus | undefined = useStore((st) => st.serverMapStatus ?? st.settings?.serverMap)
  const [f, setF] = useField('serverMap', {
    enabled: !!s?.serverMap?.enabled,
    url: s?.serverMap?.url ?? '',
    publicUrl: s?.serverMap?.publicUrl ?? '',
    contact: s?.serverMap?.contact ?? '',
    contactPublic: !!s?.serverMap?.contactPublic,
  })
  const tun = s?.tunnel
  const tunnelUrl = tun?.enabled && tun.subdomain && tun.host ? `https://${tun.subdomain}.${tun.host}` : ''
  return (
    <Card title={t('map_title')} note={t('map_help')}>
      <Row label={t('map_enable')}>
        <Toggle checked={f.enabled} onChange={(v) => setF({ ...f, enabled: v })} />
      </Row>
      <Row label={t('map_public_url')} hint={t('map_public_url_help')}>
        <input type="text" value={f.publicUrl} placeholder={tunnelUrl || 'https://…'} onChange={(e) => setF({ ...f, publicUrl: e.target.value })} />
      </Row>
      <Row label={t('map_url')}>
        <input type="text" value={f.url} placeholder={status?.defaultMap || 'https://map.magicdab.org'} onChange={(e) => setF({ ...f, url: e.target.value })} />
      </Row>
      <Row label={t('map_contact')} hint={t('map_contact_help')}>
        <input type="text" value={f.contact} maxLength={200} placeholder="e-mail, Discord" onChange={(e) => setF({ ...f, contact: e.target.value })} />
      </Row>
      <Row label={t('map_contact_public')}>
        <Toggle checked={f.contactPublic} onChange={(v) => setF({ ...f, contactPublic: v })} />
      </Row>
      <Row label={t('map_status')} wide>
        <MapStatus s={status} />
      </Row>
    </Card>
  )
}

/** Listed or not and why, the last error, the last successful heartbeat. */
function MapStatus({ s }: { s?: ServerMapStatus }) {
  const t = useT()
  // (registered, but the map has not verified the address yet)
  const state = s?.state === 'listed' && s.visible === false ? 'unverified' : s?.state || 'off'
  const time = (unix: number) => dateTime(unix)
  const head =
    state === 'unavailable' && s?.problem
      ? `${t('map_state_unavailable')}: ${t('map_problem_' + s.problem)}`
      : state === 'error' && s?.errorKind
        ? t('map_err_' + s.errorKind)
        : t('map_state_' + state)
  const on = s && state !== 'off'
  return (
    <div className="map-status">
      <span className={'map-state ' + state}>{head}</span>
      {(state === 'listed' || state === 'unverified') && s?.url && <span>{t('map_listed_as').replace('{u}', s.url)}</span>}
      {on && s.notice && (
        <span className="hint">
          {t('map_notice')}: {s.notice}
        </span>
      )}
      {on && s.error && (
        <span className="hint">
          {t('map_last_error')}: {s.error}
          {s.errorAt ? ` (${time(s.errorAt)})` : ''}
        </span>
      )}
      {on && s.retryAt && (
        <span className="hint">
          {t('map_next_try')}: {time(s.retryAt)}
        </span>
      )}
      {on && s.lastOk && (
        <span className="hint">
          {t('map_last_ok')}: {time(s.lastOk)}
        </span>
      )}
      {on && s.stationsAt && (
        <span className="hint">
          {t('map_stations_at')}: {time(s.stationsAt)}
        </span>
      )}
      {(state === 'listed' || state === 'unverified') && s?.page && (
        <a href={s.page} target="_blank" rel="noreferrer">
          {s.page}
        </a>
      )}
    </div>
  )
}

// ------------------------------------------------------------------ receiver

function Receiver() {
  const t = useT()
  const s = useStore((st) => st.settings?.settings)
  const devices: string[] = useStore((st) => st.settings?.rtlsdrDevices ?? EMPTY)
  const soapyDevices: { args: string; label: string }[] = useStore((st) => st.settings?.soapyDevices ?? EMPTY)
  const state = useStore((st) => st.state)
  const [dev, setDev] = useField<any>('device', s?.device ?? { type: 'none' })
  const [ppm, setPpm] = useField('ppm', s?.ppm ?? 0)
  const [cable, setCable] = useField('cableChannels', s?.cableChannels ?? false)
  const [follow, setFollow] = useField('muxFollow', s?.muxFollow ?? false)
  const [followMap, setFollowMap] = useField('followMap', s?.followMap ?? false)
  const [idle, setIdle] = useField('idleScan', s?.idleScan ?? { enabled: false, idleMinutes: 5, intervalMinutes: 0 })
  const [maxServices, setMaxServices] = useField('maxServices', s?.maxServices ?? 8)
  const [etiDelay, setEtiDelay] = useField('etiDelayMs', s?.etiDelayMs ?? 1000)
  const [bgPad, setBgPad] = useField('backgroundPad', s?.backgroundPad ?? true)
  const [sensitive, setSensitive] = useField('sensitiveDemod', s?.sensitiveDemod ?? false)
  const [usbReset, setUsbReset] = useField('usbReset', s?.usbReset ?? true)
  const [monitorAll, setMonitorAll] = useField('monitorAll', s?.monitorAll ?? false)
  const [spi, setSpi] = useField('spi', s?.spi ?? true)
  const [opus, setOpus] = useField('opusBitrate', s?.opusBitrate ?? 192000)
  const [streams, setStreams] = useField('streams', s?.streams ?? { enabled: false, max: 2, bitrate: 128 })
  const [lockCh, setLockCh] = useField<string | null>('lockChannel', s?.lockChannel ?? null)
  const [lockSvc, setLockSvc] = useField<string | null>('lockService', s?.lockService ?? null)
  const channels = useStore((st) => st.hello?.channels ?? EMPTY)
  const ensemble = useStore((st) => st.ensemble)
  if (!s) return null
  const d = state?.device
  // recordings to play as the input: the ones made here, and on Windows (the
  // program's computer) any file through the system's own window
  const windows = useStore((st) => st.update?.platform === 'windows-x64')
  const rawFiles: { name: string; size: number; path?: string }[] = (useStore((st) => st.rawRecord?.files) ?? EMPTY).filter((f) => !!f.path)
  const picked = useStore((st) => st.picked)
  const askedPick = useRef(0)
  useEffect(() => {
    if (dev.type === 'rawFile') send({ type: 'rawRecord', action: 'list' })
  }, [dev.type])
  useEffect(() => {
    // (the answer to this page's own question, once)
    if (picked?.path && askedPick.current && picked.at >= askedPick.current) {
      askedPick.current = 0
      setDev({ ...dev, path: picked.path })
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [picked])
  // (SoapySDR: the antenna inputs of the running receiver, and one chosen before)
  const listedAntennas = d?.kind === 'soapy' ? (d.antennas ?? []) : []
  const antennas: string[] = dev.antenna && !listedAntennas.includes(dev.antenna) ? [...listedAntennas, dev.antenna] : listedAntennas
  // (the channel kept, also when it is none now: a stream's, and the stream is gone)
  const lockChannels = channels.map((c) => c.name)
  if (lockCh && !lockChannels.includes(lockCh)) lockChannels.push(lockCh)
  // the stations of the multiplex received (and the one kept, if not on it)
  // (by the SId as the server writes it: hex, no leading zeros)
  const stations = (ensemble.services ?? []).filter((x) => !x.isData).map((x) => ({ sid: x.sid.toString(16).toUpperCase(), label: x.label }))
  if (lockSvc && !stations.some((x) => x.sid === lockSvc)) stations.push({ sid: lockSvc, label: lockSvc })
  return (
    <>
      {/* (a server's operator keeps it on a channel for the listeners; a phone has one listener) */}
      {!androidApp && (
      <Card title={t('set_card_lock')} note={t('set_lock_note')}>
        <Row label={t('set_lock_channel')}>
          <select value={lockCh ?? ''} onChange={(e) => setLockCh(e.target.value || null)}>
            <option value="">{t('set_lock_none')}</option>
            {lockChannels.map((c) => (
              <option key={c} value={c}>
                {c}
              </option>
            ))}
          </select>
        </Row>
        <Row label={t('set_lock_service')}>
          <select value={lockSvc ?? ''} onChange={(e) => setLockSvc(e.target.value || null)}>
            <option value="">{t('set_lock_none')}</option>
            {stations.map((x) => (
              <option key={x.sid} value={x.sid}>
                {x.label} ({x.sid})
              </option>
            ))}
          </select>
        </Row>
      </Card>
      )}
      <Card title={t('set_card_input')}>
        {!androidApp && (
        <Row label={t('device')}>
          <select
            value={dev.type}
            onChange={(e) => {
              const type = e.target.value
              // (back to the saved input: as it was)
              if (type === s.device?.type) setDev(s.device)
              else if (type === 'rtlSdr') setDev({ type, index: 0, ppm: 0, bias_tee: false })
              else if (type === 'rtlTcp') setDev({ type, host: '127.0.0.1', port: 1234 })
              else if (type === 'rawFile') setDev({ type, path: '', looping: true })
              else if (type === 'hackrf') setDev({ type, serial: '' })
              else if (type === 'soapy') setDev({ type, args: soapyDevices[0]?.args ?? 'driver=sdrplay', bias_tee: false })
              else setDev({ type })
            }}
          >
            <option value="rtlSdr">RTL-SDR</option>
            <option value="rtlTcp">rtl_tcp</option>
            <option value="dtr100">DTR-100 (USB DAB)</option>
            <option value="hackrf">HackRF One</option>
            <option value="soapy">SoapySDR (SDRplay…)</option>
            <option value="rawFile">{t('set_raw_file')}</option>
            <option value="none">{t('no_tuner')}</option>
          </select>
        </Row>
        )}
        {dev.type === 'rtlSdr' && (
          <>
            <Row label={t('rtl_index')}>
              <select value={dev.index ?? 0} onChange={(e) => setDev({ ...dev, index: parseInt(e.target.value) })}>
                {(devices.length ? devices : ['0']).map((x, i) => (
                  <option key={i} value={i}>
                    {x}
                  </option>
                ))}
              </select>
            </Row>
            <Row label="Bias-T" hint={t('set_bias_hint')}>
              <Toggle checked={!!dev.bias_tee} onChange={(v) => setDev({ ...dev, bias_tee: v })} />
            </Row>
            <Row label={t('set_rtl_filter')} hint={t('set_rtl_filter_hint')}>
              <select value={dev.bandwidth ?? 1600000} onChange={(e) => setDev({ ...dev, bandwidth: parseInt(e.target.value) })}>
                <option value={0}>{t('set_rtl_filter_wide')}</option>
                <option value={1600000}>1.6 MHz</option>
                <option value={1550000}>1.55 MHz</option>
              </select>
            </Row>
            {!windows && !androidApp && (
              <Row label={t('set_usb_reset')} hint={t('set_usb_reset_hint')}>
                <Toggle checked={!!usbReset} onChange={setUsbReset} />
              </Row>
            )}
          </>
        )}
        {dev.type === 'dtr100' && <div className="hint">{t('set_dtr100_hint')}</div>}
        {dev.type === 'hackrf' && (
          <>
            <Row label={t('set_hackrf_serial')} hint={t('set_hackrf_serial_hint')}>
              <input type="text" value={dev.serial ?? ''} onChange={(e) => setDev({ ...dev, serial: e.target.value.trim() })} />
            </Row>
            <div className="hint">{t('set_hackrf_hint')}</div>
          </>
        )}
        {dev.type === 'soapy' && (
          <>
            <Row label={t('set_soapy_args')} hint={t('set_soapy_hint')}>
              <div className="set-inline">
                <input type="text" value={dev.args ?? ''} placeholder="driver=sdrplay" onChange={(e) => setDev({ ...dev, args: e.target.value.trim() })} />
                {soapyDevices.length > 0 && (
                  <select value="" onChange={(e) => e.target.value && setDev({ ...dev, args: e.target.value })}>
                    <option value="">{t('set_soapy_found')}</option>
                    {soapyDevices.map((d) => (
                      <option key={d.args} value={d.args}>
                        {d.label}
                      </option>
                    ))}
                  </select>
                )}
              </div>
            </Row>
            {antennas.length > 0 && (
              <Row label={t('set_soapy_antenna')}>
                <select
                  value={dev.antenna ?? ''}
                  onChange={(e) => {
                    // (the driver's choice: no key, as the server saves it)
                    const next = { ...dev }
                    if (e.target.value) next.antenna = e.target.value
                    else delete next.antenna
                    setDev(next)
                  }}
                >
                  <option value="">{t('set_soapy_antenna_default')}</option>
                  {antennas.map((a) => (
                    <option key={a} value={a}>
                      {a}
                    </option>
                  ))}
                </select>
              </Row>
            )}
            <Row label="Bias-T" hint={t('set_bias_hint')}>
              <Toggle checked={!!dev.bias_tee} onChange={(v) => setDev({ ...dev, bias_tee: v })} />
            </Row>
          </>
        )}
        {dev.type === 'rtlTcp' && (
          <Row label={t('host_port')} hint={t('set_rtltcp_hint')}>
            <div className="set-inline">
              <input type="text" value={dev.host} onChange={(e) => setDev({ ...dev, host: e.target.value.trim() })} />
              <input type="number" className="num" min={1} max={65535} value={dev.port} onChange={(e) => setDev({ ...dev, port: parseInt(e.target.value) || 0 })} />
            </div>
          </Row>
        )}
        {dev.type === 'rawFile' && (
          <>
            <Row label={t('file_path')}>
              <div className="set-inline">
                <input type="text" value={dev.path} placeholder="/data/recordings/…uff" onChange={(e) => setDev({ ...dev, path: e.target.value })} />
                {windows && isLocal() && (
                  <button
                    className="btn"
                    onClick={() => {
                      askedPick.current = Date.now()
                      send({ type: 'pickFile', label: t('iq_recordings') })
                    }}
                  >
                    {t('file_pick')}
                  </button>
                )}
              </div>
            </Row>
            {rawFiles.length > 0 && (
              <Row label={t('file_recordings')}>
                <select value={rawFiles.some((f) => f.path === dev.path) ? dev.path : ''} onChange={(e) => e.target.value && setDev({ ...dev, path: e.target.value })}>
                  <option value="">{t('file_recordings_choose')}</option>
                  {rawFiles.map((f) => (
                    <option key={f.name} value={f.path}>
                      {f.name} ({(f.size / 1048576).toFixed(0)} MB)
                    </option>
                  ))}
                </select>
              </Row>
            )}
            <Row label={t('looping')}>
              <Toggle checked={!!dev.looping} onChange={(v) => setDev({ ...dev, looping: v })} />
            </Row>
          </>
        )}
        {d && (
          <Row label={t('set_device_state')}>
            <div className="set-status">
              <span className={d.error ? 'bad' : ''}>
                {d.name || ''}
                {d.error ? `: ${d.error}` : ''}
              </span>
              {d.kind === 'rtltcp' && (
                <span className="hint">
                  {t('stream_rate')}: {d.streamRate ? `${d.streamRate.toFixed(0)} kS/s` : ''}, {t('stream_stalls')}: {d.stalls ?? 0}
                  {d.lastStallMs ? ` (${t('last')}: ${(d.lastStallMs / 1000).toFixed(1)} s)` : ''}
                </span>
              )}
            </div>
          </Row>
        )}
        <Row label={t('ppm')} hint={t('set_ppm_hint')}>
          <input type="number" className="num" min={-200} max={200} value={ppm} onChange={(e) => setPpm(parseInt(e.target.value) || 0)} />
        </Row>
        <Row label={t('set_cable_channels')} hint={t('set_cable_channels_hint')}>
          <Toggle checked={!!cable} onChange={setCable} />
        </Row>
        <Row label={t('set_mux_follow')} hint={t('set_mux_follow_hint')}>
          <Toggle checked={!!follow} onChange={setFollow} />
        </Row>
        <Row label={t('set_follow_map')} hint={t('set_follow_map_hint')}>
          <Toggle checked={!!follow && !!followMap} disabled={!follow} onChange={setFollowMap} />
        </Row>
      </Card>
      <Gain />
      {!androidApp && <ChannelMaps />}
      <Card title={t('set_card_scan')}>
        <Row label={t('idle_scan')} hint={t('set_idle_hint')}>
          <Toggle checked={!!idle.enabled} onChange={(v) => setIdle({ ...idle, enabled: v })} />
        </Row>
        <Row label={t('idle_minutes')}>
          <input type="number" className="num" min={1} disabled={!idle.enabled} value={idle.idleMinutes} onChange={(e) => setIdle({ ...idle, idleMinutes: Math.max(1, parseInt(e.target.value) || 1) })} />
        </Row>
        <Row label={t('interval_minutes')}>
          <input type="number" className="num" min={0} disabled={!idle.enabled} value={idle.intervalMinutes} onChange={(e) => setIdle({ ...idle, intervalMinutes: Math.max(0, parseInt(e.target.value) || 0) })} />
        </Row>
      </Card>
      <Card title={t('set_card_decoding')}>
        <Row label={t('set_eti_delay')} hint={t('set_eti_delay_hint')}>
          <input type="number" className="num" min={0} max={10000} step={100} value={etiDelay} onChange={(e) => setEtiDelay(Math.max(0, Math.min(10000, parseInt(e.target.value) || 0)))} />
        </Row>
        <Row label={t('max_services')} hint={t('set_max_services_hint')}>
          <input type="number" className="num" min={1} max={32} value={maxServices} onChange={(e) => setMaxServices(Math.max(1, Math.min(32, parseInt(e.target.value) || 1)))} />
        </Row>
        <Row label={t('background_pad')} hint={t('set_background_pad_hint')}>
          <Toggle checked={bgPad} onChange={setBgPad} />
        </Row>
        <Row label={t('sensitive_demod')} hint={t('set_sensitive_demod_hint')}>
          <Toggle checked={sensitive} onChange={setSensitive} />
        </Row>
        <Row label={t('monitor_all')} hint={t('set_monitor_all_hint')}>
          <Toggle checked={monitorAll} onChange={setMonitorAll} />
        </Row>
        <Row label={t('spi')}>
          <Toggle checked={spi} onChange={setSpi} />
        </Row>
        <Row label={t('opus_bitrate')} hint={t('set_opus_hint')}>
          <select value={opus} onChange={(e) => setOpus(parseInt(e.target.value))}>
            {[64000, 96000, 128000, 160000, 192000, 256000].map((b) => (
              <option key={b} value={b}>
                {b / 1000} kbit/s
              </option>
            ))}
          </select>
        </Row>
      </Card>
      {!androidApp && (
      <Card title={t('set_card_streams')}>
        <Row label={t('streams_on')} hint={t('set_streams_hint').replace('{url}', `${location.origin}${location.pathname.replace(/[^/]*$/, '')}stream/<SId>`)}>
          <Toggle checked={!!streams.enabled} onChange={(v) => setStreams({ ...streams, enabled: v })} />
        </Row>
        <Row label={t('streams_max')} hint={t('set_streams_max_hint')}>
          <input type="number" className="num" min={1} max={32} disabled={!streams.enabled} value={streams.max} onChange={(e) => setStreams({ ...streams, max: Math.max(1, Math.min(32, parseInt(e.target.value) || 1)) })} />
        </Row>
        <Row label={t('streams_bitrate')}>
          <select value={streams.bitrate} disabled={!streams.enabled} onChange={(e) => setStreams({ ...streams, bitrate: parseInt(e.target.value) })}>
            {[64, 96, 128, 160, 192, 256].map((b) => (
              <option key={b} value={b}>
                {b} kbit/s
              </option>
            ))}
          </select>
        </Row>
      </Card>
      )}
    </>
  )
}

/** The slider of the manual gain sets it once it rests this long, or is let go of. */
const GAIN_REST_MS = 400

/** Gain works at once: it is listened to while being set. */
function useGain() {
  const saved = useStore((st) => st.settings?.settings?.gain)
  const state = useStore((st) => st.state)
  const [gain, setGain] = useState<any>(saved)
  // The slider on its way is not the gain yet: every position passed would be
  // set in the tuner (each change is heard), and the server's answers to the
  // ones before would pull the slider back under the finger.
  const [sliding, setSliding] = useState<number | null>(null)
  const pending = useRef<number | null>(null)
  const rest = useRef<number | undefined>(undefined)
  useEffect(() => {
    setGain(saved)
  }, [saved])
  // (the view left with the slider on its way)
  useEffect(
    () => () => {
      window.clearTimeout(rest.current)
      if (pending.current !== null) saveSettings({ gain: { mode: 'manual', index: pending.current } })
    },
    [],
  )
  const gains = state?.device.gains ?? []
  const apply = (g: any) => {
    setGain(g)
    saveSettings({ gain: g })
  }
  const settle = () => {
    window.clearTimeout(rest.current)
    const index = pending.current
    pending.current = null
    setSliding(null)
    if (index !== null) apply({ mode: 'manual', index })
  }
  const slide = (index: number) => {
    pending.current = index
    setSliding(index)
    window.clearTimeout(rest.current)
    rest.current = window.setTimeout(settle, GAIN_REST_MS)
  }
  const setMode = (mode: string) => apply(mode === 'manual' ? { mode, index: state?.device.gainIndex ?? Math.floor(gains.length / 2) } : { mode })
  // (a HackRF has no AGC of its own)
  const hardware = state?.device.kind !== 'hackrf'
  return { gain, gains, index: sliding ?? gain?.index, slide, settle, setMode, hardware }
}

type GainControl = ReturnType<typeof useGain>

function GainMode({ g }: { g: GainControl }) {
  const t = useT()
  return (
    <Choice
      value={g.gain.mode}
      options={[
        ['software', t('gain_software')],
        ...(g.hardware ? [['hardware', t('gain_hardware')] as [string, string]] : []),
        ['manual', t('gain_manual')],
      ]}
      onChange={g.setMode}
    />
  )
}

function GainSlider({ g }: { g: GainControl }) {
  return (
    <div className="set-inline">
      <input
        type="range"
        min={0}
        max={g.gains.length - 1}
        value={g.index}
        onChange={(e) => g.slide(parseInt(e.target.value))}
        onPointerUp={g.settle}
        onKeyUp={g.settle}
        onBlur={g.settle}
      />
      <span className="set-value">{g.gains[g.index]?.toFixed(1)} dB</span>
    </div>
  )
}

function Gain() {
  const t = useT()
  const g = useGain()
  if (!g.gain) return null
  return (
    <Card title={t('set_card_gain')} note={t('set_gain_live')}>
      <Row label={t('gain_mode')}>
        <GainMode g={g} />
      </Row>
      {g.gain.mode === 'manual' && g.gains.length > 0 && (
        <Row label={t('set_gain_value')}>
          <GainSlider g={g} />
        </Row>
      )}
    </Card>
  )
}

/** The gain in one line (the signal view): for an admin, with a tuner. */
export function GainBar() {
  const t = useT()
  const g = useGain()
  const noTuner = useStore((st) => !!st.state?.noTuner)
  if (!g.gain || noTuner) return null
  return (
    <div className="gain-bar">
      <span className="hint">{t('gain_mode')}</span>
      <GainMode g={g} />
      {g.gain.mode === 'manual' && g.gains.length > 0 && <GainSlider g={g} />}
    </div>
  )
}

/** Channels fed by ETI / EDI streams (e.g. ODR-DabMux) or IQ recordings instead of the tuner. */
function ChannelMaps() {
  const t = useT()
  const s = useStore((st) => st.settings?.settings)
  // (the channels for streams first: a stream there covers none of the band)
  const band = useStore((st) => st.hello?.channels ?? EMPTY)
  const channels = [...VIRTUAL_CHANNELS, ...band.map((c) => c.name).filter((c) => !isVirtual(c))]
  const state = useStore((st) => st.state)
  const [maps, setMaps] = useField<ChannelMap[]>('channelMaps', s?.channelMaps ?? EMPTY)
  const [own, setOwn] = useField('listenerMultiplex', s?.listenerMultiplex ?? true)
  const [limit, setLimit] = useField('listenerMultiplexLimit', s?.listenerMultiplexLimit ?? 4)
  const edit = (i: number, m: Partial<ChannelMap>) => setMaps(maps.map((x, j) => (j === i ? { ...x, ...m } : x)))
  return (
    <Card title={t('set_card_maps')} note={t('channel_maps_help')}>
      <div className="set-row wide">
        <div className="maps">
          {maps.map((m, i) => (
            <div key={i} className="map-row">
              <select value={m.channel} onChange={(e) => edit(i, { channel: e.target.value })}>
                {channels.map((c) => (
                  <option key={c} value={c}>
                    {c}
                  </option>
                ))}
              </select>
              <input type="text" className={validMap(m) ? '' : 'invalid'} value={m.url} placeholder="edi+tcp://host:13000" onChange={(e) => edit(i, { url: e.target.value })} />
              <button className="icon-btn" onClick={() => setMaps(maps.filter((_, j) => j !== i))} aria-label={t('remove')} title={t('remove')}>
                ✕
              </button>
            </div>
          ))}
          {!maps.length && <div className="hint">{t('set_no_maps')}</div>}
          <div className="set-inline">
            <button className="btn" onClick={() => setMaps([...maps, { channel: channels.find((c) => !maps.some((m) => m.channel === c)) ?? '5A', url: '' }])}>
              + {t('add_map')}
            </button>
            {state?.input === 'eti' && (
              <span className="hint">
                {state.channel}: {state.etiConnected ? t('eti_connected') : t('eti_connecting')}
              </span>
            )}
          </div>
        </div>
      </div>
      <Row label={t('set_listener_mux')} hint={t('set_listener_mux_hint')}>
        <Toggle checked={own} onChange={setOwn} label={t('set_listener_mux')} />
      </Row>
      <Row label={t('set_listener_mux_limit')} hint={t('set_listener_mux_limit_hint')}>
        <input
          type="number"
          className="num"
          min={0}
          max={16}
          disabled={!own}
          value={limit}
          onChange={(e) => setLimit(Math.max(0, Math.min(16, parseInt(e.target.value) || 0)))}
        />
      </Row>
    </Card>
  )
}

// ------------------------------------------------------------------ FM

function FmSettings() {
  const t = useT()
  const s = useStore((st) => st.settings?.settings)
  const fmPorts: string[] = useStore((st) => st.settings?.fmPorts ?? EMPTY)
  const fmAudios: [string, string][] = useStore((st) => st.settings?.fmAudioDevices ?? EMPTY)
  const [enabled, setEnabled] = useField('fmEnabled', s?.fm?.enabled ?? true)
  const [port, setPort] = useField('fmPort', s?.fm?.port ?? '')
  const [audio, setAudio] = useField('fmAudio', s?.fm?.audio ?? '')
  const [antennas, setAntennas] = useField('fmAntennas', s?.fm?.antennas ?? 1)
  const [linking, setLinking] = useField('linkingEnabled', s?.linking?.enabled ?? true)
  const [matchLevel, setMatchLevel] = useField('linkingMatchLevel', s?.linking?.matchLevel ?? true)
  if (!s) return null
  return (
    <>
      <Card title={t('set_card_fm')} note={t('set_fm_note')}>
        <Row label={t('set_fm_enabled')}>
          <Toggle checked={enabled} onChange={setEnabled} />
        </Row>
        <Row label={t('set_fm_port')}>
          <select value={port} disabled={!enabled} onChange={(e) => setPort(e.target.value)}>
            <option value="">{t('set_auto')}</option>
            {[...new Set([...fmPorts, ...(port ? [port] : [])])].map((p) => (
              <option key={p} value={p}>
                {p.replace(/^\/dev\/(hostdev\/)?/, '')}
              </option>
            ))}
          </select>
        </Row>
        <Row label={t('set_fm_audio')}>
          <select value={audio} disabled={!enabled} onChange={(e) => setAudio(e.target.value)}>
            <option value="">{t('set_auto_tef')}</option>
            {fmAudios.map(([dev, name]) => (
              <option key={dev} value={dev}>
                {name} ({dev})
              </option>
            ))}
            {audio && !fmAudios.some(([x]) => x === audio) && <option value={audio}>{audio}</option>}
          </select>
        </Row>
        <Row label={t('fm_antennas')}>
          <input type="number" className="num" min={1} max={4} disabled={!enabled} value={antennas} onChange={(e) => setAntennas(Math.max(1, Math.min(4, parseInt(e.target.value) || 1)))} />
        </Row>
      </Card>
      <Card title={t('set_card_linking')} badge={t('set_experimental')} note={t('set_linking_experimental')}>
        <Row label={t('set_linking_enabled')} hint={enabled ? undefined : t('set_linking_needs_fm')}>
          <Toggle checked={linking && enabled} disabled={!enabled} onChange={setLinking} />
        </Row>
        <Row label={t('set_linking_match')} hint={t('set_linking_match_hint')}>
          <Toggle checked={matchLevel} disabled={!enabled || !linking} onChange={setMatchLevel} />
        </Row>
      </Card>
    </>
  )
}

// ------------------------------------------------------------------ TII

function TiiSettings({ go }: { go: (tab: Tab) => void }) {
  const t = useT()
  const admin = useStore((st) => st.admin)
  const s = useStore((st) => st.settings?.settings)
  const hello = useStore((st) => st.hello)
  const [mode, setMode] = useField('tiiMode', s?.tiiMode ?? 'sensitive')
  const [log, setLog] = useField('tiiLog', !!s?.tiiLog)
  const [txdb, setTxdb] = useField<{ magicdab: boolean; prefer: 'csv' | 'magicdab' }>('txdb', {
    magicdab: !!s?.txdb?.magicdab,
    prefer: s?.txdb?.prefer === 'csv' ? 'csv' : 'magicdab',
  })
  const loc = s?.location ?? hello?.location
  return (
    <>
      <Card title={t('set_card_location')}>
        <Row label={loc ? locText(loc) : t('set_no_location')} hint={t('set_tii_location_hint')}>
          {admin && (
            <button className="btn" onClick={() => go('station')}>
              {t('set_change')}
            </button>
          )}
        </Row>
      </Card>
      <Card title={t('set_card_txdb')}>
        <Row label={t('set_txdb_magicdab')} hint={t('set_txdb_magicdab_hint')}>
          <Toggle checked={txdb.magicdab} disabled={!admin || !s} onChange={(v) => setTxdb({ ...txdb, magicdab: v })} />
        </Row>
        <Row label={t('set_txdb_csv')} hint={t('set_txdb_hint')}>
          <div className="set-inline">
            <span className="set-value">
              {hello?.txdb.count ?? 0}
              {hello?.txdb.updated ? ` (${new Date(hello.txdb.updated * 1000).toLocaleDateString()})` : ''}
            </span>
            {admin && (
              <label className="btn">
                {t('import_db')}
                <input
                  type="file"
                  accept=".csv,text/csv,text/plain"
                  hidden
                  onChange={async (e) => {
                    const f = e.target.files?.[0]
                    if (f) importTxDb(await f.text())
                    e.target.value = ''
                  }}
                />
              </label>
            )}
            {admin && (
              <button
                className="icon-btn"
                disabled={!hello?.txdb.count}
                title={t('txdb_clear')}
                aria-label={t('txdb_clear')}
                onClick={() => confirm(t('txdb_clear_confirm')) && clearTxDb()}
              >
                <Trash2 />
              </button>
            )}
          </div>
        </Row>
        {admin && s && (
          <Row label={t('set_txdb_prefer')} hint={t('set_txdb_prefer_hint')}>
            <Choice
              value={txdb.prefer}
              options={[
                ['magicdab', t('set_txdb_magicdab')],
                ['csv', t('set_txdb_csv')],
              ]}
              onChange={(v) => setTxdb({ ...txdb, prefer: v })}
            />
          </Row>
        )}
        {!!hello?.txdb.sources?.length && (
          <Row label={t('set_txdb_sources')} wide>
            <ul className="txdb-sources">
              {hello.txdb.sources.map((src) => (
                <li key={src.id}>
                  {safeUrl(src.url) ? (
                    <a href={safeUrl(src.url)} target="_blank" rel="noreferrer">
                      {src.name || src.id}
                    </a>
                  ) : (
                    src.name || src.id
                  )}
                  {src.licence && (
                    <>
                      {', '}
                      {safeUrl(src.licenceUrl) ? (
                        <a href={safeUrl(src.licenceUrl)} target="_blank" rel="noreferrer">
                          {src.licence}
                        </a>
                      ) : (
                        src.licence
                      )}
                    </>
                  )}
                  {src.attribution && <div className="hint">{src.attribution}</div>}
                </li>
              ))}
            </ul>
          </Row>
        )}
      </Card>
      {admin && s && (
        <Card title={t('set_card_tii')}>
          <Row label={t('tii_mode')} hint={t('set_tii_mode_hint')}>
            <Choice
              value={mode}
              options={[
                ['sensitive', t('tii_sensitive')],
                ['reliable', t('tii_reliable')],
              ]}
              onChange={setMode}
            />
          </Row>
          <Row label={t('tii_log')}>
            <Toggle checked={log} onChange={setLog} />
          </Row>
        </Card>
      )}
    </>
  )
}

// ------------------------------------------------------------------ internet

/** A webhook or a chat (its fields inside): the language of its messages, a test once it is saved, remove. */
function NotifyRow({ saved, lang, onLang, onTest, onRemove, children }: {
  saved: boolean
  lang: string
  onLang: (lang: string) => void
  onTest: () => void
  onRemove: () => void
  children: ReactNode
}) {
  const t = useT()
  return (
    <div className="map-row hook-row">
      {children}
      <select value={lang} aria-label={t('discord_lang')} onChange={(e) => onLang(e.target.value)}>
        {LANGUAGES.map(([l, name]) => (
          <option key={l} value={l}>
            {name}
          </option>
        ))}
      </select>
      <button className="btn" disabled={!saved} title={saved ? undefined : t('set_save_first')} onClick={onTest}>
        Test
      </button>
      <button className="icon-btn" onClick={onRemove} aria-label={t('remove')} title={t('remove')}>
        ✕
      </button>
    </div>
  )
}

/** Where the changes of the multiplexes go: Discord webhooks, Telegram chats. */
function Notifications() {
  const t = useT()
  const s = useStore((st) => st.settings?.settings)
  // the server never sends the webhooks' addresses: only their places and languages
  // (none chosen: English, where a webhook was set before the choice)
  const savedHooks: Webhook[] = (s?.discordWebhooks ?? EMPTY).map((w: { id: number; lang?: string | null }) => ({ id: w.id, url: '', lang: w.lang ?? 'en' }))
  const [hooks, setHooks, hooksChanged] = useField<Webhook[]>('discordWebhooks', savedHooks)
  const editHook = (i: number, w: Partial<Webhook>) => setHooks(hooks.map((x, j) => (j === i ? { ...x, ...w } : x)))
  // (nor the tokens of the bots)
  const savedChats: BotChat[] = (s?.telegramChats ?? EMPTY).map((c: { id: number; chat: string; lang?: string | null }) => ({ id: c.id, token: '', chat: c.chat, lang: c.lang ?? 'en' }))
  const [chats, setChats, chatsChanged] = useField<BotChat[]>('telegramChats', savedChats)
  const editChat = (i: number, c: Partial<BotChat>) => setChats(chats.map((x, j) => (j === i ? { ...x, ...c } : x)))
  // (a new one: its messages in the language of this page)
  const lang = useStore((st) => st.lang)
  return (
    <Card title={t('set_card_notify')} note={t('set_notify_hint')}>
      <Row wide label="Discord" hint={t('set_discord_hint')}>
        <div className="maps">
          {hooks.map((h, i) => (
            <NotifyRow
              key={h.id ?? 'new' + i}
              saved={!hooksChanged && h.id !== undefined}
              lang={h.lang}
              onLang={(lang) => editHook(i, { lang })}
              onTest={() => send({ type: 'testDiscord', index: h.id })}
              onRemove={() => setHooks(hooks.filter((_, j) => j !== i))}
            >
              <input
                type="text"
                autoComplete="off"
                spellCheck={false}
                aria-label={t('discord_webhook')}
                title={h.id !== undefined && !h.url ? t('secret_kept') : undefined}
                className={fieldOk('discordWebhooks', [h]) ? '' : 'invalid'}
                placeholder={h.id !== undefined ? '••••••••' : 'https://discord.com/api/webhooks/…'}
                value={h.url}
                onChange={(e) => editHook(i, { url: e.target.value })}
              />
            </NotifyRow>
          ))}
          {!hooks.length && <div className="hint">{t('set_no_webhooks')}</div>}
          {hooks.length < MAX_WEBHOOKS && (
            <div className="set-inline">
              <button className="btn" onClick={() => setHooks([...hooks, { url: '', lang }])}>
                + {t('add_webhook')}
              </button>
            </div>
          )}
        </div>
      </Row>
      <Row wide label="Telegram" hint={t('set_telegram_hint')}>
        <div className="maps">
          {chats.map((c, i) => (
            <NotifyRow
              key={c.id ?? 'new' + i}
              saved={!chatsChanged && c.id !== undefined}
              lang={c.lang}
              onLang={(lang) => editChat(i, { lang })}
              onTest={() => send({ type: 'testTelegram', index: c.id })}
              onRemove={() => setChats(chats.filter((_, j) => j !== i))}
            >
              <input
                type="text"
                autoComplete="off"
                spellCheck={false}
                aria-label={t('telegram_token')}
                title={c.id !== undefined && !c.token ? t('secret_kept') : undefined}
                className={tokenOk(c) ? '' : 'invalid'}
                placeholder={c.id !== undefined ? '••••••••' : t('telegram_token')}
                value={c.token}
                onChange={(e) => editChat(i, { token: e.target.value })}
              />
              <input
                type="text"
                autoComplete="off"
                spellCheck={false}
                aria-label={t('telegram_chat')}
                className={'hook-chat' + (chatOk(c) ? '' : ' invalid')}
                placeholder={t('telegram_chat')}
                value={c.chat}
                onChange={(e) => editChat(i, { chat: e.target.value })}
              />
            </NotifyRow>
          ))}
          {!chats.length && <div className="hint">{t('set_no_chats')}</div>}
          {chats.length < MAX_CHATS && (
            <div className="set-inline">
              <button className="btn" onClick={() => setChats([...chats, { token: '', chat: '', lang }])}>
                + {t('add_chat')}
              </button>
            </div>
          )}
        </div>
      </Row>
    </Card>
  )
}

function Internet() {
  const t = useT()
  const s = useStore((st) => st.settings?.settings)
  const [internet, setInternet] = useField('internet', s?.internet ?? true)
  const [vis, setVis] = useField('radioVis', s?.radioVis ?? true)
  const [playingOnly, setPlayingOnly] = useField('radiodnsPlayingOnly', !!s?.radiodnsPlayingOnly)
  const [chat, setChat] = useField('chatEnabled', s?.chatEnabled ?? true)
  const [noIndex, setNoIndex] = useField('noIndex', !!s?.noIndex)
  if (!s) return null
  return (
    <>
      <Card title={t('set_card_online')}>
        <Row label={t('internet')} hint={t('set_internet_hint')}>
          <Toggle checked={internet} onChange={setInternet} />
        </Row>
        <Row label={t('set_radiodns_playing')} hint={t('set_radiodns_playing_hint')}>
          <Toggle checked={playingOnly && internet} disabled={!internet} onChange={setPlayingOnly} />
        </Row>
        <Row label={t('radio_vis')}>
          <Toggle checked={vis && internet} disabled={!internet} onChange={setVis} />
        </Row>
      </Card>
      {!androidApp && <Notifications />}
      {!androidApp && (
      <Card title={t('set_card_listeners')}>
        <Row label={t('set_chat_enabled')}>
          <Toggle checked={chat} onChange={setChat} />
        </Row>
        <Row label={t('no_index')}>
          <Toggle checked={noIndex} onChange={setNoIndex} />
        </Row>
      </Card>
      )}
      <Updates />
    </>
  )
}

/** Updates of the program (manifest address, check, install; the Android app: check and install, Android asks). */
function Updates() {
  const t = useT()
  const u = useStore((st) => st.update)
  const [url, setUrl, urlChanged] = useField('updateUrl', u?.customUrl ?? '')
  const [auto, setAuto] = useField('updateAuto', u?.auto ?? false)
  const apkBusy = useApkBusy()
  const apk = useStore((st) => st.apk)
  if (!u) return null
  return (
    <Card title={t('upd_title')}>
      <Row label={t('upd_version')}>
        <span className="set-value">
          {u.current} {u.platform ? `(${u.platform})` : ''}
        </span>
      </Row>
      {u.container ? (
        <Row label={t('upd_container')} />
      ) : (
        <>
          {/* (the app: the manifest of its build, and Android asks before each install) */}
          {androidApp ? (
            <Row label={<span className="hint">{t('upd_android')}</span>} />
          ) : (
            <>
              <Row label={t('upd_url')} hint={u.defaultUrl ? t('set_upd_default').replace('{u}', u.defaultUrl) : undefined}>
                <input type="text" className={fieldOk('updateUrl', url) ? '' : 'invalid'} placeholder={u.defaultUrl || 'https://…/latest.json'} value={url} onChange={(e) => setUrl(e.target.value)} />
              </Row>
              <Row label={t('upd_auto')}>
                <Toggle checked={auto} onChange={setAuto} />
              </Row>
            </>
          )}
          <Row
            label={u.busy ? t('upd_busy') : u.available ? t('upd_available').replace('{v}', u.available.version) : u.url && !u.error ? t('upd_latest') : ''}
            hint={
              u.error ? (
                <span className="bad">{u.error}</span>
              ) : u.available?.notes ? (
                <span className="set-notes">{u.available.notes}</span>
              ) : undefined
            }
          >
            <div className="set-inline">
              <button className="btn" disabled={u.busy || !u.url || urlChanged} title={urlChanged ? t('set_save_first') : undefined} onClick={() => send({ type: 'updateCheck' })}>
                {t('upd_check')}
              </button>
              {u.available && (
                <button className="btn primary" disabled={u.busy || apkBusy} onClick={() => installApk(u.available!) || send({ type: 'updateInstall' })}>
                  {t('upd_install')}
                </button>
              )}
            </div>
          </Row>
          {androidApp && apk && apk.state !== 'idle' && <Row label={<ApkProgress />} wide />}
        </>
      )}
    </Card>
  )
}

// ------------------------------------------------------------------ tunnel

/** Public tunnel through an frp server (as in fm-dx-webserver). */
function Tunnel() {
  const t = useT()
  const s = useStore((st) => st.settings?.settings)
  const status = useStore((st) => st.tunnelStatus ?? st.settings?.tunnel)
  const [f, setF, changed] = useField<any>('tunnel', { host: 'dxserver.eu', port: 7000, ...(s?.tunnel ?? {}) })
  if (!s) return null
  const url = s.tunnel?.enabled && s.tunnel.subdomain && s.tunnel.host ? `https://${s.tunnel.subdomain}.${s.tunnel.host}` : ''
  const state = status?.state ?? 'off'
  return (
    <>
      <Card title={t('set_card_tunnel')} note={t('set_tunnel_note')}>
        <Row label={t('tunnel_enable')}>
          <Toggle checked={!!f.enabled} onChange={(v) => setF({ ...f, enabled: v })} />
        </Row>
        <Row label={t('set_device_state')}>
          <div className="set-status">
            <span className={'tunnel-state ' + state}>
              {t('tunnel_state_' + state)}
              {status?.message ? `: ${status.message}` : ''}
            </span>
            {url && !changed && (
              <a href={url} target="_blank" rel="noreferrer">
                {url}
              </a>
            )}
            {state === 'error' && status?.blocked && <span className="hint">{t('tunnel_blocked_hint').replace('{path}', status.blocked)}</span>}
          </div>
        </Row>
        {/* (the port of the tunnel server, not of this receiver: 3222 there only times out) */}
        <Row label={t('tunnel_host')} hint={f.host === 'dxserver.eu' && f.port !== 7000 ? t('tunnel_port_hint') : undefined}>
          <div className="set-inline">
            <input type="text" value={f.host} placeholder="dxserver.eu" onChange={(e) => setF({ ...f, host: e.target.value.trim() })} />
            <input
              type="number"
              className="num"
              value={f.port}
              title={t('tunnel_port')}
              aria-label={t('tunnel_port')}
              onChange={(e) => setF({ ...f, port: parseInt(e.target.value) || 0 })}
            />
          </div>
        </Row>
        <Row label={t('tunnel_user')}>
          <input type="text" value={f.username ?? ''} onChange={(e) => setF({ ...f, username: e.target.value.trim() })} />
        </Row>
        <Row label={t('tunnel_subdomain')} hint={f.subdomain && f.host ? `https://${f.subdomain}.${f.host}` : undefined}>
          <input type="text" value={f.subdomain ?? ''} onChange={(e) => setF({ ...f, subdomain: e.target.value.trim().toLowerCase() })} />
        </Row>
        {/* the server never sends the token: only that there is one (empty keeps it) */}
        <Row label={t('tunnel_token')} hint={s.tunnel?.hasToken ? t('secret_kept') : undefined}>
          <input
            type="password"
            value={f.token ?? ''}
            placeholder={s.tunnel?.hasToken ? '••••••••' : ''}
            autoComplete="new-password"
            onChange={(e) => setF({ ...f, token: e.target.value.trim() })}
          />
        </Row>
        <Row label={t('tunnel_kcp')}>
          <Toggle checked={!!f.lowLatency} onChange={(v) => setF({ ...f, lowLatency: v })} />
        </Row>
      </Card>
    </>
  )
}

// ------------------------------------------------------------------ the view

export default function SettingsView() {
  const t = useT()
  const admin = useStore((s) => s.admin)
  const [tab, setTab] = useState<Tab>('general')
  const draft = useDraft((d) => d.values)
  const changedTabs = new Set(Object.keys(draft).map((k) => TAB_OF[k]))
  // (no FM tuner in the Android app)
  const fmAvailable = useStore((s) => s.settings?.fmAvailable !== false)
  // (inside another program: no tunnel of its own, embed.rs)
  const embedded = useStore((s) => !!s.hello?.embedded)
  // (the server's tabs, TII among them, only for the logged in admin)
  // (the Android app: the stick of the phone, nothing made public)
  const tabs: Tab[] = admin
    ? ['general', ...SERVER_TABS.filter((x) => (x !== 'fm' || fmAvailable) && !(androidApp && PUBLIC_TABS.includes(x)) && !(embedded && x === 'tunnel'))]
    : ['general']
  // (logged out: back to what is left)
  const current = tabs.includes(tab) ? tab : 'general'
  // (another tab starts at its top; on a phone the row of tabs shows the chosen one)
  const body = useRef<HTMLDivElement>(null)
  const nav = useRef<HTMLElement>(null)
  useEffect(() => {
    // (a block: scrolling returns a promise in new browsers, not a clean-up)
    body.current?.scrollTo(0, 0)
    const n = nav.current
    const el = n?.querySelector<HTMLElement>('.settings-nav-item.active')
    if (n && el && n.scrollWidth > n.clientWidth) n.scrollLeft = el.offsetLeft - (n.clientWidth - el.offsetWidth) / 2
  }, [current])
  const label = (x: Tab) =>
    t(x === 'station' ? (androidApp ? 'set_tab_station_app' : 'set_tab_station') : x === 'fm' ? 'set_tab_fm' : x === 'internet' ? 'set_tab_internet' : x === 'api' ? 'set_tab_api' : x)
  const item = (x: Tab) => (
    <button key={x} role="tab" aria-selected={current === x} className={'settings-nav-item' + (current === x ? ' active' : '')} onClick={() => setTab(x)}>
      {label(x)}
      {changedTabs.has(x) && <span className="set-dot" title={t('set_changed')} />}
    </button>
  )
  return (
    <>
      <ViewHeader />
      <div className="settings">
        <nav className="settings-nav" role="tablist" ref={nav}>
          <div className="settings-nav-group">{t('set_group_browser')}</div>
          {item('general')}
          {admin && <div className="settings-nav-group">{t('set_group_server')}</div>}
          {tabs.filter((x) => x !== 'general').map(item)}
          {/* (not in the program's own window: it logs in with its token only on
              connecting, so a logout there left it behind a password until a restart) */}
          {admin && !androidApp && !desktop && (
            <button className="settings-nav-item logout" onClick={logout}>
              {t('logout')}
            </button>
          )}
        </nav>
        <div className="settings-body" ref={body}>
          <div className="settings-page" key={current}>
            {current === 'general' && <General />}
            {current === 'station' && <Station />}
            {current === 'receiver' && <Receiver />}
            {current === 'fm' && <FmSettings />}
            {current === 'tii' && <TiiSettings go={setTab} />}
            {current === 'internet' && <Internet />}
            {current === 'access' && <AccessSettings />}
            {current === 'api' && <ApiSettings />}
            {current === 'tunnel' && <Tunnel />}
          </div>
          <SaveBar where={(key) => label(TAB_OF[key] ?? 'general')} />
        </div>
      </div>
    </>
  )
}
