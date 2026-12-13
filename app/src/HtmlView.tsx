import { useEffect, useRef } from 'react'
import { fileUrl } from './api'
import { cacheBust } from './state'

/**
 * A Marp HTML deck; `slide` is shown through Marp's `#<n>` fragment. A new `version` reloads
 * the file (at the current slide); a new slide only changes the fragment.
 */
export function HtmlView({ path, version, slide }: { path: string; version: number; slide: number }) {
  const frame = useRef<HTMLIFrameElement>(null)
  const loaded = useRef<{ path: string; version: number } | null>(null)

  useEffect(() => {
    const f = frame.current
    if (!f) return
    const base = cacheBust(fileUrl(path), version)
    const l = loaded.current
    if (l && l.path === path && l.version === version) {
      // Same document: a fragment change navigates within it.
      try {
        f.contentWindow?.location.replace(`${base}#${slide}`)
      } catch {
        f.src = `${base}#${slide}`
      }
      return
    }
    loaded.current = { path, version }
    f.src = `${base}#${Math.max(slide, 1)}`
  }, [path, version, slide])

  return <iframe className="html-frame" ref={frame} title="HTML deck" />
}
