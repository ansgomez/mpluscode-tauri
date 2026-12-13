import * as pdfjs from 'pdfjs-dist'
import type { PDFDocumentProxy, RenderTask } from 'pdfjs-dist'
import workerUrl from 'pdfjs-dist/build/pdf.worker.min.mjs?url'
import { useCallback, useEffect, useLayoutEffect, useRef, useState, type RefObject } from 'react'
import { applyReload, cacheBust, landing, mostVisiblePage, type LoadResult, type Shown } from './state'

pdfjs.GlobalWorkerOptions.workerSrc = workerUrl

interface Doc {
  pdf: PDFDocumentProxy
  /** Page sizes at scale 1. */
  sizes: { w: number; h: number }[]
}

/** Loads the whole file first: a truncated file (being rewritten) fails here, not mid-render. */
async function load(url: string | null, version: number): Promise<LoadResult<Doc>> {
  if (url === null) return { ok: false, error: 'the file is outside the course folder' }
  let pdf: PDFDocumentProxy | null = null
  try {
    const res = await fetch(cacheBust(url, version), { cache: 'no-store' })
    if (!res.ok) return { ok: false, error: res.status === 404 ? 'not built' : `HTTP ${res.status}` }
    const data = new Uint8Array(await res.arrayBuffer())
    if (data.length === 0) return { ok: false, error: 'empty file' }
    pdf = await pdfjs.getDocument({ data }).promise
    const sizes = []
    for (let i = 1; i <= pdf.numPages; i++) {
      const v = (await pdf.getPage(i)).getViewport({ scale: 1 })
      sizes.push({ w: v.width, h: v.height })
    }
    return { ok: true, doc: { pdf, sizes }, pageCount: pdf.numPages }
  } catch (e) {
    void pdf?.loadingTask.destroy()
    return { ok: false, error: e instanceof Error ? e.message : String(e) }
  }
}

/** The page count of a PDF, or null when it cannot be read (sidebar of PDF projects). */
export async function pageCountOf(url: string | null, version: number): Promise<number | null> {
  if (url === null) return null
  try {
    const res = await fetch(cacheBust(url, version), { cache: 'no-store' })
    if (!res.ok) return null
    const pdf = await pdfjs.getDocument({ data: new Uint8Array(await res.arrayBuffer()) }).promise
    const n = pdf.numPages
    void pdf.loadingTask.destroy()
    return n
  } catch {
    return null
  }
}

export interface Jump {
  page: number
  seq: number
}

interface Props {
  /** The PDF's `mpc` URL (null: not servable). */
  url: string | null
  version: number
  jump: Jump | null
  onPage: (index: number) => void
  onPageCount: (count: number | null) => void
}

type State = Shown<Doc> & { error: string | null; url: string | null }

