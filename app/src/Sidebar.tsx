import { useEffect, useRef } from 'react'
import { pageLabel, type BuildStatus, type CourseView, type Group, type SlideView } from './state'

interface Props {
  course: CourseView
  groups: Group[]
  deck: number | null
  slide: number | null
  slides: SlideView[]
  pageCounts: Record<string, number | null>
  builds: Record<number, BuildStatus>
  onDeck: (deck: number) => void
  onSlide: (slide: number) => void
}

const busy = (b?: BuildStatus) => b && (b.state === 'queued' || b.state === 'running' || b.state === 'busy')

/** Groups → decks → slides of the selected deck; PDF projects: applications → PDFs. */
export function Sidebar({ course, groups, deck, slide, slides, pageCounts, builds, onDeck, onSlide }: Props) {
  const list = useRef<HTMLDivElement>(null)
  const pdfProject = course.kind === 'pdf'

  // Keeps the selected row in view.
  useEffect(() => {
    list.current?.querySelector('.selected')?.scrollIntoView({ block: 'nearest' })
  }, [deck, slide])

  return (
    <div className="sidebar" ref={list} tabIndex={0}>
      {groups.map((g) => (
        <div key={g.group} className="group">
          {g.group && <div className="group-header">{g.group}</div>}
          {g.decks.map((i) => {
            const d = course.decks[i]
            const open = i === deck
            const b = builds[i]
            return (
              <div key={i}>
                <div className={`row deck${open && (slide === null || pdfProject) ? ' selected' : ''}${open ? ' open' : ''}`} onClick={() => onDeck(i)} title={d.pdf}>
                  {!pdfProject && <span className="chevron">{open ? '▾' : '▸'}</span>}
                  <span className="name">{d.name}</span>
                  {pdfProject && <span className="meta">{pageLabel(pageCounts[d.pdf])}</span>}
                  {busy(b) && <span className="badge" title={b!.message}>building…</span>}
                  {b?.state === 'failed' && <span className="badge failed" title={b.message}>failed</span>}
                </div>
                {open &&
                  !pdfProject &&
                  slides.map((s) => (
                    <div key={s.number} className={`row slide${slide === s.number ? ' selected' : ''}`} onClick={() => onSlide(s.number)} title={s.text}>
                      <span className="num">{s.number}</span>
                      <span className="name">{s.title || '(untitled)'}</span>
                    </div>
                  ))}
              </div>
            )
          })}
        </div>
      ))}
    </div>
  )
}
