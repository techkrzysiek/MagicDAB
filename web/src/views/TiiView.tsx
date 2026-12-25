import { useEffect, useMemo, useRef, useState } from 'react'
import L from 'leaflet'
import { Eye, X } from 'lucide-react'
import { useStore } from '../store'
import { useT } from '../i18n'
import { ViewHeader, esc, safeUrl } from '../components/common'
import { ago, kw, mhz } from '../util'
import { send } from '../ws'
import type { TiiCode } from '../types'

// A transmitter's own signal: the SNR the server measures on its TII carriers
// (older DX recordings: the SNR of the multiplex plus its TII level, which
// gives the signal of a transmitter without TII to the strongest code),
// coloured with the SNR thresholds of the signal bars (below 7 dB weak, below
// 10 dB fair, from 10 dB good); white with a grey rim: known but not heard now
// (a layer of its own, to hide).
function cssColor(name: string, fallback: string) {
  const v = getComputedStyle(document.documentElement).getPropertyValue(name).trim()
  return v || fallback
}
// An element's height kept in a CSS variable on another (the map's overlays
// placed around Leaflet's own controls); returns the cleanup.
function trackHeight(el: HTMLElement | null, on: HTMLElement | null, name: string) {
  if (!el || !on || typeof ResizeObserver === 'undefined') return undefined
  const ro = new ResizeObserver(() => on.style.setProperty(name, `${el.offsetHeight}px`))
  ro.observe(el)
  return () => ro.disconnect()
}
function txSnr(snr: number | null, level: number | null) {
  return snr === null || level === null ? null : snr + level
}
function levelColor(est: number | null) {
  if (est === null) return '#9e9e9e'
  if (est < 7) return cssColor('--sig-low', '#ef4f5f')
  if (est < 10) return cssColor('--sig-mid', '#f5a524')
  return cssColor('--sig-good', '#22b37a')
}

// The base maps, the same in both tabs: the plain one by default (the
// topographic one is busy), the topographic and a dark one to choose (the
// plain one with its colours turned, as map.magicdab.org has it: no other
// source of tiles); the choice kept.
const OSM_ATTR = '© <a href="https://www.openstreetmap.org/copyright">OpenStreetMap</a> contributors'
function baseMaps(m: L.Map, t: (k: string) => string): Record<string, L.TileLayer> {
  const osm = (dark: boolean) =>
    L.tileLayer('https://tile.openstreetmap.org/{z}/{x}/{y}.png', {
      maxZoom: 18,
      // OSM blocks tiles sent without a Referer; set on each tile so that a proxy's
      // Referrer-Policy (e.g. same-origin from nginx) cannot strip it
      referrerPolicy: 'strict-origin-when-cross-origin',
      attribution: OSM_ATTR,
      ...(dark ? { className: 'tiles-dark' } : {}),
    })
  const layers: Record<string, L.TileLayer> = {
    topo: L.tileLayer('https://{s}.tile.opentopomap.org/{z}/{x}/{y}.png', {
      maxZoom: 17,
      attribution: `${OSM_ATTR}, SRTM | © <a href="https://opentopomap.org">OpenTopoMap</a> (CC-BY-SA)`,
    }),
    plain: osm(false),
    dark: osm(true),
  }
  let chosen = 'plain'
  try {
    chosen = localStorage.getItem('magicdab-tii-map') || 'plain'
  } catch {
    // (no stored choice)
  }
  ;(layers[chosen] ?? layers.plain).addTo(m)
  m.on('baselayerchange', (e: L.LayersControlEvent) => {
    const key = Object.keys(layers).find((k) => layers[k] === e.layer)
    try {
      if (key) localStorage.setItem('magicdab-tii-map', key)
    } catch {
      // (not kept)
    }
  })
  return { [t('tii_map_topo')]: layers.topo, [t('tii_map_plain')]: layers.plain, [t('tii_map_dark')]: layers.dark }
}

interface Row {
  code: string
  level: number | null
  /** Own SNR (server), null where not measured. */
  own: number | null
  distance: number | null
  azimuth: number | null
  location: string
  /** the site's page at its source (RadioPolska), opened in a new tab */
  url: string | null
  lat: number | null
  lon: number | null
  power: number | null
  altitude: number | null
  height: number | null
  /** the antenna's polarization as the list gives it (v, h, m) */
  polarization: string | null
  detected: boolean
}

