import { useCallback, useEffect, useMemo, useRef, useState, type PointerEvent as ReactPointerEvent } from 'react'
import { api, fileUrl, pickFolder, subscribe } from './api'
import { BuildLog } from './BuildLog'
import { pageCountOf, type Jump } from './PdfView'
import { SettingsDialog } from './SettingsDialog'
import { Sidebar } from './Sidebar'
import { Terminal, type AgentRequest } from './Terminal'
import { Viewer, type Mode } from './Viewer'
import {
  groupDecks,
  HOOKS_UNREACHABLE_NOTICE,
  nextDeck,
  noticeAfterHooksReachable,
  nextSlide,
  prevDeck,
  prevSlide,
  type BuildStatus,
  type CourseSettings,
  type CourseView,
  type SlideView,
  type Target,
} from './state'

/** Base of the viewer's cache-busting versions (a new run never reuses an old URL). */
const BASE_VERSION = Date.now()
let seq = 0
const nextSeq = () => ++seq

export default function App() {
  const [course, setCourse] = useState<CourseView | null>(null)
  const [deck, setDeck] = useState<number | null>(null)
  const [slide, setSlide] = useState<number | null>(null)
  const [slides, setSlides] = useState<Record<number, SlideView[]>>({})
  const [pageCounts, setPageCounts] = useState<Record<string, number | null>>({})
  const [versions, setVersions] = useState<Record<string, number>>({})
  const [builds, setBuilds] = useState<Record<number, BuildStatus>>({})
  const [mode, setMode] = useState<Mode>('pdf')
  const [jump, setJump] = useState<Jump | null>(null)
  const [agentRequest, setAgentRequest] = useState<AgentRequest | null>(null)
  const [agentKind, setAgentKind] = useState<CourseSettings['agent']>('claude')
  const [recent, setRecent] = useState<string[]>([])
  const [showRecent, setShowRecent] = useState(false)
  const [showSettings, setShowSettings] = useState(false)
  const [showLog, setShowLog] = useState(false)
  const [logVersion, setLogVersion] = useState(0)
  const [notice, setNotice] = useState<string | null>(null)
  const [sideWidth, setSideWidth] = useState(260)
  const [termWidth, setTermWidth] = useState(560)

  const agentRunning = useRef(false)
  const live = useRef({ course, deck, slide, slides })
  live.current = { course, deck, slide, slides }

  const grouped = useMemo(() => groupDecks(course?.decks ?? []), [course])
  const numbers = useCallback(
    (d: number) => (live.current.course?.kind === 'pdf' ? [] : (live.current.slides[d] ?? []).map((s) => s.number)),
    [],
  )

  // MARK: data loading

  const loadSlides = useCallback(async (view: CourseView, decks: number[]) => {
    if (view.kind === 'pdf') return
    const loaded = await Promise.all(decks.map((i) => api.deckSlides(i).then((s) => [i, s] as const, () => [i, [] as SlideView[]] as const)))
    if (live.current.course !== view) return
    setSlides((old) => ({ ...old, ...Object.fromEntries(loaded) }))
  }, [])

  const countPages = useCallback(async (view: CourseView) => {
    if (view.kind !== 'pdf') return
    for (const d of view.decks) {
      const n = await pageCountOf(fileUrl(view.serve_root, d.pdf), Date.now())
      if (live.current.course !== view) return
      setPageCounts((old) => ({ ...old, [d.pdf]: n }))
    }
  }, [])

  const bump = useCallback((paths: (string | null)[]) => {
    const v = Date.now()
    setVersions((old) => {
      const next = { ...old }
      for (const p of paths) if (p) next[p] = v
      return next
    })
  }, [])

  const refreshSettings = useCallback(() => {
    api.getSettings().then((s) => setAgentKind(s.agent), () => {})
  }, [])

  // MARK: selection

  const select = useCallback((t: Target, jumpTo = true) => {
    setDeck(t.deck)
    setSlide(t.slide)
    if (jumpTo) setJump({ page: (t.slide ?? 1) - 1, seq: nextSeq() })
    api.select(t.deck, t.slide).catch((e) => setNotice(String(e)))
  }, [])

  /** Shows `view`; selects the entry with `keepPdf` (same course) or the initial entry. */
  const install = useCallback(
    (view: CourseView, keepPdf: string | null) => {
      const old = live.current
      live.current = { ...old, course: view }
      setCourse(view)
      setSlides({})
      setBuilds({})
      if (old.course?.root !== view.root) setPageCounts({})
      const kept = keepPdf === null ? -1 : view.decks.findIndex((d) => d.pdf === keepPdf)
      if (view.decks.length === 0) {
        setDeck(null)
        setSlide(null)
        setNotice('No decks or PDFs found in this folder.')
      } else if (kept >= 0) {
        select({ deck: kept, slide: old.slide }, false)
      } else {
        select({ deck: Math.min(view.initial_deck, view.decks.length - 1), slide: null })
      }
      void loadSlides(
        view,
        view.decks.map((_, i) => i),
      )
      void countPages(view)
      refreshSettings()
    },
    [select, loadSlides, countPages, refreshSettings],
  )

  const startAgent = (fresh: boolean, stop: boolean) => setAgentRequest({ seq: nextSeq(), fresh, stop })

  const openPath = useCallback(
    async (path: string) => {
      setShowRecent(false)
      setNotice(null)
      try {
        const prevRoot = live.current.course?.root
        const view = await api.openFolder(path)
        install(view, null)
        // Opening another course stopped its agent; the same course keeps a running one.
        if (view.root !== prevRoot || !agentRunning.current) startAgent(false, false)
      } catch (e) {
        setNotice(String(e))
      }
      api.recentFolders().then(setRecent, () => {})
    },
    [install],
  )

  // MARK: events

  useEffect(() => {
    api.recentFolders().then(setRecent, () => {})
    return subscribe({
      courseChanged: (view) => {
        const { course: old, deck: d } = live.current
        const sameRoot = old?.root === view.root
        const keep = sameRoot && d !== null ? (old?.decks[d]?.pdf ?? null) : null
        install(view, keep)
        if (!sameRoot) startAgent(false, false)
      },
      fileChanged: ({ deck_index }) => {
        const d = live.current.course?.decks[deck_index]
        if (!d) return
        bump([d.pdf, d.html])
        if (live.current.course?.kind === 'pdf') {
          const view = live.current.course
          void pageCountOf(fileUrl(view!.serve_root, d.pdf), Date.now()).then((n) => live.current.course === view && setPageCounts((o) => ({ ...o, [d.pdf]: n })))
        }
      },
      turnEnded: (t) => {
        const { course: view, deck: open } = live.current
        if (!view) return
        const changed = new Set(t.changed_decks)
        if (open !== null) changed.add(open)
        bump([...changed].flatMap((i) => [view.decks[i]?.pdf ?? null, view.decks[i]?.html ?? null]))
        if (view.kind === 'pdf') void countPages(view)
        else void loadSlides(view, [...changed])
        if (t.jump) select({ deck: t.jump[0], slide: t.jump[1] })
      },
      buildStatus: (b) => {
        setBuilds((old) => ({ ...old, [b.deck_index]: b }))
        if (b.state === 'ok' || b.state === 'failed') setLogVersion((v) => v + 1)
      },
      hooksUnreachable: () => setNotice(HOOKS_UNREACHABLE_NOTICE),
      // A false alarm (a trust or login prompt kept the first hook away): the notice goes.
      hooksReachable: () => setNotice(noticeAfterHooksReachable),
    })
  }, [install, bump, countPages, loadSlides, select])

  // ↑/↓ between slides, Alt+↑/↓ between decks (not while typing or in the terminal).
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'ArrowUp' && e.key !== 'ArrowDown') return
      const target = e.target as HTMLElement | null
      if (target?.closest('.terminal, input, select, textarea, .modal')) return
      const { course: view, deck: d, slide: s } = live.current
      if (!view || d === null) return
      const down = e.key === 'ArrowDown'
      const order = groupDecks(view.decks).order
      const t = e.altKey
        ? (down ? nextDeck : prevDeck)(order, d, numbers)
        : (down ? nextSlide : prevSlide)(order, d, s, numbers)
      e.preventDefault()
      if (t) select(t)
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [numbers, select])

  // MARK: actions

  const open = async () => {
    const p = await pickFolder().catch((e) => {
      setNotice(String(e))
      return null
    })
    if (p) await openPath(p)
  }

  const copyContext = async () => {
    try {
      await api.copyContext()
      setNotice('Context copied. Paste it into the agent with your prompt.')
    } catch (e) {
      setNotice(`Could not copy the context: ${String(e)}`)
    }
  }

  const current = course && deck !== null ? course.decks[deck] : null
  const deckSlides = deck !== null ? (slides[deck] ?? []) : []
  const pdfProject = course?.kind === 'pdf'
  const slideCount = pdfProject ? ((current && pageCounts[current.pdf]) ?? 0) : deckSlides.length

  const onPage = (index: number) => {
    if (deck === null) return
    const n = pdfProject ? index + 1 : deckSlides.length > 0 ? Math.min(index + 1, deckSlides.length) : index + 1
    if (n === slide) return
    setSlide(n)
    api.select(deck, n).catch(() => {})
  }

  const onHtmlSlide = (n: number) => {
    if (deck === null || n === slide) return
    setSlide(n)
    api.select(deck, n).catch(() => {})
  }

  const onPageCount = (n: number | null) => {
    if (current && pdfProject) setPageCounts((o) => ({ ...o, [current.pdf]: n }))
  }

  const onMode = (m: Mode) => {
    setMode(m)
    setJump({ page: (slide ?? 1) - 1, seq: nextSeq() })
  }

  return (
    <div className="app">
      <div className="toolbar">
        <button onClick={() => void open()}>Open folder…</button>
        <div className="menu-anchor">
          <button onClick={() => setShowRecent((v) => !v)} disabled={recent.length === 0}>
            Recent ▾
          </button>
          {showRecent && (
            <div className="menu" onMouseLeave={() => setShowRecent(false)}>
              {recent.map((r) => (
                <button key={r} onClick={() => void openPath(r)} title={r}>
                  {r}
                </button>
              ))}
            </div>
          )}
        </div>
        <button onClick={() => setShowSettings(true)} disabled={!course}>
          Settings
        </button>
        <span className="sep" />
        <button onClick={() => startAgent(false, true)} disabled={!course} title="Stop the agent and resume its last session">
          Restart agent
        </button>
        <button onClick={() => startAgent(true, true)} disabled={!course} title="Stop the agent and start a new session">
          New session
        </button>
        {agentKind === 'generic' && (
          <button onClick={() => void copyContext()} disabled={!course} title="Copy the context line for the agent">
            Copy context
          </button>
        )}
        <span className="spacer" />
        <span className="course-root" title={course?.root}>
          {course?.root ?? ''}
        </span>
      </div>
      {notice && (
        <div className="notice">
          <span>{notice}</span>
          <button onClick={() => setNotice(null)}>×</button>
        </div>
      )}
      <div className="main">
        <div className="pane side" style={{ width: sideWidth }}>
          {course ? (
            <Sidebar
              course={course}
              groups={grouped.groups}
              deck={deck}
              slide={slide}
              slides={deckSlides}
              pageCounts={pageCounts}
              builds={builds}
              onDeck={(i) => select({ deck: i, slide: null })}
              onSlide={(n) => deck !== null && select({ deck, slide: n })}
            />
          ) : (
            <div className="empty">Open a Marp course, a deck folder or a PDF project.</div>
          )}
        </div>
        <Splitter onDrag={(dx) => setSideWidth((w) => clamp(w + dx, 160, 600))} />
        <div className="pane center">
          {current ? (
            <Viewer
              deck={current}
              deckIndex={deck!}
              covered={showSettings || showRecent}
              mode={pdfProject ? 'pdf' : mode}
              onMode={onMode}
              slide={slide}
              slideCount={slideCount}
              version={(p) => versions[p] ?? BASE_VERSION}
              url={(p) => fileUrl(course!.serve_root, p)}
              jump={jump}
              build={deck !== null ? builds[deck] : undefined}
              onPage={onPage}
              onHtmlSlide={onHtmlSlide}
              onPageCount={onPageCount}
              onRebuild={() => deck !== null && api.rebuild(deck).catch((e) => setNotice(String(e)))}
              onLog={() => setShowLog((v) => !v)}
            />
          ) : (
            <div className="empty">{course ? 'Select a deck.' : 'No folder open.'}</div>
          )}
          {showLog && <BuildLog version={logVersion} onClose={() => setShowLog(false)} />}
        </div>
        <Splitter onDrag={(dx) => setTermWidth((w) => clamp(w - dx, 280, 1200))} />
        <div className="pane term" style={{ width: termWidth }}>
          {!course && <div className="term-hint">The agent starts here when a folder is open.</div>}
          <Terminal request={agentRequest} onRunning={(r) => (agentRunning.current = r)} />
        </div>
      </div>
      {showSettings && <SettingsDialog onClose={() => setShowSettings(false)} onSaved={refreshSettings} />}
    </div>
  )
}

const clamp = (v: number, lo: number, hi: number) => Math.min(Math.max(v, lo), hi)

/** A vertical divider that reports horizontal drags. */
function Splitter({ onDrag }: { onDrag: (dx: number) => void }) {
  const down = (e: ReactPointerEvent) => {
    let x = e.clientX
    const el = e.currentTarget as HTMLElement
    el.setPointerCapture(e.pointerId)
    document.body.classList.add('dragging')
    const move = (m: PointerEvent) => {
      onDrag(m.clientX - x)
      x = m.clientX
    }
    const up = () => {
      el.removeEventListener('pointermove', move)
      el.removeEventListener('pointerup', up)
      document.body.classList.remove('dragging')
    }
    el.addEventListener('pointermove', move)
    el.addEventListener('pointerup', up)
  }
  return <div className="splitter" onPointerDown={down} />
}
