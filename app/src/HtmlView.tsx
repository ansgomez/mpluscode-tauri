import { useEffect, useRef } from 'react'
import { api, subscribe } from './api'
import { beaconSlide, cacheBust, debounce, deckRect, sameDeckRect, type DeckRect } from './state'

interface Props {
  /** The deck's `mpc` URL (null: not servable). */
  url: string | null
  version: number
  /** The deck's index (the `deck-slide` events of other decks are ignored). */
  deckIndex: number
  slide: number
  slideCount: number
  /** A dialog or menu lies over the viewer: the deck view hides (it is drawn above the page). */
  covered: boolean
  /** The deck moved to another slide (Marp's own keys or clicks). */
  onSlide: (slide: number) => void
}

/** Quiet time before a new viewer rectangle is reported. */
const BOUNDS_DEBOUNCE_MS = 30

/**
 * A Marp HTML deck. The deck runs in its own webview (`deck`, no app permissions), which the
 * backend lays over this component's slot; this component only reports where the slot is.
 * A new `version` reloads the deck at the current slide; a new slide moves it there (the
 * backend sets `location.hash`). The deck reports its slide back through the backend
 * (`deck-slide`), not to this page.
 */
export function HtmlView({ url, version, deckIndex, slide, slideCount, covered, onSlide }: Props) {
  const slot = useRef<HTMLDivElement>(null)
  const loaded = useRef<string | null>(null)
  const shown = useRef(slide)
  // No URL: nothing to show, so the deck view hides as when covered.
  const hidden = covered || url === null
  const cb = useRef({ onSlide, slideCount, deckIndex, hidden })
  cb.current = { onSlide, slideCount, deckIndex, hidden }
  const report = useRef<{ now: () => void; later: () => void } | null>(null)

  useEffect(() => {
    if (url === null) {
      if (loaded.current !== null) void api.deckLoad(null, 0).catch(() => {})
      loaded.current = null
      return
    }
    const src = cacheBust(url, version)
    if (loaded.current !== src) {
      loaded.current = src
      shown.current = slide
      api.deckLoad(src, Math.max(slide, 1)).catch((e) => console.error('M+Code: deck view:', e))
    } else if (shown.current !== slide) {
      shown.current = slide
      void api.deckGoto(slide).catch(() => {})
    }
  }, [url, version, slide])

  // The slot's rectangle: on every size change (window, splitters, notices, build log),
  // debounced; at once when it must hide. Unmounting hides and unloads the deck.
  useEffect(() => {
    let last: DeckRect | null | undefined
    const send = () => {
      const r = deckRect(slot.current?.getBoundingClientRect() ?? null, cb.current.hidden)
      if (last !== undefined && sameDeckRect(last, r)) return
      last = r
      void api.deckBounds(r).catch(() => {})
    }
    const later = debounce(send, BOUNDS_DEBOUNCE_MS)
    report.current = { now: send, later }
    const ro = new ResizeObserver(() => later())
    if (slot.current) ro.observe(slot.current)
    window.addEventListener('resize', later)
    send()
    return () => {
      later.cancel()
      ro.disconnect()
      window.removeEventListener('resize', later)
      report.current = null
      loaded.current = null
      void api.deckBounds(null).catch(() => {})
      void api.deckLoad(null, 0).catch(() => {})
    }
  }, [])

  useEffect(() => {
    if (hidden) report.current?.now()
    else report.current?.later()
  }, [hidden])

  useEffect(
    () =>
      subscribe({
        deckSlide: ({ deck_index, slide: s }) => {
          if (deck_index !== cb.current.deckIndex) return
          const n = beaconSlide(s, cb.current.slideCount)
          if (n === null || n === shown.current) return
          shown.current = n
          cb.current.onSlide(n)
        },
      }),
    [],
  )

  // Deck HTML (shared repos, agent edits) never runs in this page: it gets its own webview,
  // which has no capability and whose commands the backend refuses (by webview label).
  return (
    <div className="deck-slot" ref={slot}>
      {url === null && <div className="placeholder">The HTML file is outside the course folder.</div>}
    </div>
  )
}
