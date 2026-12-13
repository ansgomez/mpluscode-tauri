import { useEffect, useRef, useState } from 'react'
import { api } from './api'

/** The build output; refreshed while open (the log is kept by the backend). */
export function BuildLog({ version, onClose }: { version: number; onClose: () => void }) {
  const [log, setLog] = useState('')
  const pre = useRef<HTMLPreElement>(null)

  useEffect(() => {
    api.buildLog().then(setLog, (e) => setLog(String(e)))
  }, [version])

  useEffect(() => {
    const p = pre.current
    if (p) p.scrollTop = p.scrollHeight
  }, [log])

  return (
    <div className="build-log">
      <div className="build-log-bar">
        <span>Build log</span>
        <button onClick={onClose}>Close</button>
      </div>
      <pre ref={pre}>{log || 'No builds yet.'}</pre>
    </div>
  )
}
