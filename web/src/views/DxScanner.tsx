import { useEffect, useMemo, useRef, useState } from 'react'
import L from 'leaflet'
import { useStore, useChannelAllowed, fixedChannelOf, load, save } from '../store'
import { useT } from '../i18n'
import { send } from '../ws'
import { channelOrder, dayClockTime, downloadText, isVirtual, kw, mhz, utcMark } from '../util'
import { Flag, esc, useDismiss } from '../components/common'
import type { DxResult } from '../types'

function levelColor(level: number | null) {
  if (level === null) return '#9e9e9e'
  if (level >= -6) return '#22b3a6'
  if (level >= -15) return '#f5a524'
  return '#ef5d8a'
}

type SortKey = 'time' | 'channel' | 'frequency' | 'ueid' | 'label' | 'services' | 'snr' | 'tii' | 'level' | 'location' | 'power' | 'distance' | 'azimuth'

/** What a column sorts by: a number or a text, null (not known) always last. */
function sortValue(r: DxResult, k: SortKey): number | string | null {
  switch (k) {
    case 'time':
      return r.time
    case 'channel':
      return channelOrder(r.channel)
    case 'frequency':
      return r.frequency || null
    case 'ueid':
      return r.ueid
    case 'label':
      return r.label.trim()
    case 'services':
      return r.services
    case 'snr':
      return r.snr
    case 'tii':
      return r.main !== null ? r.main * 100 + (r.sub ?? 0) : null
    case 'level':
      return r.level
    case 'location':
      return r.location?.trim() || null
    case 'power':
      return r.power
    case 'distance':
      return r.distance
    case 'azimuth':
      return r.azimuth
  }
}

/** Columns whose first click sorts from the most (the newest, the strongest, the farthest). */
const MOST_FIRST: SortKey[] = ['time', 'services', 'snr', 'level', 'power', 'distance']

