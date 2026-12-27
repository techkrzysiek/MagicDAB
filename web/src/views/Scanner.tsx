import { Fragment, useEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import L from 'leaflet'
import { ChevronDown, ChevronRight, Download, Play, Square, Trash2 } from 'lucide-react'
import { useStore, useChannelAllowed, fixedChannelOf, load, save } from '../store'
import { useT } from '../i18n'
import { send, setSubscriptions } from '../ws'
import { selectService, startScan, stopScan, tune } from '../actions'
import { ageColor, baseMaps } from '../maps'
import { ago, channelOrder, dayClockTime, downloadText, hex, isVirtual, kw } from '../util'
import { Flag, esc, scrollIntoList, useDismiss, useMedia } from '../components/common'
import { ScanStatus, useMayStopScan } from '../components/ScanStatus'
import { TuneLockButton } from '../components/TuneDialog'
import type { DxResult, EnsembleEntry } from '../types'

/** The site of a transmitter without the mast: "Town/Hill" is "Town". */
const place = (r: DxResult) => (r.location ?? '').split('/')[0].trim()
const code = (r: DxResult) => (r.main !== null ? `${r.main}-${r.sub}` : '')
/** Day and time to the minute: the list goes back for weeks. */
const when = (t: number) => dayClockTime(t).slice(0, 11)
const muxOf = (r: { channel: string; eid: number }) => `${r.channel} ${r.eid}`

/** Sorted by a column: a number or a text, what is not known always last. */
function sorted<T>(rows: T[], value: (r: T) => number | string | null, desc: boolean): T[] {
  const dir = desc ? -1 : 1
  return [...rows].sort((a, b) => {
    const [va, vb] = [value(a), value(b)]
    if (va === null || vb === null) return va === vb ? 0 : va === null ? 1 : -1
    const c = typeof va === 'string' || typeof vb === 'string' ? String(va).localeCompare(String(vb), undefined, { numeric: true, sensitivity: 'base' }) : va - vb
    return c * dir
  })
}

/** The order of a table, in this browser. */
function useSort<K extends string>(name: string, first: K, desc: boolean, mostFirst: K[]) {
  const [sort, setSort] = useState(() => load<{ key: K; desc: boolean }>(name, { key: first, desc }))
  const by = (key: K) => {
    const next = { key, desc: sort.key === key ? !sort.desc : mostFirst.includes(key) }
    setSort(next)
    save(name, next)
  }
  const head = (key: K, text: string) => (
    <th key={key} className="sortable" aria-sort={sort.key === key ? (sort.desc ? 'descending' : 'ascending') : undefined} onClick={() => by(key)}>
      {text}
      <span className="sort-mark">{sort.key === key ? (sort.desc ? '▾' : '▴') : ''}</span>
    </th>
  )
  return { sort, head }
}

/** What to scan and how; while a scan runs, how far it is. */
function Controls() {
  const t = useT()
  const hello = useStore((s) => s.hello)
  const scan = useStore((s) => s.state?.scan)
  const fixed = useStore(fixedChannelOf)
  const mayStop = useMayStopScan(scan)
  // (the admin and listeners with the tuning password: a scan that goes on and
  // on takes the tuner, server radio/incoming.rs)
  const mayChoose = useStore((s) => s.admin || s.tuner)
  const allowed = useChannelAllowed()
  // (nothing on the air on a stream's channel: only without a tuner, where all are streams)
  const noTuner = useStore((s) => !!s.state?.noTuner)
  const all = (hello?.channels ?? []).map((c) => c.name).filter((n) => (noTuner || !isVirtual(n)) && allowed(n))
  // (the choices of the last scan, in this browser; channels: null for all of
  // them, order: null for the one that suits the scan)
  const [mode, setMode] = useState(() => load('dxScanMode', 'normal'))
  const [loop, setLoop] = useState(() => load('scanLoop', load<number>('dxScanCycles', 1) === 0))
  const [order, setOrder] = useState<string | null>(() => load<string | null>('scanOrder', null))
  const [picked, setPicked] = useState<string[] | null>(() => load<string[] | null>('dxScanChannels', null))
  const [open, setOpen] = useState(false)
  // (none of the saved ones allowed any more: all of them again)
  const kept = (picked ?? []).filter((c) => all.includes(c))
  const channels = picked === null || (picked.length && !kept.length) ? null : kept
  const keep = <T,>(set: (v: T) => void, key: string) => (v: T) => {
    set(v)
    save(key, v)
  }
  const pick = (v: string[]) => keep(setPicked, 'dxScanChannels')(all.every((c) => v.includes(c)) ? null : v)
  const inOrder = order ?? (loop ? 'random' : 'band')
  const start = () => startScan(mayChoose ? { mode, order: inOrder, passes: loop ? 0 : 1, ...(channels ? { channels } : {}) } : undefined)

  if (scan)
    return (
      <div className="scan-card">
        <div className="scan-row">
          {mayStop && (
            <button className="btn danger" onClick={stopScan}>
              <Square /> {t('stop_scan')}
            </button>
          )}
          <div className="scan-prog">
            <ScanStatus scan={scan} />
            <div className="progress">
              <div style={{ width: `${((scan.index + 1) / scan.total) * 100}%` }} />
            </div>
          </div>
        </div>
      </div>
    )
  return (
    <div className="scan-card">
      <div className="scan-row">
        <button className="btn primary" onClick={start} disabled={!!fixed || channels?.length === 0} title={fixed ? t('channel_fixed') : undefined}>
          <Play /> {t('start_scan')}
        </button>
        {mayChoose && (
          <>
            <div className="seg small">
              <button className={loop ? '' : 'on'} onClick={() => keep(setLoop, 'scanLoop')(false)}>
                {t('scan_once')}
              </button>
              <button className={loop ? 'on' : ''} onClick={() => keep(setLoop, 'scanLoop')(true)}>
                {t('scan_loop')}
              </button>
            </div>
            <select value={mode} onChange={(e) => keep(setMode, 'dxScanMode')(e.target.value)} title={t('scan_speed')} aria-label={t('scan_speed')}>
              <option value="fast">{t('mode_fast')}</option>
              <option value="normal">{t('mode_normal')}</option>
              <option value="precise">{t('mode_precise')}</option>
            </select>
            <select
              value={inOrder}
              onChange={(e) => keep(setOrder, 'scanOrder')(e.target.value)}
              title={inOrder === 'random' && loop ? t('scan_order_random_hint') : t('scan_order')}
              aria-label={t('scan_order')}
            >
              <option value="band">{t('scan_order_band')}</option>
              <option value="random">{t('scan_order_random')}</option>
            </select>
            <button className="btn" onClick={() => setOpen(!open)} aria-expanded={open}>
              {t('select_channels')}: {channels ? `${channels.length}/${all.length}` : t('all').toLowerCase()} <ChevronDown />
            </button>
          </>
        )}
        {!fixed && <TuneLockButton />}
      </div>
      {open && mayChoose && (
        <div className="scan-chips">
          <button className="btn" onClick={() => pick(all)}>
            {t('all')}
          </button>
          <button className="btn" onClick={() => pick([])}>
            {t('none')}
          </button>
          {all.map((c) => {
            const on = !channels || channels.includes(c)
            return (
              <button key={c} className={'chan-chip' + (on ? ' on' : '')} aria-pressed={on} onClick={() => pick(on ? (channels ?? all).filter((x) => x !== c) : [...(channels ?? []), c])}>
                {c}
              </button>
            )
          })}
        </div>
      )}
      <div className="hint">{t('idle_info')}</div>
    </div>
  )
}

/** The transmitters heard: a line to each in the colour of how long ago.
 *  `focus`: those of one multiplex stand out. */
function TxMap({ rows, sel, onSel, focus }: { rows: DxResult[]; sel: number | null; onSel: (id: number) => void; focus: string | null }) {
  const t = useT()
  const loc = useStore((s) => s.hello?.location)
  const div = useRef<HTMLDivElement>(null)
  const map = useRef<L.Map | null>(null)
  const layer = useRef<L.LayerGroup | null>(null)
  // (the sites shown before: a new one outside the view moves it)
  const shown = useRef<Set<string>>(new Set())
  useEffect(() => {
    if (!div.current || map.current) return
    const m = L.map(div.current).setView(loc ? [loc.lat, loc.lon] : [50, 19], loc ? 7 : 5)
    L.control.layers(baseMaps(m, t), {}, { position: 'topleft' }).addTo(m)
    layer.current = L.layerGroup().addTo(m)
    map.current = m
    const size = new ResizeObserver(() => m.invalidateSize())
    size.observe(div.current)
    return () => {
      size.disconnect()
      m.remove()
      map.current = null
      shown.current.clear()
    }
  }, [loc])
  useEffect(() => {
    const [m, lg] = [map.current, layer.current]
    if (!m || !lg) return
    lg.clearLayers()
    const now = Date.now() / 1000
    const home: L.LatLngTuple | null = loc ? [loc.lat, loc.lon] : null
    const pts: L.LatLngExpression[] = home ? [home] : []
    let moved = false
    // (the oldest drawn first: the fresh ones on top)
    for (const r of [...rows].sort((a, b) => a.time - b.time)) {
      if (r.lat === null || r.lon === null) continue
      const at: L.LatLngTuple = [r.lat, r.lon]
      const dim = !!focus && muxOf(r) !== focus
      const on = sel === r.id || (!!focus && !dim)
      const color = ageColor(now - r.time)
      if (home) L.polyline([home, at], { color, weight: on ? 3.5 : 2, opacity: dim ? 0.15 : on ? 0.95 : 0.7, interactive: false }).addTo(lg)
      L.circleMarker(at, { radius: on ? 8 : 6, color: '#ffffff', weight: 2, fillColor: color, opacity: dim ? 0.35 : 1, fillOpacity: dim ? 0.25 : 1 })
        .bindTooltip(`<b>${esc(r.location ?? '')}</b><br>${esc(r.channel)} ${esc(r.label)} ${esc(code(r))}<br>${esc(t('tii_heard_ago').replace('{t}', ago(r.time)))}`)
        .on('click', () => onSel(r.id))
        .addTo(lg)
      pts.push(at)
      const key = at.join(' ')
      if (!shown.current.has(key)) {
        shown.current.add(key)
        moved ||= shown.current.size === 1 || !m.getBounds().contains(at)
      }
    }
    if (home) L.circleMarker(home, { radius: 7, color: '#ffffff', fillColor: '#6d3fd8', fillOpacity: 1, weight: 3 }).addTo(lg)
    if (moved) m.fitBounds(L.latLngBounds(pts), { padding: [24, 24], maxZoom: 9 })
  }, [rows, sel, focus, loc])
  return (
    <div className="scan-map">
      <div className="dx-map" ref={div} />
      <div className="tii-legend">
        <i style={{ background: ageColor(0) }} /> {t('dur_1h')} <i style={{ background: ageColor(7200) }} /> {t('dur_24h')} <i style={{ background: ageColor(2 * 86400) }} /> {t('tii_older')}
      </div>
    </div>
  )
}

const Dot = ({ time }: { time: number }) => <span style={{ color: ageColor(Date.now() / 1000 - time) }}>●</span>
/** Two lines in a cell of the narrow tables. */
const Two = ({ top, below }: { top: ReactNode; below: ReactNode }) => (
  <td className="scan-two">
    <b>{top}</b>
    <span className="hint">{below}</span>
  </td>
)
const km = (r?: DxResult) => (r?.distance != null ? `${r.distance.toFixed(0)} km` : '')
const db = (v: number) => `${v.toFixed(1)} dB`

type MuxKey = 'channel' | 'label' | 'services' | 'snr' | 'far' | 'seen'

/** The station list by multiplex; a row opens to the transmitters heard. */
function MuxTable({ rows, focus, onFocus, sel, onSel, narrow }: { rows: DxResult[]; focus: string | null; onFocus: (k: string | null) => void; sel: number | null; onSel: (id: number) => void; narrow: boolean }) {
  const t = useT()
  const admin = useStore((s) => s.admin)
  const list = useStore((s) => s.serviceList)
  const current = useStore((s) => s.ensemble)
  const { sort, head } = useSort<MuxKey>('scanMuxSort', 'channel', false, ['services', 'snr', 'far', 'seen'])
  // (the farthest first)
  const by = useMemo(() => {
    const m = new Map<string, DxResult[]>()
    for (const r of rows) if (r.main !== null) m.set(muxOf(r), [...(m.get(muxOf(r)) ?? []), r])
    for (const v of m.values()) v.sort((a, b) => (b.distance ?? -1) - (a.distance ?? -1))
    return m
  }, [rows])
  const shown = useMemo(() => {
    const value = (e: EnsembleEntry): number | string | null => {
      switch (sort.key) {
        case 'channel':
          return channelOrder(e.channel)
        case 'label':
          return e.label.trim()
        case 'services':
          return e.services.length
        case 'snr':
          return e.snr || null
        case 'far':
          return by.get(muxOf(e))?.[0]?.distance ?? null
        case 'seen':
          return e.lastSeen
      }
    }
    return sorted(list, value, sort.desc)
  }, [list, by, sort])
  const listen = (e: EnsembleEntry) => (e.services[0] ? selectService(e.services[0].sid, 0, e.channel) : tune(e.channel))
  const buttons = (e: EnsembleEntry) => (
    <td className="scan-btns" onClick={(ev) => ev.stopPropagation()}>
      <button className="icon-btn" title={t('nav_service')} aria-label={`${t('nav_service')}: ${e.label.trim()}`} onClick={() => listen(e)}>
        <Play />
      </button>
      {admin && (
        <button className="icon-btn" title={t('remove')} aria-label={`${t('remove')}: ${e.label.trim()}`} onClick={() => send({ type: 'serviceList', action: 'remove', channel: e.channel, eid: e.eid })}>
          <Trash2 />
        </button>
      )}
    </td>
  )
  /** The farthest one, how many more; codes heard while listening, before a scan heard them; or none. */
  const far = (e: EnsembleEntry, tx: DxResult[]) => {
    const f = tx.find((r) => r.distance !== null)
    const more = tx.length > 1 && <span className="hint"> +{tx.length - 1}</span>
    if (narrow) return f ? <Two top={km(f)} below={<>{place(f)}{more}</>} /> : <td className="hint">{tx.map(code).join(', ') || e.tii.join(', ') || t('scan_no_code')}</td>
    if (f) return <td>{place(f)} <b>{km(f)}</b>{more}</td>
    return <td>{tx.map(code).join(', ') || e.tii.join(', ') || <span className="hint">{t('scan_no_code')}</span>}</td>
  }
  return (
    <div className="table-wrap">
      <table className="table scan-table">
        <thead>
          <tr>
            {!narrow && <th style={{ width: 18 }} />}
            {head('channel', t('channel'))}
            {head('label', t('ensemble'))}
            {!narrow && <th>EId</th>}
            {!narrow && head('services', t('nav_stations'))}
            {!narrow && head('snr', 'SNR')}
            {head('far', narrow ? t('distance') : t('scan_farthest'))}
            {!narrow && head('seen', t('last_seen'))}
            <th />
          </tr>
        </thead>
        <tbody>
          {shown.map((e) => {
            const k = muxOf(e)
            const tx = by.get(k) ?? []
            const open = focus === k
            const now = current.valid && current.eid === e.eid && current.channel === e.channel
            return (
              <Fragment key={k}>
                <tr className={(open ? 'sel' : '') + (now ? ' scan-now' : '')} onClick={() => onFocus(open ? null : k)} aria-expanded={tx.length ? open : undefined}>
                  {!narrow && <td className="hint">{tx.length > 0 && (open ? <ChevronDown size={14} /> : <ChevronRight size={14} />)}</td>}
                  <td>{e.channel}</td>
                  {narrow ? (
                    <Two top={e.label} below={`${e.snr ? db(e.snr) + ', ' : ''}${ago(e.lastSeen)}`} />
                  ) : (
                    <>
                      <td>
                        <b>{e.label}</b>
                      </td>
                      <td>
                        {e.ecc ? hex(e.ecc, 2) : ''}
                        {hex(e.eid)}
                      </td>
                      <td>{e.services.length}</td>
                      <td>{e.snr ? db(e.snr) : ''}</td>
                    </>
                  )}
                  {far(e, tx)}
                  {!narrow && <td>{ago(e.lastSeen)}</td>}
                  {buttons(e)}
                </tr>
                {open &&
                  tx.map((r) => (
                    <tr key={r.id} className={'scan-tx' + (sel === r.id ? ' sel' : '')} onClick={() => onSel(r.id)}>
                      {!narrow && <td />}
                      <td>
                        <Dot time={r.time} /> {code(r)}
                      </td>
                      <td colSpan={narrow ? 1 : 3} className="scan-loc" title={r.location ?? ''}>
                        {(narrow ? place(r) : r.location) || <span className="hint">{t('tii_not_listed')}</span>}
                      </td>
                      {!narrow && <td>{db(r.best)}</td>}
                      <td>
                        <b>{km(r)}</b> {!narrow && r.azimuth !== null && `${r.azimuth.toFixed(0)}°`}
                        {!narrow && r.power !== null && <span className="hint">, {kw(r.power)} kW</span>}
                      </td>
                      <td colSpan={narrow ? 1 : 2}>
                        {!narrow && ago(r.time)} <span className="hint">{r.count}×</span>
                      </td>
                    </tr>
                  ))}
              </Fragment>
            )
          })}
        </tbody>
      </table>
    </div>
  )
}

type TxKey = 'time' | 'channel' | 'label' | 'tii' | 'location' | 'distance' | 'azimuth' | 'power' | 'best' | 'count' | 'first'

function txValue(r: DxResult, k: TxKey): number | string | null {
  switch (k) {
    case 'channel':
      return channelOrder(r.channel)
    case 'label':
      return r.label.trim()
    case 'tii':
      return r.main !== null ? r.main * 100 + (r.sub ?? 0) : null
    case 'location':
      return r.location?.trim() || null
    default:
      return r[k]
  }
}

/** The transmitters heard, a row each. `off`: those hidden, shown on request. */
function TxTable({ rows, off, sel, onSel, onMenu, narrow, wide }: { rows: DxResult[]; off: (r: DxResult) => boolean; sel: number | null; onSel: (id: number) => void; onMenu: (x: number, y: number, r: DxResult) => void; narrow: boolean; wide: boolean }) {
  const t = useT()
  const { sort, head } = useSort<TxKey>('scanTxSort', 'time', true, ['time', 'distance', 'power', 'best', 'count', 'first'])
  const shown = useMemo(() => sorted(rows, (r) => txValue(r, sort.key), sort.desc), [rows, sort])
  const box = useRef<HTMLTableSectionElement>(null)
  // (chosen on the map: its row in sight)
  useEffect(() => {
    const row = sel !== null && box.current?.querySelector<HTMLElement>(`[data-id="${sel}"]`)
    if (row) scrollIntoList(row)
  }, [sel])
  const site = (r: DxResult) => (r.main === null ? t('scan_no_code') : t('tii_not_listed'))
  return (
    <div className="table-wrap">
      <table className="table scan-table">
        <thead>
          <tr>
            {head('time', t('tii_heard'))}
            {narrow ? (
              <>
                {head('location', t('location'))}
                {head('distance', t('distance'))}
              </>
            ) : (
              <>
                {head('channel', t('channel'))}
                {head('label', t('ensemble'))}
                {head('tii', 'TII')}
                {head('location', t('location'))}
                {head('distance', t('distance'))}
                {wide && head('azimuth', t('azimuth'))}
                {wide && head('power', t('power'))}
                {head('best', wide ? t('scan_best') : 'SNR')}
                {head('count', t('scan_times'))}
                {wide && head('first', t('scan_first'))}
              </>
            )}
          </tr>
        </thead>
        <tbody ref={box}>
          {shown.map((r) => (
            <tr
              key={r.id}
              data-id={r.id}
              className={(sel === r.id ? 'sel' : '') + (off(r) ? ' dx-off' : '')}
              onClick={() => onSel(r.id)}
              onContextMenu={(e) => {
                e.preventDefault()
                onSel(r.id)
                onMenu(e.clientX, e.clientY, r)
              }}
            >
              <td title={dayClockTime(r.time)}>
                <Dot time={r.time} /> {narrow ? ago(r.time) : when(r.time)}
              </td>
              {narrow ? (
                <>
                  <Two top={place(r) || site(r)} below={`${r.channel} ${r.label.trim()}${r.main !== null ? ', ' + code(r) : ''}`} />
                  <Two top={km(r)} below={`${db(r.best)}, ${r.count}×`} />
                </>
              ) : (
                <>
                  <td>{r.channel}</td>
                  <td>
                    <Flag code={r.country} size={12} /> {r.label}
                  </td>
                  <td>{code(r)}</td>
                  <td className="scan-loc" title={r.location ?? ''}>
                    {(wide ? r.location : place(r)) || <span className="hint">{site(r)}</span>}
                  </td>
                  <td>
                    <b>{km(r)}</b>
                  </td>
                  {wide && <td>{r.azimuth !== null ? `${r.azimuth.toFixed(0)}°` : ''}</td>}
                  {wide && <td>{r.power !== null ? `${kw(r.power)} kW` : ''}</td>}
                  <td>{db(r.best)}</td>
                  <td>{r.count}</td>
                  {wide && <td>{when(r.first)}</td>}
                </>
              )}
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  )
}

/** What the exports of the transmitters hold. The JSON has the layout other DX
 *  tools read: per reception its TII codes with the transmitters' coordinates, 0
 *  where unknown; times in UTC. */
function txCsv(rows: DxResult[]) {
  return [
    'Time;Channel;Frequency;UEID;Label;Services;SNR;Main;Sub;Level;Location;Power;Distance;Azimuth;Latitude;Longitude;First;Times;BestSNR',
    ...rows.map((r) =>
      [
        new Date(r.time * 1000).toISOString(), r.channel, r.frequency || '', r.ueid, r.label, r.services, r.snr, r.main ?? '', r.sub ?? '', r.level ?? '', r.location ?? '',
        r.power ?? '', r.distance ?? '', r.azimuth ?? '', r.lat ?? '', r.lon ?? '', new Date(r.first * 1000).toISOString(), r.count, r.best,
      ].join(';'),
    ),
  ].join('\n')
}

function txJson(rows: DxResult[]) {
  const { hello } = useStore.getState()
  const utc = (s: number) => new Date(s * 1000).toISOString().slice(0, 19).replace('T', ' ')
  const tx: Record<string, unknown>[] = []
  let last = ''
  for (const r of [...rows].sort((a, b) => a.time - b.time || muxOf(a).localeCompare(muxOf(b)))) {
    const key = `${r.time}/${muxOf(r)}`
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
  const now = Date.now() / 1000
  return JSON.stringify(
    {
      jsonVersion: 1,
      application: { name: 'MagicDAB', version: hello?.version ?? '' },
      created: utc(now),
      scanStartTime: utc(rows.length ? Math.min(...rows.map((r) => r.time)) : now),
      utc: true,
      data: { rx: { lat: hello?.location?.lat ?? null, lon: hello?.location?.lon ?? null, alt: 0 }, tx },
    },
    null,
    2,
  )
}

function muxCsv(list: EnsembleEntry[]) {
  return [
    'Channel;Frequency;EId;ECC;Label;Services;SNR;TII;LastSeen',
    ...list.map((e) =>
      [e.channel, e.frequency ?? '', hex(e.eid), e.ecc ? hex(e.ecc, 2) : '', e.label, e.services.length, e.snr.toFixed(1), e.tii.join(' '), new Date(e.lastSeen * 1000).toISOString()].join(';'),
    ),
  ].join('\n')
}

/** The transmitters and multiplexes left out of the list, to take back. */
function HiddenList() {
  const t = useT()
  const hidden = useStore((s) => s.dxHidden)
  const n = hidden.transmitters.length + hidden.multiplexes.length
  if (!n) return null
  return (
    <details className="dx-hidden">
      <summary>
        {t('dx_hidden')} ({n})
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
  )
}

/** The scanner: its controls, and what the scans heard, by multiplex (the
 *  station list) or by transmitter (kept by the server, dxlog.rs), on a map too. */
export default function Scanner() {
  const t = useT()
  const admin = useStore((s) => s.admin)
  const mayChoose = useStore((s) => s.admin || s.tuner)
  const list = useStore((s) => s.serviceList)
  const results = useStore((s) => s.dxResults)
  const hidden = useStore((s) => s.dxHidden)
  // (a small window: the map is a choice of its own, not beside the list)
  const beside = useMedia('(min-width: 1181px)')
  const wide = useMedia('(min-width: 1900px)')
  const narrow = useMedia('(max-width: 760px)')
  const [chosen, setChosen] = useState<'mux' | 'tx' | 'map'>(() => load('scanTab', 'mux'))
  const tab = chosen === 'map' && beside ? 'mux' : chosen
  const setTab = (v: 'mux' | 'tx' | 'map') => {
    setChosen(v)
    save('scanTab', v)
  }
  const [sel, setSel] = useState<number | null>(null)
  const [focus, setFocus] = useState<string | null>(null)
  const [showHidden, setShowHidden] = useState(false)
  useEffect(() => {
    setSubscriptions({ scanner: true })
    return () => setSubscriptions({ scanner: false })
  }, [])

  const hiddenTx = (r: DxResult) => r.main !== null && hidden.transmitters.some((x) => x.ueid === r.ueid && x.main === r.main && x.sub === r.sub)
  const hiddenMux = (r: DxResult) => hidden.multiplexes.some((x) => x.ueid === r.ueid)
  const off = (r: DxResult) => hiddenTx(r) || hiddenMux(r)
  // (a multiplex heard once without a code and once with one is there with the transmitter only)
  const heard = useMemo(() => {
    const coded = new Set(results.filter((r) => r.main !== null).map(muxOf))
    return results.filter((r) => r.main !== null || !coded.has(muxOf(r)))
  }, [results])
  const unhidden = useMemo(() => heard.filter((r) => !off(r)), [heard, hidden])
  const rows = showHidden ? heard : unhidden
  const nHidden = heard.length - unhidden.length

  // right click (a long press on a phone) on a transmitter: hide it, or show it again
  const [menu, setMenu] = useState<{ x: number; y: number; r: DxResult } | null>(null)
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

  const map = <TxMap rows={rows} sel={sel} onSel={setSel} focus={tab === 'mux' || tab === 'map' ? focus : null} />
  const clear = () => {
    if (tab === 'tx') {
      if (confirm(t('scan_clear_ask'))) send({ type: 'scan', action: 'clear' })
    } else if (confirm(t('clear_list') + '?')) send({ type: 'serviceList', action: 'clear' })
  }
  const tools = tab !== 'map' && (
    <>
      <button className="btn" disabled={tab === 'tx' ? !unhidden.length : !list.length} title={t('export_csv')} onClick={() => (tab === 'tx' ? downloadText('magicdab-dx.csv', txCsv(unhidden)) : downloadText('magicdab-ensembles.csv', muxCsv(list)))}>
        <Download /> CSV
      </button>
      {tab === 'tx' && (
        <button className="btn" disabled={!unhidden.length} title={t('export_json')} onClick={() => downloadText('magicdab-dx.json', txJson(unhidden), 'application/json')}>
          <Download /> JSON
        </button>
      )}
      {(tab === 'tx' ? mayChoose : admin) && (
        <button className="btn" disabled={tab === 'tx' ? !results.length : !list.length} title={tab === 'tx' ? undefined : t('clear_list')} onClick={clear}>
          {t('clear')}
        </button>
      )}
    </>
  )
  const choice = (v: 'mux' | 'tx' | 'map', text: string, n?: number) => (
    <button className={tab === v ? 'on' : ''} onClick={() => setTab(v)}>
      {text}
      {n !== undefined && <span className="cnt"> {n}</span>}
    </button>
  )
  return (
    <>
      <Controls />
      <div className={'scan-cols' + (beside ? ' beside' : '')}>
        <div className="scan-list">
          <div className="scan-row scan-head">
            <div className="seg small">
              {choice('mux', t('ensembles'), list.length)}
              {choice('tx', t('transmitters'), unhidden.filter((r) => r.main !== null).length)}
              {!beside && choice('map', t('scan_map'))}
            </div>
            {tab === 'tx' && nHidden > 0 && (
              <label className="dx-show-hidden">
                <input type="checkbox" checked={showHidden} onChange={(e) => setShowHidden(e.target.checked)} /> {t('dx_show_hidden')} ({nHidden})
              </label>
            )}
            {!narrow && <span className="scan-tools">{tools}</span>}
          </div>
          {tab === 'mux' && <MuxTable rows={unhidden} focus={focus} onFocus={setFocus} sel={sel} onSel={setSel} narrow={narrow} />}
          {tab === 'tx' && <TxTable rows={rows} off={off} sel={sel} onSel={setSel} onMenu={(x, y, r) => setMenu({ x, y, r })} narrow={narrow} wide={wide} />}
          {tab === 'map' && map}
          {narrow && tools && <div className="scan-row scan-foot">{tools}</div>}
          {tab === 'tx' && <HiddenList />}
        </div>
        {beside && map}
      </div>
      {menu && (
        <div ref={menuBox} className="dropdown-menu dx-menu" style={{ left: Math.max(8, Math.min(menu.x, window.innerWidth - 300)), top: Math.max(8, Math.min(menu.y, window.innerHeight - 110)) }}>
          <div className="dropdown-title">
            {menu.r.label.trim()}
            {menu.r.main !== null ? `, TII ${code(menu.r)}` : ''}
          </div>
          {off(menu.r) ? (
            <button onClick={() => unhide(menu.r)}>{t('dx_unhide')}</button>
          ) : (
            <>
              {menu.r.main !== null && (
                <button onClick={() => hide(menu.r, true)}>
                  {t('dx_hide_tx')}
                  {menu.r.location ? <span className="hint">{menu.r.location}</span> : null}
                </button>
              )}
              <button onClick={() => hide(menu.r, false)}>{t('dx_hide_mux')}</button>
            </>
          )}
        </div>
      )}
    </>
  )
}
