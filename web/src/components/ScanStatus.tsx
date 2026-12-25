import { useEffect, useState } from 'react'
import { useStore } from '../store'
import { useT } from '../i18n'
import { send } from '../ws'
import type { ScanState } from '../types'

/** Seconds left of what keeps the scan on its channel (a DX recording, the
 *  report of a new multiplex), counted down here between the server's states. */
function useWaitLeft(scan: ScanState | null | undefined) {
  const wait = scan?.wait
  const [until, setUntil] = useState<number | null>(null)
  const [, tick] = useState(0)
  useEffect(() => {
    setUntil(wait ? Date.now() + wait.seconds * 1000 : null)
  }, [wait?.reason, wait?.seconds, scan?.channel])
  useEffect(() => {
    if (until === null) return
    const id = setInterval(() => tick((n) => n + 1), 1000)
    return () => clearInterval(id)
  }, [until])
  return until === null ? null : Math.max(0, Math.ceil((until - Date.now()) / 1000))
}

/** "Scanning 5B (2/38), pass 3, channels with DAB: 1, stations: 12", and why it stays: "5B: DX recording, 42 s left".
 *  (channels, not multiplexes: one multiplex on several channels counts on each) */
export function ScanStatus({ scan }: { scan: ScanState }) {
  const t = useT()
  const left = useWaitLeft(scan)
  const mayStop = useMayStopScan(scan)
  return (
    <span>
      {t('scan_running')} {scan.channel} ({scan.index + 1}/{scan.total}){scan.passes !== 1 && scan.pass != null && `, ${t('scan_pass').replace('{n}', String(scan.pass))}`},{' '}
      {t('scan_channels_found')}: {scan.found}
      {scan.stations != null && `, ${t('scan_stations')}: ${scan.stations}`}
      {!!scan.transmitters && `, ${t('scan_transmitters')}: ${scan.transmitters}`}
      {scan.wait && left !== null && (
        <span className="scan-wait">
          {' '}
          {scan.channel}: {t(`scan_wait_${scan.wait.reason}` as never).replace('{s}', String(left))}
          {mayStop && (
            <>
              {' '}
              <button className="btn" onClick={() => send({ type: 'scan', action: 'skip' })}>
                {t('scan_skip')}
              </button>
            </>
          )}
        </span>
      )}
    </span>
  )
}

/** The scan may be stopped here: not one the admin (or the tuning password) started, by a listener without either. */
export function useMayStopScan(scan: ScanState | null | undefined) {
  const privileged = useStore((s) => s.admin || s.tuner)
  return !scan?.privileged || privileged
}