export default function DxScanner() {
  const t = useT()
  const hello = useStore((s) => s.hello)
  const results = useStore((s) => s.dxResults)
  const scan = useStore((s) => s.state?.scan)
  const fixed = useStore(fixedChannelOf)
  // (listeners: the channels they may tune to)
  const allowed = useChannelAllowed()
  // (nothing from afar on a stream's channel: only without a tuner, where all are streams)
  const noTuner = useStore((s) => !!s.state?.noTuner)
  const all = (hello?.channels ?? []).map((c) => c.name).filter((n) => (noTuner || !isVirtual(n)) && allowed(n))
  // (the choices of the last scan, in this browser; channels: null for all of them)
  const [mode, setModeState] = useState(() => load('dxScanMode', 'normal'))
  const [cycles, setCyclesState] = useState(() => load('dxScanCycles', 1))
  const [picked, setPicked] = useState<string[] | null>(() => load<string[] | null>('dxScanChannels', null))
  // (none of the saved ones allowed any more: all of them again)
  const kept = (picked ?? []).filter((c) => all.includes(c))
  const channels = picked === null || (picked.length && !kept.length) ? all : kept
  const setMode = (v: string) => {
    setModeState(v)
    save('dxScanMode', v)
  }
  const setCycles = (v: number) => {
    setCyclesState(v)
    save('dxScanCycles', v)
  }
  const setChannels = (v: string[]) => {
    const next = all.length && all.every((c) => v.includes(c)) ? null : v
    setPicked(next)
    save('dxScanChannels', next)
  }
  const [sel, setSel] = useState<number | null>(null)
  // (the order of the table, in this browser)
  const [sort, setSortState] = useState(() => load<{ key: SortKey; desc: boolean }>('dxSort', { key: 'time', desc: true }))
  const sortBy = (key: SortKey) => {
    const next = { key, desc: sort.key === key ? !sort.desc : MOST_FIRST.includes(key) }
    setSortState(next)
    save('dxSort', next)
  }
  // the transmitters and multiplexes left out (data/dx-hidden.json on the server)
  const hidden = useStore((s) => s.dxHidden)
  const [showHidden, setShowHidden] = useState(false)
  const hiddenTx = (r: DxResult) => r.main !== null && hidden.transmitters.some((x) => x.ueid === r.ueid && x.main === r.main && x.sub === r.sub)
  const hiddenMux = (r: DxResult) => hidden.multiplexes.some((x) => x.ueid === r.ueid)
  const isHidden = (r: DxResult) => hiddenMux(r) || hiddenTx(r)
  const unhidden = useMemo(() => results.filter((r) => !isHidden(r)), [results, hidden])
  const hiddenCount = results.length - unhidden.length
  const hiddenEntries = hidden.transmitters.length + hidden.multiplexes.length
  // right click (a long press on a phone) on a result: hide it, or show it again
  const [menu, setMenu] = useState<{ x: number; y: number; i: number } | null>(null)
  const menuBox = useRef<HTMLDivElement>(null)
  useDismiss([menuBox], !!menu, () => setMenu(null))
  const hide = (r: DxResult, tx: boolean) => {
    send({ type: 'dxHide', action: 'hide', ueid: r.ueid, label: r.label.trim(), ...(tx ? { main: r.main, sub: r.sub, location: r.location } : {}) })
    setMenu(null)
  }
  const unhide = (r: DxResult) => {
    if (hiddenTx(r)) send({ type: 'dxHide', action: 'show', ueid: r.ueid, main: r.main, sub: r.sub })
    if (hiddenMux(r)) send({ type: 'dxHide', action: 'show', ueid: r.ueid })
    setMenu(null)
  }
  const mapDiv = useRef<HTMLDivElement>(null)
  const map = useRef<L.Map | null>(null)
  const layer = useRef<L.LayerGroup | null>(null)
  // (the transmitters already on the map: a new one outside the view moves it)
  const shownKeys = useRef<Set<string>>(new Set())
  // (the results by their place in the list: the map and the table point at them so)
  const rows = useMemo(() => {
    const items = results.map((r, i) => ({ r, i, hidden: isHidden(r) })).filter((x) => showHidden || !x.hidden)
    const dir = sort.desc ? -1 : 1
    return items.sort((a, b) => {
      const va = sortValue(a.r, sort.key)
      const vb = sortValue(b.r, sort.key)
      if (va === null || vb === null) return va === vb ? b.i - a.i : va === null ? 1 : -1
      const c = typeof va === 'string' || typeof vb === 'string' ? String(va).localeCompare(String(vb), undefined, { numeric: true, sensitivity: 'base' }) : va - vb
      return c * dir || b.i - a.i
    })
  }, [results, hidden, showHidden, sort])

  useEffect(() => {
    if (!mapDiv.current || map.current) return
    const loc = hello?.location
    const m = L.map(mapDiv.current).setView(loc ? [loc.lat, loc.lon] : [50, 19], loc ? 7 : 6)
    L.tileLayer('https://tile.openstreetmap.org/{z}/{x}/{y}.png', {
      maxZoom: 18,
      // OSM blocks tiles sent without a Referer; set on each tile so that a proxy's
      // Referrer-Policy (e.g. same-origin from nginx) cannot strip it
      referrerPolicy: 'strict-origin-when-cross-origin',
      attribution: '© <a href="https://www.openstreetmap.org/copyright">OpenStreetMap</a> contributors',
    }).addTo(m)
    layer.current = L.layerGroup().addTo(m)
    map.current = m
    setTimeout(() => m.invalidateSize(), 50)
    return () => {
      m.remove()
      map.current = null
    }
  }, [hello?.location])

  useEffect(() => {
    const lg = layer.current
    if (!lg) return
    lg.clearLayers()
    const loc = hello?.location
    if (loc) L.circleMarker([loc.lat, loc.lon], { radius: 7, color: '#fff', fillColor: '#6d3fd8', fillOpacity: 1, weight: 3 }).addTo(lg)
    if (!results.length) shownKeys.current.clear()
    const pts: L.LatLngExpression[] = loc ? [[loc.lat, loc.lon]] : []
    let outside = false
    const seen = new Set<string>()
    rows.forEach(({ r, i, hidden: off }) => {
      if (r.lat === null || r.lon === null) return
      const key = `${r.ueid}-${r.main}-${r.sub}`
      if (seen.has(key)) return
      seen.add(key)
      pts.push([r.lat, r.lon])
      if (!shownKeys.current.has(key)) {
        shownKeys.current.add(key)
        if (map.current && !map.current.getBounds().contains([r.lat, r.lon])) outside = true
      }
      L.circleMarker([r.lat, r.lon], { radius: sel === i ? 9 : 6, color: '#fff', weight: 1.5, fillColor: off ? '#9e9e9e' : levelColor(r.level), fillOpacity: off ? 0.5 : 0.9 })
        .bindTooltip(esc(`${r.channel} ${r.label} ${r.main}-${r.sub} ${r.location ?? ''}`))
        .on('click', () => setSel(i))
        .addTo(lg)
    })
    // (a transmitter heard outside the view, e.g. far away or without the
    // receiver location, where the map starts over Poland: all of them shown)
    if (outside && map.current && pts.length) map.current.fitBounds(L.latLngBounds(pts), { padding: [24, 24], maxZoom: 9 })
  }, [rows, sel, hello?.location])

  // (the exports: what is not hidden)
  const csv = () =>
    [
      'Time;Channel;Frequency;UEID;Label;Services;SNR;Main;Sub;Level;Location;Power;Distance;Azimuth;Latitude;Longitude',
      ...unhidden.map((r) =>
        [new Date(r.time * 1000).toISOString(), r.channel, r.frequency || '', r.ueid, r.label, r.services, r.snr, r.main ?? '', r.sub ?? '', r.level ?? '', r.location ?? '', r.power ?? '', r.distance ?? '', r.azimuth ?? '', r.lat ?? '', r.lon ?? ''].join(';'),
      ),
    ].join('\n')

  // (the layout other DX tools read: one entry per reception with its TII codes,
  // the transmitters' coordinates, 0 where unknown; times in UTC)
  const json = () => {
    const utc = (t: number) => new Date(t * 1000).toISOString().slice(0, 19).replace('T', ' ')
    const tx: Record<string, unknown>[] = []
    let last = ''
    for (const r of [...unhidden].sort((a, b) => a.time - b.time)) {
      const key = `${r.time}/${r.channel}/${r.ueid}`
      if (key !== last) {
        last = key
        tx.push({ timestamp: utc(r.time), frequency: r.frequency || null, ueid: r.ueid, label: r.label, snr: r.snr, numServices: r.services, channel: r.channel, tii: [] })
      }
      if (r.main === null || r.sub === null) continue
      ;(tx[tx.length - 1].tii as unknown[]).push({
        main: r.main, sub: r.sub, level: r.level, location: r.location ?? '', power: r.power ?? 0,
        txLat: r.lat ?? 0, txLon: r.lon ?? 0, txAlt: r.altitude ?? 0, txAntHeight: r.height ?? 0,
        distance: r.distance, azimuth: r.azimuth,
      })
    }
    const loc = hello?.location
    return JSON.stringify(
      {
        jsonVersion: 1,
        application: { name: 'MagicDAB', version: hello?.version ?? '' },
        created: utc(Date.now() / 1000),
        scanStartTime: unhidden.length ? utc(Math.min(...unhidden.map((r) => r.time))) : utc(Date.now() / 1000),
        utc: true,
        data: { rx: { lat: loc?.lat ?? null, lon: loc?.lon ?? null, alt: 0 }, tx },
      },
      null,
      2,
    )
  }

  const running = scan?.dx
  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 10, minHeight: 0 }}>
      <p className="hint" style={{ margin: 0 }}>{t('dx_info')}</p>
      <div className="form" style={{ maxWidth: 'none' }}>
        <label>{t('mode')}</label>
        <div className="row">
          <select value={mode} onChange={(e) => setMode(e.target.value)} disabled={!!running}>
            <option value="fast">{t('mode_fast')}</option>
            <option value="normal">{t('mode_normal')}</option>
            <option value="precise">{t('mode_precise')}</option>
          </select>
          <label style={{ marginLeft: 12 }}>{t('cycles')}</label>
          <input type="number" min={0} value={cycles} style={{ width: 70 }} onChange={(e) => setCycles(parseInt(e.target.value) || 0)} disabled={!!running} />
          {running ? (
            <button className="btn danger" onClick={() => send({ type: 'dxScan', action: 'stop' })}>
              {t('stop')}
            </button>
          ) : (
            <button className="btn primary" disabled={!channels.length || !!fixed} title={fixed ? t('channel_fixed') : undefined} onClick={() => send({ type: 'dxScan', action: 'start', mode, cycles, channels })}>
              {t('start')}
            </button>
          )}
          {running && (
            <span>
              {t('cycle')} {running.cycle}
              {running.cycles ? `/${running.cycles}` : ''}, {scan?.channel} ({(scan?.index ?? 0) + 1}/{scan?.total})
            </span>
          )}
        </div>
        <label>{t('select_channels')}</label>
        <div className="row" style={{ gap: 4 }}>
          <button className="btn" onClick={() => setChannels(all)}>
            {t('all')}
          </button>
          <button className="btn" onClick={() => setChannels([])}>
            {t('none')}
          </button>
          {all.map((c) => (
            <button
              key={c}
              className={'chan-chip' + (channels.includes(c) ? ' on' : '')}
              onClick={() => setChannels(channels.includes(c) ? channels.filter((x) => x !== c) : [...channels, c])}
            >
              {c}
            </button>
          ))}
        </div>
      </div>
      <div className="dx-map" ref={mapDiv} />
      <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
        <b>
          {t('results')} ({unhidden.length})
        </b>
        {hiddenCount > 0 && (
          <label className="dx-show-hidden">
            <input type="checkbox" checked={showHidden} onChange={(e) => setShowHidden(e.target.checked)} /> {t('dx_show_hidden')} ({hiddenCount})
          </label>
        )}
        <span style={{ flex: 1 }} />
        <button className="btn" disabled={!unhidden.length} onClick={() => downloadText('magicdab-dx.csv', csv())}>
          {t('export_csv')}
        </button>
        <button className="btn" disabled={!unhidden.length} onClick={() => downloadText('magicdab-dx.json', json(), 'application/json')}>
          {t('export_json')}
        </button>
        <button className="btn" disabled={!results.length} onClick={() => send({ type: 'dxScan', action: 'clear' })}>
          {t('clear')}
        </button>
      </div>
      <div style={{ overflow: 'auto', maxHeight: 420 }}>
        <div className="table-wrap">
          <table className="table">
            <thead>
              <tr>
                {(
                  [
                    ['time', t('time') + utcMark()],
                    ['channel', t('channel')],
                    ['frequency', t('frequency')],
                    ['ueid', 'UEID'],
                    ['label', t('ensemble')],
                    ['services', t('services')],
                    ['snr', 'SNR'],
                    ['tii', 'TII'],
                    ['level', t('level')],
                    ['location', t('location')],
                    ['power', t('power')],
                    ['distance', t('distance')],
                    ['azimuth', t('azimuth')],
                  ] as [SortKey, string][]
                ).map(([k, name]) => (
                  <th key={k} className="sortable" aria-sort={sort.key === k ? (sort.desc ? 'descending' : 'ascending') : undefined} onClick={() => sortBy(k)}>
                    {name}
                    <span className="sort-mark">{sort.key === k ? (sort.desc ? '▾' : '▴') : ''}</span>
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {rows.map(({ r, i, hidden: off }) => {
                return (
                  <tr
                    key={i}
                    className={(sel === i ? 'sel' : '') + (off ? ' dx-off' : '')}
                    onClick={() => setSel(i)}
                    onContextMenu={(e) => {
                      e.preventDefault()
                      setSel(i)
                      setMenu({ x: e.clientX, y: e.clientY, i })
                    }}
                  >
                    {/* (with the day: a scan may run over midnight and for days) */}
                    <td style={{ whiteSpace: 'nowrap' }}>{dayClockTime(r.time)}</td>
                    <td>{r.channel}</td>
                    <td>{mhz(r.frequency)}</td>
                    <td>
                      <Flag code={r.country} size={12} /> {r.ueid}
                    </td>
                    <td>{r.label}</td>
                    <td>{r.services}</td>
                    <td>{r.snr.toFixed(1)} dB</td>
                    <td>{r.main !== null ? `${r.main}-${r.sub}` : ''}</td>
                    <td>{r.level !== null ? `${r.level.toFixed(1)} dB` : ''}</td>
                    <td>{r.location ?? ''}</td>
                    <td>{r.power !== null ? `${kw(r.power)} kW` : ''}</td>
                    <td>{r.distance !== null ? `${r.distance.toFixed(1)} km` : ''}</td>
                    <td>{r.azimuth !== null ? `${r.azimuth.toFixed(0)}°` : ''}</td>
                  </tr>
                )
              })}
            </tbody>
          </table>
        </div>
      </div>
      {hiddenEntries > 0 && (
        <details className="dx-hidden">
          <summary>
            {t('dx_hidden')} ({hiddenEntries})
          </summary>
          <p className="hint">{t('dx_hidden_help')}</p>
          {hidden.multiplexes.map((m) => (
            <div key={'m' + m.ueid} className="dx-hidden-row">
              <span>
                <b>{m.label || m.ueid}</b> <span className="hint">{m.ueid}, {t('dx_whole_mux')}</span>
              </span>
              <button className="btn" onClick={() => send({ type: 'dxHide', action: 'show', ueid: m.ueid })}>
                {t('dx_unhide')}
              </button>
            </div>
          ))}
          {hidden.transmitters.map((x) => (
            <div key={`t${x.ueid}-${x.main}-${x.sub}`} className="dx-hidden-row">
              <span>
                <b>{x.label || x.ueid}</b> TII {x.main}-{x.sub}
                {x.location ? `, ${x.location}` : ''} <span className="hint">{x.ueid}</span>
              </span>
              <button className="btn" onClick={() => send({ type: 'dxHide', action: 'show', ueid: x.ueid, main: x.main, sub: x.sub })}>
                {t('dx_unhide')}
              </button>
            </div>
          ))}
        </details>
      )}
      {menu &&
        results[menu.i] &&
        (() => {
          const r = results[menu.i]
          const off = isHidden(r)
          return (
            <div ref={menuBox} className="dropdown-menu dx-menu" style={{ left: Math.max(8, Math.min(menu.x, window.innerWidth - 300)), top: Math.max(8, Math.min(menu.y, window.innerHeight - 110)) }}>
              <div className="dropdown-title">
                {r.label.trim()}
                {r.main !== null ? `, TII ${r.main}-${r.sub}` : ''}
              </div>
              {off ? (
                <button onClick={() => unhide(r)}>{t('dx_unhide')}</button>
              ) : (
                <>
                  {r.main !== null && (
                    <button onClick={() => hide(r, true)}>
                      {t('dx_hide_tx')}
                      {r.location ? <span className="hint">{r.location}</span> : null}
                    </button>
                  )}
                  <button onClick={() => hide(r, false)}>{t('dx_hide_mux')}</button>
                </>
              )}
            </div>
          )
        })()}
    </div>
  )
}
