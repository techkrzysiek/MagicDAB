import { useState } from 'react'
import { useStore } from '../store'
import { useT } from '../i18n'
import { ViewHeader } from '../components/common'
import Scanner from './Scanner'
import ChangesView from './ChangesView'
import DxRecordings from './DxRecordings'

export default function ScannerView() {
  const t = useT()
  const admin = useStore((s) => s.admin)
  const nChanges = useStore((s) => s.changeLog.length)
  const recording = useStore((s) => !!s.dxrec?.active)
  const [chosen, setTab] = useState<'scan' | 'changes' | 'recordings'>('scan')
  const tab = chosen === 'recordings' && !admin ? 'scan' : chosen
  return (
    <>
      <ViewHeader />
      <div className="settings-tabs">
        <button className={'tab' + (tab === 'scan' ? ' active' : '')} onClick={() => setTab('scan')}>
          {t('scanner_tab')}
        </button>
        <button className={'tab' + (tab === 'changes' ? ' active' : '')} onClick={() => setTab('changes')}>
          {t('changes')} ({nChanges})
        </button>
        {admin && (
          <button className={'tab' + (tab === 'recordings' ? ' active' : '')} onClick={() => setTab('recordings')}>
            {recording ? '● ' : ''}
            {t('dxrec_tab')}
          </button>
        )}
      </div>
      <div className="view-body">{tab === 'recordings' ? <DxRecordings /> : tab === 'changes' ? <ChangesView /> : <Scanner />}</div>
    </>
  )
}
