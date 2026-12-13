import { HtmlView } from './HtmlView'
import { PdfView, type Jump } from './PdfView'
import type { BuildStatus, DeckView } from './state'

export type Mode = 'pdf' | 'html'

interface Props {
  deck: DeckView
  mode: Mode
  onMode: (m: Mode) => void
  slide: number | null
  slideCount: number
  version: (path: string) => number
  /** The `mpc` URL of a course file. */
  url: (path: string) => string | null
  jump: Jump | null
  build: BuildStatus | undefined
  onPage: (index: number) => void
  /** The HTML deck moved to `slide` by itself. */
  onHtmlSlide: (slide: number) => void
  onPageCount: (count: number | null) => void
  onRebuild: () => void
  onLog: () => void
}

function statusText(b: BuildStatus | undefined): string {
  if (!b) return ''
  switch (b.state) {
    case 'queued':
      return `${b.kind.toUpperCase()} build queued`
    case 'running':
      return `Building ${b.kind.toUpperCase()}…`
    case 'busy':
      return b.message || 'Machine busy, retrying…'
    case 'ok':
      return `${b.kind.toUpperCase()} built`
    case 'failed':
      return `${b.kind.toUpperCase()} build failed${b.message ? `: ${b.message}` : ''}`
  }
}

/** The deck's PDF or HTML, with the PDF | HTML switch (Marp decks) and the build status line. */
export function Viewer({ deck, mode, onMode, slide, slideCount, version, url, jump, build, onPage, onHtmlSlide, onPageCount, onRebuild, onLog }: Props) {
  const html = !deck.is_pdf_only && deck.html ? deck.html : null
  const showHtml = mode === 'html' && html !== null
  return (
    <div className="viewer">
      <div className="viewer-bar">
        {html !== null && (
          <div className="segmented" role="tablist">
            <button className={!showHtml ? 'on' : ''} onClick={() => onMode('pdf')}>
              PDF
            </button>
            <button className={showHtml ? 'on' : ''} onClick={() => onMode('html')}>
              HTML
            </button>
          </div>
        )}
        <span className="deck-title">{deck.name}</span>
        <span className="spacer" />
        {slide !== null && slideCount > 0 && (
          <span className="slide-pos">
            {slide} / {slideCount}
          </span>
        )}
      </div>
      <div className="viewer-body">
        {showHtml ? (
          <HtmlView url={url(html)} version={version(html)} slide={slide ?? 1} slideCount={slideCount} onSlide={onHtmlSlide} />
        ) : (
          <PdfView url={url(deck.pdf)} version={version(deck.pdf)} jump={jump} onPage={onPage} onPageCount={onPageCount} />
        )}
      </div>
      <div className={`status-line${build?.state === 'failed' ? ' failed' : ''}`}>
        <span className="status-text">{statusText(build)}</span>
        <span className="spacer" />
        {!deck.is_pdf_only && <button onClick={onRebuild}>Rebuild</button>}
        <button onClick={onLog}>Build log</button>
      </div>
    </div>
  )
}
