import { useEffect, useState } from 'react'
import { api } from './api'
import type { CourseSettings } from './state'

const orNull = (s: string) => (s.trim() === '' ? null : s)

/** Per-folder settings: agent profile and command, project type, build commands, commit rule. */
export function SettingsDialog({ onClose, onSaved }: { onClose: () => void; onSaved: () => void }) {
  const [s, setS] = useState<CourseSettings | null>(null)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    api.getSettings().then(setS, (e) => setError(String(e)))
  }, [])

  const save = async () => {
    if (!s) return
    try {
      await api.setSettings(s)
      onSaved()
      onClose()
    } catch (e) {
      setError(String(e))
    }
  }

  const text = (key: 'agent_command' | 'build_html' | 'build_pdf' | 'wsl_distro' | 'root_override', label: string, placeholder: string) => (
    <label>
      <span>{label}</span>
      <input type="text" value={s?.[key] ?? ''} placeholder={placeholder} spellCheck={false} onChange={(e) => setS({ ...s!, [key]: orNull(e.target.value) })} />
    </label>
  )

  return (
    <div className="modal-backdrop" onMouseDown={onClose}>
      <div className="modal" onMouseDown={(e) => e.stopPropagation()} onKeyDown={(e) => e.key === 'Escape' && onClose()}>
        <h2>Folder settings</h2>
        {!s ? (
          <p>{error ?? 'Loading…'}</p>
        ) : (
          <form
            onSubmit={(e) => {
              e.preventDefault()
              void save()
            }}
          >
            <label>
              <span>Agent</span>
              <select value={s.agent} onChange={(e) => setS({ ...s, agent: e.target.value as CourseSettings['agent'] })}>
                <option value="claude">Claude (hooks)</option>
                <option value="generic">Generic (any command)</option>
              </select>
            </label>
            {text('agent_command', 'Agent command', s.agent === 'claude' ? 'claude --permission-mode auto' : 'e.g. vibe')}
            <label>
              <span>Project type</span>
              <select value={s.kind ?? ''} onChange={(e) => setS({ ...s, kind: (e.target.value || null) as CourseSettings['kind'] })}>
                <option value="">Automatic</option>
                <option value="marp">Marp</option>
                <option value="pdf">PDF project</option>
              </select>
            </label>
            {text('build_html', 'Build HTML', 'default')}
            {text('build_pdf', 'Build PDF', 'default')}
            {text('root_override', 'Course root', 'automatic')}
            {text('wsl_distro', 'WSL distribution (Windows)', 'default')}
            <label className="check">
              <input type="checkbox" checked={s.commit_only_when_asked} onChange={(e) => setS({ ...s, commit_only_when_asked: e.target.checked })} />
              <span>Commit only when I ask</span>
            </label>
            {error && <p className="error">{error}</p>}
            <div className="buttons">
              <button type="button" onClick={onClose}>
                Cancel
              </button>
              <button type="submit" className="primary">
                Save
              </button>
            </div>
          </form>
        )}
      </div>
    </div>
  )
}