/** v, h, m (the lists: RadioPolska lower case, the CSV upper) in words; anything else as given */
function polarizationName(p: string, t: (k: string) => string) {
  const k = p.trim().toLowerCase()
  if (k === 'v') return t('pol_v')
  if (k === 'h') return t('pol_h')
  if (k === 'm' || k === 'vh' || k === 'hv') return t('pol_m')
  return p.toUpperCase()
}

function TiiPlot({ pairs }: { pairs: number[] }) {
  const ref = useRef<HTMLCanvasElement>(null)
  useEffect(() => {
    const c = ref.current
    if (!c) return
    const w = (c.width = c.clientWidth * devicePixelRatio)
    const h = (c.height = c.clientHeight * devicePixelRatio)
    const g = c.getContext('2d')!
    g.clearRect(0, 0, w, h)
    if (!pairs.length) return
    const max = Math.max(...pairs, 1e-9)
    const bw = w / pairs.length
    for (let i = 0; i < pairs.length; i++) {
      const v = pairs[i] / max
      const comb = i % 24
      g.fillStyle = `hsl(${(comb * 15) % 360} 70% 60%)`
      g.fillRect(i * bw, h - v * (h - 12), Math.max(1, bw - 0.5), v * (h - 12))
    }
    g.fillStyle = '#c9ccd1'
    g.font = `${10 * devicePixelRatio}px sans-serif`
    g.fillText('TII', 4 * devicePixelRatio, 12 * devicePixelRatio)
  }, [pairs])
  return <canvas ref={ref} style={{ width: '100%', height: '100%' }} />
}

