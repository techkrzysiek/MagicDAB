import { useStore } from '../store'
import { useT } from '../i18n'
import { ANNOUNCEMENT_TYPES, whenShort } from '../util'

/** "2:05": how long an announcement lasted. */
function length(s: number) {
  const v = Math.max(0, Math.round(s))
  return `${Math.floor(v / 60)}:${String(v % 60).padStart(2, '0')}`
}

/** The announcements the main receiver saw switched on (FIG 0/19, the server's
 *  annlog.rs): when, how long, which kind, on which station and multiplex, the
 *  newest first. */
export default function AnnLogView() {
  const t = useT()
  const entries = useStore((s) => s.annLog)
  const name = (types: string[]) =>
    types
      .map((x) => {
        const i = ANNOUNCEMENT_TYPES.indexOf(x)
        return i >= 0 ? t(`ann_${i}`) : x
      })
      .join(', ')
  if (!entries.length) return <div className="data-empty hint">{t('ann_log_empty')}</div>
  return (
    <table className="table ann-log">
      <thead>
        <tr>
          <th>{t('time')}</th>
          <th>{t('dxrec_length')}</th>
          <th>{t('ann_now')}</th>
          <th>{t('station')}</th>
          <th>{t('ensemble')}</th>
        </tr>
      </thead>
      <tbody>
        {[...entries].reverse().map((e, n) => (
          <tr key={`${e.start}.${e.cluster}.${e.subch}.${n}`} className={e.end == null ? 'on-air' : undefined}>
            <td className="nowrap">{whenShort(e.start)}</td>
            <td className="nowrap" title={e.cut ? t('ann_log_cut') : undefined}>
              {e.end == null ? t('ann_log_on_air') : e.cut ? `≥ ${length(e.end - e.start)}` : length(e.end - e.start)}
            </td>
            <td>{name(e.types)}</td>
            <td>{e.service || `SubCh ${e.subch}`}</td>
            <td className="hint">
              {e.channel} {e.ensemble}
            </td>
          </tr>
        ))}
      </tbody>
    </table>
  )
}
