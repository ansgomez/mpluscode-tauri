import { useEffect, useRef } from 'react'
import { cacheBust, slideFromMessage } from './state'

interface Props {
  /** The deck's `mpc` URL (null: not servable). */
  url: string | null
  version: number
  slide: number
  slideCount: number
  /** The deck moved to another slide (Marp's own keys or clicks). */
  onSlide: (slide: number) => void
}

/**
 * A Marp HTML deck. A new `version` reloads it at the current slide. A new slide is sent to
 * the page (`mpc-goto`, handled by the script the `mpc` scheme injects), so it does not reload;
 * the page reports its slide back (`mpc-slide`).
 */
export function HtmlView({ url, version, slide, slideCount, onSlide }: Props) {
  const frame = useRef<HTMLIFrameElement>(null)
  const loaded = useRef<string | null>(null)
  const shown = useRef(slide)
  const cb = useRef({ onSlide, slideCount })
  cb.current = { onSlide, slideCount }

  useEffect(() => {
    const f = frame.current
    if (!f || url === null) return
    const src = cacheBust(url, version)
    if (loaded.current !== src) {
      loaded.current = src
      shown.current = slide
      f.src = `${src}#${Math.max(slide, 1)}`
    } else if (shown.current !== slide) {
      shown.current = slide
      f.contentWindow?.postMessage({ type: 'mpc-goto', n: slide }, '*')
    }
  }, [url, version, slide])

  useEffect(() => {
    const onMessage = (e: MessageEvent) => {
      if (!frame.current || e.source !== frame.current.contentWindow) return
      const n = slideFromMessage(e.data, cb.current.slideCount)
      if (n === null || n === shown.current) return
      shown.current = n
      cb.current.onSlide(n)
    }
    window.addEventListener('message', onMessage)
    return () => window.removeEventListener('message', onMessage)
  }, [])

  if (url === null) return <div className="placeholder">The HTML file is outside the course folder.</div>
  // Deck HTML (shared repos, agent edits) runs scripts but may never navigate the app window
  // (where it would get the app's IPC) or open windows: no allow-top-navigation, no popups.
  // No allow-same-origin: the deck gets an opaque origin ("null"), so its IPC requests carry
  // `Origin: null` and are refused (WebView2 injects Tauri's IPC script into subframes too).
  // The `mpc` scheme answers CORS requests from "null" for the deck's fonts and media; slide
  // sync uses postMessage, which the parent matches by `event.source`, not by origin.
  return <iframe className="html-frame" ref={frame} title="HTML deck" sandbox="allow-scripts" />
}
