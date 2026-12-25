import { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { ArrowLeftRight, ChevronDown, ChevronRight, Lock, Search, X } from 'lucide-react'
import { useStore, load, save, useChannelAllowed, fixedChannelOf } from '../store'
import { useT } from '../i18n'
import { Logo, FavStar, ListenerCount, SignalBars, Tip, scrollIntoList } from '../components/common'
import { selectService, tune, tuningLocked } from '../actions'
import { ageShort, channelOrder, componentLabel, dlsKey, fullSid, hex, secondaries } from '../util'
import type { EnsembleEntry, SecondaryEntry, ServiceEntry } from '../types'

/** "DAB+, HE-AAC v2": the kind of the service and its codec where known (DAB is always MP2). */
const serviceKind = (s: ServiceEntry) => {
  const codec = s.format?.codec ?? (s.codec === 'DAB' ? 'MP2' : null)
  return codec ? `${s.codec}, ${codec}` : s.codec
}

export type StationMode = 'mux' | 'all' | 'fav'

/** One multiplex carrying a station (from the service list). */
interface MuxRef {
  channel: string
  eid: number
  label: string
  snr: number
  lastSeen: number
}

interface Station {
  key: string
  sid: number
  ecc: number | null
  label: string
  muxes: MuxRef[]
  /** a secondary component of the service `parent` (SCIdS 1, 2...) */
  scids?: number
  parent?: string
}

/** Name of a secondary component of the service list: its label, else its service's with its number. */
const secondaryLabel = (c: SecondaryEntry, parent: string) => c.label.trim() || `${parent} ${c.scids + 1}`

const FRESH = 6 * 3600

/** Stable fallback for store selectors (a new [] each time loops with zustand 5). */
const EMPTY: string[] = []

/** Search text and scroll positions survive switching views (the browser unmounts). */
const memo: { query: Record<string, string>; scroll: Record<string, number> } = {
  query: {},
  scroll: {},
}

function loadFlag(key: string, def: boolean) {
  try {
    const v = localStorage.getItem('magicdab.' + key)
    return v === null ? def : (JSON.parse(v) as boolean)
  } catch {
    return def
  }
}

function snrLevel(snr: number) {
  return snr >= 10 ? 3 : snr >= 6 ? 2 : snr > 0 ? 1 : 0
}

/** Best multiplex to tune for a station: the current one, else the best fresh signal, else the newest. */
function bestMux(muxes: MuxRef[], current: string | null | undefined) {
  const now = Date.now() / 1000
  return (
    muxes.find((m) => m.channel === current) ??
    [...muxes].sort((a, b) => {
      const fa = now - a.lastSeen < FRESH ? 1 : 0
      const fb = now - b.lastSeen < FRESH ? 1 : 0
      return fb - fa || (fa ? b.snr - a.snr : b.lastSeen - a.lastSeen)
    })[0]
  )
}

/** The multiplexes of a station; a tap on one plays the station from that multiplex. */
function MuxChips({ muxes, current, onPick }: { muxes: MuxRef[]; current: string | null | undefined; onPick: (channel: string) => void }) {
  const lang = useStore((s) => s.lang)
  const now = Date.now() / 1000
  return (
    <span className="mux-chips">
      {muxes.map((m) => {
        const fresh = now - m.lastSeen < FRESH
        return (
          <button
            type="button"
            key={m.channel + m.eid}
            className={'mux-chip' + (m.channel === current ? ' current' : '') + (fresh ? '' : ' stale')}
            title={`${m.label}, ${fresh && m.snr ? m.snr.toFixed(1) + ' dB, ' : ''}${ageShort(m.lastSeen, lang)}`}
            onClick={(e) => {
              // (not the row's tap, which moves on to the next multiplex)
              e.stopPropagation()
              onPick(m.channel)
            }}
          >
            {fresh && m.snr > 0 && <SignalBars level={snrLevel(m.snr)} synced snr={m.snr} />}
            {m.channel}
          </button>
        )
      })}
    </span>
  )
}

/** Station browser: current multiplex, all stations found by scans, favourites. */
export function StationBrowser({ full, panel }: { full?: boolean; panel?: boolean }) {
  const t = useT()
  const ensemble = useStore((s) => s.ensemble)
  const serviceList = useStore((s) => s.serviceList)
  const selected = useStore((s) => s.selected)
  const favorites = useStore((s) => s.favorites)
  const dlsAll = useStore((s) => s.dlsAll)
  const admin = useStore((s) => s.admin)
  const locked = useStore((s) => tuningLocked(s) || !!fixedChannelOf(s))
  // multiplexes this listener may tune to (and the current one)
  const allowed = useChannelAllowed()
  // mapped channels a listener plays on a receiver of its own (the lock is for the main one)
  const ownMuxes = useStore((s) => (s.hello?.listenerMultiplex && !s.admin ? s.state?.mappedChannels ?? EMPTY : EMPTY))
  // multiplexes not from the air: ETI/EDI streams and recordings mapped to channels
  const mappedChannels = useStore((s) => s.state?.mappedChannels ?? EMPTY)
  const recordedChannels = useStore((s) => s.state?.recordedChannels ?? EMPTY)
  // on its own multiplex: where the main receiver is (phones have no channel row)
  const own = useStore((s) => (s.state?.slot ? s.state : null))
  // the desktop side panel sits next to the list of the current multiplex
  const storeKey = panel ? 'stationModePanel' : 'stationMode'
  const [mode, setModeState] = useState<StationMode>(() => {
    try {
      const m = JSON.parse(localStorage.getItem('magicdab.' + storeKey) ?? 'null') as StationMode | null
      return m && !(panel && m === 'mux') ? m : panel ? 'all' : 'mux'
    } catch {
      return panel ? 'all' : 'mux'
    }
  })
  const where = panel ? 'panel' : 'full'
  const [grouped, setGroupedState] = useState(() => loadFlag('grouped.' + where, false))
  const [query, setQueryState] = useState(memo.query[where] ?? '')
  // multiplexes folded (true) or unfolded (false) by the listener, also after a
  // reload; the others are folded except the one playing
  const [collapsed, setCollapsedState] = useState<Record<string, boolean>>(() => load('muxFolds.' + where, {}))
  const setMode = (m: StationMode) => {
    setModeState(m)
    save(storeKey, m)
  }
  const setGrouped = (g: boolean) => {
    setGroupedState(g)
    save('grouped.' + where, g)
  }
  const setQuery = (q: string) => {
    setQueryState(q)
    memo.query[where] = q
  }
  const setCollapsed = (c: Record<string, boolean>) => {
    setCollapsedState(c)
    save('muxFolds.' + where, c)
  }
  // keep the place in the list when coming back to it
  const listRef = useRef<HTMLUListElement>(null)
  const scrollKey = `${where}:${mode}:${grouped}`
  useLayoutEffect(() => {
    if (listRef.current) listRef.current.scrollTop = memo.scroll[scrollKey] ?? 0
  }, [scrollKey])
  const onScroll = (e: React.UIEvent<HTMLUListElement>) => {
    memo.scroll[scrollKey] = e.currentTarget.scrollTop
  }
  const current = ensemble.valid ? ensemble.channel : null
  const isPlaying = (sid: number, channel?: string | null, scids = 0) =>
    selected?.sid === sid && (selected.scids ?? 0) === scids && (!channel || channel === current)
  const ownMux = (ch: string) => ownMuxes.includes(ch) && allowed(ch)
  const reachable = (ch: string) => ch === current || !locked || admin || ownMux(ch)
  // the station playing comes into sight when it changes (also from elsewhere)
  useEffect(() => {
    const id = requestAnimationFrame(() => {
      const row = listRef.current?.querySelector<HTMLElement>('.st-row.selected')
      if (row) scrollIntoList(row)
    })
    return () => cancelAnimationFrame(id)
  }, [selected?.sid, selected?.scids, current, mode, grouped])

  const stations = useMemo(() => {
    // one multiplex on several channels (same EId and name): its newest
    // reception tells what it carries now, an older one may still have a
    // station that has left it since
    const ident = (e: EnsembleEntry) => `${e.ecc}:${e.eid}:${e.label.trim().toLowerCase()}`
    const newest = new Map<string, EnsembleEntry>()
    for (const e of serviceList) {
      const n = newest.get(ident(e))
      if (!n || e.lastSeen > n.lastSeen) newest.set(ident(e), e)
    }
    const map = new Map<string, Station>()
    // (when the name of each station was received)
    const named = new Map<string, number>()
    for (const e of serviceList) {
      if (!allowed(e.channel) && e.channel !== ensemble.channel) continue
      const latest = newest.get(ident(e))
      for (const s of e.services) {
        if (latest && latest !== e && !latest.services.some((x) => x.sid === s.sid)) continue
        const ecc = s.ecc ?? e.ecc ?? null
        const key = `${ecc ?? ''}:${s.sid}`
        let st = map.get(key)
        if (!st) {
          st = { key, sid: s.sid, ecc, label: s.label, muxes: [] }
          map.set(key, st)
        }
        // the name as last received (a renamed station, wherever it was before)
        if (e.lastSeen > (named.get(key) ?? -Infinity)) {
          st.label = s.label
          named.set(key, e.lastSeen)
        }
        if (!st.muxes.some((m) => m.channel === e.channel && m.eid === e.eid)) {
          st.muxes.push({ channel: e.channel, eid: e.eid, label: e.label, snr: e.snr, lastSeen: e.lastSeen })
        }
      }
      // secondary components: stations of their own in this list
      for (const c of e.secondary ?? []) {
        if (latest && latest !== e && !latest.secondary?.some((x) => x.sid === c.sid && x.scids === c.scids)) continue
        const svc = e.services.find((x) => x.sid === c.sid)
        if (!svc) continue
        const ecc = svc.ecc ?? e.ecc ?? null
        const key = `${ecc ?? ''}:${c.sid}:${c.scids}`
        const label = secondaryLabel(c, svc.label)
        let st = map.get(key)
        if (!st) {
          st = { key, sid: c.sid, ecc, label, muxes: [], scids: c.scids, parent: svc.label }
          map.set(key, st)
        }
        if (e.lastSeen > (named.get(key) ?? -Infinity)) {
          Object.assign(st, { label, parent: svc.label })
          named.set(key, e.lastSeen)
        }
        if (!st.muxes.some((m) => m.channel === e.channel && m.eid === e.eid)) {
          st.muxes.push({ channel: e.channel, eid: e.eid, label: e.label, snr: e.snr, lastSeen: e.lastSeen })
        }
      }
    }
    for (const st of map.values()) st.muxes.sort((a, b) => b.lastSeen - a.lastSeen || channelOrder(a.channel) - channelOrder(b.channel))
    return [...map.values()].sort((a, b) => a.label.localeCompare(b.label))
  }, [serviceList, allowed, ensemble.channel])

  const q = query.trim().toLowerCase()
  const match = (label: string, sid: number) => !q || label.toLowerCase().includes(q) || hex(sid).toLowerCase().includes(q)

  const muxServices = (ensemble.services ?? []).filter((s) => s.isAudio && match(s.label, s.sid))
  const favStations = stations.filter((s) => !s.scids && favorites.includes(s.sid) && match(s.label, s.sid))
  // favourites only received live (not in the service list yet)
  const liveFavs = (ensemble.services ?? []).filter(
    (s) => s.isAudio && favorites.includes(s.sid) && !stations.some((x) => x.sid === s.sid && !x.scids) && match(s.label, s.sid),
  )

  // the first tap plays the station, another tap on the playing station moves
  // it to the next multiplex carrying it
  const play = (st: Station) => {
    const scids = st.scids ?? 0
    if (isPlaying(st.sid, null, scids) && st.muxes.length > 1 && st.muxes.some((m) => m.channel === current)) {
      // the next multiplex carrying it that this listener may tune to
      const i = st.muxes.findIndex((m) => m.channel === current)
      const next = [...st.muxes.slice(i + 1), ...st.muxes.slice(0, i)].find((m) => reachable(m.channel))
      if (!next) {
        useStore.getState().notify('warning', 'tuner_locked')
        return
      }
      selectService(st.sid, scids, next.channel)
      return
    }
    const m = bestMux(st.muxes.filter((x) => reachable(x.channel)), current) ?? bestMux(st.muxes, current)
    if (!m) return
    selectService(st.sid, scids, m.channel)
  }
  // a tap on one of the station's multiplexes: that one, at once
  const playOn = (st: Station, channel: string) => {
    if (!reachable(channel)) {
      useStore.getState().notify('warning', 'tuner_locked')
      return
    }
    if (isPlaying(st.sid, channel, st.scids ?? 0)) return
    selectService(st.sid, st.scids ?? 0, channel)
  }
  const stationOf = (sid: number, ecc: number | null | undefined, scids = 0) =>
    stations.find((x) => x.sid === sid && (x.scids ?? 0) === scids && (x.ecc === null || ecc == null || x.ecc === ecc))

  const stationRow = (st: Station) => {
    const onCurrent = st.muxes.some((m) => m.channel === current)
    const blocked = locked && !admin && !st.muxes.some((m) => reachable(m.channel))
    return (
      <li
        key={st.key}
        className={'st-row' + (isPlaying(st.sid, null, st.scids ?? 0) && onCurrent ? ' selected' : '') + (blocked ? ' blocked' : '')}
        onClick={() => play(st)}
        title={st.scids ? t('secondary_in').replace('{s}', st.parent ?? '') : undefined}
      >
        <Logo label={st.label} sid={st.sid} ecc={st.ecc} plain={!!st.scids} small />
        <div className="st-txt">
          <div className="st-name">{st.label}</div>
          <div className="st-sub">
            <MuxChips muxes={st.muxes} current={current} onPick={(ch) => playOn(st, ch)} />
          </div>
        </div>
        {blocked && <Lock size={16} className="st-lock" />}
        {onCurrent && !st.scids && <ListenerCount sid={st.sid} />}
        {!st.scids && <FavStar sid={st.sid} />}
      </li>
    )
  }

  return (
    <div className={'stations' + (full ? ' full' : '')}>
      {full && own && (
        <div className="own-mux hint">
          {t('own_mux_note')
            .replace('{c}', own.channel ?? '')
            .replace('{m}', own.mainChannel ?? '')}
        </div>
      )}
      <div className="st-tools">
        <div className="seg">
          {!panel && (
            <button className={mode === 'mux' ? 'on' : ''} onClick={() => setMode('mux')}>
              {t('this_mux')}
            </button>
          )}
          <button className={mode === 'all' ? 'on' : ''} onClick={() => setMode('all')}>
            {t('all_stations')} <span className="cnt">{stations.length}</span>
          </button>
          <button className={mode === 'fav' ? 'on' : ''} onClick={() => setMode('fav')}>
            {t('favorites')}
          </button>
        </div>
        <div className="st-search">
          <Search size={16} />
          <input value={query} onChange={(e) => setQuery(e.target.value)} placeholder={t('search_station')} />
          {query && (
            <button className="icon-btn" onClick={() => setQuery('')} aria-label="clear">
              <X size={16} />
            </button>
          )}
        </div>
        {mode === 'all' && (
          <label className="st-group">
            <input type="checkbox" checked={grouped} onChange={(e) => setGrouped(e.target.checked)} /> {t('group_by_mux')}
          </label>
        )}
      </div>

      {mode === 'mux' && (
        <ul className="st-list" ref={listRef} onScroll={onScroll}>
          {!ensemble.valid && (
            <li className="st-empty">
              {t('no_ensemble')}
              {/* (the stations found before are a tap away) */}
              {stations.length > 0 && (
                <div>
                  <button className="btn" onClick={() => setMode('all')}>
                    {t('show_all_stations').replace('{n}', String(stations.length))}
                  </button>
                </div>
              )}
            </li>
          )}
          {muxServices.flatMap((s) => [
            <li
              key={s.sid}
              className={'st-row' + (isPlaying(s.sid) ? ' selected' : '')}
              onClick={() => {
                const st = stationOf(s.sid, s.ecc)
                if (st && isPlaying(s.sid)) play(st)
                else selectService(s.sid, 0)
              }}
            >
              <Logo label={s.label} sid={s.sid} small />
              <div className="st-txt">
                <div className="st-name">{s.label || s.sidHex}</div>
                <div className="st-sub">{dlsAll[s.sid] ? <span className="st-dls">{dlsAll[s.sid]}</span> : <span className="hint">{fullSid(s)}</span>}</div>
              </div>
              <ListenerCount sid={s.sid} />
              {(stationOf(s.sid, s.ecc)?.muxes.length ?? 0) > 1 && (
                <span className="st-more" title={t('tap_again_mux')}>
                  <ArrowLeftRight size={13} />
                  {(stationOf(s.sid, s.ecc)?.muxes.length ?? 1) - 1}
                </span>
              )}
              <FavStar sid={s.sid} />
            </li>,
            ...secondaries(s).map((c) => {
              const label = componentLabel(s, c)
              const line = dlsAll[dlsKey(s.sid, c.scids)]
              return (
                <li
                  key={`${s.sid}:${c.scids}`}
                  className={'st-row secondary' + (isPlaying(s.sid, null, c.scids ?? 0) ? ' selected' : '')}
                  onClick={() => selectService(s.sid, c.scids ?? 0)}
                >
                  <Logo label={label} sid={s.sid} plain small />
                  <div className="st-txt">
                    <div className="st-name">{label}</div>
                    <div className="st-sub">{line ? <span className="st-dls">{line}</span> : <span className="hint">{t('secondary_in').replace('{s}', s.label)}</span>}</div>
                  </div>
                </li>
              )
            }),
          ])}
        </ul>
      )}

      {mode === 'all' && !grouped && (
        <ul className="st-list" ref={listRef} onScroll={onScroll}>
          {stations.filter((s) => match(s.label, s.sid)).map(stationRow)}
          {!stations.length && <li className="st-empty">{t('no_stations')}</li>}
        </ul>
      )}

      {mode === 'all' && grouped && (
        <ul className="st-list" ref={listRef} onScroll={onScroll}>
          {serviceList.map((e) => {
            const key = e.channel + e.eid
            const rows = e.services.filter((s) => match(s.label, s.sid))
            if (q && !rows.length) return null
            const isCur = e.channel === current && ensemble.eid === e.eid
            const open = !!q || (key in collapsed ? !collapsed[key] : isCur)
            if (!allowed(e.channel) && !isCur) return null
            const now = Date.now() / 1000
            const fresh = now - e.lastSeen < FRESH
            return (
              <li key={key} className="st-group-item">
                <div className={'st-mux' + (isCur ? ' current' : '')} onClick={() => setCollapsed({ ...collapsed, [key]: open })}>
                  {open ? <ChevronDown size={16} /> : <ChevronRight size={16} />}
                  <span className="mux-chip current-able">{e.channel}</span>
                  <span className="st-mux-name">{e.label}</span>
                  {mappedChannels.includes(e.channel) && (
                    recordedChannels.includes(e.channel) ? (
                      <span className="badge mux-src">{t('mux_src_recording')}</span>
                    ) : (
                      <Tip className="badge mux-src" text={t('mux_src_net_help')} end>
                        ETI/EDI
                      </Tip>
                    )
                  )}
                  {fresh && e.snr > 0 && (
                    <span className="mux-signal">
                      <SignalBars level={snrLevel(e.snr)} synced snr={e.snr} /> {e.snr.toFixed(1)} dB
                    </span>
                  )}
                  <span className="cnt">{e.services.length}</span>
                </div>
                {open && (
                  <ul className="st-list nested">
                    {/* (a multiplex without stations on the list: tuning it is the only way to learn them) */}
                    {!e.services.length && !(e.secondary ?? []).length && (isCur ? (
                      <li className="st-empty">{t('mux_empty')}</li>
                    ) : (
                      <li className={'st-row' + (locked && !admin && !ownMux(e.channel) ? ' blocked' : '')} onClick={() => tune(e.channel)}>
                        <div className="st-txt">
                          <div className="st-name">{t('mux_tune')}</div>
                          <div className="st-sub hint">{t('mux_empty')}</div>
                        </div>
                        {locked && !admin && !ownMux(e.channel) && <Lock size={16} className="st-lock" />}
                      </li>
                    ))}
                    {rows.map((s) => {
                      const blocked = locked && !isCur && !admin && !ownMux(e.channel)
                      return (
                        <li
                          key={s.sid}
                          className={'st-row' + (isPlaying(s.sid, e.channel) && isCur ? ' selected' : '') + (blocked ? ' blocked' : '')}
                          onClick={() => selectService(s.sid, s.scids, e.channel)}
                        >
                          <Logo label={s.label} sid={s.sid} ecc={s.ecc ?? e.ecc} eid={e.eid} small />
                          <div className="st-txt">
                            <div className="st-name">{s.label}</div>
                            <div className="st-sub hint">
                              {serviceKind(s)}{s.bitrate ? `, ${s.bitrate} kbps` : ''}
                            </div>
                          </div>
                          {blocked && <Lock size={16} className="st-lock" />}
                          {isCur && <ListenerCount sid={s.sid} />}
                          <FavStar sid={s.sid} />
                        </li>
                      )
                    })}
                    {/* (secondary components: after the stations, as their own) */}
                    {(e.secondary ?? [])
                      .map((c) => ({ c, parent: e.services.find((x) => x.sid === c.sid) }))
                      .filter(({ c, parent }) => parent && match(secondaryLabel(c, parent.label), c.sid))
                      .map(({ c, parent }) => {
                        const label = secondaryLabel(c, parent?.label ?? '')
                        const blocked = locked && !isCur && !admin && !ownMux(e.channel)
                        return (
                          <li
                            key={`${c.sid}:${c.scids}`}
                            className={'st-row secondary' + (isPlaying(c.sid, e.channel, c.scids) && isCur ? ' selected' : '') + (blocked ? ' blocked' : '')}
                            onClick={() => selectService(c.sid, c.scids, e.channel)}
                          >
                            <Logo label={label} sid={c.sid} ecc={parent?.ecc ?? e.ecc} plain small />
                            <div className="st-txt">
                              <div className="st-name">{label}</div>
                              <div className="st-sub hint">{t('secondary_in').replace('{s}', parent?.label ?? '')}</div>
                            </div>
                            {blocked && <Lock size={16} className="st-lock" />}
                          </li>
                        )
                      })}
                  </ul>
                )}
              </li>
            )
          })}
        </ul>
      )}

      {mode === 'fav' && (
        <ul className="st-list" ref={listRef} onScroll={onScroll}>
          {liveFavs.map((s) => (
            <li key={'live' + s.sid} className={'st-row' + (isPlaying(s.sid) ? ' selected' : '')} onClick={() => selectService(s.sid, 0)}>
              <Logo label={s.label} sid={s.sid} small />
              <div className="st-txt">
                <div className="st-name">{s.label}</div>
                <div className="st-sub hint">{current}</div>
              </div>
              <ListenerCount sid={s.sid} />
              <FavStar sid={s.sid} />
            </li>
          ))}
          {favStations.map(stationRow)}
          {!favStations.length && !liveFavs.length && <li className="st-empty">{t('no_favorites')}</li>}
        </ul>
      )}
    </div>
  )
}

export default function StationsView() {
  return (
    <div className="view-body stations-view">
      <StationBrowser full />
    </div>
  )
}