function TiiNow() {
  const t = useT()
  const tii = useStore((s) => s.tii)
  // (the multiplex' SNR: each transmitter's signal is it plus its TII level)
  // (to half a dB: the map is not redrawn at every small change)
  const snr = useStore((s) => (s.signal && s.signal.synced ? Math.round(s.signal.snr * 2) / 2 : null))
  const pairs = useStore((s) => s.tiiPairs)
  // (the DTR-100 gives the codes its chip found, no carriers to plot)
  const dongle = useStore((s) => s.signal?.input === 'dongle')
  const ens = useStore((s) => s.ensemble)
  const hello = useStore((s) => s.hello)
  const mapDiv = useRef<HTMLDivElement>(null)
  const map = useRef<L.Map | null>(null)
  const layer = useRef<L.LayerGroup | null>(null)
  const unheard = useRef<L.LayerGroup | null>(null)
  const viewDiv = useRef<HTMLDivElement>(null)
  const tableDiv = useRef<HTMLDivElement>(null)
  const fitted = useRef<string>('')
  const [selected, setSelected] = useState<string | null>(null)
  const [seen, setSeen] = useState<Record<string, TiiCode>>({})
  const [sortKey, setSortKey] = useState<'level' | 'code' | 'distance'>('level')

  // remember codes detected since the view was opened (per ensemble)
  useEffect(() => {
    setSeen({})
    setSelected(null)
  }, [tii?.eid, tii?.frequency])
  useEffect(() => {
    if (!tii) return
    setSeen((prev) => {
      const n = { ...prev }
      for (const c of tii.codes) n[c.code] = c
      return n
    })
  }, [tii])

  const rows: Row[] = useMemo(() => {
    const detected = new Set((tii?.codes ?? []).map((c) => c.code))
    const out: Row[] = []
    for (const c of Object.values(seen)) {
      const now = tii?.codes.find((x) => x.code === c.code)
      out.push({
        code: c.code,
        level: now ? now.level : null,
        own: now && typeof now.snr === 'number' ? now.snr : null,
        distance: c.distance,
        azimuth: c.azimuth,
        location: c.tx?.location ?? '',
        url: safeUrl(c.tx?.url) ?? null,
        lat: c.tx?.lat ?? null,
        lon: c.tx?.lon ?? null,
        power: c.tx?.powerKw ?? null,
        altitude: c.tx?.altitude ?? null,
        height: c.tx?.height ?? null,
        polarization: c.tx?.polarization?.trim() || null,
        detected: detected.has(c.code),
      })
    }
    const sorted = out.sort((a, b) => {
      if (sortKey === 'code') return a.code.localeCompare(b.code, undefined, { numeric: true })
      if (sortKey === 'distance') return (a.distance ?? 1e9) - (b.distance ?? 1e9)
      if (a.detected !== b.detected) return a.detected ? -1 : 1
      return (b.level ?? -999) - (a.level ?? -999)
    })
    return sorted
  }, [seen, tii, sortKey])

  const rowSnr = (r: Row) => (r.own !== null ? r.own : txSnr(snr, r.level))

  // The signal no code explains: the multiplex' SNR less the transmitters heard
  // (power sum of their own SNR), shown when it is over half of it, i.e. a
  // transmitter sends no TII (or its code is too weak to be found).
  // (none before the first result after a retune: the codes are still being summed)
  const hidden = useMemo(() => {
    if (snr === null || snr < 8 || !tii?.eid) return null
    if (tii.codes.some((c) => typeof c.snr !== 'number')) return null
    const heard = tii.codes.reduce((a, c) => a + 10 ** ((c.snr as number) / 10), 0)
    const total = 10 ** (snr / 10)
    return heard > total / 2 ? null : 10 * Math.log10(total - heard)
  }, [snr, tii])

  // the panel's height for the map controls: on a phone the panel spans the
  // map's width and the zoom and layer buttons go below it
  useEffect(() => trackHeight(tableDiv.current, viewDiv.current, '--tii-table-h'), [])

  // the sources of the transmitters shown (the MagicDAB list): their attribution
  // in the map's corner, next to the map tiles'
  const txSources = useStore((st) => st.hello?.txdb.sources)
  // (a line of its own above the map tiles' one: the sources of the transmitters)
  const txAttr = useRef<L.Control | null>(null)
  useEffect(() => {
    const m = map.current
    if (!m) return
    const ids = new Set<string>()
    for (const c of tii?.codes ?? []) if (c.tx?.src) ids.add(c.tx.src)
    for (const k of tii?.known ?? []) if (k.src) ids.add(k.src)
    const link = (url: string, text: string) => (safeUrl(url) ? `<a href="${esc(safeUrl(url)!)}" target="_blank" rel="noreferrer">${esc(text)}</a>` : esc(text))
    const texts = [...ids]
      .map((id) => txSources?.find((x) => x.id === id))
      .filter((x) => !!x)
      .map((x) => `© ${link(x!.url, x!.name || x!.id)}${x!.licence ? `, ${link(x!.licenceUrl, x!.licence)}` : ''}`)
    const box = txAttr.current?.getContainer()
    if (!box) return
    box.innerHTML = texts.join(', ')
    // (empty: no line at all)
    box.classList.toggle('tii-attr-empty', !texts.length)
  }, [tii, txSources])

  // map setup
  useEffect(() => {
    if (!mapDiv.current || map.current) return
    const loc = hello?.location
    const m = L.map(mapDiv.current, { zoomControl: true, attributionControl: true }).setView(loc ? [loc.lat, loc.lon] : [50.0, 19.0], loc ? 8 : 6)
    const base = baseMaps(m, t)
    // the transmitters not heard now: hidden until the listener shows them
    const off = L.layerGroup()
    let hide = true
    try {
      hide = localStorage.getItem('magicdab-tii-unheard') !== 'show'
    } catch {
      // (no stored choice)
    }
    if (!hide) off.addTo(m)
    // (top left under the zoom: the right side holds the transmitters' panel)
    L.control.layers(base, { [t('tii_unheard')]: off }, { position: 'topleft' }).addTo(m)
    const keep = (v: string) => () => {
      try {
        localStorage.setItem('magicdab-tii-unheard', v)
      } catch {
        // (not kept)
      }
    }
    m.on('overlayadd', keep('show'))
    m.on('overlayremove', keep('hide'))
    layer.current = L.layerGroup().addTo(m)
    unheard.current = off
    map.current = m
    setTimeout(() => m.invalidateSize(), 50)
    // the boxes at the bottom stay above the attribution (two lines on a phone)
    // the transmitters' sources on a line above the tiles' attribution (bottom corners
    // stack the later control on top)
    // (a control of its own: a second L.control.attribution takes every layer's
    // attribution too, and the tiles' OpenStreetMap credit showed twice)
    const TxAttribution = L.Control.extend({
      onAdd: () => {
        const box = L.DomUtil.create('div', 'leaflet-control-attribution tii-attr-empty')
        L.DomEvent.disableClickPropagation(box)
        return box
      },
    })
    txAttr.current = new TxAttribution({ position: 'bottomright' }).addTo(m)
    const untrack = trackHeight(m.attributionControl.getContainer()?.parentElement ?? null, viewDiv.current, '--tii-attr-h')
    return () => {
      untrack?.()
      m.remove()
      map.current = null
      txAttr.current = null
    }
  }, [hello?.location])

  // markers
  useEffect(() => {
    const m = map.current
    const lg = layer.current
    const off = unheard.current
    if (!m || !lg || !off) return
    lg.clearLayers()
    off.clearLayers()
    const pts: L.LatLngExpression[] = []
    const loc = hello?.location
    if (loc) {
      L.circleMarker([loc.lat, loc.lon], { radius: 7, color: '#ffffff', fillColor: '#6d3fd8', fillOpacity: 1, weight: 3 }).addTo(lg)
      pts.push([loc.lat, loc.lon])
    }
    // known but not detected transmitters of this ensemble: white dots, a dark rim
    for (const k of tii?.known ?? []) {
      if (k.code && rows.some((r) => r.code === k.code)) continue
      L.circleMarker([k.lat, k.lon], { radius: 5, color: '#4a4f57', weight: 2, fillColor: '#ffffff', fillOpacity: 0.95 })
        .bindTooltip(esc(k.code ? `${k.code} ${k.location}` : `${k.location} (${t('tii_no_code')})`))
        .addTo(off)
    }
    // lines from the receiver to the transmitters heard, in the colour of their level
    if (loc) {
      for (const r of rows) {
        if (r.lat === null || r.lon === null || !r.detected) continue
        L.polyline(
          [
            [loc.lat, loc.lon],
            [r.lat, r.lon],
          ],
          { color: levelColor(rowSnr(r)), weight: selected === r.code ? 4 : 2, opacity: selected === r.code ? 0.95 : 0.7, interactive: false },
        ).addTo(lg)
      }
    }
    for (const r of rows) {
      if (r.lat === null || r.lon === null) continue
      // (its signal under the code)
      const est = r.detected ? rowSnr(r) : null
      const db = est !== null ? `<span class="db">${est.toFixed(1)} dB</span>` : r.detected && r.level !== null ? `<span class="db">${r.level.toFixed(1)} dB</span>` : ''
      const icon = L.divIcon({
        className: '',
        html: r.detected
          ? `<div class="tii-marker${selected === r.code ? ' sel' : ''}" style="background:${levelColor(est)}"><b>${esc(r.code)}</b>${db}</div>`
          : `<div class="tii-marker off${selected === r.code ? ' sel' : ''}"><b>${esc(r.code)}</b></div>`,
        iconSize: [0, 0],
      })
      L.marker([r.lat, r.lon], { icon })
        .on('click', () => setSelected(r.code))
        .addTo(r.detected ? lg : off)
      pts.push([r.lat, r.lon])
    }
    const key = (tii?.eid ?? '') + rows.filter((r) => r.lat !== null).length
    if (pts.length > 1 && fitted.current !== key) {
      fitted.current = key
      m.fitBounds(L.latLngBounds(pts), { padding: [60, 60], maxZoom: 10 })
    }
  }, [rows, selected, hello?.location, tii?.known, tii?.eid, snr])

  const sel = rows.find((r) => r.code === selected)
  // (no list of its own and none of the map's: the MagicDAB list answers codes as they are heard)
  const noDb = (hello?.txdb.count ?? 0) === 0 && !hello?.txdb.remote && !hello?.txdb.magicdab
  // panels over the map that can be put away (a small screen: the map itself)
  const [panels, setPanels] = useState<Record<string, boolean>>(() => {
    try {
      return JSON.parse(localStorage.getItem('magicdab.tiiPanels') ?? '{}')
    } catch {
      return {}
    }
  })
  useEffect(() => {
    localStorage.setItem('magicdab.tiiPanels', JSON.stringify(panels))
  }, [panels])
  const toggle = (k: 'table' | 'details' | 'plot') => setPanels((p) => ({ ...p, [k]: !p[k] }))
  const hideBtn = (k: 'table' | 'details' | 'plot', cls = '') => (
    <button className={'icon-btn tii-hide ' + cls} onClick={() => toggle(k)} title={t('panel_hide')} aria-label={t('panel_hide')}>
      <X size={14} />
    </button>
  )
  const shown = (k: 'table' | 'details' | 'plot') => !panels[k] && !(k === 'plot' && dongle)

  return (
    <>
      <div className="tii-view" ref={viewDiv}>
        <div className="tii-map" ref={mapDiv} />
        {(noDb || !hello?.location) && <div className="tii-msg">{noDb ? t('tii_no_db') : t('tii_no_location')}</div>}
        {(!shown('table') || !shown('details') || (!shown('plot') && !dongle)) && (
          <div className="tii-chips">
            {!shown('table') && (
              <button className="chip" onClick={() => toggle('table')} title={t('tii_show_table')}>
                <Eye size={13} /> {t('transmitters')}
              </button>
            )}
            {!shown('details') && (
              <button className="chip" onClick={() => toggle('details')} title={t('tii_show_details')}>
                <Eye size={13} /> {t('ensemble')}
              </button>
            )}
            {!shown('plot') && !dongle && (
              <button className="chip tii-chip-plot" onClick={() => toggle('plot')} title={t('tii_show_plot')}>
                <Eye size={13} /> {t('tii')}
              </button>
            )}
          </div>
        )}
        {/* (over the table's corner, not in it: the table scrolls sideways on a phone) */}
        {shown('table') && hideBtn('table', 'tii-hide-table')}
        <div className="tii-table" ref={tableDiv} hidden={!shown('table')}>
          <div className="table-wrap">
            <table className="table">
              <thead>
                <tr>
                  <th onClick={() => setSortKey('code')}>{t('code')}</th>
                  <th onClick={() => setSortKey('level')} title={t('tii_level_hint')}>{t('level')} ▾</th>
                  <th title={t('tii_snr_hint')}>SNR ≈</th>
                  <th onClick={() => setSortKey('distance')}>{t('distance')}</th>
                  <th>{t('azimuth')}</th>
                  <th>{t('location')}</th>
                </tr>
              </thead>
              <tbody>
                {rows.length === 0 && (
                  <tr>
                    <td colSpan={5} className="hint">
                      {t('tii_none')}
                    </td>
                  </tr>
                )}
                {rows.map((r) => (
                  <tr key={r.code} className={(selected === r.code ? 'sel ' : '') + (r.detected ? '' : 'dim')} onClick={() => setSelected(r.code)}>
                    <td>{r.code}</td>
                    <td>{r.level !== null ? `${r.level.toFixed(1)} dB` : ''}</td>
                    <td>
                      {rowSnr(r) !== null && (
                        <span className="tii-snr" style={{ color: levelColor(rowSnr(r)) }}>
                          {rowSnr(r)!.toFixed(1)} dB
                        </span>
                      )}
                    </td>
                    <td>{r.distance !== null ? `${r.distance.toFixed(1)} km` : ''}</td>
                    <td>{r.azimuth !== null ? `${r.azimuth.toFixed(0)}°` : ''}</td>
                    <td>
                      {r.url ? (
                        <a href={r.url} target="_blank" rel="noreferrer" onClick={(e) => e.stopPropagation()}>
                          {r.location}
                        </a>
                      ) : (
                        r.location
                      )}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </div>
        <div className="tii-details" hidden={!shown('details')}>
          {hideBtn('details')}
          <div>
            {t('ensemble')}: <b>{ens.label ?? '-'}</b>
          </div>
          <div>
            {t('channel')}: <b>{ens.channel ?? '-'}</b>
            {ens.frequency ? ` (${ens.frequency} kHz)` : ''}
          </div>
          <div>
            ECC: <b>{ens.eccHex ?? '-'}</b> | EID: <b>{ens.eidHex ?? '-'}</b> | TX: <b>{tii?.eid ? tii.codes.length : '-'}</b>
          </div>
          {hidden !== null && (
            <div className="tii-hidden" title={t('tii_hidden_hint')}>
              {t('tii_hidden')}: <b>≈{hidden.toFixed(1)} dB</b>
            </div>
          )}
          {sel && (
            <div style={{ borderTop: '1px solid var(--divider-soft)', marginTop: 6, paddingTop: 6 }}>
              <div>
                {sel.url ? (
                  <a href={sel.url} target="_blank" rel="noreferrer">
                    <b>{sel.location || sel.code}</b>
                  </a>
                ) : (
                  <b>{sel.location || sel.code}</b>
                )}
              </div>
              {sel.power !== null && (
                <div>
                  ERP: <b>{kw(sel.power)} kW</b>
                </div>
              )}
              {sel.polarization && (
                <div>
                  {t('polarization')}: <b>{polarizationName(sel.polarization, t)}</b>
                </div>
              )}
              {sel.altitude !== null && (
                <div>
                  Altitude: <b>{sel.altitude} m + {sel.height} m</b>
                </div>
              )}
              {sel.lat !== null && (
                <div>
                  GPS: <b>{sel.lat.toFixed(5)}° N, {sel.lon?.toFixed(5)}° E</b>
                </div>
              )}
              {sel.distance !== null && (
                <div>
                  {t('distance')}: <b>{sel.distance.toFixed(1)} km</b>, {t('azimuth')}: <b>{sel.azimuth?.toFixed(1)}°</b>
                </div>
              )}
            </div>
          )}
          {ens.frequency ? <div className="hint">{mhz(ens.frequency)} MHz</div> : null}
        </div>
        <div className="tii-plot" hidden={!shown('plot')}>
          {hideBtn('plot')}
          <TiiPlot pairs={pairs} />
        </div>
      </div>
    </>
  )
}

// The transmitters this receiver heard (the TII codes of the station list,
// kept 30 days by the server), by when it last heard them; lines from the
// receiver to them in the colour of how long ago: the last hour, the last day,
// before.
const WINDOWS: [number, string][] = [
  [6 * 3600, 'dur_6h'],
  [24 * 3600, 'dur_24h'],
  [3 * 86400, 'dur_3d'],
  [7 * 86400, 'dur_7d'],
  [30 * 86400, 'dur_30d'],
]
function ageColor(age: number) {
  if (age <= 3600) return cssColor('--sig-good', '#22b37a')
  if (age <= 86400) return cssColor('--sig-mid', '#f5a524')
  return '#7d8ba3'
}

interface HeardRow {
  key: string
  channel: string
  label: string
  code: string
  heard: number
  location: string
  url: string | null
  lat: number | null
  lon: number | null
  distance: number | null
  azimuth: number | null
}

function TiiHistory() {
  const t = useT()
  const hello = useStore((s) => s.hello)
  const heard = useStore((s) => s.heardTx)
  const list = useStore((s) => s.serviceList)
  const mapDiv = useRef<HTMLDivElement>(null)
  const map = useRef<L.Map | null>(null)
  const layer = useRef<L.LayerGroup | null>(null)
  const fitted = useRef('')
  const [selected, setSelected] = useState<string | null>(null)
  const [sortKey, setSortKey] = useState<'heard' | 'distance' | 'channel'>('heard')
  const [win, setWin] = useState<number>(() => {
    const v = Number(localStorage.getItem('magicdab.tiiHistoryWindow'))
    return WINDOWS.some(([w]) => w === v) ? v : 7 * 86400
  })
  useEffect(() => localStorage.setItem('magicdab.tiiHistoryWindow', String(win)), [win])
  // the list over the map can be put away (the map itself), back from a chip
  const [listOff, setListOff] = useState(() => localStorage.getItem('magicdab.tiiHistoryList') === 'off')
  useEffect(() => localStorage.setItem('magicdab.tiiHistoryList', listOff ? 'off' : 'on'), [listOff])
  // (the ages move on: a new look every half a minute)
  const [tick, setTick] = useState(0)
  useEffect(() => {
    const id = setInterval(() => setTick((n) => n + 1), 30000)
    return () => clearInterval(id)
  }, [])
  // asked again when the station list changes (a code heard or forgotten), a little after
  useEffect(() => {
    const id = setTimeout(() => send({ type: 'getHeardTx' }), heard ? 3000 : 0)
    return () => clearTimeout(id)
  }, [list])

  const now = Date.now() / 1000 + (heard?.offset ?? 0)
  const noDb = (hello?.txdb.count ?? 0) === 0 && !hello?.txdb.remote && !hello?.txdb.magicdab
  const rows: HeardRow[] = useMemo(() => {
    const out: HeardRow[] = (heard?.rows ?? [])
      .filter((r) => now - r.heard <= win)
      .map((r) => ({
        key: `${r.channel} ${r.eid} ${r.code}`,
        channel: r.channel,
        label: r.label,
        code: r.code,
        heard: r.heard,
        location: r.tx?.location ?? '',
        url: safeUrl(r.tx?.url) ?? null,
        lat: r.tx?.lat ?? null,
        lon: r.tx?.lon ?? null,
        distance: r.distance,
        azimuth: r.azimuth,
      }))
    return out.sort((a, b) => {
      if (sortKey === 'distance') return (a.distance ?? 1e9) - (b.distance ?? 1e9)
      if (sortKey === 'channel') return a.channel.localeCompare(b.channel, undefined, { numeric: true }) || a.code.localeCompare(b.code, undefined, { numeric: true })
      return b.heard - a.heard
    })
  }, [heard, win, sortKey, tick])

  // map setup
  useEffect(() => {
    if (!mapDiv.current || map.current) return
    const loc = hello?.location
    const m = L.map(mapDiv.current, { zoomControl: true, attributionControl: true }).setView(loc ? [loc.lat, loc.lon] : [50.0, 19.0], loc ? 7 : 5)
    L.control.layers(baseMaps(m, t), {}, { position: 'topleft' }).addTo(m)
    layer.current = L.layerGroup().addTo(m)
    map.current = m
    setTimeout(() => m.invalidateSize(), 50)
    return () => {
      m.remove()
      map.current = null
    }
  }, [hello?.location])

  // the sites (one marker for the codes of a site on several multiplexes), the lines to them
  useEffect(() => {
    const m = map.current
    const lg = layer.current
    if (!m || !lg) return
    lg.clearLayers()
    const loc = hello?.location
    const pts: L.LatLngExpression[] = []
    if (loc) pts.push([loc.lat, loc.lon])
    const sites = new Map<string, HeardRow[]>()
    for (const r of rows) {
      if (r.lat === null || r.lon === null) continue
      const k = `${r.lat.toFixed(4)} ${r.lon.toFixed(4)}`
      sites.set(k, [...(sites.get(k) ?? []), r])
    }
    const sel = rows.find((r) => r.key === selected)
    // (the oldest drawn first: the fresh ones on top)
    const ordered = [...sites.values()].sort((a, b) => Math.max(...a.map((r) => r.heard)) - Math.max(...b.map((r) => r.heard)))
    for (const site of ordered) {
      const { lat, lon } = site[0] as { lat: number; lon: number }
      const color = ageColor(now - Math.max(...site.map((r) => r.heard)))
      const on = !!sel && site.includes(sel)
      if (loc) {
        L.polyline(
          [
            [loc.lat, loc.lon],
            [lat, lon],
          ],
          { color, weight: on ? 4 : 2, opacity: on ? 0.95 : 0.7, interactive: false },
        ).addTo(lg)
      }
      const tip = [`<b>${esc(site[0].location)}</b>`, ...site.map((r) => `${esc(r.channel)} ${esc(r.label)} ${esc(r.code)}<br>${esc(t('tii_heard_ago').replace('{t}', ago(r.heard - (heard?.offset ?? 0))))}`)].join('<br>')
      L.circleMarker([lat, lon], { radius: on ? 8 : 6, color: '#ffffff', weight: 2, fillColor: color, fillOpacity: 1 })
        .bindTooltip(tip)
        .on('click', () => setSelected(site[0].key))
        .addTo(lg)
      pts.push([lat, lon])
    }
    if (loc) {
      L.circleMarker([loc.lat, loc.lon], { radius: 7, color: '#ffffff', fillColor: '#6d3fd8', fillOpacity: 1, weight: 3 }).addTo(lg)
    }
    const key = `${win} ${sites.size}`
    if (pts.length > 1 && fitted.current !== key) {
      fitted.current = key
      m.fitBounds(L.latLngBounds(pts), { padding: [60, 60], maxZoom: 9 })
    }
  }, [rows, selected, hello?.location])

  return (
    <div className="tii-view tii-history">
      <div className="tii-map" ref={mapDiv} />
      {(noDb || !hello?.location) && <div className="tii-msg">{noDb ? t('tii_no_db') : t('tii_no_location')}</div>}
      <div className="tii-chips" title={t('tii_history_hint')}>
        {WINDOWS.map(([w, k]) => (
          <button key={w} className={'chip' + (w === win ? ' on' : '')} onClick={() => setWin(w)}>
            {t(k)}
          </button>
        ))}
        {listOff && (
          <button className="chip" onClick={() => setListOff(false)} title={t('tii_show_table')}>
            <Eye size={13} /> {t('transmitters')} ({rows.length})
          </button>
        )}
      </div>
      <div className="tii-legend">
        <i style={{ background: ageColor(0) }} /> {t('dur_1h')} <i style={{ background: ageColor(7200) }} /> {t('dur_24h')} <i style={{ background: ageColor(2 * 86400) }} /> {t('tii_older')}
      </div>
      {!listOff && (
        <button className="icon-btn tii-hide tii-hide-table" onClick={() => setListOff(true)} title={t('panel_hide')} aria-label={t('panel_hide')}>
          <X size={14} />
        </button>
      )}
      <div className="tii-table" hidden={listOff}>
        <div className="table-wrap">
          <table className="table">
            <thead>
              <tr>
                <th onClick={() => setSortKey('channel')}>{t('ensemble')}</th>
                <th>{t('code')}</th>
                <th onClick={() => setSortKey('heard')}>{t('tii_heard')} ▾</th>
                <th>{t('location')}</th>
                <th onClick={() => setSortKey('distance')}>{t('distance')}</th>
                <th>{t('azimuth')}</th>
              </tr>
            </thead>
            <tbody>
              {rows.length === 0 && heard && (
                <tr>
                  <td colSpan={6} className="hint">
                    {t('tii_history_none')}
                  </td>
                </tr>
              )}
              {rows.map((r) => (
                <tr key={r.key} className={selected === r.key ? 'sel' : ''} onClick={() => setSelected(r.key)}>
                  <td>
                    {r.channel} {r.label}
                  </td>
                  <td>{r.code}</td>
                  <td>
                    <span style={{ color: ageColor(now - r.heard) }}>●</span> {t('tii_ago').replace('{t}', ago(r.heard - (heard?.offset ?? 0)))}
                  </td>
                  <td className="tii-loc" title={r.location}>
                    {r.url ? (
                      <a href={r.url} target="_blank" rel="noreferrer" onClick={(e) => e.stopPropagation()}>
                        {r.location}
                      </a>
                    ) : (
                      r.location || <span className="hint">{t('tii_not_listed')}</span>
                    )}
                  </td>
                  <td>{r.distance !== null ? `${r.distance.toFixed(0)} km` : ''}</td>
                  <td>{r.azimuth !== null ? `${r.azimuth.toFixed(0)}°` : ''}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </div>
    </div>
  )
}

/** TII: the transmitters of the multiplex now, and those this receiver heard. */
export default function TiiView() {
  const t = useT()
  const [tab, setTab] = useState<'now' | 'history'>(() => (localStorage.getItem('magicdab.tiiTab') === 'history' ? 'history' : 'now'))
  useEffect(() => localStorage.setItem('magicdab.tiiTab', tab), [tab])
  return (
    <>
      <ViewHeader />
      <div className="settings-tabs">
        <button className={'tab' + (tab === 'now' ? ' active' : '')} onClick={() => setTab('now')}>
          {t('tii_now')}
        </button>
        <button className={'tab' + (tab === 'history' ? ' active' : '')} onClick={() => setTab('history')}>
          {t('tii_history')}
        </button>
      </div>
      {tab === 'now' ? <TiiNow /> : <TiiHistory />}
    </>
  )
}