/** A PDF in a continuous scroll at fit-to-width; pages render when they come near the view. */
export function PdfView({ url, version, jump, onPage, onPageCount }: Props) {
  const scroller = useRef<HTMLDivElement>(null)
  const [state, setState] = useState<State>({ doc: null, pageCount: 0, page: 0, error: null, url: null })
  const [width, setWidth] = useState(0)
  const current = useRef(0)
  const scrollTo = useRef<number | null>(null)
  const jumpRef = useRef(jump)
  jumpRef.current = jump
  /** The last jump acted on (a reload must not repeat it). */
  const handled = useRef<number | null>(null)
  /** A load is in flight: a jump waits for it (the new document may have more pages). */
  const loading = useRef(false)
  const cb = useRef({ onPage, onPageCount })
  cb.current = { onPage, onPageCount }
  const stateRef = useRef(state)
  stateRef.current = state

  // (Re)load: the shown document is replaced only by a document that loaded.
  useEffect(() => {
    let cancelled = false
    loading.current = true
    load(url, version).then((r) => {
      if (cancelled) {
        if (r.ok) void r.doc.pdf.loadingTask.destroy()
        return
      }
      loading.current = false
      const prev = stateRef.current
      const same = prev.url === url
      const j = jumpRef.current
      // Another file opens at the jump; a reload at a jump still pending, else where it was.
      const pending = j && (!same || j.seq !== handled.current) ? j.page : null
      const base: Shown<Doc> = same ? { doc: prev.doc, pageCount: prev.pageCount, page: current.current } : { doc: null, pageCount: 0, page: 0 }
      if (r.ok) {
        const l = landing(base.page, pending, r.pageCount)
        base.page = l.page
        if (j && pending !== null && l.jumpDone) handled.current = j.seq
      }
      const next = applyReload(base, r)
      if (r.ok && prev.doc && prev.doc !== r.doc) void prev.doc.pdf.loadingTask.destroy()
      if (!same && prev.doc && !r.ok) void prev.doc.pdf.loadingTask.destroy()
      current.current = next.page
      scrollTo.current = next.doc ? next.page : null
      setState({ ...next, url: r.ok || same ? url : null })
      cb.current.onPageCount(next.doc ? next.pageCount : null)
    })
    return () => {
      cancelled = true
    }
  }, [url, version])

  useEffect(() => () => void stateRef.current.doc?.pdf.loadingTask.destroy(), [])

  // Fit to width; pages re-render (debounced) when the width settles.
  useEffect(() => {
    const el = scroller.current!
    let timer: number | undefined
    const measure = () => setWidth(Math.max(0, el.clientWidth - 32))
    measure()
    const ro = new ResizeObserver(() => {
      window.clearTimeout(timer)
      timer = window.setTimeout(() => {
        const keep = current.current
        measure()
        scrollTo.current = keep
      }, 120)
    })
    ro.observe(el)
    return () => {
      ro.disconnect()
      window.clearTimeout(timer)
    }
  }, [])

  const pageEl = (i: number) => scroller.current?.querySelector<HTMLElement>(`[data-page="${i}"]`) ?? null

  // Restores the page after a load or resize.
  useLayoutEffect(() => {
    if (scrollTo.current === null || !state.doc) return
    const el = pageEl(scrollTo.current)
    if (el && scroller.current) scroller.current.scrollTop = el.offsetTop - 8
    scrollTo.current = null
  })

  // Jumps to a selected slide; a jump past the end waits for the reloaded document.
  useEffect(() => {
    if (!jump || jump.seq === handled.current || !state.doc || state.url !== url || loading.current) return
    const l = landing(current.current, jump.page, state.pageCount)
    if (l.jumpDone) handled.current = jump.seq
    const el = pageEl(l.page)
    if (el && scroller.current) scroller.current.scrollTop = el.offsetTop - 8
    current.current = l.page
  }, [jump, state.doc, state.url, state.pageCount, url])

  const onScroll = useCallback(() => {
    const s = scroller.current
    if (!s) return
    const box = s.getBoundingClientRect()
    const visible: { index: number; area: number }[] = []
    s.querySelectorAll<HTMLElement>('[data-page]').forEach((el) => {
      const r = el.getBoundingClientRect()
      const h = Math.min(r.bottom, box.bottom) - Math.max(r.top, box.top)
      if (h > 0) visible.push({ index: Number(el.dataset.page), area: h * r.width })
    })
    const atEnd = s.scrollTop + s.clientHeight >= s.scrollHeight - 2
    const best = mostVisiblePage(visible, atEnd)
    if (best !== null && best !== current.current) {
      current.current = best
      cb.current.onPage(best)
    }
  }, [])

  const raf = useRef(0)
  const scrolled = () => {
    cancelAnimationFrame(raf.current)
    raf.current = requestAnimationFrame(onScroll)
  }

  return (
    <div className="pdf-scroll" ref={scroller} onScroll={scrolled}>
      {state.doc ? (
        state.doc.sizes.map((size, i) => (
          <Page key={i} doc={state.doc!} index={i} size={size} width={width} root={scroller} />
        ))
      ) : (
        <div className="placeholder">{state.error === 'not built' ? 'Not built yet.' : state.error ? `Cannot show the PDF: ${state.error}` : 'Loading…'}</div>
      )}
      {state.doc && state.error && <div className="reload-error">Reload failed ({state.error}); showing the previous version.</div>}
    </div>
  )
}

function Page({ doc, index, size, width, root }: { doc: Doc; index: number; size: { w: number; h: number }; width: number; root: RefObject<HTMLDivElement | null> }) {
  const box = useRef<HTMLDivElement>(null)
  const [near, setNear] = useState(false)

  useEffect(() => {
    const io = new IntersectionObserver((e) => setNear(e[0].isIntersecting), { root: root.current, rootMargin: '150% 0px' })
    io.observe(box.current!)
    return () => io.disconnect()
  }, [root])

  useEffect(() => {
    const el = box.current!
    if (!near || width <= 0) {
      if (!near) el.replaceChildren()
      return
    }
    let task: RenderTask | null = null
    let cancelled = false
    doc.pdf
      .getPage(index + 1)
      .then((page) => {
        if (cancelled) return
        const dpr = window.devicePixelRatio || 1
        const viewport = page.getViewport({ scale: (width / size.w) * dpr })
        const canvas = document.createElement('canvas')
        canvas.width = Math.floor(viewport.width)
        canvas.height = Math.floor(viewport.height)
        task = page.render({ canvas, viewport })
        return task.promise.then(() => {
          if (!cancelled) el.replaceChildren(canvas)
        })
      })
      .catch(() => {
        // cancelled or the document was replaced
      })
    return () => {
      cancelled = true
      task?.cancel()
    }
  }, [doc, index, size.w, width, near])

  return (
    <div
      className="pdf-page"
      data-page={index}
      ref={box}
      style={{ width: width > 0 ? width : undefined, aspectRatio: `${size.w} / ${size.h}` }}
    />
  )
}
